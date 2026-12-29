//! `summonr listen ADDR`: accept signed requests from other devices over HTTP
//! and hand them, unchanged, to this device's core. Trust comes from the
//! signatures, which the core checks; this server only frames and bounds.

use crate::rpc::Client;
use crate::tls::{load_server_config, NetStream};
use crate::util::Paths;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PATH: &str = "/summonr/v1/signed";
/// Bodies over this are refused before any signature work.
pub const MAX_BODY: usize = 1_048_576;
pub(crate) const MAX_CONNECTIONS: usize = 64;
pub(crate) const MAX_CONNECTIONS_PER_IP: usize = 16;

/// Bounded global and per-IP connection counter so one client cannot starve
/// the listener for everyone else.
pub(crate) struct ConnectionLimiter {
    max_total: usize,
    max_per_ip: usize,
    state: Mutex<(usize, HashMap<IpAddr, usize>)>,
}

pub(crate) struct ConnectionPermit {
    limiter: Arc<ConnectionLimiter>,
    ip: IpAddr,
}

impl ConnectionLimiter {
    pub(crate) fn new(max_total: usize, max_per_ip: usize) -> Arc<Self> {
        Arc::new(Self {
            max_total,
            max_per_ip,
            state: Mutex::new((0, HashMap::new())),
        })
    }

    pub(crate) fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnectionPermit> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (total, by_ip) = &mut *guard;
        let ip_count = by_ip.get(&ip).copied().unwrap_or(0);
        if *total >= self.max_total || ip_count >= self.max_per_ip {
            return None;
        }
        *total += 1;
        *by_ip.entry(ip).or_insert(0) += 1;
        Some(ConnectionPermit {
            limiter: self.clone(),
            ip,
        })
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut guard = self.limiter.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (total, by_ip) = &mut *guard;
        *total = total.saturating_sub(1);
        if let Some(count) = by_ip.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                by_ip.remove(&self.ip);
            }
        }
    }
}

pub fn listen(paths: &Paths, addr: &str) -> i32 {
    let cfg = match crate::util::load_config(paths) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("summonr listen: {e}");
            return 2;
        }
    };
    let tls = match cfg.tls {
        Some(ref t) => match load_server_config(&t.cert, &t.key) {
            Ok(sc) => Some(sc),
            Err(e) => {
                eprintln!("summonr listen: {e}");
                return 2;
            }
        },
        None => None,
    };
    if let Err(e) = crate::tls::require_tls_for_bind_addr(addr, tls.is_some()) {
        eprintln!("summonr listen: {e}");
        return 2;
    }
    let identity = match Client::connect(paths).and_then(|mut c| c.call("identity", json!({}))) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("summonr listen: {}", e.message);
            return 8;
        }
    };
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("summonr listen: cannot listen on {addr}: {e}");
            return 8;
        }
    };
    if let Err(e) = crate::tls::require_tls_for_listener(&listener, addr, tls.is_some()) {
        eprintln!("summonr listen: {e}");
        return 2;
    }
    let scheme = if tls.is_some() { "https" } else { "http" };
    println!("Summonr is listening for signed requests");
    println!("  url          {scheme}://{addr}");
    println!("  core key     {}", identity["key"].as_str().unwrap_or(""));
    println!("  fingerprint  {}", crate::keys::grouped(identity["id"].as_str().unwrap_or("")));
    println!("  Only familiars you added can call it, and only the rituals you allowed.");
    if tls.is_some() {
        println!("  TLS is enabled on this listener.");
    } else {
        println!("  Requests and replies are signed but not encrypted (loopback only); configure `tls: {{cert, key}}` in config.yaml for remote listeners.");
    }
    serve_with_tls(listener, paths.clone(), REQUEST_DEADLINE, tls);
    0
}

/// How long a client has to send a whole request.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(10);

/// Accept connections until the process ends.
#[allow(dead_code)]
pub fn serve(listener: TcpListener, paths: Paths) {
    serve_with(listener, paths, REQUEST_DEADLINE);
}

#[allow(dead_code)]
pub fn serve_with(listener: TcpListener, paths: Paths, deadline: Duration) {
    serve_with_tls(listener, paths, deadline, None);
}

pub fn serve_tcp<F>(
    listener: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    deadline: Duration,
    on_conn: F,
) where
    F: Fn(NetStream, Option<std::net::SocketAddr>) + Send + Sync + 'static,
{
    let limiter = ConnectionLimiter::new(MAX_CONNECTIONS, MAX_CONNECTIONS_PER_IP);
    let on_conn = Arc::new(on_conn);
    for stream in listener.incoming().flatten() {
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        let Some(permit) = limiter.try_acquire(peer.ip()) else {
            continue;
        };
        let (tls, on_conn) = (tls.clone(), on_conn.clone());
        std::thread::spawn(move || {
            let _permit = permit;
            let _ = stream.set_read_timeout(Some(deadline));
            let _ = stream.set_write_timeout(Some(deadline));
            let local = stream.local_addr().ok();
            if let Ok(net) = NetStream::wrap(stream, tls.as_ref()) {
                on_conn(net, local);
            }
        });
    }
}

pub fn serve_with_tls(
    listener: TcpListener,
    paths: Paths,
    deadline: Duration,
    tls: Option<Arc<rustls::ServerConfig>>,
) {
    serve_tcp(listener, tls, deadline, move |net, local| {
        serve_one(net, local, &paths, deadline);
    });
}

pub fn write_json_response(
    stream: &mut impl Write,
    status: &str,
    body: &[u8],
    extra: &str,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn respond(stream: &mut NetStream, status: &str, body: &str) {
    if !status.starts_with("200") {
        let from = stream.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "unknown".into());
        eprintln!("summonr listen: {from}: {status}");
    }
    let _ = write_json_response(stream, status, body.as_bytes(), "Connection: close\r\n");
}

/// Reads that give each call only what is left of the request's deadline,
/// so a client cannot hold a connection by trickling bytes.
pub struct Deadline {
    pub stream: NetStream,
    pub until: std::time::Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let expired = || std::io::Error::new(std::io::ErrorKind::TimedOut, "request deadline passed");
        let left = self
            .until
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(expired)?;
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

pub struct HttpHead {
    pub method: String,
    pub target: String,
    pub content_length: Option<usize>,
    pub host: Option<String>,
    pub has_origin: bool,
    pub authorization: Option<String>,
    pub invalid: bool,
}

/// Parse an HTTP/1.1 request line and headers without enforcing route, auth,
/// or status-code precedence so callers keep their own HTTP boundary policy.
pub fn read_http_head(reader: &mut BufReader<Deadline>) -> Option<HttpHead> {
    let mut line = String::new();
    if reader.by_ref().take(8193).read_line(&mut line).unwrap_or(0) == 0 || line.len() > 8192 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let version = parts.next();
    let extra = parts.next();
    let mut content_length = None;
    let mut length_seen = false;
    let mut host: Option<String> = None;
    let mut has_origin = false;
    let mut authorization: Option<String> = None;
    let mut invalid = method.is_empty()
        || target.is_empty()
        || version != Some("HTTP/1.1")
        || extra.is_some();
    let mut header_bytes = 0usize;
    loop {
        let mut h = String::new();
        let n = reader.by_ref().take(8193).read_line(&mut h).unwrap_or(0);
        header_bytes += n;
        if n == 0 || h.len() > 8192 || header_bytes > 16384 {
            return None;
        }
        if h.trim().is_empty() {
            break;
        }
        if h.starts_with(' ') || h.starts_with('\t') {
            invalid = true;
            continue;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.is_empty() || k.chars().any(char::is_whitespace) {
                invalid = true;
            }
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => {
                    invalid |= length_seen;
                    length_seen = true;
                    match v.trim().parse() {
                        Ok(n) => content_length = Some(n),
                        Err(_) => invalid = true,
                    }
                }
                "transfer-encoding" => invalid = true,
                "host" => {
                    if host.is_some() {
                        invalid = true;
                    }
                    let trimmed = v.trim();
                    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
                        invalid = true;
                    }
                    host = Some(trimmed.to_string());
                }
                "origin" => has_origin = true,
                "authorization" => {
                    if authorization.is_some() {
                        invalid = true;
                    }
                    authorization = Some(v.trim().to_string());
                }
                _ => {}
            }
        } else {
            invalid = true;
        }
    }
    Some(HttpHead {
        method,
        target,
        content_length,
        host,
        has_origin,
        authorization,
        invalid,
    })
}

pub fn read_http_body(reader: &mut BufReader<Deadline>, len: usize) -> Option<Vec<u8>> {
    let mut body = vec![0u8; len];
    let mut filled = 0;
    while filled < len {
        match reader.read(&mut body[filled..]) {
            Ok(0) | Err(_) => return None,
            Ok(n) => filled += n,
        }
    }
    Some(body)
}

fn host_matches_local(host: &str, local: Option<std::net::SocketAddr>) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() || h.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(a) = local else {
        return false;
    };
    let h_bare = if let Some(rest) = h.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else {
            return false;
        };
        if let Some(port) = tail.strip_prefix(':') {
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
        } else if !tail.is_empty() {
            return false;
        }
        addr.to_string()
    } else if let Some((addr, port)) = h.rsplit_once(':') {
        if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        addr.to_string()
    } else {
        h.clone()
    };
    if h == a.to_string().to_ascii_lowercase()
        || h_bare == a.ip().to_string().to_ascii_lowercase()
    {
        return true;
    }
    a.ip().is_loopback() && matches!(h_bare.as_str(), "localhost" | "127.0.0.1" | "::1")
}

/// One request per connection, which must arrive whole within `deadline`.
fn serve_one(
    stream: NetStream,
    local: Option<std::net::SocketAddr>,
    paths: &Paths,
    deadline: Duration,
) {
    let until = std::time::Instant::now() + deadline;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(360)));
    let mut reader = BufReader::new(Deadline { stream, until });
    let Some(head) = read_http_head(&mut reader) else {
        return;
    };
    if head.invalid {
        return respond(&mut reader.get_mut().stream, "400 Bad Request", r#"{"error":"bad request"}"#);
    }
    let host_ok = head
        .host
        .as_deref()
        .is_some_and(|h| host_matches_local(h, local));
    if !host_ok {
        return respond(
            &mut reader.get_mut().stream,
            "400 Bad Request",
            r#"{"error":"invalid Host header"}"#,
        );
    }
    if head.target.split('?').next() != Some(PATH) {
        return respond(&mut reader.get_mut().stream, "404 Not Found", r#"{"error":"not found"}"#);
    }
    if head.method != "POST" {
        return respond(&mut reader.get_mut().stream, "405 Method Not Allowed", r#"{"error":"POST only"}"#);
    }
    if head.has_origin {
        return respond(&mut reader.get_mut().stream, "403 Forbidden", r#"{"error":"browser requests are refused"}"#);
    }
    let Some(length) = head.content_length.filter(|_| !head.invalid) else {
        return respond(&mut reader.get_mut().stream, "400 Bad Request", r#"{"error":"bad request"}"#);
    };
    if length > MAX_BODY {
        return respond(&mut reader.get_mut().stream, "413 Payload Too Large", r#"{"error":"request too large"}"#);
    }
    let Some(body) = read_http_body(&mut reader, length) else {
        return;
    };
    let mut stream = reader.into_inner().stream;
    let frame: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return respond(&mut stream, "400 Bad Request", r#"{"error":"not JSON"}"#),
    };
    // Only signed envelopes are forwarded; the core verifies them.
    if !frame.get("signed").is_some_and(Value::is_object) {
        return respond(&mut stream, "400 Bad Request", r#"{"error":"only signed requests are accepted"}"#);
    }
    match Client::connect(paths).and_then(|mut c| c.send_frame(json!({"signed": frame["signed"]}))) {
        Ok(reply) => respond(&mut stream, "200 OK", &json!({"signed": reply["signed"]}).to_string()),
        Err(e) => {
            eprintln!("summonr listen: {}", e.message);
            respond(&mut stream, "503 Service Unavailable", r#"{"error":"core unavailable"}"#);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Core;
    use crate::util::new_id;
    use serde_json::json;

    /// A core with `total-receipt` allowed for `alpha`, and a listener in front.
    fn serving() -> (Paths, Arc<Core>, String) {
        let root = std::env::temp_dir().join(new_id("summonr-listen"));
        let p = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
        let core = Core::open(p.clone()).unwrap();
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let ritual = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join("tests/fixtures/rituals/total-receipt.yaml");
        core.dispatch("inscribe", json!({"path": ritual.to_str().unwrap()})).unwrap();
        core.dispatch("familiar_new", json!({"name": "alpha"})).unwrap();
        core.dispatch("familiar_allow", json!({"name": "alpha", "rituals": ["total-receipt"]})).unwrap();
        let c = core.clone();
        std::thread::spawn(move || c.serve());
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(p.socket()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = p.clone();
        std::thread::spawn(move || serve(listener, paths));
        (p, core, url)
    }

    fn done(p: &Paths, core: &Core) {
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    fn raw(url: &str, request: &str) -> String {
        let mut s = std::net::TcpStream::connect(url.trim_start_matches("http://")).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn oversized_body_is_413() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");
        let r = raw(&url, &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nContent-Length: 2000000\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 413"), "{r}");
        done(&p, &core);
    }

    #[test]
    fn wrong_path_404_and_wrong_method_405() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");
        assert!(raw(&url, &format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Length: 2\r\n\r\n{{}}")).starts_with("HTTP/1.1 404"));
        assert!(raw(&url, &format!("GET /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\n\r\n")).starts_with("HTTP/1.1 405"));
        done(&p, &core);
    }

    #[test]
    fn origin_refused() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");
        let r = raw(&url, &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nOrigin: http://evil\r\nContent-Length: 2\r\n\r\n{{}}"));
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        done(&p, &core);
    }

    #[test]
    fn unsigned_body_is_400() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");
        let body = r#"{"method":"grant","params":{}}"#;
        let r = raw(&url, &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(r.starts_with("HTTP/1.1 400"), "unsigned requests never reach the core: {r}");
        done(&p, &core);
    }

    #[test]
    fn header_name_whitespace_is_400() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");
        let r = raw(
            &url,
            &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nContent-Length : 2\r\n\r\n{{}}"),
        );
        assert!(r.starts_with("HTTP/1.1 400"), "whitespace in header name must be 400: {r}");
        let r2 = raw(
            &url,
            &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nX Bad: 1\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(r2.starts_with("HTTP/1.1 400"), "whitespace in any header name must be 400: {r2}");
        done(&p, &core);
    }

    #[test]
    fn forwards_and_returns_signed_reply() {
        let (p, core, url) = serving();
        let key = crate::keys::load(&p.config.join("familiars/alpha.key")).unwrap();
        let route = crate::link::PeerRoute::new(&crate::util::Config::default(), "self", &url).unwrap();
        let mut link = crate::link::SignedLink::new(key, core.key.public(), Box::new(move |f: &Value| route.send(f)));
        use crate::link::CoreLink;
        let listed = link.call("rituals", json!({})).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(link.call("grant", json!({})).unwrap_err().code, "not_authorized");
        done(&p, &core);
    }

    #[test]
    fn http_link_round_trip_through_a_pinned_peer() {
        let (p, core, url) = serving();
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        // The same home pins its own core as a peer, as another device would.
        core.dispatch("peer_add", json!({"name": "self", "url": url, "key": core.key.public().text()})).unwrap();
        let mut link = crate::link::link_for(&p, Some("alpha"), Some("self")).unwrap();
        let started = link
            .call("invoke", json!({"target": "total-receipt", "args": {"text": "{\"amounts_minor\":[100,25]}"}}))
            .unwrap();
        let ended = link.call("wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
        assert_eq!(ended["result"]["total_minor"], 125, "{ended}");
        done(&p, &core);
    }

    #[test]
    fn slow_headers_are_cut_off() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let root = std::env::temp_dir().join(new_id("summonr-slow"));
        let p = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
        std::thread::spawn(move || serve_with(listener, p, Duration::from_millis(300)));
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(b"POST /summonr/v1/signed HTTP/1.1\r\n").unwrap();
        // Trickle a header one byte at a time, each well inside a per-read timeout.
        let start = std::time::Instant::now();
        let mut closed = false;
        for b in b"X-Slow: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
            std::thread::sleep(Duration::from_millis(50));
            if s.write_all(&[*b]).is_err() {
                closed = true;
                break;
            }
            let mut buf = [0u8; 64];
            s.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
            if let Ok(0) = s.read(&mut buf) {
                closed = true;
                break;
            }
        }
        assert!(closed, "a request that trickles in must be cut off at the deadline");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn connection_limiter_caps_per_ip_without_starving_others() {
        let limiter = ConnectionLimiter::new(4, 2);
        let a: IpAddr = "127.0.0.1".parse().unwrap();
        let b: IpAddr = "127.0.0.2".parse().unwrap();
        let p1 = limiter.try_acquire(a).unwrap();
        let p2 = limiter.try_acquire(a).unwrap();
        assert!(limiter.try_acquire(a).is_none(), "per-IP cap enforced");
        // Another IP still gets slots up to the global limit.
        let q1 = limiter.try_acquire(b).unwrap();
        let q2 = limiter.try_acquire(b).unwrap();
        assert!(limiter.try_acquire("127.0.0.3".parse().unwrap()).is_none());
        drop(p1);
        let p3 = limiter.try_acquire(a).unwrap();
        drop((p2, p3, q1, q2));
    }

    #[test]
    fn bb_r8_0006_http11_rejects_obs_fold_colonless_version_and_bad_host() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");

        // 1. Missing HTTP/1.1 version -> 400
        let r_no_ver = raw(
            &url,
            &format!("POST /summonr/v1/signed\r\nHost: {host}\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(r_no_ver.starts_with("HTTP/1.1 400"), "missing HTTP/1.1 must be 400: {r_no_ver}");

        // 2. Wrong HTTP version -> 400
        let r_bad_ver = raw(
            &url,
            &format!("POST /summonr/v1/signed HTTP/1.0\r\nHost: {host}\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(r_bad_ver.starts_with("HTTP/1.1 400"), "non-HTTP/1.1 must be 400: {r_bad_ver}");

        // 3. Colon-less header line -> 400
        let r_colonless = raw(
            &url,
            &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nMalformedLineWithoutColon\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(r_colonless.starts_with("HTTP/1.1 400"), "colon-less header must be 400: {r_colonless}");

        // 4. obs-fold header continuation -> 400
        let r_obsfold = raw(
            &url,
            &format!("POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\n Content-Length: 999\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(r_obsfold.starts_with("HTTP/1.1 400"), "obs-fold header must be 400: {r_obsfold}");

        // 5. Missing Host header -> 400
        let r_no_host = raw(
            &url,
            "POST /summonr/v1/signed HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(r_no_host.starts_with("HTTP/1.1 400"), "missing Host must be 400: {r_no_host}");

        // 6. Spoofed / non-matching Host header -> 400
        let r_bad_host = raw(
            &url,
            "POST /summonr/v1/signed HTTP/1.1\r\nHost: evil.example:8080\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(r_bad_host.starts_with("HTTP/1.1 400"), "spoofed Host must be 400: {r_bad_host}");

        done(&p, &core);
    }

    #[test]
    fn deeply_nested_and_special_key_json_refused_without_crashing() {
        let (p, core, url) = serving();
        let host = url.trim_start_matches("http://");

        // Deeply nested JSON object beyond serde_json's recursion limit must be refused with 400.
        let depth = 256;
        let nested_body = format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
        let r_nested = raw(
            &url,
            &format!(
                "POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n{nested_body}",
                nested_body.len()
            ),
        );
        assert!(
            r_nested.starts_with("HTTP/1.1 400"),
            "deeply nested JSON must be refused with 400: {r_nested}"
        );

        // Special internal serde_json key must be refused cleanly without crashing.
        let mut special_body = String::from("{\"signed\":{}}");
        for _ in 0..8 {
            let escaped = serde_json::to_string(&special_body).unwrap();
            special_body = format!("{{\"$serde_json::private::RawValue\":{escaped}}}");
        }
        assert!(special_body.len() < MAX_BODY);
        let r_special = raw(
            &url,
            &format!(
                "POST /summonr/v1/signed HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n{special_body}",
                special_body.len()
            ),
        );
        assert!(
            r_special.starts_with("HTTP/1.1 400"),
            "special-key JSON must be refused with 400: {r_special}"
        );

        // Confirm the listener process/thread is still healthy and serves a valid signed request.
        let key = crate::keys::load(&p.config.join("familiars/alpha.key")).unwrap();
        let route = crate::link::PeerRoute::new(&crate::util::Config::default(), "self", &url).unwrap();
        let mut link = crate::link::SignedLink::new(
            key,
            core.key.public(),
            Box::new(move |f: &Value| route.send(f)),
        );
        use crate::link::CoreLink;
        let listed = link.call("rituals", json!({})).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");

        done(&p, &core);
    }

}
