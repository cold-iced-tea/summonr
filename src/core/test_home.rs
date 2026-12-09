//! A throwaway Summonr home for core tests, driven through the RPC dispatcher.
use super::*;
use crate::store::test_support::TempDir;
use std::path::Path;

/// Read one complete HTTP request before a loopback fixture sends its reply.
pub(super) fn read_http_request_body(stream: &std::net::TcpStream) -> std::io::Result<Vec<u8>> {
    use std::io::{self, BufRead, BufReader, Read};

    let mut request = BufReader::new(stream);
    let mut content_length = 0;
    let mut line = String::new();
    loop {
        line.clear();
        if request.read_line(&mut line)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete request headers"));
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, e)
                })?;
            }
        }
    }
    let mut body = vec![0; content_length];
    request.read_exact(&mut body)?;
    Ok(body)
}

pub(super) struct Home {
    pub(super) core: Arc<Core>,
    pub(super) root: PathBuf,
    temp: Option<TempDir>,
    server: Mutex<Option<std::thread::JoinHandle<Result<(), String>>>>,
}

impl Home {
    pub(super) fn new(config: &str) -> Self {
        Self::new_in(TempDir::new("summonr-safe"), config)
    }

    pub(super) fn new_in(temp: TempDir, config: &str) -> Self {
        let root = temp.to_path_buf();
        let paths = Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(paths.config.join("config.yaml"), config).unwrap();
        let core = Core::open(paths).unwrap();
        Self::from_core(core, root, Some(temp))
    }

    fn from_core(core: Arc<Core>, root: PathBuf, temp: Option<TempDir>) -> Self {
        Self {
            core,
            root,
            temp,
            server: Mutex::new(None),
        }
    }

    pub(super) fn start_server(&self) {
        let core = self.core.clone();
        let mut server = self.server.lock().unwrap();
        assert!(server.is_none(), "test core already has a server");
        *server = Some(std::thread::spawn(move || core.serve()));
    }

    fn stop_server(&mut self) {
        self.core.stop.store(true, Ordering::SeqCst);
        if let Some(server) = self
            .server
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = server.join();
        }
    }

    /// A home whose mailbox holds one receipt in Inbox, with inbox-triage
    /// inscribed and granted.
    pub(super) fn triage() -> (Self, TempDir) {
        let root = TempDir::new("summonr-safe-mail");
        let mailbox = root.join("mail");
        for f in ["Inbox", "Receipts"] {
            std::fs::create_dir_all(mailbox.join(f)).unwrap();
        }
        std::fs::write(
            mailbox.join("Inbox/001.eml"),
            "From: shop@example.com\nSubject: your receipt\n\nYour receipt: total 12.00",
        )
        .unwrap();
        let h = Home::new(&format!("mail_root: \"{}\"\n", mailbox.display()));
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        h.inscribe(&repo("tests/fixtures/rituals/classify-message.yaml"), false);
        h.inscribe(&repo("tests/fixtures/rituals/inbox-triage.yaml"), false);
        h.core
            .dispatch(
                "grant",
                json!({"ritual":"inbox-triage","scopes":[{"reagent":"mail","all":true}],"on":{"folder":"Inbox"},"hold":"never"}),
            )
            .unwrap();
        h.core
            .dispatch(
                "grant",
                json!({"ritual":"inbox-triage","scopes":[{"reagent":"mail","select":["locate"]}]}),
            )
            .unwrap();
        (h, root)
    }

    pub(super) fn inscribe(&self, path: &Path, replace: bool) {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        self.core
            .dispatch(
                "inscribe",
                json!({"path": path.to_str().unwrap(), "replace": replace}),
            )
            .unwrap();
    }

    pub(super) fn inscribe_def(&self, def: Value, replace: bool) {
        let path = self.root.join(format!("{}.json", new_id("r")));
        std::fs::write(&path, def.to_string()).unwrap();
        self.inscribe(&path, replace);
    }

    pub(super) fn run(&self, params: Value) -> Value {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let started = self.core.dispatch("invoke", params).unwrap();
        self.core
            .dispatch(
                "wait",
                json!({"summon": started["summon"], "timeout_ms": 20000}),
            )
            .unwrap()
    }

    /// Stop this core and open a new one on the same home, as after a crash
    /// or a restart. Waits for the old core's threads to let go of it.
    pub(super) fn restart(mut self) -> Home {
        self.stop_server();
        for _ in 0..500 {
            if Arc::strong_count(&self.core) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            Arc::strong_count(&self.core),
            1,
            "the old core is still in use"
        );
        let paths = self.core.paths.clone();
        let root = self.root.clone();
        let temp = self.temp.take();
        drop(self);
        // The old core's lock and database handles close as it drops; give a
        // loaded machine a moment before calling it a failure.
        let mut last = String::new();
        for _ in 0..100 {
            match Core::open(paths.clone()) {
                Ok(core) => return Self::from_core(core, root, temp),
                Err(e) => last = e,
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("cannot reopen the core: {last}");
    }

    pub(super) fn call(&self, method: &str, params: Value) -> Result<Value, RpcErr> {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        self.core.dispatch(method, params)
    }

    pub(super) fn petitions(&self) -> i64 {
        self.core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM petitions", [], |r| r.get(0))
            .unwrap()
    }

    pub(super) fn path(&self, name: &str) -> String {
        self.root.join(name).to_str().unwrap().to_string()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop_server();
    }
}

pub(super) fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}
