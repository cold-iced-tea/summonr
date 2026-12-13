//! Command-backed model providers: `providers.NAME: {kind: command, ...}`
//! runs an owner-configured program (`codex exec`, `claude -p`, a llama.cpp
//! script) as the backend of `NAME/LABEL` model steps.
//!
//! The prompt (instructions, task, and the schema the answer must match) goes
//! to the program's stdin, or into `${prompt}` in its arguments. Its stdout is
//! the answer. Nothing constrains the program's decoder, so the step checks
//! the answer against its schema afterward, exactly as for an HTTP backend:
//! non-JSON or a mismatch makes the step `invalid` (an answer that is
//! exactly one ```` ```json ```` fence is unwrapped first), which `retry` and
//! `on_failure` treat as they do for any model. The program runs without a
//! shell, in its own process group, which is killed on timeout or cancel.
use crate::backend::{ChatReq, ChatResp};
use crate::reagent::Fail;
use crate::reagents::proc::{is_sensitive_env, run_bounded_launch, Launch};
use crate::util::{Config, ProviderConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most stdout an answer may be.
const MAX_OUTPUT: usize = 4 << 20;
const DEFAULT_TIMEOUT_MS: u64 = 600_000;
const MAX_TIMEOUT_MS: u64 = 365 * 86_400_000;

fn passes_prompt_on_stdin(p: &ProviderConfig) -> bool {
    p.stdin.as_deref().unwrap_or("prompt") == "prompt"
}

fn validate_cwd_path(cwd: &str, require_exists: bool) -> Result<PathBuf, String> {
    let path = Path::new(cwd);
    if !path.is_absolute() {
        return Err(format!("`cwd` must be an absolute directory, not `{cwd}`"));
    }
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(format!("`cwd` must not contain `..` traversal: `{cwd}`"));
            }
            other => {
                cur.push(other);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "`cwd` must not traverse or point to a symlink: `{}`",
                                cur.display()
                            ));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if require_exists {
                            return Err(format!("`cwd` does not exist: `{cwd}`"));
                        }
                    }
                    Err(e) => {
                        return Err(format!("cannot inspect `cwd` `{}`: {e}", cur.display()));
                    }
                }
            }
        }
    }
    if require_exists {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("cannot inspect `cwd` `{cwd}`: {e}"))?;
        if !meta.file_type().is_dir() {
            return Err(format!("`cwd` must be a real directory, not `{cwd}`"));
        }
    }
    Ok(path.to_path_buf())
}

/// Check a command provider when `config.yaml` is loaded.
pub fn validate(name: &str, p: &ProviderConfig, cfg: &Config) -> Result<(), String> {
    let program = p.program.as_deref().unwrap_or("");
    if program.trim().is_empty() {
        return Err("a command provider needs `program`".into());
    }
    if !p.url.is_empty() || p.api_key_env.is_some() {
        return Err("a command provider takes no `url` or `api_key_env`; pass what the program needs with `env`".into());
    }
    if let Some(cwd) = &p.cwd {
        validate_cwd_path(cwd, false)?;
    }
    let stdin = p.stdin.as_deref().unwrap_or("prompt");
    if !matches!(stdin, "prompt" | "none") {
        return Err(format!("`stdin` is `prompt` or `none`, not `{stdin}`"));
    }
    let mut prompt_args = 0;
    for a in &p.args {
        let mut rest = a.as_str();
        while let Some(at) = rest.find("${") {
            let after = &rest[at + 2..];
            let end = after.find('}').ok_or_else(|| format!("unclosed `${{` in argument `{a}`"))?;
            match &after[..end] {
                "model" => {}
                "prompt" => prompt_args += 1,
                other => return Err(format!("argument `{a}` names `${{{other}}}`; arguments may use only `${{model}}` and `${{prompt}}`")),
            }
            rest = &after[end + 1..];
        }
    }
    match (stdin, prompt_args) {
        ("prompt", 0) | ("none", 1) => {}
        ("prompt", _) => return Err("with `stdin: prompt` the prompt goes to stdin; remove `${prompt}` from `args` or set `stdin: none`".into()),
        ("none", 0) => return Err("with `stdin: none`, put `${prompt}` in `args` so the program receives the prompt".into()),
        _ => return Err("use `${prompt}` in one argument only".into()),
    }
    if p.timeout_ms == Some(0) {
        return Err("`timeout_ms` must be positive".into());
    }
    if p.timeout_ms.is_some_and(|ms| ms > MAX_TIMEOUT_MS) {
        return Err(format!("`timeout_ms` must not exceed {MAX_TIMEOUT_MS}ms"));
    }
    if let Some(names) = &p.env {
        // Names only; their values are read when the provider is called.
        for n in names {
            if n.is_empty() || n.contains(['=', '\0']) {
                return Err(format!("invalid `env` name `{n}`; list variable names, not NAME=value"));
            }
            if is_sensitive_env(n, Some(cfg)) {
                return Err(format!("`env` lists `{n}`, a credential Summonr never passes to programs"));
            }
        }
    }
    let _ = name;
    Ok(())
}

/// The one text the program receives: instructions, then the task, then the
/// schema the answer must match.
pub(crate) fn prompt_text(req: &ChatReq) -> String {
    let mut text = String::new();
    if !req.system.trim().is_empty() {
        text.push_str(req.system.trim());
        text.push_str("\n\n");
    }
    text.push_str(req.user);
    if let Some(schema) = req.schema {
        text.push_str("\n\nReply with only one JSON value, and no other text, that matches this JSON schema:\n");
        text.push_str(&crate::schema::serialize_with_order(schema, req.schema_order));
    }
    text
}

/// The arguments with `${model}` and `${prompt}` filled in. A value that
/// would begin an argument with `-` is refused, so neither a label nor a
/// prompt can turn into an option of the program.
fn render_args(name: &str, label: &str, p: &ProviderConfig, prompt: Option<&str>) -> Result<Vec<String>, String> {
    if label.contains(['\n', '\r', '\0']) {
        return Err(format!("model label `{label}` for provider `{name}` cannot contain line breaks"));
    }
    if label.starts_with('-') {
        return Err(format!(
            "model label `{label}` for provider `{name}` cannot begin with `-`"
        ));
    }
    let mut out = Vec::with_capacity(p.args.len());
    for a in &p.args {
        let prompt_val = prompt.unwrap_or("${prompt}");
        if a.contains("${prompt}") && prompt_val.contains(['\n', '\r', '\0']) {
            return Err(format!(
                "provider `{name}` passes the prompt as an argument, which cannot span lines; \
                 this step's prompt has several lines (its schema and instructions are part of it). \
                 Set `stdin: prompt` if the program can read the prompt from standard input"
            ));
        }
        let mut s = String::new();
        let mut rest = a.as_str();
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else { break };
            let prefix = &rest[..start];
            s.push_str(prefix);
            let substituted = match &after[..end] {
                "model" => Some(label),
                "prompt" => Some(prompt_val),
                _ => None,
            };
            if let Some(val) = substituted {
                // Reject flag-name injection like `-${model}` / `--${prompt}` where a
                // placeholder directly follows leading dashes without an explicit `=`.
                if !s.is_empty() && s.bytes().all(|b| b == b'-') {
                    return Err(format!(
                        "provider `{name}`: argument `{a}` substitutes a value directly as a flag option"
                    ));
                }
                if val.starts_with('-') && !s.contains('=') {
                    return Err(format!(
                        "provider `{name}`: argument `{a}` would substitute an option-like value (`{}`)",
                        val.chars().take(40).collect::<String>()
                    ));
                }
                s.push_str(val);
            } else {
                s.push_str(&rest[start..start + 3 + end]);
            }
            rest = &after[end + 1..];
        }
        s.push_str(rest);
        if s.starts_with('-') && !a.starts_with('-') {
            return Err(format!(
                "provider `{name}`: argument `{a}` would begin with `-` (`{}`), which the program could read as an option",
                s.chars().take(40).collect::<String>()
            ));
        }
        out.push(s);
    }
    Ok(out)
}

fn cwd_of(p: &ProviderConfig) -> Result<PathBuf, String> {
    match &p.cwd {
        Some(cwd) => validate_cwd_path(cwd, true),
        None => Ok(std::env::temp_dir()),
    }
}

/// The request as recorded before dispatch: the program, its arguments with
/// the prompt left as `${prompt}`, and the prompt text.
pub(crate) fn payload(name: &str, label: &str, p: &ProviderConfig, req: &ChatReq) -> Result<Value, String> {
    let prompt = prompt_text(req);
    Ok(json!({
        "backend": name,
        "kind": "command",
        "model": label,
        "program": p.program,
        "args": render_args(name, label, p, None)?,
        "stdin": if passes_prompt_on_stdin(p) { "prompt" } else { "none" },
        "prompt": prompt,
    }))
}

/// What identifies the backend without running it: the configured command.
/// A change to the program, its arguments, directory, environment names or
/// prompt delivery changes the digest; the program's own version does not
/// (it is not asked).
pub(crate) fn fingerprint(name: &str, label: &str, p: &ProviderConfig) -> Value {
    let described = json!({
        "program": p.program, "args": p.args, "cwd": p.cwd, "env": p.env,
        "stdin": if passes_prompt_on_stdin(p) { "prompt" } else { "none" },
    });
    json!({
        "backend": name,
        "model": label,
        "kind": "command",
        "digest": format!("command:{}", &crate::util::sha256_hex(described.to_string().as_bytes())[..16]),
    })
}

/// The JSON inside an answer that is one Markdown code fence and nothing else
/// (```` ```json ```` or a bare ```` ``` ````), which agent CLIs often print
/// even when told not to. Prose around the fence, a second fence, or another
/// language tag is left alone for the schema check to refuse.
fn unfence(text: &str) -> Option<&str> {
    let body = text.trim().strip_prefix("```")?.strip_suffix("```")?;
    let (tag, inner) = body.split_once('\n')?;
    if !matches!(tag.trim(), "" | "json" | "JSON") || inner.contains("```") {
        return None;
    }
    Some(inner.trim_end_matches(['\n', '\r']))
}

fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

fn redact_stderr(raw: &str, env: Option<&[(String, String)]>) -> String {
    let mut out = crate::backend::redact_backend_error(raw, &[]);
    if let Some(vars) = env {
        for (_, v) in vars {
            if v.len() >= 8 {
                out = out.replace(v, "[REDACTED]");
            }
        }
    }
    out
}

/// Run the program for one model call.
pub(crate) fn chat(name: &str, label: &str, p: &ProviderConfig, cfg: Option<&Config>, req: ChatReq) -> Result<ChatResp, String> {
    if !req.images.is_empty() {
        return Err(format!(
            "provider `{name}` (kind: command) does not support multimodal images"
        ));
    }
    if req.max_output_tokens.is_some() || req.provider_output_tokens.is_some() {
        return Err(format!(
            "provider `{name}` (kind: command) cannot enforce output token limits"
        ));
    }
    if req.context_window.is_some() {
        return Err(format!(
            "provider `{name}` (kind: command) cannot enforce context_window limits"
        ));
    }
    if !req.settings.is_empty() {
        return Err(format!(
            "provider `{name}` (kind: command) does not support model settings"
        ));
    }
    let fallback = Config::default();
    let cfg = cfg.unwrap_or(&fallback);
    let cwd = cwd_of(p)?;
    let prompt = prompt_text(&req);
    let payload = payload(name, label, p, &req)?;
    let on_stdin = passes_prompt_on_stdin(p);
    let args = render_args(name, label, p, (!on_stdin).then_some(prompt.as_str()))?;
    let env = match &p.env {
        Some(names) => Some(crate::cmd_reagent::resolve_env(name, names, &[], cfg).map_err(|e| e.message())?),
        None => None,
    };
    let timeout_ms = p.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(format!(
            "provider `{name}`: timeout_ms {timeout_ms} is out of supported range (1..={MAX_TIMEOUT_MS})"
        ));
    }
    let mut limit = Duration::from_millis(timeout_ms);
    if let Some(t) = req.timeout {
        limit = limit.min(t);
    }
    let started = Instant::now();
    let deadline = started.checked_add(limit).ok_or_else(|| {
        format!(
            "provider `{name}`: timeout_ms {} exceeds supported clock range",
            limit.as_millis()
        )
    })?;
    let program = p.program.as_deref().unwrap_or_default();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env_for_redact = env.clone();
    let launch = Launch { env, stdin: on_stdin.then(|| prompt.clone()) };
    let (code, stdout, stderr) = run_bounded_launch(program, &arg_refs, &cwd, Some(deadline), MAX_OUTPUT + 1, Some(cfg), &launch)
        .map_err(|f| match f {
            Fail::Exhausted(_) => format!("provider `{name}` ran past its time limit of {}ms (process group killed)", limit.as_millis()),
            Fail::Cancelled => format!("provider `{name}` stopped: the run was cancelled (process group killed)"),
            other => format!("provider `{name}`: {}", other.message()),
        })?;
    if code != 0 {
        let redacted = redact_stderr(stderr.trim(), env_for_redact.as_deref());
        let tail: String = crate::util::tail_lines(&redacted, 5).replace('\n', " | ");
        return Err(format!("provider `{name}` exited with code {code}: {}", if tail.is_empty() { "(no stderr)" } else { &tail }));
    }
    if stdout.len() > MAX_OUTPUT {
        return Err(format!("provider `{name}` wrote more than {} MiB to stdout", MAX_OUTPUT >> 20));
    }
    let mut content = stdout.trim_end_matches(['\n', '\r']).to_string();
    if req.schema.is_some() {
        if let Some(inner) = unfence(&content) {
            content = inner.to_string();
        }
    }
    let total_ms = started.elapsed().as_millis() as u64;
    let mut resp = ChatResp::basic(content, payload, "estimated");
    resp.prompt_tokens = estimate_tokens(&prompt);
    resp.output_tokens = estimate_tokens(&resp.content);
    resp.eval_ms = total_ms;
    resp.total_ms = total_ms;
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn rendered_arguments_preserve_literal_placeholder_text_in_values() {
        let p = ProviderConfig {
            args: vec!["${model}/${prompt}".into()],
            ..Default::default()
        };
        assert_eq!(
            render_args("local", "literal-${prompt}", &p, Some("hello")).unwrap(),
            ["literal-${prompt}/hello"],
        );
    }

    fn script(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        crate::util::write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
        path.to_str().unwrap().to_string()
    }

    fn provider(program: &str) -> ProviderConfig {
        ProviderConfig { kind: "command".into(), program: Some(program.into()), ..Default::default() }
    }

    fn ask(p: &ProviderConfig, schema: Option<&Value>, user: &str) -> Result<ChatResp, String> {
        let settings = BTreeMap::new();
        let req = ChatReq {
            model: "default", system: "Be brief.", user, schema, schema_order: None, settings: &settings,
            timeout: None, max_output_tokens: None, provider_output_tokens: None, context_window: None, images: &[], resident: false,
        };
        chat("mycli", "default", p, None, req)
    }

    trait Errs {
        fn err_text(self) -> String;
    }
    impl Errs for Result<ChatResp, String> {
        fn err_text(self) -> String {
            match self {
                Ok(r) => panic!("expected an error, got {}", r.content),
                Err(e) => e,
            }
        }
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(crate::util::new_id("summonr-cmdmodel"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_prompt_goes_to_stdin_and_stdout_is_the_answer() {
        let d = tmp();
        let schema = json!({"type": "object", "required": ["label"], "properties": {"label": {"type": "string"}}});
        let echo = provider(&script(&d, "echo.sh", "cat"));
        let r = ask(&echo, Some(&schema), "Classify: hello").unwrap();
        assert!(r.content.starts_with("Be brief.\n\nClassify: hello\n\nReply with only one JSON value"), "{}", r.content);
        assert!(r.content.ends_with(&schema.to_string()));
        assert!(!r.constrained);
        assert_eq!(r.token_confidence, "estimated");
        assert!(r.prompt_tokens > 0 && r.output_tokens > 0);
        assert_eq!(r.payload["kind"], "command");
        assert_eq!(r.payload["prompt"], r.content.as_str());
        let answer = provider(&script(&d, "json.sh", "cat >/dev/null\necho '{\"label\": \"spam\"}'"));
        assert_eq!(ask(&answer, Some(&schema), "x").unwrap().content, "{\"label\": \"spam\"}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_answer_wrapped_in_one_code_fence_is_unwrapped() {
        let d = tmp();
        let schema = json!({"type": "object"});
        let answer = |name: &str, body: &str| {
            let p = provider(&script(&d, name, &format!("cat >/dev/null\nprintf '%s' '{body}'")));
            ask(&p, Some(&schema), "x").unwrap().content
        };
        assert_eq!(answer("json.sh", "```json\n{\"a\": 1}\n```\n"), "{\"a\": 1}");
        assert_eq!(answer("bare.sh", "\n```\n{\"a\": \"x\\ny\"}\n```"), "{\"a\": \"x\\ny\"}");
        // Prose around the fence, or several fences, stay as they are: the
        // schema check then refuses them.
        assert_eq!(answer("prose.sh", "Here:\n```json\n{}\n```"), "Here:\n```json\n{}\n```");
        assert_eq!(answer("two.sh", "```\n{}\n```\n```\n{}\n```"), "```\n{}\n```\n```\n{}\n```");
        assert_eq!(answer("rust.sh", "```rust\n{}\n```"), "```rust\n{}\n```");
        // Without a schema the answer is text and is left alone.
        let p = provider(&script(&d, "text.sh", "cat >/dev/null\nprintf '%s' '```\nhi\n```'"));
        assert_eq!(ask(&p, None, "x").unwrap().content, "```\nhi\n```");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn arguments_carry_the_label_and_a_one_line_prompt_but_never_an_option() {
        let d = tmp();
        let mut p = provider(&script(&d, "args.sh", "printf '%s|%s' \"$1\" \"$2\""));
        p.args = vec!["-m=${model}".into(), "${prompt}".into()];
        p.stdin = Some("none".into());
        let settings = BTreeMap::new();
        let req = |user: &'static str| ChatReq { model: "m", system: "", user, schema: None, schema_order: None, settings: &settings, timeout: None, max_output_tokens: None, provider_output_tokens: None, context_window: None, images: &[], resident: false };
        assert_eq!(chat("c", "fast", &p, None, req("say hi")).unwrap().content, "-m=fast|say hi");
        assert!(chat("c", "fast", &p, None, req("two\nlines")).err_text().contains("cannot span lines"));
        assert!(chat("c", "fast", &p, None, req("--yolo")).err_text().contains("option"));
        // The recorded payload never carries the prompt inside the arguments.
        assert_eq!(payload("c", "fast", &p, &req("say hi")).unwrap()["args"], json!(["-m=fast", "${prompt}"]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failing_or_slow_program_is_an_error_with_its_stderr() {
        let d = tmp();
        let fail = provider(&script(&d, "fail.sh", "echo 'not logged in' >&2\nexit 3"));
        let e = ask(&fail, None, "x").err_text();
        assert!(e.contains("exited with code 3") && e.contains("not logged in"), "{e}");
        let mut slow = provider(&script(&d, "slow.sh", "sleep 30"));
        slow.timeout_ms = Some(200);
        let started = Instant::now();
        assert!(ask(&slow, None, "x").err_text().contains("time limit"));
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancelling_kills_the_whole_process_group() {
        let d = tmp();
        let pidfile = d.join("child.pid");
        let p = provider(&script(&d, "spawn.sh", &format!("sleep 60 &\necho $! > {}\nwait", pidfile.display())));
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        let worker = std::thread::spawn(move || {
            let _g = crate::cancel::enter(f2);
            ask(&p, None, "x")
        });
        for _ in 0..200 {
            if pidfile.exists() && !std::fs::read_to_string(&pidfile).unwrap().trim().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let child: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        let started = Instant::now();
        flag.store(true, Ordering::SeqCst);
        let e = worker.join().unwrap().err_text();
        assert!(e.contains("cancelled"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        // The grandchild in the group is gone too.
        let mut alive = true;
        for _ in 0..100 {
            alive = unsafe { libc::kill(child, 0) } == 0 && !std::fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default().contains(") Z ");
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive, "process {child} survived the cancel");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_environment_is_an_allowlist_without_credentials() {
        let d = tmp();
        std::env::set_var("SUMMONR_TEST_CMDMODEL_VAR", "visible");
        let mut p = provider(&script(&d, "env.sh", "cat >/dev/null\nprintf '%s|%s' \"$SUMMONR_TEST_CMDMODEL_VAR\" \"$HOME\""));
        p.env = Some(vec!["SUMMONR_TEST_CMDMODEL_VAR".into()]);
        assert_eq!(ask(&p, None, "x").unwrap().content, "visible|");
        let cfg = Config::default();
        p.env = Some(vec!["OPENAI_API_KEY".into()]);
        assert!(validate("c", &p, &cfg).unwrap_err().contains("credential"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn configuration_is_checked_and_fingerprinted_without_running() {
        let cfg = Config::default();
        let ok = provider("/nonexistent/runner");
        validate("c", &ok, &cfg).unwrap();
        let bad = |f: &dyn Fn(&mut ProviderConfig), why: &str| {
            let mut p = provider("/bin/true");
            f(&mut p);
            let e = validate("c", &p, &cfg).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        };
        bad(&|p| p.program = None, "needs `program`");
        bad(&|p| p.url = "http://x".into(), "no `url`");
        bad(&|p| p.cwd = Some("rel".into()), "absolute");
        bad(&|p| p.stdin = Some("file".into()), "`prompt` or `none`");
        bad(&|p| p.args = vec!["${prompt}".into()], "remove `${prompt}`");
        bad(&|p| p.stdin = Some("none".into()), "put `${prompt}`");
        bad(&|p| p.args = vec!["${secret}".into()], "only `${model}`");
        // The digest follows the configured command; the program is never run.
        let a = fingerprint("c", "x", &ok);
        let mut changed = ok.clone();
        changed.args = vec!["--fast".into()];
        assert_eq!(a, fingerprint("c", "x", &ok));
        assert_ne!(a["digest"], fingerprint("c", "x", &changed)["digest"]);
        assert_eq!(a["kind"], "command");
    }

    #[test]
    fn command_prompt_preserves_schema_property_order() {
        let def = crate::ritual::parse_file(
            r#"
ritual: cmd-ordered
model: ollama/qwen3:4b
steps:
  - id: decide
    model:
      prompt: "classify"
      schema_order: true
      schema:
        reason: string
        category: [a, b]
"#,
        )
        .unwrap();
        let step = def.steps[0].model.as_ref().unwrap();
        let settings = BTreeMap::new();
        let req = ChatReq {
            model: "default",
            system: "Be brief.",
            user: "hello",
            schema: step.schema.as_ref(),
            schema_order: step.schema_order.as_ref(),
            settings: &settings,
            timeout: None,
            max_output_tokens: None,
            provider_output_tokens: None,
            context_window: None,
            images: &[],
            resident: false,
        };
        let prompt = prompt_text(&req);
        assert!(
            prompt.find("\"reason\":{").unwrap() < prompt.find("\"category\":{").unwrap(),
            "command backend prompt must emit reason before category: {prompt}"
        );
    }

    #[test]
    fn bb_r16_0005_command_backend_fails_closed_on_images_limits_timeout_cwd_and_flags() {
        let d = tmp();
        let cfg = Config::default();
        let echo = provider(&script(&d, "echo.sh", "cat"));

        // 1. Fail closed on multimodal images, token limits, context_window, and settings.
        let img = crate::backend::ImagePart {
            sha256: "0".repeat(64),
            mime: "image/png".into(),
            bytes: vec![1, 2, 3],
        };
        let empty_settings = BTreeMap::new();
        let mut non_empty_settings = BTreeMap::new();
        non_empty_settings.insert("temperature".into(), json!(0.2));

        let img_req = ChatReq {
            model: "default", system: "", user: "hi", schema: None, schema_order: None,
            settings: &empty_settings, timeout: None, max_output_tokens: None,
            provider_output_tokens: None, context_window: None, images: &[img], resident: false,
        };
        assert!(chat("c", "default", &echo, None, img_req).err_text().contains("multimodal images"));

        let max_tok_req = ChatReq {
            model: "default", system: "", user: "hi", schema: None, schema_order: None,
            settings: &empty_settings, timeout: None, max_output_tokens: Some(128),
            provider_output_tokens: None, context_window: None, images: &[], resident: false,
        };
        assert!(chat("c", "default", &echo, None, max_tok_req).err_text().contains("output token limits"));

        let ctx_req = ChatReq {
            model: "default", system: "", user: "hi", schema: None, schema_order: None,
            settings: &empty_settings, timeout: None, max_output_tokens: None,
            provider_output_tokens: None, context_window: Some(4096), images: &[], resident: false,
        };
        assert!(chat("c", "default", &echo, None, ctx_req).err_text().contains("context_window"));

        let settings_req = ChatReq {
            model: "default", system: "", user: "hi", schema: None, schema_order: None,
            settings: &non_empty_settings, timeout: None, max_output_tokens: None,
            provider_output_tokens: None, context_window: None, images: &[], resident: false,
        };
        assert!(chat("c", "default", &echo, None, settings_req).err_text().contains("model settings"));

        // 2. Extreme timeout_ms fails cleanly without panicking.
        let mut huge_timeout = echo.clone();
        huge_timeout.timeout_ms = Some(u64::MAX);
        assert!(validate("c", &huge_timeout, &cfg).unwrap_err().contains("must not exceed"));
        assert!(ask(&huge_timeout, None, "hi").err_text().contains("supported range"));

        // 3. Reject `..` traversal and symlinks in cwd.
        let mut trav = echo.clone();
        trav.cwd = Some(format!("{}/../outside", d.display()));
        assert!(validate("c", &trav, &cfg).unwrap_err().contains(".."));

        let real_sub = d.join("real");
        std::fs::create_dir_all(&real_sub).unwrap();
        let sym_sub = d.join("link");
        std::os::unix::fs::symlink(&real_sub, &sym_sub).unwrap();
        let mut sym_p = echo.clone();
        sym_p.cwd = Some(sym_sub.to_string_lossy().into_owned());
        assert!(validate("c", &sym_p, &cfg).unwrap_err().contains("symlink"));
        assert!(ask(&sym_p, None, "hi").err_text().contains("symlink"));

        // 4. Template flag injection (`-${model}` or leading `-` label) is rejected.
        let mut dash_tpl = echo.clone();
        dash_tpl.args = vec!["-${model}".into()];
        assert!(render_args("c", "fast", &dash_tpl, None).unwrap_err().contains("flag option"));
        assert!(render_args("c", "--evil", &echo, None).unwrap_err().contains("cannot begin with `-`"));

        // 5. Stderr bearer tokens are redacted.
        let leaky = provider(&script(&d, "leaky.sh", "echo 'Authorization: Bearer secret-tok-999' >&2\nexit 1"));
        let err = ask(&leaky, None, "hi").err_text();
        assert!(!err.contains("secret-tok-999"), "stderr token leaked: {err}");
        assert!(err.contains("[REDACTED]"), "expected [REDACTED] in stderr: {err}");

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn whet_r31_validate_cwd_handles_not_found_distinction() {
        // Kills foil-summonr-8099eb05 (L52: e.kind() == NotFound -> != NotFound)
        let missing = "/nonexistent-summonr-whet-r31-cwd-dir";
        assert!(
            validate_cwd_path(missing, false).is_ok(),
            "non-existent absolute cwd must be allowed when require_exists=false"
        );
        let err = validate_cwd_path(missing, true).unwrap_err();
        assert!(err.contains("does not exist"), "expected does not exist, got: {err}");
    }

    #[test]
    fn whet_r33_validate_exact_max_timeout_and_bad_env_names() {
        let cfg = Config::default();
        let mut p = ProviderConfig {
            kind: "command".into(),
            program: Some("/bin/true".into()),
            ..Default::default()
        };

        // Kills foil-summonr-3ae6e21f (L113: ms > MAX_TIMEOUT_MS -> ms >= MAX_TIMEOUT_MS)
        p.timeout_ms = Some(MAX_TIMEOUT_MS);
        assert!(
            validate("cmd", &p, &cfg).is_ok(),
            "exact MAX_TIMEOUT_MS must be accepted"
        );

        // Kills foil-summonr-9903d7bd (L119: n.is_empty() || n.contains(['=', '\\0']) -> &&)
        p.env = Some(vec!["".into()]);
        assert!(validate("cmd", &p, &cfg).is_err(), "empty env name must fail");
        p.env = Some(vec!["FOO=bar".into()]);
        assert!(
            validate("cmd", &p, &cfg).is_err(),
            "env name containing '=' must fail"
        );
    }

    #[test]
    fn whet_r36_redact_stderr_len8_and_chat_exact_max_timeout() {
        // Kills foil-summonr-5ceb8c03 (L273: v.len() >= 8 -> v.len() > 8)
        let env = vec![("SECRET".to_string(), "12345678".to_string())];
        let redacted = redact_stderr("failed with 12345678 here", Some(&env));
        assert_eq!(redacted, "failed with [REDACTED] here");

        // Kills foil-summonr-324e7e21 (L315: timeout_ms > MAX_TIMEOUT_MS -> >=)
        let mut p = ProviderConfig {
            kind: "command".into(),
            program: Some("/bin/echo".into()),
            args: vec!["ok".into()],
            timeout_ms: Some(MAX_TIMEOUT_MS),
            ..Default::default()
        };
        let resp = ask(&p, None, "hi").expect("exact MAX_TIMEOUT_MS must be accepted");
        assert_eq!(resp.content.trim(), "ok");
        p.timeout_ms = Some(MAX_TIMEOUT_MS + 1);
        assert!(ask(&p, None, "hi").is_err());
    }
}
