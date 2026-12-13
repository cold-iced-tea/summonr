//! Model backends.
//! - `ollama/<model>` talks to a local Ollama server (`/api/chat`).
//! - `openai/<model>` talks to any OpenAI-compatible server (`/v1/chat/completions`,
//!   including OpenAI, OpenRouter, vLLM, llama-server, LM Studio).
//! - `anthropic/<model>` talks to an Anthropic Messages server (`/v1/messages`).
//! - Named providers in `config.yaml` (`providers.<name>`) map `<name>/<model>` to
//!   any of the three protocol families (`kind: openai | anthropic | ollama`) with
//!   a custom `url` and optional `api_key_env`, or to `kind: command`, a local
//!   program that answers on stdout (see `command_backend`).
//! - `mock/keyword` is a deterministic stand-in used by tests and dry demos; it
//!   is labeled as a mock everywhere it appears.

use crate::util::{AttunementLevel, ProviderConfig, SchemaMode, SeedMode};
use base64::Engine;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// One image carried to a vision-capable model.
#[derive(Clone)]
pub struct ImagePart {
    pub sha256: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for ImagePart {
    /// Never prints the bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePart")
            .field("sha256", &self.sha256)
            .field("mime", &self.mime)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// `Inline` sends the bytes; `Placeholder` is the record form (digest only).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImageMode {
    Inline,
    Placeholder,
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Error text for a request that carried images: no image base64 may
/// survive (servers often echo the input) and the text stays bounded.
fn scrub_error(err: String, images: &[ImagePart]) -> String {
    if images.is_empty() {
        return err;
    }
    let mut out = err;
    // Exact copies become sentinels first so the digest marker survives the
    // run elision below (a digest is itself 64 alphabet characters).
    for (n, i) in images.iter().enumerate() {
        out = out.replace(&b64(&i.bytes), &format!("\u{1}{n}\u{1}"));
    }
    // Truncated, `\/`-escaped or line-wrapped copies: elide any long run of
    // base64-looking characters.
    out = elide_base64_runs(&out);
    for (n, i) in images.iter().enumerate() {
        out = out.replace(&format!("\u{1}{n}\u{1}"), &format!("[sight:{}]", i.sha256));
    }
    match out.char_indices().nth(2000) {
        Some((at, _)) => {
            out.truncate(at);
            out.push_str("...[truncated]");
            out
        }
        None => out,
    }
}

/// Replace every run of 64 or more base64-alphabet characters (plus the
/// escape and line-break characters a server may add) with a marker.
fn elide_base64_runs(s: &str) -> String {
    const MARK: &str = "[sight:redacted]";
    let is_b64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '\\' | '/' | '+' | '=' | '\n' | '\r');
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().count() >= 64 {
            out.push_str(MARK);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in s.chars() {
        if is_b64(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn placeholder(img: &ImagePart) -> Value {
    json!({"sight": {"sha256": img.sha256, "mime": img.mime, "bytes": img.bytes.len()}})
}

/// Conservative upper-bound prompt token estimate: 3 characters per token
/// (rounded up), plus 256 tokens per attached image.
pub const CHARS_PER_TOKEN_ESTIMATE: u64 = 3;

/// The least context Ollama is asked for: its own default window.
pub const MIN_NUM_CTX: u64 = 4096;
/// Output room assumed when a step sets no generation cap.
pub const UNCAPPED_OUTPUT_ROOM: u64 = 2048;

/// How much context to ask Ollama to allocate for one request: enough for the
/// estimated prompt and output, rounded up to a power of two (so consecutive
/// requests mostly fit the context already loaded instead of reloading the
/// model), and never more than the model's window. Asking for the whole window
/// would allocate a KV cache for it: hundreds of thousands of tokens for many
/// current models, far beyond a small GPU.
pub fn ollama_num_ctx(needed: u64, window: u64) -> u64 {
    needed
        .max(MIN_NUM_CTX)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX)
        .min(window)
}
pub const IMAGE_TOKEN_ESTIMATE: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextWindow {
    pub tokens: u64,
    pub source: &'static str,
}

/// Conservative upper-bound estimate of prompt tokens before sending a request.
pub fn estimate_prompt_tokens(
    system: &str,
    user: &str,
    schema: Option<&Value>,
    schema_mode: Option<SchemaMode>,
    image_count: usize,
) -> u64 {
    let schema_chars = match (schema, schema_mode) {
        (Some(s), Some(SchemaMode::Prompt)) => {
            SCHEMA_IN_PROMPT.chars().count()
                + serde_json::to_string(s).map_or(0, |j| j.chars().count())
        }
        _ => 0,
    };
    let total_chars = system.chars().count() + user.chars().count() + schema_chars;
    (total_chars as u64)
        .div_ceil(CHARS_PER_TOKEN_ESTIMATE)
        .saturating_add((image_count as u64).saturating_mul(IMAGE_TOKEN_ESTIMATE))
}

#[derive(Clone, Copy, Debug)]
pub struct ContextBudget {
    pub window: ContextWindow,
    pub ollama_num_ctx: u64,
}

#[derive(Debug)]
pub struct ContextOverflow {
    pub estimated_prompt_tokens: u64,
    pub output_allowance: u64,
    pub required_tokens: u64,
    pub window: ContextWindow,
    pub message: String,
}

/// Resolve a model's context window, check that the estimated prompt + output
/// allowance fits, and compute the Ollama `num_ctx` allocation.
#[allow(clippy::too_many_arguments)]
pub fn check_context_window(
    cfg: &crate::util::Config,
    model_id: &str,
    settings: &BTreeMap<String, Value>,
    system: &str,
    user: &str,
    schema: Option<&Value>,
    schema_mode: Option<SchemaMode>,
    image_count: usize,
    cap: Option<GenerationCap>,
    allow_live: bool,
    timeout: Option<Duration>,
) -> Result<Option<ContextBudget>, ContextOverflow> {
    let Some(window) = resolve_context_window(cfg, model_id, settings, allow_live, timeout) else {
        return Ok(None);
    };
    let estimated_prompt_tokens =
        estimate_prompt_tokens(system, user, schema, schema_mode, image_count);
    let output_allowance = cap.map_or(0, |c| c.tokens);
    let required_tokens = estimated_prompt_tokens.saturating_add(output_allowance.max(1));
    if required_tokens > window.tokens {
        let message = format!(
            "context_window_exceeded: estimated prompt (~{estimated_prompt_tokens} tokens at {CHARS_PER_TOKEN_ESTIMATE} chars/token) + output allowance ({output_allowance} tokens) = {required_tokens} tokens exceeds `{model_id}` context window ({} tokens, from {})",
            window.tokens,
            window.source,
        );
        return Err(ContextOverflow {
            estimated_prompt_tokens,
            output_allowance,
            required_tokens,
            window,
            message,
        });
    }
    let output_room = cap.map_or(UNCAPPED_OUTPUT_ROOM, |c| c.tokens);
    let ollama_num_ctx = ollama_num_ctx(
        estimated_prompt_tokens.saturating_add(output_room),
        window.tokens,
    );
    Ok(Some(ContextBudget {
        window,
        ollama_num_ctx,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpProto { Ollama, OpenAi, Anthropic }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol { Http(HttpProto), Command, Mock }

impl Protocol {
    fn parse(kind: &str) -> Option<Self> {
        Some(match kind {
            "ollama" => Self::Http(HttpProto::Ollama),
            "openai" => Self::Http(HttpProto::OpenAi),
            "anthropic" => Self::Http(HttpProto::Anthropic),
            "command" => Self::Command,
            _ => return None,
        })
    }
}

impl HttpProto {
    fn chat_url(self, base: &str) -> String {
        match self {
            Self::Ollama => format!("{base}/api/chat"),
            Self::OpenAi => v1_endpoint(base, "chat/completions"),
            Self::Anthropic => v1_endpoint(base, "messages"),
        }
    }

    fn schema_path(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Ollama => Some(&["format"]),
            Self::OpenAi => Some(&["response_format", "json_schema", "schema"]),
            Self::Anthropic => None,
        }
    }

    fn headers<'a>(self, api_key: Option<&'a str>, bearer: &'a Option<String>) -> Vec<(&'static str, &'a str)> {
        match self {
            Self::Ollama => Vec::new(),
            Self::OpenAi => bearer.as_deref().map(|a| vec![("Authorization", a)]).unwrap_or_default(),
            Self::Anthropic => {
                let mut h = vec![("anthropic-version", "2023-06-01")];
                if let Some(k) = api_key { h.push(("x-api-key", k)); }
                h
            }
        }
    }
}

pub struct ChatReq<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub user: &'a str,
    pub schema: Option<&'a Value>,
    pub schema_order: Option<&'a crate::schema::SchemaOrder>,
    pub settings: &'a BTreeMap<String, Value>,
    /// Remaining time across this summon and all ancestors.
    pub timeout: Option<Duration>,
    /// Remaining total-token budget; generation must never exceed this.
    /// Prompt tokens are reported afterward, so this is not an exact cap on
    /// combined prompt + generation usage.
    pub max_output_tokens: Option<u64>,
    /// Owner-configured provider limit, independent of token accounting.
    pub provider_output_tokens: Option<u64>,
    /// Context to ask for, in tokens: sized to this request and capped by the
    /// model's window (see `ollama_num_ctx`). Forwarded as Ollama
    /// `options.num_ctx` when the step did not set `num_ctx` explicitly.
    pub context_window: Option<u64>,
    /// Images attached to the user turn, sent before the text.
    pub images: &'a [ImagePart],
    /// Whether the model is configured as resident (keeps Ollama `keep_alive: -1`).
    pub resident: bool,
}

impl ChatReq<'_> {
    fn generation_cap(&self, protocol: Protocol) -> Result<Option<GenerationCap>, String> {
        resolve_generation_cap(protocol, self.settings, self.max_output_tokens, self.provider_output_tokens)
    }

    fn wire_generation_cap(&self, protocol: Protocol) -> Result<Option<u64>, String> {
        match self.generation_cap(protocol)?.map(|cap| cap.tokens) {
            Some(0) => Err("no token mana remains for generation".into()),
            cap => Ok(cap),
        }
    }
}

pub struct ChatResp {
    pub content: String,
    pub done_reason: Option<String>,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub output_tokens: u64,
    pub load_ms: u64,
    pub prompt_ms: u64,
    pub eval_ms: u64,
    pub total_ms: u64,
    /// The exact body sent to the backend.
    pub payload: Value,
    /// A fingerprint supplied by this response, if the provider reports one.
    pub fingerprint: Option<String>,
    /// Whether the backend's decoder enforced the output schema.
    pub constrained: bool,
    /// How the HTTP request carried the schema (decoder, prompt, or none).
    pub schema_carried: &'static str,
    /// `exact` when the backend reported token counts, `estimated` otherwise.
    pub token_confidence: &'static str,
    /// Optional provider-reported USD cost converted to microdollars (e.g., OpenRouter `usage.cost`).
    pub provider_cost_microusd: Option<u64>,
}

impl ChatResp {
    pub fn basic(content: String, payload: Value, token_confidence: &'static str) -> Self {
        Self {
            content,
            done_reason: None,
            prompt_tokens: 0,
            cached_prompt_tokens: 0,
            output_tokens: 0,
            load_ms: 0,
            prompt_ms: 0,
            eval_ms: 0,
            total_ms: 0,
            payload,
            fingerprint: None,
            constrained: false,
            schema_carried: "none",
            token_confidence,
            provider_cost_microusd: None,
        }
    }
}

/// A registered provider, with the configuration it came from (a command
/// provider needs it to know which environment variables are secrets).
type Registered = (ProviderConfig, Option<std::sync::Arc<crate::util::Config>>);

fn provider_registry() -> &'static RwLock<BTreeMap<String, Registered>> {
    static REGISTRY: OnceLock<RwLock<BTreeMap<String, Registered>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Register custom providers. Providers are added or replaced by name, so
/// two configurations loaded in one process (as tests do) do not erase each
/// other's providers.
#[cfg_attr(not(test), allow(dead_code))]
pub fn register_providers(providers: &BTreeMap<String, ProviderConfig>) {
    if let Ok(mut guard) = provider_registry().write() {
        for (name, p) in providers {
            guard.insert(name.clone(), (p.clone(), None));
        }
    }
}

/// Register the providers of a loaded `config.yaml`.
pub fn register_config(cfg: &crate::util::Config) {
    let shared = std::sync::Arc::new(cfg.clone());
    if let Ok(mut guard) = provider_registry().write() {
        for (name, p) in &cfg.providers {
            guard.insert(name.clone(), (p.clone(), Some(shared.clone())));
        }
    }
}

fn lookup_provider(name: &str) -> Option<ProviderConfig> {
    lookup_registered(name).map(|(p, _)| p)
}

pub fn attunement_for(backend: &str, model: &str) -> Option<AttunementLevel> {
    lookup_provider(backend)?.resolved_attunement(model)
}

pub fn attunement_evidence(attunement: Option<AttunementLevel>) -> Value {
    match attunement {
        Some(level) => json!(level),
        None => json!("undeclared"),
    }
}

pub fn attunement_seed_warning(
    provider: &str,
    attunement: Option<AttunementLevel>,
    settings: &BTreeMap<String, Value>,
) -> Option<String> {
    (settings.contains_key("seed") && attunement.and_then(|level| level.seed) == Some(SeedMode::Ignored))
        .then(|| format!("seed is not honored by provider `{provider}`"))
}

fn lookup_registered(name: &str) -> Option<Registered> {
    provider_registry()
        .read()
        .ok()
        .and_then(|g| g.get(name).cloned())
}

/// Resolve the protocol family (`ollama`, `openai`, `anthropic`, `command`, `mock`)
/// and optional API key environment variable for a backend prefix.
fn resolve_protocol(backend: &str) -> Result<(Protocol, Option<String>), String> {
    if let Some(p) = lookup_provider(backend) {
        let kind = Protocol::parse(&p.kind).ok_or_else(|| {
            format!("provider `{backend}` has unsupported kind `{}`; use openai, anthropic, ollama, or command", p.kind)
        })?;
        let key = p
            .api_key_env
            .as_deref()
            .and_then(|env_name| std::env::var(env_name).ok())
            .filter(|s| !s.trim().is_empty());
        return Ok((kind, key));
    }
    match backend {
        "ollama" => Ok((Protocol::Http(HttpProto::Ollama), None)),
        "openai" => {
            let key = std::env::var("SUMMONR_OPENAI_API_KEY")
                .ok()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .filter(|s| !s.trim().is_empty());
            Ok((Protocol::Http(HttpProto::OpenAi), key))
        }
        "anthropic" => {
            let key = std::env::var("SUMMONR_ANTHROPIC_API_KEY")
                .ok()
                .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
                .filter(|s| !s.trim().is_empty());
            Ok((Protocol::Http(HttpProto::Anthropic), key))
        }
        "mock" => Ok((Protocol::Mock, None)),
        other => Err(format!(
            "backend `{other}` is not supported; use ollama/, openai/, anthropic/, mock/, or a provider configured in config.yaml"
        )),
    }
}

pub use summonr_proto::util::{split_model, validate_settings};

/// Maximum response body size accepted from a model backend (16 MiB).
const MAX_BACKEND_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum error body bytes read from a failing backend HTTP response (16 KiB).
const MAX_BACKEND_ERROR_BYTES: u64 = 16 * 1024;
/// Maximum characters retained in a redacted backend error message.
const MAX_BACKEND_ERROR_CHARS: usize = 16 * 1024;
/// Maximum concurrent/abandoned detached HTTPS helper threads.
const MAX_HTTPS_HELPER_THREADS: usize = 64;

static ACTIVE_HTTPS_HELPER_THREADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct HttpsHelperGuard;

impl HttpsHelperGuard {
    fn try_acquire() -> Result<Self, String> {
        use std::sync::atomic::Ordering;
        let mut cur = ACTIVE_HTTPS_HELPER_THREADS.load(Ordering::SeqCst);
        loop {
            if cur >= MAX_HTTPS_HELPER_THREADS {
                return Err(
                    "too many concurrent or abandoned HTTPS backend requests; try again later"
                        .into(),
                );
            }
            match ACTIVE_HTTPS_HELPER_THREADS.compare_exchange(
                cur,
                cur + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Ok(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for HttpsHelperGuard {
    fn drop(&mut self) {
        ACTIVE_HTTPS_HELPER_THREADS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "x-api-key" | "api-key" | "cookie"
    )
}

pub(crate) fn redact_backend_error(raw: &str, headers: &[(&str, &str)]) -> String {
    let mut out = raw.to_string();
    for (k, v) in headers {
        if !is_sensitive_header(k) || v.is_empty() {
            continue;
        }
        out = out.replace(v, "[REDACTED]");
        if let Some(tok) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            let tok = tok.trim();
            if !tok.is_empty() {
                out = out.replace(tok, "[REDACTED]");
            }
        }
    }
    // Also redact common echoed bearer tokens even if not in request headers.
    for prefix in ["Bearer ", "bearer "] {
        let mut search_from = 0;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel + prefix.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']'))
                .map_or(out.len(), |i| start + i);
            if end > start && &out[start..end] != "[REDACTED]" {
                out.replace_range(start..end, "[REDACTED]");
                search_from = start + "[REDACTED]".len();
            } else {
                search_from = end;
            }
        }
    }
    if let Some((at, _)) = out.char_indices().nth(MAX_BACKEND_ERROR_CHARS) {
        out.truncate(at);
        out.push_str("...[truncated]");
    }
    out
}

fn read_bounded_bytes(
    reader: impl std::io::Read,
    limit: u64,
) -> Result<(Vec<u8>, bool), std::io::Error> {
    use std::io::Read;
    let mut buf = Vec::new();
    reader.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    let exceeded = buf.len() as u64 > limit;
    if exceeded {
        buf.truncate(limit as usize);
    }
    Ok((buf, exceeded))
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    let timeout = timeout.unwrap_or(Duration::from_secs(1800));
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(timeout.min(Duration::from_secs(5)))
        .timeout(timeout)
        .build()
}

fn http(method: &str, url: &str, body: Option<&Value>) -> Result<Value, String> {
    http_with_headers(method, url, body, &[], None)
}

fn http_with_timeout(
    method: &str,
    url: &str,
    body: Option<&Value>,
    timeout: Option<Duration>,
) -> Result<Value, String> {
    http_with_headers(method, url, body, &[], timeout)
}

/// The message a request returns when its run was cancelled while waiting.
pub const CANCELLED: &str = "the run was cancelled while the backend was answering";

fn http_with_headers(
    method: &str,
    url: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
    timeout: Option<Duration>,
) -> Result<Value, String> {
    let raw = body.map(std::string::ToString::to_string);
    http_with_headers_raw(method, url, raw.as_deref(), headers, timeout)
}

fn http_with_headers_raw(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
    timeout: Option<Duration>,
) -> Result<Value, String> {
    let Some(cancel) = crate::cancel::current() else {
        return http_blocking_raw(method, url, body, headers, timeout);
    };
    // A plain-HTTP backend (a local Ollama) gets a socket Summonr owns and
    // closes on cancel, so the backend sees the hang-up and stops.
    if url.starts_with("http://") {
        return match crate::cancellable_http::request_raw(method, url, body, headers, timeout, &cancel) {
            crate::cancellable_http::Outcome::Done(r) => r,
            crate::cancellable_http::Outcome::Cancelled => Err(CANCELLED.into()),
        };
    }
    // ureq 2 cannot abort an HTTPS request in progress, so it runs on a
    // helper thread and this one returns as soon as the run is cancelled.
    // The abandoned request keeps its connection until the backend answers
    // or the timeout ends it (a server may go on generating until then).
    let guard = HttpsHelperGuard::try_acquire()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let (method, url) = (method.to_string(), url.to_string());
    let body = body.map(str::to_owned);
    let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    std::thread::spawn(move || {
        let _guard = guard;
        let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let _ = tx.send(http_blocking_raw(&method, &url, body.as_deref(), &headers, timeout));
    });
    loop {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("backend request thread ended without an answer".into())
            }
        }
    }
}

fn http_blocking_raw(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
    timeout: Option<Duration>,
) -> Result<Value, String> {
    let mut req = agent(timeout).request(method, url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let res = match body {
        Some(b) => req.set("Content-Type", "application/json").send_string(b),
        None => req.call(),
    };
    match res {
        Ok(r) => {
            if (300..400).contains(&r.status()) {
                return Err(format!(
                    "backend returned redirect status {} (redirects are disabled)",
                    r.status()
                ));
            }
            let (bytes, exceeded) = read_bounded_bytes(r.into_reader(), MAX_BACKEND_RESPONSE_BYTES)
                .map_err(|e| redact_backend_error(&format!("backend read failed: {e}"), headers))?;
            if exceeded {
                return Err(format!(
                    "backend response exceeded maximum size ({MAX_BACKEND_RESPONSE_BYTES} bytes)"
                ));
            }
            serde_json::from_slice::<Value>(&bytes)
                .map_err(|e| format!("backend sent unreadable JSON: {e}"))
        }
        Err(ureq::Error::Status(code, r)) => {
            let body_text = match read_bounded_bytes(r.into_reader(), MAX_BACKEND_ERROR_BYTES) {
                Ok((bytes, exceeded)) => {
                    let mut text = String::from_utf8_lossy(&bytes).trim().to_string();
                    if exceeded {
                        text.push_str("...[truncated]");
                    }
                    text
                }
                Err(_) => String::new(),
            };
            Err(format!(
                "backend returned {code}: {}",
                redact_backend_error(&body_text, headers)
            ))
        }
        Err(e) => Err(redact_backend_error(
            &format!("backend unreachable at {url}: {e}"),
            headers,
        )),
    }
}

fn v1_endpoint(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/{path}")
    } else {
        format!("{base}/v1/{path}")
    }
}

pub fn chat(base_url: &str, model_id: &str, req: ChatReq) -> Result<ChatResp, String> {
    chat_with_schema(base_url, model_id, req, None)
}

pub fn probe_chat(
    base_url: &str,
    model_id: &str,
    req: ChatReq,
    schema_in_prompt: bool,
) -> Result<ChatResp, String> {
    let mode = if schema_in_prompt { SchemaMode::Prompt } else { SchemaMode::Enforced };
    chat_with_schema(base_url, model_id, req, Some(mode))
}

fn chat_with_schema(
    base_url: &str,
    model_id: &str,
    req: ChatReq,
    schema_override: Option<SchemaMode>,
) -> Result<ChatResp, String> {
    let (backend, model) = split_model(model_id)?;
    let (kind, api_key) = resolve_protocol(backend)?;
    let schema_mode = schema_override.or_else(|| attunement_for(backend, model).and_then(|level| level.schema));
    match kind {
        Protocol::Http(proto) => {
            http_chat(proto, base_url, backend, model, api_key.as_deref(), req, schema_mode)
        }
        Protocol::Mock => Ok(mock_chat(req)),
        Protocol::Command => {
            let (p, cfg) = lookup_registered(backend).ok_or_else(|| format!("provider `{backend}` is not configured"))?;
            crate::command_backend::chat(backend, model, &p, cfg.as_deref(), req)
        }
    }
}

/// Build the exact outgoing request payload for `model_id` before dispatch.
pub fn payload(model_id: &str, req: &ChatReq) -> Result<Value, String> {
    let (backend, model) = split_model(model_id)?;
    let (kind, _) = resolve_protocol(backend)?;
    let schema_mode = attunement_for(backend, model).and_then(|level| level.schema);
    match kind {
        Protocol::Http(proto) => http_payload(proto, backend, model, req, ImageMode::Placeholder, schema_mode),
        Protocol::Mock => {
            let mut p = json!({
                "backend": "mock",
                "model": model_id,
                "system": req.system,
                "user": req.user
            });
            if !req.images.is_empty() {
                p["images"] = json!(req.images.iter().map(|i| &i.sha256).collect::<Vec<_>>());
            }
            Ok(p)
        }
        Protocol::Command => {
            let p = lookup_provider(backend).ok_or_else(|| format!("provider `{backend}` is not configured"))?;
            crate::command_backend::payload(backend, model, &p, req)
        }
    }
}

/// Check settings with the same payload builders used for real requests.
pub fn validate_model_settings(
    model_id: &str,
    settings: &BTreeMap<String, Value>,
    schema: Option<&Value>,
) -> Result<(), String> {
    let (provider, model) = split_model(model_id)?;
    let (kind, _) = resolve_protocol(provider)?;
    let req = ChatReq {
        model,
        system: "",
        user: "",
        schema,
        schema_order: None,
        settings,
        timeout: None,
        max_output_tokens: None,
        provider_output_tokens: None,
        context_window: None,
        images: &[],
        resident: false,
    };
    let schema_mode = attunement_for(provider, model).and_then(|level| level.schema);
    match kind {
        Protocol::Http(proto) => {
            http_payload(proto, provider, model, &req, ImageMode::Placeholder, schema_mode).map(|_| ())
        }
        // These backends have no backend-specific setting restrictions.
        Protocol::Mock | Protocol::Command => Ok(()),
    }
}

#[derive(Clone, Copy, Debug)]
struct OllamaShowInfo {
    vision: bool,
    context_window: Option<u64>,
}

/// Extract a model's context window from an Ollama `/api/show` payload:
/// `model_info.*.context_length` and/or loaded `num_ctx` (from `parameters`,
/// top-level `num_ctx`, or `details.num_ctx`). When both are present, returns
/// the smaller so a Modelfile `num_ctx` cap is respected.
pub fn parse_ollama_context_window(show: &Value) -> Option<u64> {
    let model_ctx = show
        .get("model_info")
        .and_then(Value::as_object)
        .and_then(|info| {
            info.iter()
                .filter(|(k, _)| *k == "context_length" || k.ends_with(".context_length"))
                .filter_map(|(_, v)| v.as_u64().filter(|&n| n > 0))
                .min()
        });
    let param_num_ctx = show
        .get("parameters")
        .and_then(Value::as_str)
        .and_then(|params| {
            params.lines().find_map(|line| {
                let mut parts = line.split_whitespace();
                if parts.next() == Some("num_ctx") {
                    parts
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .filter(|&n| n > 0)
                } else {
                    None
                }
            })
        });
    let field_num_ctx = show
        .get("num_ctx")
        .or_else(|| show.get("details").and_then(|d| d.get("num_ctx")))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    let loaded_num_ctx = param_num_ctx.or(field_num_ctx);
    match (model_ctx, loaded_num_ctx) {
        (Some(m), Some(n)) => Some(m.min(n)),
        (Some(m), None) => Some(m),
        (None, Some(n)) => Some(n),
        (None, None) => None,
    }
}

fn cached_ollama_show_info(base_url: &str, model: &str) -> Option<OllamaShowInfo> {
    ollama_show_cache()
        .lock()
        .ok()
        .and_then(|c| c.get(&(base_url.to_string(), model.to_string())).copied())
}

fn ollama_show_cache() -> &'static Mutex<HashMap<(String, String), OllamaShowInfo>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String), OllamaShowInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ollama_show_info(
    base_url: &str,
    model: &str,
    timeout: Option<Duration>,
    refresh: bool,
) -> Result<OllamaShowInfo, String> {
    let cache = ollama_show_cache();
    let key = (base_url.to_string(), model.to_string());
    if !refresh {
        if let Some(info) = cache.lock().ok().and_then(|c| c.get(&key).copied()) {
            return Ok(info);
        }
    }
    let r = http_with_timeout(
        "POST",
        &format!("{base_url}/api/show"),
        Some(&json!({"model": model})),
        timeout,
    )?;
    let vision = r["capabilities"]
        .as_array()
        .is_some_and(|c| c.iter().any(|x| x.as_str() == Some("vision")));
    let info = OllamaShowInfo {
        vision,
        context_window: parse_ollama_context_window(&r),
    };
    if let Ok(mut c) = cache.lock() {
        c.insert(key, info);
    }
    Ok(info)
}

/// Query Ollama `/api/show` fresh for `model` and return its learned context window.
pub fn probe_ollama_context_window(base_url: &str, model: &str) -> Option<u64> {
    ollama_show_info(base_url, model, Some(Duration::from_secs(5)), true)
        .ok()
        .and_then(|info| info.context_window)
}

/// Resolve a model's context window from config (`providers.<name>.context` /
/// `attunement`), or—for Ollama—from the `/api/show` cache (and live `/api/show`
/// when `allow_live` is true), capped by any explicit step `num_ctx`.
pub fn resolve_context_window(
    cfg: &crate::util::Config,
    model_id: &str,
    settings: &BTreeMap<String, Value>,
    allow_live: bool,
    timeout: Option<Duration>,
) -> Option<ContextWindow> {
    let mut window = cfg
        .configured_context_window(model_id)
        .map(|(tokens, source)| ContextWindow { tokens, source });
    if window.is_none() {
        if let Ok((backend, model)) = split_model(model_id) {
            let is_ollama = cfg
                .providers
                .get(backend)
                .map_or(backend == "ollama", |p| p.kind == "ollama");
            if is_ollama {
                let base_url = cfg.backend_url_for(model_id);
                let info = if allow_live {
                    ollama_show_info(&base_url, model, timeout, false).ok()
                } else {
                    cached_ollama_show_info(&base_url, model)
                };
                if let Some(tokens) = info.and_then(|i| i.context_window) {
                    window = Some(ContextWindow {
                        tokens,
                        source: "ollama_show",
                    });
                }
            }
        }
    }
    if let Some(step_ctx) = settings
        .get("num_ctx")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
    {
        window = Some(match window {
            Some(w) if w.tokens <= step_ctx => w,
            _ => ContextWindow {
                tokens: step_ctx,
                source: "step_setting",
            },
        });
    }
    window
}

/// Whether `model_id`'s backend can take images. Ollama is asked once per
/// `(url, model)` and must list the `vision` capability.
pub fn supports_images(base_url: &str, model_id: &str, timeout: Option<Duration>) -> Result<(), String> {
    let (backend, model) = split_model(model_id)?;
    let (kind, _) = resolve_protocol(backend)?;
    match kind {
        Protocol::Command => {
            return Err(format!(
                "model `{model_id}` is a command provider, which takes text only, not images"
            ))
        }
        Protocol::Http(HttpProto::Ollama) => {}
        Protocol::Http(HttpProto::OpenAi | HttpProto::Anthropic) | Protocol::Mock => return Ok(()),
    }
    let vision = ollama_show_info(base_url, model, timeout, false)?.vision;
    if vision {
        Ok(())
    } else {
        Err(format!("model `{model_id}` does not support images"))
    }
}

fn parse_provider_cost_microusd(v: &Value) -> Option<u64> {
    let usd = v.as_f64()?;
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    let micro = (usd * 1_000_000.0).ceil();
    if micro > u64::MAX as f64 {
        None
    } else {
        Some(micro as u64)
    }
}

fn http_payload(
    proto: HttpProto,
    provider: &str,
    model: &str,
    req: &ChatReq,
    mode: ImageMode,
    schema_mode: Option<SchemaMode>,
) -> Result<Value, String> {
    match proto {
        HttpProto::Ollama => ollama_payload(provider, model, req, mode, schema_mode),
        HttpProto::OpenAi => openai_payload(provider, model, req, mode, schema_mode),
        HttpProto::Anthropic => anthropic_payload(model, req, mode),
    }
}

fn http_chat(
    proto: HttpProto,
    base: &str,
    provider: &str,
    model: &str,
    api_key: Option<&str>,
    req: ChatReq,
    schema_mode: Option<SchemaMode>,
) -> Result<ChatResp, String> {
    let timeout = req.timeout;
    let body = http_payload(proto, provider, model, &req, ImageMode::Inline, schema_mode)?;
    // Anthropic Messages API without forced tool-use checks schema afterward.
    let schema_carried = match proto {
        HttpProto::Anthropic => "none",
        HttpProto::Ollama | HttpProto::OpenAi => http_schema_carried(req.schema, schema_mode),
    };
    let recorded = if req.images.is_empty() {
        body.clone()
    } else {
        http_payload(proto, provider, model, &req, ImageMode::Placeholder, schema_mode)?
    };
    let wire = match proto.schema_path() {
        Some(path) => crate::schema::serialize_body_with_ordered_schema(&body, path, req.schema_order),
        None => body.to_string(),
    };
    let bearer = api_key.map(|k| format!("Bearer {k}"));
    let headers = proto.headers(api_key, &bearer);
    let url = proto.chat_url(base);
    let started = Instant::now();
    let r = http_with_headers_raw("POST", &url, Some(&wire), &headers, timeout)
        .map_err(|e| scrub_error(e, req.images))?;
    let (content, done_reason, prompt_tokens, cached_prompt_tokens, output_tokens, timings, provider_cost_microusd) =
        match proto {
            HttpProto::Ollama => {
                let ns = |k: &str| r.get(k).and_then(Value::as_u64).unwrap_or(0) / 1_000_000;
                (
                    r["message"]["content"].as_str(),
                    r["done_reason"].as_str().map(String::from),
                    r.get("prompt_eval_count").and_then(Value::as_u64),
                    0,
                    r.get("eval_count").and_then(Value::as_u64),
                    (ns("load_duration"), ns("prompt_eval_duration"), ns("eval_duration")),
                    None,
                )
            }
            HttpProto::OpenAi => {
                let choice = r["choices"]
                    .as_array()
                    .and_then(|c| c.first())
                    .ok_or("backend response has no choices")?;
                (
                    choice["message"]["content"].as_str(),
                    choice["finish_reason"].as_str().map(String::from),
                    r["usage"]["prompt_tokens"].as_u64(),
                    r["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
                    r["usage"]["completion_tokens"].as_u64(),
                    (0, 0, 0),
                    parse_provider_cost_microusd(&r["usage"]["cost"]),
                )
            }
            HttpProto::Anthropic => {
                let cached = r["usage"]["cache_read_input_tokens"].as_u64().unwrap_or(0);
                let text = r["content"]
                    .as_array()
                    .and_then(|bs| bs.iter().find_map(|b| b.get("text").and_then(Value::as_str)));
                let stop = r["stop_reason"]
                    .as_str()
                    .map(|s| if s == "max_tokens" { "length" } else { s }.to_string());
                (
                    text,
                    stop,
                    r["usage"]["input_tokens"].as_u64().map(|u| u.saturating_add(cached)),
                    cached,
                    r["usage"]["output_tokens"].as_u64(),
                    (0, 0, 0),
                    None,
                )
            }
        };
    let content = content.ok_or("backend response has no text content")?.to_string();
    let confidence = if prompt_tokens.is_some() && output_tokens.is_some() { "exact" } else { "unknown" };
    let mut resp = ChatResp::basic(content, recorded, confidence);
    resp.done_reason = done_reason;
    resp.prompt_tokens = prompt_tokens.unwrap_or(0);
    resp.cached_prompt_tokens = cached_prompt_tokens;
    resp.output_tokens = output_tokens.unwrap_or(0);
    (resp.load_ms, resp.prompt_ms, resp.eval_ms) = timings;
    resp.total_ms = started.elapsed().as_millis() as u64;
    resp.fingerprint = r["system_fingerprint"].as_str().map(str::to_owned);
    resp.schema_carried = schema_carried;
    resp.constrained = schema_carried == "decoder";
    resp.provider_cost_microusd = provider_cost_microusd;
    Ok(resp)
}

#[derive(Clone, Copy)]
pub struct GenerationCap {
    pub tokens: u64,
    pub source: &'static str,
}

pub fn model_generation_cap(
    cfg: &crate::util::Config,
    model: &str,
    settings: &BTreeMap<String, Value>,
    remaining_tokens: Option<u64>,
) -> Result<Option<GenerationCap>, String> {
    let (name, _) = split_model(model)?;
    let kind = cfg.providers.get(name).map_or(name, |provider| provider.kind.as_str());
    let protocol = Protocol::parse(kind).unwrap_or(Protocol::Mock);
    resolve_generation_cap(protocol, settings, remaining_tokens, cfg.provider_output_cap(model))
}

fn resolve_generation_cap(
    protocol: Protocol,
    settings: &BTreeMap<String, Value>,
    remaining_tokens: Option<u64>,
    provider_tokens: Option<u64>,
) -> Result<Option<GenerationCap>, String> {
    if protocol == Protocol::Command {
        return Ok(None);
    }
    let mut explicit: Option<u64> = None;
    if let Some(v) = settings.get("max_tokens") {
        let n = v.as_i64().ok_or("max_tokens must be an integer")?;
        if n < 1 {
            return Err("max_tokens must be at least 1".into());
        }
        explicit = Some(n as u64);
    }
    if let Some(v) = settings.get("num_predict") {
        let n = v.as_i64().ok_or("num_predict must be an integer")?;
        if n < 1 {
            return Err("num_predict must be at least 1".into());
        }
        let np = n as u64;
        explicit = Some(explicit.map_or(np, |m| m.min(np)));
    }
    let cap = [(remaining_tokens, "mana"), (provider_tokens, "provider"), (explicit, "ritual")]
        .into_iter()
        .filter_map(|(tokens, source)| tokens.map(|tokens| (tokens, source)))
        .min_by_key(|(tokens, _)| *tokens)
        .map(|(tokens, source)| GenerationCap { tokens: tokens.min(i32::MAX as u64), source });
    Ok(cap.or((protocol == Protocol::Http(HttpProto::Anthropic))
        .then_some(GenerationCap { tokens: 4096, source: "backend_default" })))
}

/// `think: false` asks for what a backend without a thinking switch already
/// does, so it is accepted and sent nowhere; `think: true` is refused rather
/// than silently dropped.
fn thinking_off(backend: &str, v: &Value) -> Result<(), String> {
    if v.as_bool() == Some(false) {
        Ok(())
    } else {
        Err(format!(
            "setting `think: true` is not supported by the {backend} backend; only the ollama backend forwards `think`"
        ))
    }
}

pub const SCHEMA_IN_PROMPT: &str =
    "\n\nRespond with only a JSON object that matches this JSON Schema:\n";

fn prepare_schema<'a>(
    provider: &str,
    req: &ChatReq<'a>,
    schema_mode: Option<SchemaMode>,
) -> Result<(Cow<'a, str>, Option<&'a Value>), String> {
    let Some(schema) = req.schema else {
        return Ok((Cow::Borrowed(req.user), None));
    };
    match schema_mode {
        Some(SchemaMode::None) => Err(format!(
            "provider `{provider}` is attuned `schema: none`; this step needs a schema"
        )),
        Some(SchemaMode::Prompt) => {
            let schema = crate::schema::serialize_with_order(schema, req.schema_order);
            Ok((Cow::Owned(format!("{}{SCHEMA_IN_PROMPT}{schema}", req.user)), None))
        }
        Some(SchemaMode::Enforced) | None => Ok((Cow::Borrowed(req.user), Some(schema))),
    }
}

fn http_schema_carried(schema: Option<&Value>, schema_mode: Option<SchemaMode>) -> &'static str {
    match (schema, schema_mode) {
        (None, _) | (_, Some(SchemaMode::None)) => "none",
        (Some(_), Some(SchemaMode::Prompt)) => "prompt",
        (Some(_), Some(SchemaMode::Enforced) | None) => "decoder",
    }
}

pub(crate) fn ollama_payload(
    provider: &str,
    model: &str,
    req: &ChatReq,
    mode: ImageMode,
    schema_mode: Option<SchemaMode>,
) -> Result<Value, String> {
    validate_settings(req.settings)?;
    let (user_text, decoder_schema) = prepare_schema(provider, req, schema_mode)?;
    let mut options = serde_json::Map::new();
    let mut think = Value::Bool(false);
    for (k, v) in req.settings {
        match k.as_str() {
            "think" => think = v.clone(),
            "temperature" | "seed" | "num_predict" | "num_ctx" | "top_p" | "top_k" => {
                options.insert(k.clone(), v.clone());
            }
            "max_tokens" => {
                options.insert("num_predict".into(), v.clone());
            }
            other => {
                return Err(format!(
                    "setting `{other}` is not supported by the ollama backend"
                ))
            }
        }
    }
    if let Some(capped) = req.wire_generation_cap(Protocol::Http(HttpProto::Ollama))? {
        options.insert("num_predict".into(), json!(capped));
    }
    if !options.contains_key("num_ctx") {
        if let Some(ctx) = req.context_window {
            options.insert("num_ctx".into(), json!(ctx));
        }
    }
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        messages.push(json!({"role": "system", "content": req.system}));
    }
    let mut user = json!({"role": "user", "content": user_text});
    if !req.images.is_empty() {
        user["images"] = Value::Array(
            req.images
                .iter()
                .map(|i| match mode {
                    ImageMode::Inline => json!(b64(&i.bytes)),
                    ImageMode::Placeholder => placeholder(i),
                })
                .collect(),
        );
    }
    messages.push(user);
    let keep_alive = if req.resident { json!(-1) } else { json!("10m") };
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": false,
        "think": think,
        "options": options,
        "keep_alive": keep_alive,
    });
    if let Some(s) = decoder_schema {
        body["format"] = s.clone();
    }
    Ok(body)
}

fn multimodal_content(
    images: &[ImagePart],
    text: &str,
    mode: ImageMode,
    inline: impl Fn(&ImagePart) -> Value,
) -> Value {
    if images.is_empty() {
        return json!(text);
    }
    let mut parts: Vec<Value> = images
        .iter()
        .map(|i| match mode {
            ImageMode::Inline => inline(i),
            ImageMode::Placeholder => placeholder(i),
        })
        .collect();
    parts.push(json!({"type": "text", "text": text}));
    Value::Array(parts)
}

pub(crate) fn openai_payload(
    provider: &str,
    model: &str,
    req: &ChatReq,
    mode: ImageMode,
    schema_mode: Option<SchemaMode>,
) -> Result<Value, String> {
    validate_settings(req.settings)?;
    let (user_text, decoder_schema) = prepare_schema(provider, req, schema_mode)?;
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        messages.push(json!({"role": "system", "content": req.system}));
    }
    let content = multimodal_content(req.images, &user_text, mode, |i| {
        json!({"type": "image_url", "image_url": {
            "url": format!("data:{};base64,{}", i.mime, b64(&i.bytes))
        }})
    });
    messages.push(json!({"role": "user", "content": content}));
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": false,
    });
    for (k, v) in req.settings {
        match k.as_str() {
            "temperature" | "top_p" | "seed" => {
                body[k.as_str()] = v.clone();
            }
            "max_tokens" | "num_predict" => {}
            "think" => thinking_off("openai", v)?,
            other => {
                return Err(format!(
                    "setting `{other}` is not supported by the openai backend"
                ))
            }
        }
    }
    if let Some(capped) = req.wire_generation_cap(Protocol::Http(HttpProto::OpenAi))? {
        body["max_tokens"] = json!(capped);
    }
    if let Some(s) = decoder_schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {
                "name": "summonr_output",
                "strict": true,
                "schema": s,
            }
        });
    }
    Ok(body)
}

pub(crate) fn anthropic_payload(
    model: &str,
    req: &ChatReq,
    mode: ImageMode,
) -> Result<Value, String> {
    validate_settings(req.settings)?;
    let capped = req.wire_generation_cap(Protocol::Http(HttpProto::Anthropic))?;
    let content = multimodal_content(req.images, req.user, mode, |i| {
        json!({"type": "image", "source": {
            "type": "base64", "media_type": i.mime, "data": b64(&i.bytes)
        }})
    });
    let mut body = json!({
        "model": model,
        "max_tokens": capped,
        "messages": [{"role": "user", "content": content}],
        "stream": false,
    });
    if !req.system.is_empty() {
        body["system"] = json!(req.system);
    }
    for (k, v) in req.settings {
        match k.as_str() {
            "temperature" | "top_p" | "top_k" => {
                body[k.as_str()] = v.clone();
            }
            "max_tokens" | "num_predict" => {}
            "think" => thinking_off("anthropic", v)?,
            other => {
                return Err(format!(
                    "setting `{other}` is not supported by the anthropic backend"
                ))
            }
        }
    }
    Ok(body)
}

/// Ask the backend to unload a model. Returns a short description of what
/// happened for the elegy.
pub fn unload(base_url: &str, model_id: &str) -> String {
    let Ok((backend, model)) = split_model(model_id) else {
        return "not applicable".into();
    };
    match resolve_protocol(backend) {
        Ok((Protocol::Http(HttpProto::Ollama), _)) => {
            let body = json!({"model": model, "keep_alive": 0});
            match http("POST", &format!("{base_url}/api/generate"), Some(&body)) {
                Ok(_) => "unload requested".into(),
                Err(e) => format!("unload failed: {e}"),
            }
        }
        Ok((Protocol::Http(HttpProto::OpenAi | HttpProto::Anthropic), _)) => {
            "not applicable (stateless HTTP backend)".into()
        }
        Ok((Protocol::Command, _)) => {
            "not applicable (command backend; each call is its own process)".into()
        }
        Ok((Protocol::Mock, _)) => "not applicable (mock backend)".into(),
        Err(_) => "not applicable".into(),
    }
}

struct FingerprintCache {
    ollama_timeout: Option<Duration>,
    ollama: BTreeMap<String, (Option<Value>, Option<String>)>,
    v1: BTreeMap<(String, String), Option<Value>>,
}

impl FingerprintCache {
    fn new(ollama_timeout: Option<Duration>) -> Self {
        Self {
            ollama_timeout,
            ollama: BTreeMap::new(),
            v1: BTreeMap::new(),
        }
    }

    fn get(&mut self, base_url: &str, model_id: &str) -> Value {
        let Ok((backend, model)) = split_model(model_id) else {
            return json!({"backend": "unknown", "model": model_id, "digest": "unknown", "attunement": "undeclared"});
        };
        let mut print = match resolve_protocol(backend) {
            Ok((Protocol::Http(HttpProto::Ollama), _)) => {
                let timeout = self.ollama_timeout;
                let (tags, version) = self.ollama.entry(base_url.to_string()).or_insert_with(|| {
                    (
                        http_with_timeout("GET", &format!("{base_url}/api/tags"), None, timeout).ok(),
                        http_with_timeout("GET", &format!("{base_url}/api/version"), None, timeout)
                            .ok()
                            .and_then(|v| v["version"].as_str().map(String::from)),
                    )
                });
                ollama_print(backend, model, tags.as_ref(), version.as_deref())
            }
            Ok((Protocol::Http(proto @ (HttpProto::OpenAi | HttpProto::Anthropic)), api_key)) => {
                let models = self
                    .v1
                    .entry((backend.to_string(), base_url.to_string()))
                    .or_insert_with(|| fetch_v1_models(proto, base_url, api_key.as_deref()));
                openai_print(backend, model, models.as_ref())
            }
            Ok((Protocol::Mock, _)) => json!({"backend": "mock", "model": model, "digest": "mock"}),
            Ok((Protocol::Command, _)) => match lookup_provider(backend) {
                Some(p) => crate::command_backend::fingerprint(backend, model, &p),
                None => json!({"backend": backend, "model": model, "digest": "unknown"}),
            },
            Err(_) => json!({"backend": "unknown", "model": model_id, "digest": "unknown"}),
        };
        print["attunement"] = attunement_evidence(attunement_for(backend, model));
        print
    }
}

/// Whatever identifies the model the backend would actually run. Used to
/// notice that a ritual's baseline no longer describes its backend.
#[cfg(test)]
pub fn fingerprint(base_url: &str, model_id: &str) -> Value {
    FingerprintCache::new(None).get(base_url, model_id)
}

pub fn probe_fingerprint(base_url: &str, model_id: &str) -> Value {
    FingerprintCache::new(Some(Duration::from_secs(5))).get(base_url, model_id)
}

fn fetch_v1_models(proto: HttpProto, base_url: &str, api_key: Option<&str>) -> Option<Value> {
    let url = v1_endpoint(base_url, "models");
    let bearer = api_key.map(|k| format!("Bearer {k}"));
    let headers = proto.headers(api_key, &bearer);
    http_with_headers("GET", &url, None, &headers, Some(Duration::from_secs(5))).ok()
}

/// Discover the model IDs advertised by an inference provider before a demo run.
pub fn served_models(cfg: &crate::util::Config, provider: &str) -> Result<Vec<String>, String> {
    let (kind, key) = resolve_protocol(provider)?;
    let url = cfg.backend_url_for(&format!("{provider}/models"));
    let models = match kind {
        Protocol::Http(HttpProto::Ollama) => {
            http_with_timeout("GET", &format!("{url}/api/tags"), None, Some(Duration::from_secs(5)))?
        }
        Protocol::Http(proto @ (HttpProto::OpenAi | HttpProto::Anthropic)) => {
            fetch_v1_models(proto, &url, key.as_deref())
                .ok_or_else(|| format!("cannot list models from provider {provider}"))?
        }
        Protocol::Command | Protocol::Mock => {
            return Err("the demo requires an Ollama, OpenAI-compatible, or Anthropic model".into())
        }
    };
    let (list, name) = if kind == Protocol::Http(HttpProto::Ollama) {
        ("models", "name")
    } else {
        ("data", "id")
    };
    Ok(models[list].as_array().into_iter().flatten()
        .filter_map(|entry| entry[name].as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Fingerprints for several models, asking an Ollama or `/v1/models` server
/// once per endpoint rather than once per model.
#[cfg_attr(not(test), allow(dead_code))]
pub fn fingerprints(
    base_url: &str,
    sites: &BTreeSet<String>,
) -> serde_json::Map<String, Value> {
    fingerprints_with_resolver(sites, |_| base_url.to_string())
}

/// Fingerprints for several models using each site's configured endpoint URL.
pub fn fingerprints_for_cfg(
    cfg: &crate::util::Config,
    sites: &BTreeSet<String>,
) -> serde_json::Map<String, Value> {
    fingerprints_with_resolver(sites, |m| cfg.backend_url_for(m))
}

fn fingerprints_with_resolver(
    sites: &BTreeSet<String>,
    resolve_url: impl Fn(&str) -> String,
) -> serde_json::Map<String, Value> {
    let mut cache = FingerprintCache::new(None);
    sites
        .iter()
        .map(|m| {
            let url = resolve_url(m);
            (m.clone(), cache.get(&url, m))
        })
        .collect()
}

fn ollama_print(backend: &str, model: &str, tags: Option<&Value>, version: Option<&str>) -> Value {
    let entry = tags.and_then(|t| {
        t["models"].as_array().and_then(|ms| {
            ms.iter()
                .find(|m| {
                    let n = m["name"].as_str().unwrap_or("");
                    n == model || n == format!("{model}:latest")
                })
                .cloned()
        })
    });
    match entry {
        Some(m) => json!({
            "backend": backend,
            "model": model,
            "digest": m["digest"],
            "quantization": m["details"]["quantization_level"],
            "parameter_size": m["details"]["parameter_size"],
            "server_version": version,
        }),
        None => json!({"backend": backend, "model": model, "digest": "unknown", "server_version": version}),
    }
}

fn openai_print(backend: &str, model: &str, list: Option<&Value>) -> Value {
    let entry = list.and_then(|l| {
        l["data"].as_array().and_then(|ms| {
            ms.iter()
                .find(|m| m["id"].as_str() == Some(model))
                .cloned()
        })
    });
    match entry {
        Some(m) => json!({
            "backend": backend,
            "model": model,
            "digest": m.get("id").cloned().unwrap_or(json!(model)),
            "owned_by": m.get("owned_by").cloned().unwrap_or(Value::Null),
            "created": m.get("created").cloned().unwrap_or(Value::Null),
        }),
        None => json!({"backend": backend, "model": model, "digest": "unknown"}),
    }
}

/// Deterministic stand-in: for each enumerated field, choose the first option
/// whose name appears in the prompt, else `abstain` when that is an option.
fn mock_chat(req: ChatReq) -> ChatResp {
    let text = req.user.to_lowercase();
    let content = match req
        .schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    {
        Some(props) => {
            let mut out = serde_json::Map::new();
            for (name, spec) in props {
                let v = match spec.get("enum").and_then(Value::as_array) {
                    Some(options) => options
                        .iter()
                        .find(|o| {
                            let w = o.as_str().unwrap_or("").to_lowercase();
                            let stem = w.trim_end_matches('s');
                            !stem.is_empty() && w != "abstain" && text.contains(stem)
                        })
                        .or_else(|| options.iter().find(|o| o.as_str() == Some("abstain")))
                        .or_else(|| options.first())
                        .cloned()
                        .unwrap_or(Value::Null),
                    None => match spec
                        .get("type")
                        .and_then(|v| crate::schema::parse_type(v).ok())
                        .map(|(t, _)| t)
                    {
                        Some("boolean") => json!(false),
                        Some("integer" | "number") => json!(0),
                        Some("array") => json!([]),
                        Some("object") => json!({}),
                        Some("null") => Value::Null,
                        _ => json!("mock"),
                    },
                };
                out.insert(name.clone(), v);
            }
            Value::Object(out).to_string()
        }
        None => "mock".to_string(),
    };
    let estimate = |s: &str| (s.len() as u64) / 4 + 1;
    let mut payload = json!({"backend": "mock", "model": req.model, "system": req.system, "user": req.user, "format": req.schema, "options": req.settings});
    if !req.images.is_empty() {
        payload["images"] = json!(req.images.iter().map(|i| &i.sha256).collect::<Vec<_>>());
    }
    let mut resp = ChatResp::basic(content, payload, "estimated");
    resp.done_reason = Some("stop".into());
    resp.prompt_tokens = estimate(req.system) + estimate(req.user) + 256 * req.images.len() as u64;
    resp.output_tokens = estimate(&resp.content);
    resp.fingerprint = Some("mock".into());
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_req<'a>(settings: &'a BTreeMap<String, Value>) -> ChatReq<'a> {
        ChatReq {
            model: "test",
            system: "",
            user: "hello",
            schema: None,
            schema_order: None,
            settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        }
    }

    fn canned_http_server<F>(handler: F) -> String
    where
        F: Fn(&str, &str) -> (&'static str, String) + Send + 'static,
    {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let mut line = String::new();
                let mut r = BufReader::new(s.try_clone().unwrap());
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) <= 2 {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                let body = String::from_utf8_lossy(&body);
                let (status, out) = handler(&line, &body);
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
            }
        });
        url
    }

    #[test]
    fn provider_output_cap_uses_the_smallest_limit_in_every_http_payload() {
        for (mana, provider, ritual, expected, source) in [
            (Some(7), Some(6), Some(5), 5, "ritual"),
            (Some(7), Some(5), Some(6), 5, "provider"),
            (Some(5), Some(6), Some(7), 5, "mana"),
            (Some(5), Some(5), Some(5), 5, "mana"),
            (Some(7), None, Some(5), 5, "ritual"),
            (Some(7), None, None, 7, "mana"),
            (None, Some(5), None, 5, "provider"),
        ] {
            for setting in ["max_tokens", "num_predict"] {
                let settings = ritual
                    .map(|n| BTreeMap::from([(setting.into(), json!(n))]))
                    .unwrap_or_default();
                let req = ChatReq {
                    max_output_tokens: mana,
                    provider_output_tokens: provider,
                    ..test_req(&settings)
                };
                let cap = req.generation_cap(Protocol::Http(HttpProto::OpenAi)).unwrap().unwrap();
                assert_eq!((cap.tokens, cap.source), (expected, source));
                let ollama = ollama_payload("ollama", "test", &req, ImageMode::Inline, None).unwrap();
                let openai = openai_payload("openai", "test", &req, ImageMode::Inline, None).unwrap();
                let anthropic = anthropic_payload("test", &req, ImageMode::Inline).unwrap();
                assert_eq!(ollama["options"]["num_predict"], expected);
                assert_eq!(openai["max_tokens"], expected);
                assert_eq!(anthropic["max_tokens"], expected);
            }
        }
    }

    #[test]
    fn absent_output_caps_keep_protocol_defaults() {
        let settings = BTreeMap::new();
        let req = test_req(&settings);
        assert!(ollama_payload("ollama", "test", &req, ImageMode::Inline, None).unwrap()["options"]
            .get("num_predict").is_none());
        assert!(openai_payload("openai", "test", &req, ImageMode::Inline, None).unwrap()
            .get("max_tokens").is_none());
        assert_eq!(anthropic_payload("test", &req, ImageMode::Inline).unwrap()["max_tokens"], 4096);
    }

    #[test]
    fn generation_cap_respects_remaining_mana_and_explicit_smaller_limits() {
        for (requested, expected) in [(None, 7), (Some(100), 7), (Some(3), 3)] {
            let settings = requested
                .map(|n| BTreeMap::from([("num_predict".into(), json!(n))]))
                .unwrap_or_default();
            let req = ChatReq {
                timeout: Some(Duration::from_millis(10)),
                max_output_tokens: Some(7),
                ..test_req(&settings)
            };
            let body = ollama_payload("ollama", "test", &req, ImageMode::Inline, None).unwrap();
            assert_eq!(body["options"]["num_predict"], expected);
            let oai = openai_payload("openai", "test", &req, ImageMode::Inline, None).unwrap();
            assert_eq!(oai["max_tokens"], expected);
            let ant = anthropic_payload("test", &req, ImageMode::Inline).unwrap();
            assert_eq!(ant["max_tokens"], expected);
        }
    }

    #[test]
    fn think_is_forwarded_to_ollama_ignored_when_false_elsewhere_and_refused_when_true() {
        let req_with = |settings: &BTreeMap<String, Value>, f: &dyn Fn(&ChatReq)| {
            f(&ChatReq { model: "m", user: "hi", ..test_req(settings) });
        };
        let on = BTreeMap::from([("think".to_string(), json!(true))]);
        let off = BTreeMap::from([("think".to_string(), json!(false))]);
        req_with(&on, &|req| {
            assert_eq!(ollama_payload("ollama", "m", req, ImageMode::Inline, None).unwrap()["think"], json!(true));
            for e in [openai_payload("openai", "m", req, ImageMode::Inline, None).unwrap_err(),
                      anthropic_payload("m", req, ImageMode::Inline).unwrap_err()] {
                assert!(e.contains("`think: true`") && e.contains("only the ollama backend"), "{e}");
            }
        });
        req_with(&off, &|req| {
            assert_eq!(ollama_payload("ollama", "m", req, ImageMode::Inline, None).unwrap()["think"], json!(false));
            let o = openai_payload("openai", "m", req, ImageMode::Inline, None).unwrap();
            let a = anthropic_payload("m", req, ImageMode::Inline).unwrap();
            assert!(o.get("think").is_none() && a.get("think").is_none(), "nothing to turn off");
        });
    }

    #[test]
    fn exhausted_generation_is_rejected_before_dispatch() {
        let settings = BTreeMap::new();
        let req = ChatReq { max_output_tokens: Some(0), ..test_req(&settings) };
        assert!(ollama_payload("ollama", "test", &req, ImageMode::Inline, None)
            .unwrap_err()
            .contains("no token mana"));
        assert!(openai_payload("openai", "test", &req, ImageMode::Inline, None)
            .unwrap_err()
            .contains("no token mana"));
        assert!(anthropic_payload("test", &req, ImageMode::Inline)
            .unwrap_err()
            .contains("no token mana"));
    }

    #[test]
    fn openai_and_anthropic_chat_round_trip_and_enforced_schemas() {
        let url = canned_http_server(|line, _| {
            let body = if line.contains("/v1/chat/completions") {
                r#"{"choices":[{"message":{"content":"{\"intent\":\"receipt\"}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":5}}"#
            } else if line.contains("/v1/messages") {
                r#"{"content":[{"type":"text","text":"{\"intent\":\"receipt\"}"}],"stop_reason":"end_turn","usage":{"input_tokens":14,"output_tokens":6}}"#
            } else {
                r#"{"data":[{"id":"gpt-4o-mini","owned_by":"openai","created":123}]}"#
            };
            ("200 OK", body.to_string())
        });

        let schema = json!({"type": "object", "required": ["intent"], "properties": {"intent": {"type": "string"}}});
        let settings = BTreeMap::from([("temperature".into(), json!(0.2))]);
        let req = ChatReq {
            model: "gpt-4o-mini",
            system: "be concise",
            user: "receipt #1",
            schema: Some(&schema),
            timeout: Some(Duration::from_secs(5)),
            max_output_tokens: Some(50),
            ..test_req(&settings)
        };
        let oai = chat(&url, "openai/gpt-4o-mini", req).unwrap();
        assert_eq!(oai.content, r#"{"intent":"receipt"}"#);
        assert_eq!((oai.prompt_tokens, oai.output_tokens), (11, 5));
        assert_eq!(oai.token_confidence, "exact");
        assert!(oai.constrained);
        assert_eq!(oai.payload["response_format"]["type"], "json_schema");
        assert_eq!(oai.payload["max_tokens"], 50);

        let req_ant = ChatReq {
            model: "claude-sonnet-4",
            system: "be concise",
            user: "receipt #1",
            schema: Some(&schema),
            timeout: Some(Duration::from_secs(5)),
            max_output_tokens: Some(64),
            ..test_req(&settings)
        };
        let ant = chat(&url, "anthropic/claude-sonnet-4", req_ant).unwrap();
        assert_eq!(ant.content, r#"{"intent":"receipt"}"#);
        assert_eq!((ant.prompt_tokens, ant.output_tokens), (14, 6));
        assert_eq!(ant.token_confidence, "exact");
        assert!(!ant.constrained);
        assert_eq!(ant.payload["max_tokens"], 64);

        let fp = fingerprint(&url, "openai/gpt-4o-mini");
        assert_eq!(fp["backend"], "openai");
        assert_eq!(fp["owned_by"], "openai");
    }

    #[test]
    fn custom_provider_in_registry_routes_to_openai_protocol() {
        register_providers(&BTreeMap::from([(
            "vllm".to_string(),
            ProviderConfig {
                kind: "openai".to_string(),
                url: "http://127.0.0.1:8000/v1".to_string(),
                api_key_env: None,
                ..Default::default()
            },
        )]));
        let settings = BTreeMap::new();
        let req = ChatReq {
            model: "qwen3-8b",
            system: "sys",
            user: "usr",
            max_output_tokens: Some(32),
            ..test_req(&settings)
        };
        let p = payload("vllm/qwen3-8b", &req).unwrap();
        assert_eq!(p["model"], "qwen3-8b");
        assert_eq!(p["max_tokens"], 32);
    }

    #[test]
    fn fingerprints_ask_the_server_once_for_every_site() {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        let url = canned_http_server(move |line, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let body = if line.contains("/api/tags") {
                r#"{"models":[{"name":"a:latest","digest":"da","details":{}},{"name":"b","digest":"db","details":{}}]}"#
            } else {
                r#"{"version":"0.9"}"#
            };
            ("200 OK", body.to_string())
        });
        let sites: std::collections::BTreeSet<String> = ["ollama/a", "ollama/b", "mock/x"]
            .into_iter()
            .map(String::from)
            .collect();
        let prints = fingerprints(&url, &sites);
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "one tags and one version request in all"
        );
        assert_eq!(prints["ollama/a"]["digest"], "da");
        assert_eq!(prints["ollama/b"]["digest"], "db");
        assert_eq!(prints["ollama/b"]["server_version"], "0.9");
        assert_eq!(prints["mock/x"], fingerprint(&url, "mock/x"));
        assert_eq!(
            prints["ollama/a"],
            fingerprint(&url, "ollama/a"),
            "same shape as a single fingerprint"
        );
    }

    fn img(bytes: &[u8]) -> ImagePart {
        use sha2::{Digest, Sha256};
        ImagePart {
            sha256: Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            mime: "image/png".into(),
            bytes: bytes.to_vec(),
        }
    }

    fn with_req<T>(images: &[ImagePart], f: impl FnOnce(&ChatReq) -> T) -> T {
        let settings = BTreeMap::from([("temperature".into(), json!(0.2))]);
        let schema = json!({"type": "object"});
        let req = ChatReq {
            model: "m",
            system: "sys",
            user: "usr",
            schema: Some(&schema),
            max_output_tokens: Some(50),
            images,
            ..test_req(&settings)
        };
        f(&req)
    }

    fn register_attuned(name: &str, kind: &str, schema: &str) {
        let provider = serde_yaml::from_str(&format!(
            "kind: {kind}\nurl: 'http://127.0.0.1:9'\nattunement: {{schema: {schema}}}",
        )).unwrap();
        register_providers(&BTreeMap::from([(name.into(), provider)]));
    }

    #[test]
    fn prompt_mode_moves_schema_into_prompt() {
        let images = [img(b"image")];
        for kind in ["openai", "ollama"] {
            let name = format!("attune-prompt-{kind}");
            register_attuned(&name, kind, "prompt");
            let model = format!("{name}/m");
            for images in [&[][..], &images[..]] {
                with_req(images, |req| {
                    let body = payload(&model, req).unwrap();
                    assert!(body.get("format").is_none() && body.get("response_format").is_none());
                    let content = &body["messages"][1]["content"];
                    let text = if kind == "openai" && !images.is_empty() {
                        &content[1]["text"]
                    } else {
                        content
                    };
                    assert_eq!(text, "usr\n\nRespond with only a JSON object that matches this JSON Schema:\n{\"type\":\"object\"}");
                });
            }
        }
    }

    #[test]
    fn none_mode_refuses_schema_steps_only() {
        for kind in ["openai", "ollama"] {
            let name = format!("attune-none-{kind}");
            register_attuned(&name, kind, "none");
            let model = format!("{name}/m");
            with_req(&[], |req| {
                let error = payload(&model, req).unwrap_err();
                assert_eq!(error, format!("provider `{name}` is attuned `schema: none`; this step needs a schema"));
                let req = ChatReq { schema: None, ..*req };
                validate_model_settings(&model, req.settings, None).unwrap();
                assert_eq!(payload(&model, &req).unwrap(), payload(&format!("{kind}/m"), &req).unwrap());
            });
        }
    }

    #[test]
    fn enforced_and_undeclared_payloads_match() {
        for kind in ["openai", "ollama"] {
            let name = format!("attune-enforced-{kind}");
            register_attuned(&name, kind, "enforced");
            with_req(&[], |req| {
                assert_eq!(
                    payload(&format!("{name}/m"), req).unwrap(),
                    payload(&format!("{kind}/m"), req).unwrap(),
                );
            });
        }
    }

    #[test]
    fn fingerprint_includes_attunement() {
        let (url, _) = recording_server("200 OK", Some(r#"{"data":[{"id":"m"}]}"#));
        register_attuned("attune-fingerprint", "openai", "prompt");
        let declared = "attune-fingerprint/m";
        let builtin = "openai/m";
        let prints = fingerprints(&url, &BTreeSet::from([declared.into(), builtin.into()]));
        for (model, expected) in [
            (declared, json!({"schema": "prompt", "seed": null})),
            (builtin, json!("undeclared")),
        ] {
            assert_eq!(prints[model]["attunement"], expected);
            assert_eq!(prints[model], fingerprint(&url, model));
        }
    }

    #[test]
    fn replay_attunement_changes_the_cassette_key() {
        let name = "attune-cassette";
        let model = format!("{name}/m");
        with_req(&[], |req| {
            let legacy = crate::cassette::model_hash(&model, req);
            register_attuned(name, "openai", "prompt");
            let prompted = crate::cassette::model_hash(&model, req);
            register_attuned(name, "openai", "enforced");
            let enforced = crate::cassette::model_hash(&model, req);
            assert_ne!(prompted, legacy);
            assert_ne!(enforced, prompted);
        });
    }

    #[test]
    fn no_image_payloads_and_hashes_unchanged() {
        with_req(&[], |req| {
            assert_eq!(
                ollama_payload("ollama", "m", req, ImageMode::Inline, None)
                    .unwrap()
                    .to_string(),
                r#"{"format":{"type":"object"},"keep_alive":"10m","messages":[{"content":"sys","role":"system"},{"content":"usr","role":"user"}],"model":"m","options":{"num_predict":50,"temperature":0.2},"stream":false,"think":false}"#
            );
            assert_eq!(
                openai_payload("openai", "m", req, ImageMode::Inline, None)
                    .unwrap()
                    .to_string(),
                r#"{"max_tokens":50,"messages":[{"content":"sys","role":"system"},{"content":"usr","role":"user"}],"model":"m","response_format":{"json_schema":{"name":"summonr_output","schema":{"type":"object"},"strict":true},"type":"json_schema"},"stream":false,"temperature":0.2}"#
            );
            assert_eq!(
                anthropic_payload("m", req, ImageMode::Inline)
                    .unwrap()
                    .to_string(),
                r#"{"max_tokens":50,"messages":[{"content":"usr","role":"user"}],"model":"m","stream":false,"system":"sys","temperature":0.2}"#
            );
            assert_eq!(
                payload("mock/m", req).unwrap().to_string(),
                r#"{"backend":"mock","model":"mock/m","system":"sys","user":"usr"}"#
            );
            assert_eq!(
                crate::cassette::model_hash("m", req),
                "03af21556803bbb07ae39b451877d963961a36cb9cc183c81a46a7b8fa03f262"
            );
        });
    }

    #[test]
    fn ollama_keep_alive_is_minus_one_for_resident_and_10m_otherwise() {
        with_req(&[], |req| {
            let normal = ollama_payload("ollama", "m", req, ImageMode::Inline, None).unwrap();
            assert_eq!(normal["keep_alive"], json!("10m"));

            let resident_req = ChatReq { resident: true, ..*req };
            let resident =
                ollama_payload("ollama", "m", &resident_req, ImageMode::Inline, None).unwrap();
            assert_eq!(resident["keep_alive"], json!(-1));
        });
    }

    #[test]
    fn ollama_inline_and_placeholder_shapes() {
        let images = [img(b"\x89PNG-bytes")];
        let enc = b64(&images[0].bytes);
        with_req(&images, |req| {
            let inline = ollama_payload("ollama", "m", req, ImageMode::Inline, None).unwrap();
            assert_eq!(inline["messages"][1]["images"], json!([enc]));
            assert_eq!(inline["messages"][1]["content"], "usr");
            let ph = ollama_payload("ollama", "m", req, ImageMode::Placeholder, None).unwrap();
            assert_eq!(
                ph["messages"][1]["images"],
                json!([{"sight": {"sha256": images[0].sha256, "mime": "image/png", "bytes": 10}}])
            );
            assert!(!ph.to_string().contains(&enc));
            assert_eq!(payload("ollama/m", req).unwrap(), ph);
        });
    }

    #[test]
    fn openai_inline_and_placeholder_shapes() {
        let images = [img(b"\x89PNG-bytes"), img(b"second")];
        let enc = b64(&images[0].bytes);
        with_req(&images, |req| {
            let inline = openai_payload("openai", "m", req, ImageMode::Inline, None).unwrap();
            let c = &inline["messages"][1]["content"];
            assert_eq!(c[0]["type"], "image_url");
            assert_eq!(
                c[0]["image_url"]["url"],
                format!("data:image/png;base64,{enc}")
            );
            assert_eq!(c[2], json!({"type": "text", "text": "usr"}));
            let ph = openai_payload("openai", "m", req, ImageMode::Placeholder, None).unwrap();
            let c = &ph["messages"][1]["content"];
            assert_eq!(c[0]["sight"]["sha256"], images[0].sha256);
            assert_eq!(c[1]["sight"]["bytes"], 6);
            assert_eq!(c[2], json!({"type": "text", "text": "usr"}));
            assert!(!ph.to_string().contains(&enc));
            assert_eq!(payload("openai/m", req).unwrap(), ph);
        });
    }

    #[test]
    fn anthropic_inline_and_placeholder_shapes() {
        let images = [img(b"\x89PNG-bytes")];
        let enc = b64(&images[0].bytes);
        with_req(&images, |req| {
            let inline = anthropic_payload("m", req, ImageMode::Inline).unwrap();
            let c = &inline["messages"][0]["content"];
            assert_eq!(
                c[0],
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": enc}})
            );
            assert_eq!(c[1], json!({"type": "text", "text": "usr"}));
            let ph = anthropic_payload("m", req, ImageMode::Placeholder).unwrap();
            assert_eq!(
                ph["messages"][0]["content"][0]["sight"]["sha256"],
                images[0].sha256
            );
            assert!(!ph.to_string().contains(&enc));
            assert_eq!(payload("anthropic/m", req).unwrap(), ph);
        });
    }

    #[test]
    fn model_hash_covers_image_digests_not_bytes() {
        let a = img(b"one");
        let mut a_same_digest = a.clone();
        a_same_digest.bytes = b"different bytes, same claimed digest".to_vec();
        let b = img(b"two");
        let none = with_req(&[], |r| crate::cassette::model_hash("m", r));
        let ha = with_req(std::slice::from_ref(&a), |r| {
            crate::cassette::model_hash("m", r)
        });
        let ha2 = with_req(&[a_same_digest], |r| crate::cassette::model_hash("m", r));
        let hb = with_req(&[b], |r| crate::cassette::model_hash("m", r));
        assert_ne!(none, ha);
        assert_eq!(ha, ha2);
        assert_ne!(ha, hb);
    }

    #[test]
    fn mock_carries_image_digests_and_estimates_256_tokens_each() {
        let images = [img(b"one"), img(b"two")];
        let settings = BTreeMap::new();
        let mk = |images: &[ImagePart]| {
            mock_chat(ChatReq {
                model: "keyword",
                user: "hi",
                images,
                ..test_req(&settings)
            })
        };
        let plain = mk(&[]);
        let r = mk(&images);
        assert!(plain.payload.get("images").is_none());
        assert_eq!(
            r.payload["images"],
            json!([images[0].sha256, images[1].sha256])
        );
        assert_eq!(r.prompt_tokens, plain.prompt_tokens + 512);
        assert_eq!(r.token_confidence, "estimated");
    }

    /// Serves `/api/show` with the given capabilities; counts requests.
    fn show_server(caps: &'static str) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        let url = canned_http_server(move |line, _| {
            if line.starts_with("POST /api/show") {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            ("200 OK", format!(r#"{{"capabilities":{caps}}}"#))
        });
        (url, hits)
    }

    #[test]
    fn ollama_without_vision_is_refused() {
        let (url, hits) = show_server(r#"["completion"]"#);
        let err = supports_images(&url, "ollama/text-only", None).unwrap_err();
        assert!(err.contains("does not support images"), "{err}");
        assert!(supports_images(&url, "ollama/text-only", None).is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "cached");
    }

    #[test]
    fn ollama_with_vision_is_allowed() {
        let (url, hits) = show_server(r#"["completion","vision"]"#);
        supports_images(&url, "ollama/seer", None).unwrap();
        supports_images(&url, "ollama/seer", None).unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "cached");
        supports_images("http://127.0.0.1:1", "openai/x", None).unwrap();
        supports_images("http://127.0.0.1:1", "mock/keyword", None).unwrap();
    }

    /// Records each request body; answers `status` with `reply`, or echoes
    /// the request body when `reply` is None.
    fn recording_server(
        status: &'static str,
        reply: Option<&'static str>,
    ) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let url = canned_http_server(move |_, body| {
            let out = reply.map(String::from).unwrap_or_else(|| body.to_string());
            log.lock().unwrap().push(body.to_string());
            (status, out)
        });
        (url, seen)
    }

    fn chat_with_images(url: &str, model: &str, images: &[ImagePart]) -> Result<ChatResp, String> {
        let settings = BTreeMap::new();
        chat(
            url,
            model,
            ChatReq {
                model: "m",
                system: "sys",
                user: "usr",
                timeout: Some(Duration::from_secs(5)),
                max_output_tokens: Some(50),
                images,
                ..test_req(&settings)
            },
        )
    }

    #[test]
    fn chat_sends_inline_bytes_but_returns_the_placeholder_payload() {
        let images = [img(b"\x89PNG-bytes")];
        let enc = b64(&images[0].bytes);
        let cases = [
            ("ollama/m", r#"{"message":{"content":"ok"}}"#),
            ("openai/m", r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ("anthropic/m", r#"{"content":[{"type":"text","text":"ok"}]}"#),
        ];
        for (model, reply) in cases {
            let (url, seen) = recording_server("200 OK", Some(reply));
            let resp = chat_with_images(&url, model, &images).unwrap();
            let sent: Value = serde_json::from_str(&seen.lock().unwrap()[0]).unwrap();
            assert!(sent.to_string().contains(&enc), "{model}: server must get the bytes");
            let at = match model {
                "ollama/m" => &sent["messages"][1]["images"][0],
                "openai/m" => &sent["messages"][1]["content"][0]["image_url"]["url"],
                _ => &sent["messages"][0]["content"][0]["source"]["data"],
            };
            assert!(at.as_str().unwrap().ends_with(&enc), "{model}: wrong position");
            let recorded = resp.payload.to_string();
            assert!(!recorded.contains(&enc), "{model}: base64 leaked: {recorded}");
            assert!(recorded.contains(&images[0].sha256), "{model}");
        }
    }

    #[test]
    fn image_request_errors_are_scrubbed_and_bounded() {
        // A large image so the echoed body far exceeds the bound.
        let images = [img(&vec![7u8; 6000])];
        let enc = b64(&images[0].bytes);
        for model in ["ollama/m", "openai/m", "anthropic/m"] {
            let (url, _) = recording_server("422 Unprocessable Entity", None);
            let err = chat_with_images(&url, model, &images).err().unwrap();
            assert!(!err.contains(&enc), "{model}: base64 in error");
            assert!(!err.contains(&enc[..64]), "{model}: base64 fragment in error");
            assert!(err.chars().count() <= 2000 + 64, "{model}: unbounded ({})", err.len());
        }
        // The marker shows when the echo is short enough to survive truncation.
        let small = [img(b"tiny")];
        let (url, _) = recording_server("422 Unprocessable Entity", None);
        let err = chat_with_images(&url, "openai/m", &small).err().unwrap();
        assert!(err.contains(&format!("[sight:{}]", small[0].sha256)), "{err}");
        assert!(!err.contains(&b64(b"tiny")), "{err}");
        // Escaped and truncated copies are elided too.
        let big = [img(&vec![9u8; 600])];
        let enc = b64(&big[0].bytes);
        let escaped = enc.replace('/', "\\/");
        let reply: &'static str = format!("bad image: {}...", &escaped[..400]).leak();
        let (url, _) = recording_server("422 Unprocessable Entity", Some(reply));
        let err = chat_with_images(&url, "openai/m", &big).err().unwrap();
        assert!(err.contains("[sight:redacted]"), "{err}");
        assert!(!err.contains(&enc[..64]), "{err}");
        let reply: &'static str = format!("invalid image: {}", &enc[..120]).leak();
        let (url, _) = recording_server("422 Unprocessable Entity", Some(reply));
        let err = chat_with_images(&url, "openai/m", &big).err().unwrap();
        assert!(err.contains("[sight:redacted]") && !err.contains(&enc[..64]), "{err}");
        // No images: error text is left alone.
        let (url, _) = recording_server("422 Unprocessable Entity", Some("x".repeat(3000).leak()));
        let err = chat_with_images(&url, "openai/m", &[]).err().unwrap();
        assert!(err.len() > 3000);
    }

    #[test]
    fn ollama_num_ctx_sizes_to_the_request_not_the_window() {
        // A model advertising a 262144-token window is not asked to allocate it.
        assert_eq!(ollama_num_ctx(300, 262_144), 4096);
        assert_eq!(ollama_num_ctx(4096, 262_144), 4096);
        assert_eq!(ollama_num_ctx(4097, 262_144), 8192);
        assert_eq!(ollama_num_ctx(70_000, 262_144), 131_072);
        // Never above the window, even when rounding up would pass it.
        assert_eq!(ollama_num_ctx(5000, 6000), 6000);
        assert_eq!(ollama_num_ctx(10, 512), 512);
    }

    #[test]
    fn ollama_and_openai_wire_bytes_preserve_kept_schema_property_order() {
        let def = crate::ritual::parse_file(
            r#"
ritual: ordered-wire
model: ollama/qwen3:4b
steps:
  - id: decide
    model:
      prompt: "classify"
      schema_order: true
      schema:
        reason: string
        category: [a, b]
        detail:
          why: string
          confidence: integer
        entries:
          - note: string
            code: integer
"#,
        )
        .unwrap();
        let step = def.steps[0].model.as_ref().unwrap();
        let schema = step.schema.as_ref().unwrap();
        let order = step.schema_order.as_ref().unwrap();
        let settings = BTreeMap::new();

        // 1. Fake Ollama: inspect raw HTTP request body bytes (not a re-parsed map).
        let ollama_reply = r#"{"message":{"content":"{\"reason\":\"ok\",\"category\":\"a\",\"detail\":{\"why\":\"x\",\"confidence\":1},\"entries\":[]}"},"done_reason":"stop","prompt_eval_count":5,"eval_count":5}"#;
        let (ollama_url, ollama_seen) = recording_server("200 OK", Some(ollama_reply));
        let req = ChatReq {
            model: "qwen3:4b",
            system: "sys",
            user: "classify",
            schema: Some(schema),
            schema_order: Some(order),
            timeout: Some(Duration::from_secs(5)),
            ..test_req(&settings)
        };
        chat(&ollama_url, "ollama/qwen3:4b", req).unwrap();
        let raw_ollama = ollama_seen.lock().unwrap()[0].clone();
        let format_pos = raw_ollama.find("\"format\":").expect("format field in Ollama body");
        let fmt_slice = &raw_ollama[format_pos..];
        assert!(
            fmt_slice.find("\"reason\":{").unwrap() < fmt_slice.find("\"category\":{").unwrap(),
            "Ollama wire bytes must emit reason before category: {fmt_slice}"
        );
        assert!(
            fmt_slice.find("\"why\":{").unwrap() < fmt_slice.find("\"confidence\":{").unwrap(),
            "Ollama wire bytes must emit nested why before confidence: {fmt_slice}"
        );
        assert!(
            fmt_slice.find("\"note\":{").unwrap() < fmt_slice.find("\"code\":{").unwrap(),
            "Ollama wire bytes must emit array item note before code: {fmt_slice}"
        );

        // Without schema_order, Ollama receives alphabetical order.
        let (ollama_url2, ollama_seen2) = recording_server("200 OK", Some(ollama_reply));
        let req_unordered = ChatReq {
            model: "qwen3:4b",
            system: "sys",
            user: "classify",
            schema: Some(schema),
            timeout: Some(Duration::from_secs(5)),
            ..test_req(&settings)
        };
        chat(&ollama_url2, "ollama/qwen3:4b", req_unordered).unwrap();
        let raw_unordered = ollama_seen2.lock().unwrap()[0].clone();
        let fmt_unordered = &raw_unordered[raw_unordered.find("\"format\":").unwrap()..];
        assert!(
            fmt_unordered.find("\"category\":{").unwrap() < fmt_unordered.find("\"reason\":{").unwrap(),
            "Without schema_order, Ollama wire bytes stay alphabetical: {fmt_unordered}"
        );

        // 2. Fake OpenAI-compatible (enforced response_format.json_schema.schema): inspect raw bytes.
        let oai_reply = r#"{"choices":[{"message":{"content":"{\"reason\":\"ok\",\"category\":\"a\",\"detail\":{\"why\":\"x\",\"confidence\":1},\"entries\":[]}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":5}}"#;
        let (oai_url, oai_seen) = recording_server("200 OK", Some(oai_reply));
        let req_oai = ChatReq {
            model: "m",
            system: "sys",
            user: "classify",
            schema: Some(schema),
            schema_order: Some(order),
            timeout: Some(Duration::from_secs(5)),
            max_output_tokens: Some(64),
            ..test_req(&settings)
        };
        chat(&oai_url, "openai/m", req_oai).unwrap();
        let raw_oai = oai_seen.lock().unwrap()[0].clone();
        let rf_pos = raw_oai.find("\"response_format\":").expect("response_format in OpenAI body");
        let rf_slice = &raw_oai[rf_pos..];
        assert!(
            rf_slice.find("\"reason\":{").unwrap() < rf_slice.find("\"category\":{").unwrap(),
            "OpenAI wire bytes must emit reason before category: {rf_slice}"
        );
        assert!(
            rf_slice.find("\"why\":{").unwrap() < rf_slice.find("\"confidence\":{").unwrap(),
            "OpenAI wire bytes must emit nested why before confidence: {rf_slice}"
        );

        // 3. Prompt mode (SchemaMode::Prompt) embeds the ordered schema into the user prompt.
        let (prompt_url, prompt_seen) = recording_server("200 OK", Some(oai_reply));
        let req_prompt = ChatReq {
            model: "m",
            system: "sys",
            user: "classify",
            schema: Some(schema),
            schema_order: Some(order),
            timeout: Some(Duration::from_secs(5)),
            max_output_tokens: Some(64),
            ..test_req(&settings)
        };
        probe_chat(&prompt_url, "openai/m", req_prompt, true).unwrap();
        let raw_prompt = prompt_seen.lock().unwrap()[0].clone();
        assert!(
            raw_prompt.find("\\\"reason\\\":{").unwrap() < raw_prompt.find("\\\"category\\\":{").unwrap(),
            "Prompt-mode schema must emit reason before category: {raw_prompt}"
        );
    }

    #[test]
    fn ollama_num_ctx_saturates_without_overflow_above_half_u64_max() {
        let huge = (1u64 << 63) + 1;
        assert_eq!(ollama_num_ctx(huge, 32_768), 32_768);
        assert_eq!(ollama_num_ctx(u64::MAX, u64::MAX), u64::MAX);
    }

    #[test]
    fn resolve_generation_cap_rejects_zero_or_negative_and_picks_stricter_cap() {
        for (k, v) in [
            ("max_tokens", 0),
            ("max_tokens", -5),
            ("num_predict", 0),
            ("num_predict", -1),
        ] {
            let settings = BTreeMap::from([(k.to_string(), json!(v))]);
            let Err(err) = resolve_generation_cap(
                Protocol::Http(HttpProto::OpenAi),
                &settings,
                Some(100),
                None,
            ) else {
                panic!("non-positive generation cap `{k}={v}` must fail closed")
            };
            assert!(err.contains("at least 1"), "unexpected error: {err}");
        }
        // When both max_tokens and num_predict are set, the stricter one wins.
        let both = BTreeMap::from([
            ("max_tokens".to_string(), json!(200)),
            ("num_predict".to_string(), json!(32)),
        ]);
        let cap = resolve_generation_cap(
            Protocol::Http(HttpProto::OpenAi),
            &both,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(cap.tokens, 32);
    }

    #[test]
    fn http_blocking_raw_disables_redirects_and_redacts_error_secrets() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // 1. Redirect (302) must be rejected without following.
        let redirect_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redirect_addr = redirect_listener.local_addr().unwrap();
        let redirect_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = redirect_listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let err = http_blocking_raw(
            "POST",
            &format!("http://{redirect_addr}/v1/chat/completions"),
            Some("{}"),
            &[("Authorization", "Bearer super-secret-key")],
            Some(Duration::from_secs(5)),
        )
        .expect_err("302 redirect must fail closed");
        assert!(err.contains("redirect"), "expected redirect error, got: {err}");
        redirect_handle.join().unwrap();

        // 2. Error response echoing Authorization/x-api-key must be redacted and bounded.
        let err_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err_addr = err_listener.local_addr().unwrap();
        let err_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = err_listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = format!(
                    "echoed Bearer super-secret-key and key-xyz-999 {}",
                    "x".repeat(32_000)
                );
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let err = http_blocking_raw(
            "POST",
            &format!("http://{err_addr}/v1/chat/completions"),
            Some("{}"),
            &[
                ("Authorization", "Bearer super-secret-key"),
                ("x-api-key", "key-xyz-999"),
            ],
            Some(Duration::from_secs(5)),
        )
        .expect_err("500 response must return Err");
        assert!(!err.contains("super-secret-key"), "Bearer token leaked: {err}");
        assert!(!err.contains("key-xyz-999"), "x-api-key leaked: {err}");
        assert!(err.contains("[REDACTED]"), "expected redaction marker: {err}");
        assert!(
            err.len() <= MAX_BACKEND_ERROR_BYTES as usize + 128,
            "error message must be bounded, got len {}",
            err.len()
        );
        err_handle.join().unwrap();
    }

    #[test]
    fn read_bounded_bytes_enforces_cap() {
        let data = vec![b'a'; 1024];
        let (buf, exceeded) = read_bounded_bytes(&data[..], 100).unwrap();
        assert!(exceeded);
        assert_eq!(buf.len(), 100);
        let (buf2, exceeded2) = read_bounded_bytes(&data[..50], 100).unwrap();
        assert!(!exceeded2);
        assert_eq!(buf2.len(), 50);
    }

    #[test]
    fn whet_r31_elide_base64_64_context_window_exact_and_seed_warning() {
        // Kills foil-summonr-e4761fcd (L87: run.chars().count() >= 64 -> > 64)
        let exact_64 = "A".repeat(64);
        assert_eq!(elide_base64_runs(&exact_64), "[sight:redacted]");
        let short_63 = "A".repeat(63);
        assert_eq!(elide_base64_runs(&short_63), short_63);

        // Kills foil-summonr-bee42df2 (L199: required_tokens > window.tokens -> >=)
        let cfg = crate::util::Config::default();
        let mut settings = BTreeMap::new();
        settings.insert("num_ctx".into(), json!(10));
        let user_27 = "a".repeat(27); // 27 / 3 = 9 prompt tokens + 1 min output = 10 == window.tokens
        let budget = check_context_window(
            &cfg,
            "mock/keyword",
            &settings,
            "",
            &user_27,
            None,
            None,
            0,
            None,
            false,
            None,
        )
        .expect("exact required_tokens == window.tokens must fit")
        .expect("window must be resolved from num_ctx");
        assert_eq!(budget.window.tokens, 10);

        // Kills foil-summonr-aa2032cd (L407: seed == Some(SeedMode::Ignored) -> !=)
        let mut seed_settings = BTreeMap::new();
        seed_settings.insert("seed".into(), json!(42));
        let ignored = crate::util::AttunementLevel {
            seed: Some(crate::util::SeedMode::Ignored),
            ..Default::default()
        };
        assert!(
            attunement_seed_warning("prov", Some(ignored), &seed_settings)
                .is_some_and(|w| w.contains("seed is not honored"))
        );
        let honored = crate::util::AttunementLevel {
            seed: Some(crate::util::SeedMode::Honored),
            ..Default::default()
        };
        assert!(attunement_seed_warning("prov", Some(honored), &seed_settings).is_none());
    }

    #[test]
    fn whet_r33_https_guard_redaction_and_read_bounded_boundaries() {
        // Kills foil-summonr-bbda20a6 (L476: cur >= MAX_HTTPS_HELPER_THREADS -> >)
        // Kills foil-summonr-b8bcb2bc (L484: cur + 1 -> cur + 0)
        {
            let mut guards = Vec::with_capacity(MAX_HTTPS_HELPER_THREADS);
            for _ in 0..MAX_HTTPS_HELPER_THREADS {
                guards.push(
                    HttpsHelperGuard::try_acquire()
                        .expect("acquiring up to MAX_HTTPS_HELPER_THREADS must succeed"),
                );
            }
            assert!(
                HttpsHelperGuard::try_acquire().is_err(),
                "acquiring beyond MAX_HTTPS_HELPER_THREADS must fail"
            );
            drop(guards);
        }

        // Kills foil-summonr-9f9837b1 (L511: !is_sensitive_header(k) || v.is_empty() -> &&)
        let non_sensitive = redact_backend_error(
            "request req-123 failed",
            &[("X-Request-Id", "req-123"), ("Authorization", "")],
        );
        assert_eq!(non_sensitive, "request req-123 failed");

        // Kills foil-summonr-e9783fe8 (L528: c.is_whitespace() || matches!(...) -> &&)
        let bearer_trailing = redact_backend_error("Bearer secret123 trailing", &[]);
        assert_eq!(bearer_trailing, "Bearer [REDACTED] trailing");

        // Kills foil-summonr-7fe16b2d (L530: end > start -> end >= start)
        let bearer_empty = redact_backend_error("Bearer  next", &[]);
        assert_eq!(bearer_empty, "Bearer  next");

        // Kills foil-summonr-a833d99f (L552: buf.len() as u64 > limit -> >=)
        let (buf, exceeded) = read_bounded_bytes(b"hello".as_slice(), 5).unwrap();
        assert_eq!(buf, b"hello");
        assert!(!exceeded);
    }

    #[test]
    fn whet_r36_parse_ollama_context_window_boundaries() {
        // Kills foil-summonr-cba07ccf (L816: *k == "context_length" -> !=)
        let with_other_key = serde_json::json!({
            "model_info": {
                "llama.context_length": 8192,
                "general.parameter_count": 4096
            }
        });
        assert_eq!(parse_ollama_context_window(&with_other_key), Some(8192));

        // Kills foil-summonr-05eb379e (L817: model_info n > 0 -> n >= 0)
        let zero_model_ctx = serde_json::json!({
            "model_info": { "context_length": 0 }
        });
        assert_eq!(parse_ollama_context_window(&zero_model_ctx), None);

        // Kills foil-summonr-6067a098 (L826: parts.next() == Some("num_ctx") -> !=)
        let params_with_other = serde_json::json!({
            "parameters": "top_k 40\nnum_ctx 4096"
        });
        assert_eq!(parse_ollama_context_window(&params_with_other), Some(4096));

        // Kills foil-summonr-41c90ab7 (L830: param_num_ctx n > 0 -> n >= 0)
        let params_zero = serde_json::json!({
            "parameters": "num_ctx 0"
        });
        assert_eq!(parse_ollama_context_window(&params_zero), None);

        // Kills foil-summonr-9d257136 (L840: field_num_ctx n > 0 -> n >= 0)
        let field_zero = serde_json::json!({
            "num_ctx": 0
        });
        assert_eq!(parse_ollama_context_window(&field_zero), None);
    }
}
