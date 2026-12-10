//! A throwaway Summonr home for core tests, driven through the RPC dispatcher.
use super::*;
use crate::charter::{Charter, Custody, Kind};
use crate::envelope::{new_nonce, open_reply, seal_request};
use crate::keys::{self, Keypair};
use crate::scope::{self, GrantPattern, Scope};
use crate::store::test_support::TempDir;
use std::collections::BTreeMap;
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

    pub(super) fn inscribe_yaml(&self, yaml: &str) {
        let path = self.root.join(format!("{}.yaml", new_id("r")));
        std::fs::write(&path, yaml).unwrap();
        self.inscribe(&path, false);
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

    pub(super) fn call_as(
        &self,
        who: principal::PrincipalId,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcErr> {
        let _principal = principal::PrincipalGuard::enter(who);
        self.core.dispatch(method, params)
    }

    pub(super) fn signed_call(
        &self,
        key: &Keypair,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcErr> {
        self.signed_call_at(key, method, params, now_ms(), &new_nonce())
    }

    pub(super) fn signed_call_at(
        &self,
        key: &Keypair,
        method: &str,
        params: Value,
        ts: i64,
        nonce: &str,
    ) -> Result<Value, RpcErr> {
        signed_call_core_at(&self.core, key, method, params, ts, nonce)
    }

    pub(super) fn wait_run(&self, id: &str) -> Value {
        self.call("wait", json!({"summon": id, "timeout_ms": 20000}))
            .unwrap()
    }

    pub(super) fn summon_principals(&self, id: &str) -> (Option<String>, Option<String>) {
        self.core
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    pub(super) fn inscribe_pure(&self, name: &str) {
        self.inscribe_def(pure_ritual(name), false);
    }

    pub(super) fn inscribe_file_write(&self, name: &str, root: &str, path: &str) {
        self.inscribe_def(
            json!({
                "ritual": name,
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": path, "text": "ok"}
                }],
                "return": {"ok": true}
            }),
            false,
        );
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

    pub(super) fn inscribe_yaml_version(
        &self,
        filename: &str,
        yaml: &str,
        replace: bool,
    ) -> (u32, String) {
        let p = self.root.join(filename);
        std::fs::write(&p, yaml).unwrap();
        self.inscribe(&p, replace);
        let def = ritual::parse_file(yaml).unwrap();
        let (v, h, _) = self.core.load_ritual(&def.ritual, None).unwrap().unwrap();
        (v, h)
    }

    pub(super) fn run_to_end(&self, target: &str, args: Value) -> Value {
        let started = self
            .call("invoke", json!({"target": target, "args": args}))
            .unwrap();
        self.wait_run(started["summon"].as_str().unwrap())
    }

    pub(super) fn familiar_with_key(&self, name: &str, allow: &[&str]) -> Keypair {
        self.call("familiar_new", json!({"name": name})).unwrap();
        if !allow.is_empty() {
            self.call("familiar_allow", json!({"name": name, "rituals": allow}))
                .unwrap();
        }
        keys::load(&self.core.paths.config.join(format!("familiars/{name}.key"))).unwrap()
    }

    pub(super) fn grant_file_write(&self, ritual: &str, root: &str, hold: Option<&str>) -> Value {
        let mut req = json!({
            "ritual": ritual,
            "scopes": [{"reagent": "file", "select": ["write_text"], "all": false}],
            "on": {"root": root},
        });
        if let Some(h) = hold {
            req["hold"] = json!(h);
        }
        self.call("grant", req).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop_server();
    }
}

pub(super) fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

pub(super) fn signed_call_core(
    core: &Arc<Core>,
    key: &Keypair,
    method: &str,
    params: Value,
) -> Result<Value, RpcErr> {
    signed_call_core_at(core, key, method, params, now_ms(), &new_nonce())
}

pub(super) fn signed_call_core_at(
    core: &Arc<Core>,
    key: &Keypair,
    method: &str,
    params: Value,
    ts: i64,
    nonce: &str,
) -> Result<Value, RpcErr> {
    let frame = seal_request(key, &core.key.public().id(), method, &params, ts, nonce);
    let reply = core.handle_signed(&frame);
    open_reply(&reply, &core.key.public(), nonce)
        .expect("replies are signed by the core and bound to the nonce")
}

pub(super) fn pure_ritual(name: &str) -> Value {
    json!({
        "ritual": name,
        "reagents": {"data": {"select": ["merge"]}},
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "s",
            "operation": "data.merge",
            "arguments": {"left": {}, "right": {"ok": true}}
        }],
        "return": {"ok": true}
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_charter(
    root: &Keypair,
    signer: &Keypair,
    name: &str,
    kind: Kind,
    key: &Keypair,
    custody: Custody,
    parent: &str,
    parent_charter: Option<String>,
    scope: Scope,
    seq: u64,
) -> Charter {
    Charter::sign(
        signer,
        Charter {
            v: 1,
            org: root.public().id(),
            name: name.into(),
            kind,
            key: key.public().text(),
            custody,
            parent: parent.into(),
            parent_charter,
            scope,
            issued: now_ms(),
            expires: None,
            seq,
            signer: String::new(),
            sig: String::new(),
        },
    )
}

pub(super) fn scope(rituals: &[&str], rpc: &[&str], grants: Vec<GrantPattern>) -> Scope {
    Scope {
        rituals: rituals.iter().map(|s| (*s).into()).collect(),
        grants,
        rpc: rpc.iter().map(|s| (*s).into()).collect(),
    }
}

pub(super) fn grant_pat(
    ritual: &str,
    reagent: &str,
    action: &str,
    on: &[(&str, &str)],
) -> GrantPattern {
    GrantPattern {
        ritual: ritual.into(),
        reagent: reagent.into(),
        action: action.into(),
        on: on.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        into: BTreeMap::new(),
    }
}

/// Org-mode test fixture with pinned root key and an admitted admin summoner.
pub(super) struct OrgFixture {
    pub(super) home: Home,
    pub(super) root: Keypair,
    pub(super) admin: Keypair,
    pub(super) admin_hash: String,
    admin_name: String,
}

impl OrgFixture {
    pub(super) fn new(cfg: &str) -> Self {
        Self::from_home_named(Home::new(cfg), "org-admin")
    }

    pub(super) fn new_named(cfg: &str, admin_name: &str) -> Self {
        Self::from_home_named(Home::new(cfg), admin_name)
    }

    pub(super) fn from_home(home: Home) -> Self {
        Self::from_home_named(home, "org-admin")
    }

    pub(super) fn from_home_named(home: Home, admin_name: &str) -> Self {
        let root = keys::generate();
        let admin = keys::generate();
        home.call("org_init", json!({"root_key": root.public().text()}))
            .unwrap();
        let admin_c = make_charter(
            &root,
            &root,
            admin_name,
            Kind::Summoner,
            &admin,
            Custody::Device,
            "root",
            None,
            scope::template("admin").unwrap(),
            1,
        );
        let admin_hash = home.call("org_admit", json!({"charter": admin_c})).unwrap()["hash"]
            .as_str()
            .unwrap()
            .to_string();
        Self {
            home,
            root,
            admin,
            admin_hash,
            admin_name: admin_name.into(),
        }
    }

    pub(super) fn admit_charter(&self, charter: Charter) -> String {
        self.home
            .call("org_admit", json!({"charter": charter}))
            .unwrap()["hash"]
            .as_str()
            .unwrap()
            .to_string()
    }

    pub(super) fn admit_summoner(&self, name: &str, scope: Scope) -> (Keypair, String) {
        self.admit_summoner_under(&self.admin_name, &self.admin, &self.admin_hash, name, scope)
    }

    pub(super) fn admit_familiar(&self, name: &str, scope: Scope) -> (Keypair, String) {
        self.admit_familiar_under(&self.admin_name, &self.admin, &self.admin_hash, name, scope)
    }

    pub(super) fn admit_summoner_under(
        &self,
        parent: &str,
        parent_key: &Keypair,
        parent_hash: &str,
        name: &str,
        scope: Scope,
    ) -> (Keypair, String) {
        let key = keys::generate();
        let charter = make_charter(
            &self.root,
            parent_key,
            name,
            Kind::Summoner,
            &key,
            Custody::Device,
            parent,
            Some(parent_hash.into()),
            scope,
            1,
        );
        let hash = self.admit_charter(charter);
        (key, hash)
    }

    pub(super) fn admit_familiar_under(
        &self,
        parent: &str,
        parent_key: &Keypair,
        parent_hash: &str,
        name: &str,
        scope: Scope,
    ) -> (Keypair, String) {
        let key = keys::generate();
        let charter = make_charter(
            &self.root,
            parent_key,
            name,
            Kind::Familiar,
            &key,
            Custody::Device,
            parent,
            Some(parent_hash.into()),
            scope,
            1,
        );
        let hash = self.admit_charter(charter);
        (key, hash)
    }

    pub(super) fn activate(&self) {
        self.home.call("org_activate", json!({})).unwrap();
    }
}

/// Test `Io` wrapper that runs a one-shot callback right after the first
/// reagent operation succeeds (used for mid-run revocation/narrowing tests).
pub(super) struct HookAfterFirstOp {
    on_first: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HookAfterFirstOp {
    pub(super) fn new(cb: impl FnOnce() + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            on_first: Mutex::new(Some(Box::new(cb))),
        })
    }
}

impl crate::io::Io for HookAfterFirstOp {
    fn chat(
        &self,
        base_url: &str,
        model: &str,
        step: &str,
        req: crate::backend::ChatReq,
    ) -> Result<crate::backend::ChatResp, String> {
        crate::io::Live.chat(base_url, model, step, req)
    }

    fn call(
        &self,
        mail_root: Option<&str>,
        operation: &str,
        args: &Value,
        auth: &crate::reagent::Authority,
    ) -> Result<Value, crate::reagent::Fail> {
        let out = crate::io::Live.call(mail_root, operation, args, auth)?;
        if let Some(cb) = self.on_first.lock().unwrap().take() {
            cb();
        }
        Ok(out)
    }
}
