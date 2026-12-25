//! A pinned peer behind a home-made certificate: refused by default, reached
//! when `peer_tls.<peer>.ca` names the certificate, and nothing wider.

mod common;
use common::CliHome;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A self-signed certificate for 127.0.0.1 and its key, made with `openssl`.
fn self_signed(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let (cert, key) = (dir.join(format!("{name}.pem")), dir.join(format!("{name}.key")));
    let out = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2"])
        .args(["-subj", "/CN=test witness", "-addext", "subjectAltName=IP:127.0.0.1"])
        .args(["-addext", "basicConstraints=critical,CA:FALSE"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl is needed for this test");
    assert!(out.status.success(), "openssl: {}", String::from_utf8_lossy(&out.stderr));
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    (cert, key)
}

struct Listener(Child);
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn listen(home: &CliHome) -> (Listener, u16) {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let child = home
        .cmd()
        .args(["listen", &format!("127.0.0.1:{port}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let guard = Listener(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "the listener did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    (guard, port)
}

fn key_of(home: &CliHome) -> String {
    home.ok_json(&["identity"])["data"]["key"].as_str().unwrap().to_string()
}

/// Write the caller's config and restart its core, which reads it at start.
fn configure(home: &CliHome, yaml: &str) {
    home.write_config(yaml);
    let _ = home.cmd().args(["core", "stop", "--json"]).output();
}

#[test]
fn a_home_made_certificate_works_only_for_the_peer_that_names_it() {
    let witness = CliHome::new("summonr-ptls-w");
    let caller = CliHome::new("summonr-ptls-c");
    let (cert, key) = self_signed(witness.path(), "witness");
    let (other, _) = self_signed(witness.path(), "other");
    witness.write_config(&format!("tls: {{cert: {}, key: {}}}\n", cert.display(), key.display()));
    witness.ok_json(&["witness", "accept", "caller", "--key", &key_of(&caller)]);
    let (_listener, port) = listen(&witness);
    let url = format!("https://127.0.0.1:{port}");
    let witness_key = key_of(&witness);
    caller.ok_json(&["peer", "add", "office", "--url", &url, "--key", &witness_key]);
    caller.ok_json(&["peer", "add", "plain", "--url", &format!("http://127.0.0.1:{port}"), "--key", &witness_key]);
    caller.ok_json(&["save", common::repo_root().join("tests/fixtures/rituals/total-receipt.yaml").to_str().unwrap()]);
    caller.ok_json(&["run", "total-receipt", "--arg", "text={\"amounts_minor\":[1]}", "--wait"]);

    let push = |peer: &str| {
        let (code, body) = caller.run_json(&["witness", peer]);
        (code, body["error"]["message"].as_str().unwrap_or("").to_string())
    };

    // The bundled public roots do not know this certificate.
    let (code, message) = push("office");
    assert_eq!(code, 8, "{message}");
    assert!(message.contains("UnknownIssuer"), "{message}");
    assert!(message.contains("peer_tls.office.ca"), "the refusal names the setting: {message}");

    // Trusting a different certificate, or this one for another peer, changes nothing.
    for (peer, ca) in [("office", &other), ("someone-else", &cert)] {
        configure(&caller, &format!("peer_tls: {{{peer}: {{ca: {}}}}}\n", ca.display()));
        let (code, message) = push("office");
        assert_eq!(code, 8, "{peer}: {message}");
    }

    configure(&caller, &format!("peer_tls: {{office: {{ca: {0}}}, plain: {{ca: {0}}}}}\n", cert.display()));
    let (code, message) = push("office");
    assert_eq!(code, 0, "{message}");

    // A peer meant to be encrypted is never called in the clear.
    let (code, message) = push("plain");
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("https://"), "{message}");

    // A certificate that has gone missing is an error, not a fallback to the public roots.
    configure(&caller, &format!("peer_tls: {{office: {{ca: {}}}}}\n", witness.join("gone.pem").display()));
    let (code, message) = push("office");
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("gone.pem"), "{message}");
}

#[test]
fn peer_tls_needs_an_absolute_path() {
    let home = CliHome::new("summonr-ptls-rel");
    home.write_config("peer_tls: {office: {ca: witness.pem}}\n");
    let (code, body) = home.run_json(&["identity"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("peer_tls.office.ca"), "{body}");
}
