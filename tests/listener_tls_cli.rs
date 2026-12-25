mod common;
use common::CliHome;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Stdio;
use std::time::{Duration, Instant};

fn run_with_timeout(home: &CliHome, args: &[&str], timeout: Duration) -> (Option<i32>, String, String) {
    let mut child = home
        .cmd()
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    (status.and_then(|s| s.code()), stdout, stderr)
}

#[test]
fn listen_refuses_non_loopback_without_tls() {
    let home = CliHome::new("summonr-listen-tls");
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.10:7745"] {
        let (code, stdout, stderr) =
            run_with_timeout(&home, &["listen", addr], Duration::from_secs(3));
        assert_eq!(
            code,
            Some(2),
            "listen {addr} without TLS must exit 2; stdout={stdout:?} stderr={stderr:?}"
        );
        assert!(
            stderr.contains("tls"),
            "listen {addr} refusal must name the tls config option; stderr={stderr:?}"
        );
    }
}

#[test]
fn mcp_http_refuses_non_loopback_without_tls() {
    let home = CliHome::new("summonr-mcp-tls");
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.10:7733"] {
        let (code, stdout, stderr) =
            run_with_timeout(&home, &["mcp", "http", addr], Duration::from_secs(3));
        assert_eq!(
            code,
            Some(2),
            "mcp http {addr} without TLS must exit 2; stdout={stdout:?} stderr={stderr:?}"
        );
        assert!(
            stderr.contains("tls"),
            "mcp http {addr} refusal must name the tls config option; stderr={stderr:?}"
        );
    }
}

#[test]
fn mcp_http_loopback_does_not_print_secret_url() {
    let home = CliHome::new("summonr-mcp-redact");
    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let addr = format!("127.0.0.1:{port}");
    let mut child = home
        .cmd()
        .args(["mcp", "http", &addr])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut connected = false;
    while Instant::now() < deadline {
        if TcpStream::connect(&addr).is_ok() {
            connected = true;
            break;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "loopback mcp http exited prematurely"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(connected, "loopback mcp http never started listening on {addr}");

    let token = std::fs::read_to_string(home.join("config/mcp_token"))
        .unwrap()
        .trim()
        .to_string();
    assert!(!token.is_empty());

    // Confirm the server actually serves the token path on loopback.
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let req = format!(
        "POST /mcp/{token} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut s = TcpStream::connect(&addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    let _ = s.read_to_string(&mut resp);
    assert!(resp.starts_with("HTTP/1.1 200"), "unexpected response: {resp}");

    let _ = child.kill();
    let _ = child.wait();
    let mut stdout = String::new();
    let mut stderr = String::new();
    child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();

    assert!(
        stdout.contains("Summonr MCP server (Streamable HTTP)"),
        "expected startup banner on stdout, got stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        !stdout.contains(&token),
        "stdout must not print the secret MCP token; stdout={stdout:?}"
    );
    assert!(
        !stderr.contains(&token),
        "stderr must not print the secret MCP token; stderr={stderr:?}"
    );
}
