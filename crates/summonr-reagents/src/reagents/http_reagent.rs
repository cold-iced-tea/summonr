//! Explicit-origin, read-only HTTP. No redirects, cookies, credentials or ambient proxies.
use crate::reagent::{self, Authority, Fail, Reagent, ScopeKind, ToolSpec};
use crate::ritual::{closed_obj, nullable, Ty};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Read,
    time::{Duration, Instant},
};
pub struct Http;
const TOOLS: &[ToolSpec] = &[
    ToolSpec::read("http", "get_text", "GET bounded UTF-8 text from an explicitly granted origin; redirects refused"),
    ToolSpec::read("http", "get_json", "GET and parse bounded UTF-8 JSON from an explicitly granted origin; redirects refused"),
    ToolSpec::write("http", "post", "Authenticated HTTP POST to an explicitly granted origin; redirects refused", &["url", "auth", "headers"]).bindable(),
    ToolSpec::idempotent_write("http", "put", "Authenticated idempotent HTTP PUT to an explicitly granted origin; redirects refused", &["url", "auth", "headers"]).bindable(),
    ToolSpec::write("http", "patch", "Authenticated HTTP PATCH to an explicitly granted origin; redirects refused", &["url", "auth", "headers"]).bindable(),
    ToolSpec::idempotent_write("http", "delete", "Authenticated idempotent HTTP DELETE to an explicitly granted origin; redirects refused", &["url", "auth", "headers"]).bindable(),
];
pub fn parse_url(text: &str) -> Result<url::Url, String> {
    let trimmed = text.trim_start();
    let is_http = trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !is_http {
        return Err("URL must be HTTP(S), with a host and no credentials or fragment".into());
    }
    let u = url::Url::parse(text).map_err(|e| e.to_string())?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return Err("URL must be HTTP(S), with a host and no credentials or fragment".into());
    }
    Ok(u)
}
fn request_url(args: &Value) -> Result<url::Url, Fail> {
    let text = args["url"]
        .as_str()
        .ok_or_else(|| Fail::Invalid("http.get_text needs a string argument `url`".into()))?;
    parse_url(text).map_err(Fail::Invalid)
}
fn host_matches(pattern: &str, host: &str) -> bool {
    let p = pattern
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Some(suffix) = p.strip_prefix("*.") {
        h == suffix || h.ends_with(&format!(".{suffix}"))
    } else {
        h == p
    }
}

fn is_non_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || o[0] >= 240
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_non_public_ip(std::net::IpAddr::V4(v4));
            }
            let s = v6.segments();
            // IPv4-compatible (::a.b.c.d)
            if s[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback() {
                let v4 = std::net::Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    s[6] as u8,
                    (s[7] >> 8) as u8,
                    s[7] as u8,
                );
                return is_non_public_ip(std::net::IpAddr::V4(v4));
            }
            // NAT64 well-known prefix (64:ff9b::/96)
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                let v4 = std::net::Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    s[6] as u8,
                    (s[7] >> 8) as u8,
                    s[7] as u8,
                );
                return is_non_public_ip(std::net::IpAddr::V4(v4));
            }
            // NAT64 local-use prefix (64:ff9b:1::/48)
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001 {
                return true;
            }
            // 6to4 (2002::/16) embeds an IPv4 address in segments 1 and 2
            if s[0] == 0x2002 {
                let v4 = std::net::Ipv4Addr::new(
                    (s[1] >> 8) as u8,
                    s[1] as u8,
                    (s[2] >> 8) as u8,
                    s[2] as u8,
                );
                return is_non_public_ip(std::net::IpAddr::V4(v4));
            }
            // RFC 2765 IPv4-translated (::ffff:0:0/96)
            if s[0..4] == [0, 0, 0, 0] && s[4] == 0xffff && s[5] == 0 {
                return true;
            }
            // RFC 4380 Teredo tunneling (2001:0000::/32)
            if s[0] == 0x2001 && s[1] == 0x0000 {
                return true;
            }
            let seg0 = s[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xffc0) == 0xfec0
        }
    }
}

pub(crate) struct PinnedResolver(pub(crate) Vec<std::net::SocketAddr>);

impl ureq::Resolver for PinnedResolver {
    fn resolve(&self, _netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
        Ok(self.0.clone())
    }
}

fn resolve_egress_with<F>(
    cfg: Option<&crate::util::Config>,
    u: &url::Url,
    lookup: F,
) -> Result<Option<Vec<std::net::SocketAddr>>, Fail>
where
    F: FnOnce(&str, u16) -> std::io::Result<Vec<std::net::SocketAddr>>,
{
    let Some(egress) = cfg.map(|c| &c.egress) else {
        return Ok(None);
    };
    let raw_host = u
        .host_str()
        .ok_or_else(|| Fail::Invalid("URL has no host".into()))?;
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if egress.deny_hosts.iter().any(|p| host_matches(p, &host)) {
        return Err(Fail::Denied(format!(
            "egress policy blocks host `{host}`"
        )));
    }
    if !egress.allow_hosts.is_empty() && !egress.allow_hosts.iter().any(|p| host_matches(p, &host))
    {
        return Err(Fail::Denied(format!(
            "egress policy does not allow host `{host}`"
        )));
    }
    if egress.block_private_ips {
        if host == "localhost" || host.ends_with(".localhost") {
            return Err(Fail::Denied(format!(
                "egress policy blocks loopback host `{host}`"
            )));
        }
        let port = u
            .port_or_known_default()
            .ok_or_else(|| Fail::Invalid("URL has no known port".into()))?;
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            if is_non_public_ip(ip) {
                return Err(Fail::Denied(format!(
                    "egress policy blocks non-public IP `{ip}`"
                )));
            }
            return Ok(Some(vec![std::net::SocketAddr::new(ip, port)]));
        }
        let addrs = lookup(&host, port).map_err(|e| {
            Fail::Denied(format!(
                "egress policy blocks host `{host}`: DNS resolution failed ({e})"
            ))
        })?;
        if addrs.is_empty() {
            return Err(Fail::Denied(format!(
                "egress policy blocks host `{host}`: DNS returned no addresses"
            )));
        }
        for addr in &addrs {
            if is_non_public_ip(addr.ip()) {
                return Err(Fail::Denied(format!(
                    "egress policy blocks host `{host}` resolving to non-public IP `{}`",
                    addr.ip()
                )));
            }
        }
        return Ok(Some(addrs));
    }
    Ok(None)
}

pub(crate) fn resolve_egress(
    cfg: Option<&crate::util::Config>,
    u: &url::Url,
) -> Result<Option<Vec<std::net::SocketAddr>>, Fail> {
    resolve_egress_with(cfg, u, |host, port| {
        std::net::ToSocketAddrs::to_socket_addrs(&(host, port)).map(Iterator::collect)
    })
}

/// RFC 9110 `tchar` token validation for HTTP header names: rejects empty names,
/// `:`, whitespace, CR/LF, NUL, and non-token control characters.
pub(crate) fn is_valid_http_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Rejects CR, LF, NUL, DEL, and non-HTAB ASCII control characters in HTTP header values.
pub(crate) fn is_valid_http_header_value(val: &str) -> bool {
    !val.bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
}

pub fn check_egress(cfg: Option<&crate::util::Config>, u: &url::Url) -> Result<(), Fail> {
    resolve_egress(cfg, u).map(|_| ())
}

pub(crate) fn is_forbidden_header(name: &str, auth_header: Option<&str>) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host" | "authorization" | "cookie" | "content-length" | "transfer-encoding"
    ) || lower.starts_with("proxy-")
    {
        return true;
    }
    auth_header.is_some_and(|h| lower == h.trim().to_ascii_lowercase())
}

pub fn validate_origin(text: &str) -> Result<(), String> {
    let u = parse_url(text)?;
    if u.origin().ascii_serialization() != text {
        return Err(
            "origin must be canonical scheme://host[:port], with no path, query, or trailing slash"
                .into(),
        );
    }
    Ok(())
}
impl Reagent for Http {
    fn name(&self) -> &'static str {
        "http"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::Origin
    }
    fn target_digest(
        &self,
        _: Option<&str>,
        cfg: Option<&crate::util::Config>,
        tool: &str,
        args: &Value,
        deadline: Option<Instant>,
    ) -> Result<Option<String>, Fail> {
        if matches!(tool, "post" | "put" | "patch" | "delete") {
            target_digest(cfg, args, deadline)
        } else {
            Ok(None)
        }
    }
    fn output_type(
        &self,
        tool: &str,
        args: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "get_text" => closed_obj([
                ("url", Ty::Str),
                ("status", Ty::Int),
                ("content_type", Ty::Str),
                ("text", Ty::Str),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
            ]),
            "get_json" => {
                let val_ty = args
                    .and_then(|m| m.get("schema"))
                    .map(Ty::from_schema)
                    .unwrap_or(Ty::Any);
                closed_obj([
                    ("url", Ty::Str),
                    ("status", Ty::Int),
                    ("content_type", Ty::Str),
                    ("value", val_ty),
                    ("bytes", Ty::Int),
                    ("sha256", Ty::Str),
                ])
            }
            "post" | "put" | "patch" | "delete" => closed_obj([
                ("url", Ty::Str),
                ("status", Ty::Int),
                ("etag", nullable(Ty::Str)),
                ("content_type", Ty::Str),
                ("text", Ty::Str),
                ("json", Ty::Any),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
                ("held", nullable(Ty::Bool)),
                ("petition", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        let mut props = vec![
            ("url", json!({"type":"string","minLength":1,"maxLength":8192})),
            ("max_bytes", json!({"type":"integer","minimum":1,"maximum":1048576})),
            ("timeout_ms", json!({"type":"integer","minimum":1,"maximum":30000})),
        ];
        match name {
            "get_text" => {}
            "get_json" => props.push(("schema", json!({"type":"object"}))),
            "post" | "put" | "patch" | "delete" => {
                if name != "delete" {
                    props.push(("body", json!({})));
                }
                props.push(("headers", json!({"type":"object"})));
                props.push(("auth", json!({"type":"string","minLength":1,"maxLength":64})));
                props.push(("idempotency_key", json!({"type":"string","minLength":1,"maxLength":200})));
            }
            _ => return None,
        }
        Some(reagent::object_schema(&props, &["url"]))
    }
    fn authorize(
        &self,
        _: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<(), Fail> {
        let u = request_url(args)?;
        check_egress(auth.config, &u)?;
        let origin = u.origin().ascii_serialization();
        reagent::require_explicit_scope(auth, "http", name, "origin", &origin, "HTTP")?;
        let mut auth_header: Option<&str> = None;
        if let Some(auth_name) = args.get("auth").and_then(Value::as_str) {
            let cfg = auth
                .config
                .ok_or_else(|| Fail::Denied("no HTTP auth configuration available".into()))?;
            let entry = cfg.http_auth.get(auth_name).ok_or_else(|| {
                Fail::Denied(format!("unknown http_auth credential `{auth_name}`"))
            })?;
            if entry.origin != origin {
                return Err(Fail::Denied(format!(
                    "http_auth `{auth_name}` is pinned to `{}`, not `{origin}`",
                    entry.origin
                )));
            }
            let token = std::env::var(&entry.token_env).unwrap_or_default();
            if token.trim().is_empty() {
                return Err(Fail::Denied(format!(
                    "http_auth `{auth_name}` requires env var `{}`",
                    entry.token_env
                )));
            }
            auth_header = Some(entry.header.as_str());
        }
        if let Some(hdrs) = args.get("headers").and_then(Value::as_object) {
            for (k, v) in hdrs {
                let Some(vs) = v.as_str() else {
                    return Err(Fail::Invalid(format!("invalid HTTP header `{k}`")));
                };
                if !is_valid_http_header_name(k) || !is_valid_http_header_value(vs) {
                    return Err(Fail::Invalid(format!("invalid HTTP header `{k}`")));
                }
                if is_forbidden_header(k, auth_header) {
                    return Err(Fail::Denied(format!(
                        "HTTP header `{k}` cannot be set by a ritual"
                    )));
                }
            }
        }
        if let Some(idem_val) = args.get("idempotency_key").filter(|v| !v.is_null()) {
            let Some(idem) = idem_val.as_str() else {
                return Err(Fail::Invalid("invalid HTTP idempotency_key".into()));
            };
            if !is_valid_http_header_value(idem) {
                return Err(Fail::Invalid("invalid HTTP idempotency_key".into()));
            }
        }
        Ok(())
    }
    fn call(
        &self,
        mail_root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(mail_root, name, args, auth)?;
        // The same parse `authorize` just accepted; the request uses it.
        let u = request_url(args)?;
        let is_write = matches!(name, "post" | "put" | "patch" | "delete");
        if is_write {
            if let Some(want) = auth.expected_digest {
                reagent::verify_digest(
                    want,
                    target_digest(auth.config, args, auth.deadline),
                    "HTTP resource changed after this petition was filed",
                )?;
            }
        }
        let prep = build_agent_and_auth(auth.config, &u, args, auth.deadline)?;
        let deadline = Instant::now() + prep.timeout;
        let mut req = match name {
            "get_text" | "get_json" => prep
                .agent
                .get(u.as_str())
                .set("Accept", "text/plain, application/json, text/*;q=0.9"),
            "post" => prep.agent.post(u.as_str()),
            "put" => prep.agent.put(u.as_str()),
            "patch" => prep.agent.patch(u.as_str()),
            "delete" => prep.agent.delete(u.as_str()),
            other => return Err(Fail::Failed(format!("reagent `http` has no tool `{other}`"))),
        };
        if let Some((header, value)) = &prep.auth_header {
            req = req.set(header, value);
        }
        if let Some(hdrs) = args.get("headers").and_then(Value::as_object) {
            for (k, v) in hdrs {
                if let Some(vs) = v.as_str() {
                    req = req.set(k, vs);
                }
            }
        }
        if let Some(idem) = args.get("idempotency_key").and_then(Value::as_str) {
            req = req.set("Idempotency-Key", idem);
        }
        let response = if matches!(name, "post" | "put" | "patch") {
            match args.get("body") {
                Some(Value::String(s)) => req.send_string(s),
                Some(v) if !v.is_null() => req.send_json(v.clone()),
                _ => req.call(),
            }
        } else {
            req.call()
        }
        .map_err(|e| Fail::Failed(format!("HTTP {} failed: {e}", name.to_uppercase())))?;
        let status = response.status();
        if !(200..300).contains(&status) {
            return Err(Fail::Failed(format!(
                "HTTP status {status}; redirects are not followed"
            )));
        }
        let etag = response.header("ETag").map(str::to_string);
        let content_type = response.header("Content-Type").unwrap_or("").to_string();
        let max = args["max_bytes"].as_u64().unwrap_or(1048576) as usize;
        let mut body = response.into_reader();
        let data = crate::file_reagent::read_bounded_stream(&mut body, max, Some(deadline), "HTTP body")?;
        let hash = crate::util::sha256_hex(&data);
        let bytes = data.len();
        let text = String::from_utf8(data)
            .map_err(|_| Fail::Invalid("HTTP body is not valid UTF-8".into()))?;
        if name == "get_json" {
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| Fail::Invalid(format!("invalid JSON from `{}`: {e}", u.as_str())))?;
            if let Some(schema) = args.get("schema") {
                crate::schema::check(schema, &value, "parsed").map_err(Fail::Invalid)?;
            }
            Ok(json!({"url":u.as_str(),"status":status,"content_type":content_type,"value":value,"bytes":bytes,"sha256":hash}))
        } else if is_write {
            let parsed_json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            Ok(json!({
                "url": u.as_str(),
                "status": status,
                "etag": etag,
                "content_type": content_type,
                "text": text,
                "json": parsed_json,
                "bytes": bytes,
                "sha256": hash,
            }))
        } else {
            Ok(
                json!({"url":u.as_str(),"status":status,"content_type":content_type,"text":text,"bytes":bytes,"sha256":hash}),
            )
        }
    }
}

struct PreparedHttp {
    agent: ureq::Agent,
    auth_header: Option<(String, String)>,
    timeout: Duration,
    clamped_by_deadline: bool,
}

fn build_agent_and_auth(
    cfg: Option<&crate::util::Config>,
    u: &url::Url,
    args: &Value,
    deadline: Option<Instant>,
) -> Result<PreparedHttp, Fail> {
    let pinned_addrs = resolve_egress(cfg, u)?;
    let mut timeout = Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(5000));
    let mut clamped_by_deadline = false;
    if let Some(d) = deadline {
        let remaining = d.saturating_duration_since(Instant::now());
        if remaining < timeout {
            timeout = remaining;
            clamped_by_deadline = true;
        }
    }
    if timeout.is_zero() {
        return Err(Fail::Exhausted("HTTP deadline".into()));
    }
    let mut builder = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(timeout);
    if let Some(addrs) = pinned_addrs {
        builder = builder.resolver(PinnedResolver(addrs));
    }
    let auth_header = args.get("auth").and_then(Value::as_str).and_then(|auth_name| {
        let entry = cfg?.http_auth.get(auth_name)?;
        if entry.origin != u.origin().ascii_serialization() {
            return None;
        }
        let token = std::env::var(&entry.token_env).ok()?;
        (!token.trim().is_empty()).then(|| (entry.header.clone(), format!("{}{}", entry.prefix, token)))
    });
    Ok(PreparedHttp {
        agent: builder.build(),
        auth_header,
        timeout,
        clamped_by_deadline,
    })
}

pub fn target_digest(
    cfg: Option<&crate::util::Config>,
    args: &Value,
    deadline: Option<Instant>,
) -> Result<Option<String>, Fail> {
    let u = request_url(args)?;
    let prep = build_agent_and_auth(cfg, &u, args, deadline)?;
    let mut req = prep.agent.get(u.as_str());
    if let Some((header, value)) = &prep.auth_header {
        req = req.set(header, value);
    }
    let clamped_by_deadline = prep.clamped_by_deadline;
    // Any answer is a version of the target (a POST endpoint that answers
    // GET with 405 still answers the same way until it changes); only a
    // failure to get an answer leaves the target unknown.
    match req.call() {
        Err(ureq::Error::Status(404, _)) => Ok(Some("missing".into())),
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => {
            let status = resp.status();
            let etag = resp.header("ETag").unwrap_or("").to_string();
            let body = resp.into_reader();
            let mut data = Vec::new();
            let _ = body.take(65536).read_to_end(&mut data);
            let mut buf = format!("status={status}\netag={etag}\n").into_bytes();
            buf.extend_from_slice(&data);
            Ok(Some(crate::util::sha256_hex(&buf)))
        }
        Err(e) => {
            let timed_out = matches!(&e, ureq::Error::Transport(t) if {
                std::error::Error::source(t)
                    .and_then(|s| s.downcast_ref::<std::io::Error>())
                    .is_some_and(|io| {
                        matches!(
                            io.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        )
                    })
                    || e.to_string().contains("timed out")
            });
            if deadline.is_some_and(|d| Instant::now() >= d) || (clamped_by_deadline && timed_out) {
                Err(Fail::Exhausted("HTTP deadline".into()))
            } else {
                Err(Fail::Failed(format!("HTTP digest probe failed: {e}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origins_are_explicit_and_credentials_are_rejected() {
        for origin in [
            "https://example.com",
            "http://127.0.0.1:8000",
            "http://[::1]:8080",
        ] {
            validate_origin(origin).unwrap();
        }
        for origin in [
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?q=1",
            "file:///etc/passwd",
            "https://u:p@example.com",
            "https://example.com#fragment",
            "HTTPS://EXAMPLE.COM",
        ] {
            assert!(validate_origin(origin).is_err(), "{origin}");
        }
    }

    #[test]
    fn egress_policy_blocks_denied_unlisted_and_private_ips() {
        let cfg = crate::util::Config {
            egress: crate::util::EgressConfig {
                allow_hosts: vec!["*.example.com".into(), "169.254.169.254".into(), "93.184.216.34".into()],
                deny_hosts: vec!["bad.example.com".into()],
                block_private_ips: true,
            },
            ..Default::default()
        };
        let pub_addr: std::net::SocketAddr = "93.184.216.34:443".parse().unwrap();
        assert_eq!(
            resolve_egress_with(Some(&cfg), &parse_url("https://api.example.com/v1").unwrap(), |_, _| Ok(vec![pub_addr])).unwrap(),
            Some(vec![pub_addr])
        );
        // Trailing dot cannot bypass deny_hosts.
        assert!(check_egress(Some(&cfg), &parse_url("https://bad.example.com./v1").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("https://bad.example.com/v1").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("https://other.org/v1").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("http://169.254.169.254/latest").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("http://127.0.0.1:8080/").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("http://localhost:8080/").unwrap()).is_err());
        assert!(check_egress(Some(&cfg), &parse_url("https://93.184.216.34/v1").unwrap()).is_ok());

        // DNS failure fails closed when block_private_ips is on.
        let dns_err = resolve_egress_with(
            Some(&cfg),
            &parse_url("https://api.example.com/v1").unwrap(),
            |_, _| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "nxdomain")),
        );
        assert!(matches!(dns_err, Err(Fail::Denied(_))), "{dns_err:?}");

        // DNS returning any private IP is blocked.
        let rebind = resolve_egress_with(
            Some(&cfg),
            &parse_url("https://api.example.com/v1").unwrap(),
            |_, _| Ok(vec![pub_addr, "127.0.0.1:443".parse().unwrap()]),
        );
        assert!(matches!(rebind, Err(Fail::Denied(_))), "{rebind:?}");
    }

    #[test]
    fn non_public_ip_covers_reserved_and_embedded_ipv6_ranges() {
        for addr in [
            "0.1.2.3",
            "192.0.0.1",
            "198.18.0.1",
            "198.19.255.254",
            "240.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "2002:7f00:0001::1",
            "2002:a9fe:a9fe::1",
            "::127.0.0.1",
            "fec0::1",
        ] {
            let ip: std::net::IpAddr = addr.parse().unwrap();
            assert!(is_non_public_ip(ip), "{addr} should be non-public");
        }
        for addr in ["93.184.216.34", "1.1.1.1", "64:ff9b::93.184.216.34", "2002:5db8:d822::1"] {
            let ip: std::net::IpAddr = addr.parse().unwrap();
            assert!(!is_non_public_ip(ip), "{addr} should be public");
        }
    }

    #[test]
    fn ritual_headers_cannot_override_host_or_auth() {
        let origin = "http://127.0.0.1:18431";
        let url = format!("{origin}/x");
        std::env::set_var("SUMMONR_TEST_HDR_TOK", "tok");
        let mut cfg = crate::util::Config::default();
        cfg.http_auth.insert(
            "api".into(),
            crate::util::HttpAuthConfig {
                origin: origin.into(),
                header: "X-Api-Key".into(),
                prefix: "".into(),
                token_env: "SUMMONR_TEST_HDR_TOK".into(),
            },
        );
        let grants = vec![reagent::need("http", "post", &[("origin", origin)], &[])];
        let selected = std::sync::Mutex::new(std::collections::HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        for bad in ["Host", "host", "Authorization", "Cookie", "Proxy-Authorization", "Content-Length", "Transfer-Encoding", "X-Api-Key", "x-api-key"] {
            let r = Http.authorize(
                None,
                "post",
                &json!({"url": url, "auth": "api", "headers": {bad: "evil"}}),
                &auth,
            );
            assert!(matches!(r, Err(Fail::Denied(_))), "{bad} should be denied: {r:?}");
        }
        assert!(Http.authorize(None, "post", &json!({"url": url, "auth": "api", "headers": {"X-Trace": "ok"}}), &auth).is_ok());
    }

    #[test]
    fn authenticated_http_write_enforces_origin_pinning_idempotency_and_digest() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let url = format!("{origin}/items/1");

        // The server reports its own failures here instead of panicking on
        // its thread, so a broken exchange names its cause.
        let server_errors = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let errors = server_errors.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(3) {
                let mut reader = BufReader::new(stream);
                let mut head = Vec::new();
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line.trim().is_empty() => break,
                        Ok(_) => head.push(line),
                        Err(e) => {
                            errors.lock().unwrap().push(format!("reading the request: {e}"));
                            break;
                        }
                    }
                }
                let req_line = head.first().cloned().unwrap_or_default();
                let headers = head.get(1..).unwrap_or_default().to_vec();
                let header = |name: &str| headers.iter().find_map(|h| h.to_ascii_lowercase().strip_prefix(name).map(|v| v.trim().to_string()));
                // Read the whole body: closing a socket with unread input
                // sends a reset, which the client can see before the reply.
                let mut status = "200 OK";
                if !req_line.starts_with("GET ") {
                    match header("content-length:").map(|v| v.parse::<usize>()) {
                        Some(Ok(len)) => {
                            let mut body = vec![0; len];
                            if let Err(e) = std::io::Read::read_exact(&mut reader, &mut body) {
                                errors.lock().unwrap().push(format!("reading the body: {e}"));
                            }
                        }
                        _ => {
                            errors.lock().unwrap().push(format!("{} came without a Content-Length", req_line.trim()));
                            status = "411 Length Required";
                        }
                    }
                }
                let out = reader.get_mut();
                if req_line.starts_with("GET ") {
                    let body = b"{\"v\":1}";
                    let _ = write!(
                        out,
                        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = out.write_all(body);
                } else {
                    let has_auth = header("authorization:").is_some_and(|v| v == "bearer secret-tok");
                    let has_idem = header("idempotency-key:").is_some_and(|v| v == "ik-1");
                    let body = json!({"ok": has_auth && has_idem}).to_string();
                    let _ = write!(
                        out,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                }
                let _ = out.flush();
            }
        });

        std::env::set_var("SUMMONR_TEST_HTTP_TOK", "secret-tok");
        let mut cfg = crate::util::Config::default();
        cfg.http_auth.insert(
            "api".into(),
            crate::util::HttpAuthConfig {
                origin: origin.clone(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                token_env: "SUMMONR_TEST_HTTP_TOK".into(),
            },
        );
        cfg.http_auth.insert(
            "other".into(),
            crate::util::HttpAuthConfig {
                origin: "https://other.example.com".into(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                token_env: "SUMMONR_TEST_HTTP_TOK".into(),
            },
        );
        let grants = vec![reagent::need("http", "put", &[("origin", &origin)], &[])];
        let selected = std::sync::Mutex::new(std::collections::HashSet::new());

        // 1. Mismatched origin on http_auth is refused.
        let auth_base = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg), summon_id: None, floor: None };
        let err = reagent::call(
            None,
            "http",
            "put",
            &json!({"url": url, "auth": "other", "body": {"x": 1}}),
            &auth_base,
        )
        .unwrap_err();
        assert!(matches!(err, Fail::Denied(_)), "{err:?}");

        // 2. Digest precondition + auth + idempotency key succeed.
        let digest = target_digest(Some(&cfg), &json!({"url": url, "auth": "api"}), None)
            .unwrap()
            .unwrap();
        let auth_dig = Authority {
            expected_digest: Some(&digest),
            ..auth_base
        };
        let res = reagent::call(
            None,
            "http",
            "put",
            &json!({"url": url, "auth": "api", "idempotency_key": "ik-1", "body": {"x": 1}}),
            &auth_dig,
        )
        .unwrap_or_else(|e| panic!("{e:?}; server: {:?}", server_errors.lock().unwrap()));
        assert!(server_errors.lock().unwrap().is_empty(), "{:?}", server_errors.lock().unwrap());
        assert_eq!(res["status"], 200);
        assert_eq!(res["json"]["ok"], true);
    }

    #[test]
    fn target_digest_honors_mana_deadline_on_blackholed_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(5));
            }
        });

        let url = format!("http://{addr}/item");
        let cfg = crate::util::Config::default();
        let started = Instant::now();
        let err = reagent::target_digest_with_config(
            None,
            Some(&cfg),
            "http.put",
            &json!({"url": url, "timeout_ms": 5000}),
            Some(Instant::now() + Duration::from_millis(150)),
        )
        .unwrap_err();
        assert!(matches!(err, Fail::Exhausted(_)), "expected Exhausted, got {err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "target_digest ignored deadline: took {:?}",
            started.elapsed()
        );
        drop(server);
    }

    #[test]
    fn http_authorize_rejects_header_value_and_idempotency_crlf_and_bad_names() {
        let mut cfg = crate::util::Config::default();
        cfg.egress.block_private_ips = false;
        let origin = "http://127.0.0.1:9999";
        let url = "http://127.0.0.1:9999/api";
        let grants = vec![reagent::need("http", "post", &[("origin", origin)], &[])];
        let selected = std::sync::Mutex::new(std::collections::HashSet::new());
        let auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&cfg),
            summon_id: None,
            floor: None,
        };
        for bad_args in [
            json!({"url": url, "headers": {"X-Note": "ok\r\nAuthorization: Bearer forged"}}),
            json!({"url": url, "headers": {"X-Note": "ok\nX-Injected: 1"}}),
            json!({"url": url, "headers": {"X-Note": "ok\0null"}}),
            json!({"url": url, "headers": {"X-Bad:Name": "ok"}}),
            json!({"url": url, "headers": {"X Bad": "ok"}}),
            json!({"url": url, "idempotency_key": "k1\r\nCookie: admin=1"}),
            json!({"url": url, "idempotency_key": "k1\nX-Evil: 1"}),
        ] {
            let err = Http.authorize(None, "post", &bad_args, &auth).unwrap_err();
            assert!(matches!(err, Fail::Invalid(_)), "expected Invalid for {bad_args}, got {err:?}");
        }
        // Clean headers and idempotency_key pass.
        Http.authorize(
            None,
            "post",
            &json!({"url": url, "headers": {"X-Note": "ok"}, "idempotency_key": "ik-clean-1"}),
            &auth,
        )
        .unwrap();
    }

    #[test]
    fn egress_strips_ipv6_brackets_and_blocks_rfc2765_and_teredo() {
        let mut cfg = crate::util::Config::default();
        cfg.egress.block_private_ips = false;
        cfg.egress.deny_hosts = vec!["[::1]".into()];
        let u = parse_url("http://[::1]:8080/").unwrap();
        let err = check_egress(Some(&cfg), &u).unwrap_err();
        assert!(matches!(err, Fail::Denied(_)), "expected bracketed IPv6 deny_hosts match, got {err:?}");

        let mut cfg_priv = crate::util::Config::default();
        cfg_priv.egress.block_private_ips = true;
        for blocked in [
            "http://[::ffff:0:127.0.0.1]/",
            "http://[::ffff:0:169.254.169.254]/",
            "http://[2001:0000::1]/",
            "http://[2001:0:4136:e378:8000:63bf:3fff:fdd2]/",
        ] {
            let u = parse_url(blocked).unwrap();
            let err = check_egress(Some(&cfg_priv), &u).unwrap_err();
            assert!(matches!(err, Fail::Denied(_)), "expected {blocked} to be blocked, got {err:?}");
        }
    }

    #[test]
    fn whet_r33_is_non_public_ip_cgnat_100_64_distinction() {
        // Kills foil-summonr-8813bb93 (L68: o[0] == 100 && (o[1] & 0b1100_0000) == 64 -> !=)
        let cgnat = std::net::IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 1));
        let public_64 = std::net::IpAddr::V4(std::net::Ipv4Addr::new(1, 64, 0, 1));
        assert!(is_non_public_ip(cgnat), "100.64.0.1 (CGNAT) must be non-public");
        assert!(!is_non_public_ip(public_64), "1.64.0.1 must be public");
    }
}
