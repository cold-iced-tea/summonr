use super::test_home::Home;
use super::*;
use crate::charter::{Charter, Custody, Kind};
use crate::envelope::{new_nonce, open_reply, seal_request};
use crate::keys::{self, Keypair};
use crate::scope::{template, GrantPattern, Scope};
use std::os::unix::net::UnixStream;

fn signed_call(
    core: &Arc<Core>,
    key: &Keypair,
    method: &str,
    params: Value,
) -> Result<Value, RpcErr> {
    let nonce = new_nonce();
    let frame = seal_request(key, &core.key.public().id(), method, &params, now_ms(), &nonce);
    let reply = core.handle_signed(&frame);
    open_reply(&reply, &core.key.public(), &nonce).unwrap()
}

fn unsigned_socket_call(sock: &std::path::Path, method: &str, params: Value) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut stream = loop {
        match UnixStream::connect(sock) {
            Ok(s) => break s,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => panic!("cannot connect to {}: {e}", sock.display()),
        }
    };
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    write_frame(&mut stream, &req).unwrap();
    read_frame(&mut stream).unwrap().unwrap()
}

#[allow(clippy::too_many_arguments)]
fn make_charter(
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

#[test]
fn init_pins_root_and_is_pending() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Off);
    let root = keys::generate();
    let out = h
        .core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    assert_eq!(out["status"], "pending");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);
    let pinned = std::fs::read_to_string(h.root.join("config/root.pub")).unwrap();
    assert_eq!(pinned.trim(), root.public().text());
}

#[test]
fn admit_top_level_summoner_signed_by_root() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let out = h
        .core
        .dispatch("org_admit", json!({"charter": c}))
        .unwrap();
    assert_eq!(out["name"], "kash");
    assert_eq!(out["seq"], 1);
    assert_eq!(out["hash"], c.hash());

    let (role, key, parent): (String, String, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT role, key, parent FROM operators WHERE name='kash'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(role, "summoner");
    assert_eq!(key, kash.public().text());
    assert_eq!(parent.as_deref(), Some("root"));
}

#[test]
fn admit_familiar_signed_by_its_summoner() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let codex = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let codex_scope = Scope {
        rituals: vec!["repo-status".into(), "commit-work".into()],
        grants: Vec::new(),
        rpc: Vec::new(),
    };
    let codex_c = make_charter(
        &root,
        &kash,
        "codex",
        Kind::Familiar,
        &codex,
        Custody::Hosted,
        "kash",
        Some(kash_c.hash()),
        codex_scope,
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": codex_c}))
        .unwrap();

    let (owner, allowed): (Option<String>, String) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT owner, allowed FROM familiars WHERE name='codex'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(owner.as_deref(), Some("kash"));
    let allowed_list: Vec<String> = serde_json::from_str(&allowed).unwrap();
    assert_eq!(allowed_list, vec!["repo-status", "commit-work"]);

    let chain = h.core.org_chain("codex").unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].name, "codex");
    assert_eq!(chain[1].name, "kash");

    let tree = h.core.dispatch("org_tree", json!({})).unwrap();
    assert_eq!(tree["nodes"].as_array().unwrap().len(), 2);
}

#[test]
fn admit_attaches_charter_to_existing_familiar_with_same_key() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let codex = keys::generate();

    // Pre-existing familiar before org init.
    h.core
        .dispatch(
            "familiar_add",
            json!({"name": "codex", "key": codex.public().text()}),
        )
        .unwrap();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let codex_c = make_charter(
        &root,
        &kash,
        "codex",
        Kind::Familiar,
        &codex,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope {
            rituals: vec!["repo-status".into()],
            ..Scope::default()
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": codex_c}))
        .unwrap();

    let owner: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT owner FROM familiars WHERE name='codex'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(owner.as_deref(), Some("kash"));
}

#[test]
fn admit_attaches_charter_to_existing_familiar_with_different_key_is_conflict() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let codex_old = keys::generate();
    let codex_new = keys::generate();

    h.core
        .dispatch(
            "familiar_add",
            json!({"name": "codex", "key": codex_old.public().text()}),
        )
        .unwrap();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let bad = make_charter(
        &root,
        &kash,
        "codex",
        Kind::Familiar,
        &codex_new,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope::default(),
        1,
    );
    let err = h
        .core
        .dispatch("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict");
}

#[test]
fn admit_refuses_wrong_signer() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();
    let scribe = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let maria_c = make_charter(
        &root,
        &root,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();

    // Scribe claims parent=maria, but is signed by sibling kash.
    let bad = make_charter(
        &root,
        &kash,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Device,
        "maria",
        Some(maria_c.hash()),
        Scope::default(),
        1,
    );
    let err = h
        .core
        .dispatch("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "not_authenticated");
}

#[test]
fn admit_refuses_wider_scope() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let maria = keys::generate();
    let scribe = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let maria_c = make_charter(
        &root,
        &root,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["repo-*".into()],
            ..Scope::default()
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();

    let bad = make_charter(
        &root,
        &maria,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Device,
        "maria",
        Some(maria_c.hash()),
        Scope {
            rituals: vec!["commit-work".into()],
            ..Scope::default()
        },
        1,
    );
    let err = h
        .core
        .dispatch("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.contains("commit-work"),
        "expected message from Scope::contains, got: {}",
        err.message
    );
}

#[test]
fn admit_refuses_stale_seq() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let c2 = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        2,
    );
    h.core
        .dispatch("org_admit", json!({"charter": c2}))
        .unwrap();

    // Same seq (2) is conflict.
    let err_eq = h
        .core
        .dispatch("org_admit", json!({"charter": c2}))
        .unwrap_err();
    assert_eq!(err_eq.code, "state_conflict");

    // Lower seq (1) is conflict.
    let c1 = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let err_lt = h
        .core
        .dispatch("org_admit", json!({"charter": c1}))
        .unwrap_err();
    assert_eq!(err_lt.code, "state_conflict");
}

#[test]
fn admit_refuses_custody_hosted_for_summoner() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let bad = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Hosted,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let err = h
        .core
        .dispatch("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
}

#[test]
fn activate_refuses_unchartered_principals() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let orphan = keys::generate();

    h.core
        .dispatch(
            "familiar_add",
            json!({"name": "orphan-bot", "key": orphan.public().text()}),
        )
        .unwrap();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let err = h.core.dispatch("org_activate", json!({})).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.contains("orphan-bot"),
        "expected unchartered principal name in error, got: {}",
        err.message
    );
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);

    // Once chartered, activation succeeds.
    let orphan_c = make_charter(
        &root,
        &kash,
        "orphan-bot",
        Kind::Familiar,
        &orphan,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope::default(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": orphan_c}))
        .unwrap();
    let ok = h.core.dispatch("org_activate", json!({})).unwrap();
    assert_eq!(ok["status"], "active");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Active);
}

#[test]
fn operator_new_refused_once_initialized() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let err = h
        .core
        .dispatch("operator_new", json!({"name": "alice", "role": "admin"}))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
}

#[test]
fn active_org_refuses_unsigned() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    h.start_server();
    let sock = h.root.join("run/core.sock");

    // Unsigned ping is still allowed.
    let ping = unsigned_socket_call(&sock, "ping", json!({}));
    assert!(ping.get("result").is_some(), "expected ping ok: {ping}");

    // Unsigned rituals is refused even though rbac.enforce is false.
    let reply = unsigned_socket_call(&sock, "rituals", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "not_authorized");

    // Audited as rbac.unsigned_refused.
    let audit = signed_call(&h.core, &kash, "audit_list", json!({})).unwrap();
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "rbac.unsigned_refused" && e["target"] == "rituals"),
        "expected rbac.unsigned_refused in audit: {audit}"
    );
}

#[test]
fn summoner_rpc_outside_scope_refused_naming_ancestor() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();
    let dana = keys::generate();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let maria_c = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope {
            rituals: vec!["repo-*".into()],
            grants: Vec::new(),
            rpc: vec!["invoke".into()],
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();

    let dana_c = make_charter(
        &root,
        &maria,
        "dana",
        Kind::Summoner,
        &dana,
        Custody::Device,
        "maria",
        Some(maria_c.hash()),
        Scope {
            rituals: vec!["repo-status".into()],
            grants: Vec::new(),
            rpc: vec!["invoke".into()],
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": dana_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    // Dana tries an RPC outside her own scope -> refused naming dana.
    let err = signed_call(&h.core, &dana, "grant", json!({"ritual": "repo-status", "scopes": []}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized");
    assert!(
        err.message.contains("limited by dana"),
        "expected dana in error, got: {}",
        err.message
    );

    // Kash narrows Maria's rpc scope to empty; Dana now fails naming maria.
    let maria_c2 = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope::default(),
        2,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c2}))
        .unwrap();

    let err2 = signed_call(
        &h.core,
        &dana,
        "invoke",
        json!({"target": "repo-status", "args": {}}),
    )
    .unwrap_err();
    assert_eq!(err2.code, "not_authorized");
    assert!(
        err2.message.contains("limited by maria"),
        "expected maria in error, got: {}",
        err2.message
    );
}

#[test]
fn familiar_ritual_outside_charter_refused() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let codex = keys::generate();

    for name in ["repo-status", "commit-work"] {
        h.inscribe_def(
            json!({
                "ritual": name,
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {}, "right": {"ok": true}}}],
                "return": {"ok": true}
            }),
            false,
        );
    }

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();
    let codex_c = make_charter(
        &root,
        &kash,
        "codex",
        Kind::Familiar,
        &codex,
        Custody::Hosted,
        "kash",
        Some(kash_c.hash()),
        Scope {
            rituals: vec!["repo-status".into()],
            ..Scope::default()
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": codex_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    // repo-status is allowed.
    let ok = signed_call(
        &h.core,
        &codex,
        "invoke",
        json!({"target": "repo-status", "args": {}}),
    )
    .unwrap();
    assert!(ok["summon"].is_string());

    // commit-work is refused.
    let err = signed_call(
        &h.core,
        &codex,
        "invoke",
        json!({"target": "commit-work", "args": {}}),
    )
    .unwrap_err();
    assert_eq!(err.code, "not_authorized");
    assert!(err.message.contains("limited by codex"));
}

#[test]
fn reagent_grant_outside_chain_refused() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (h, _mail_temp) = Home::triage();
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    // Maria may invoke inbox-triage and search/read Inbox, but NOT mail.move.
    let maria_c = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope {
            rituals: vec!["inbox-triage".into(), "classify-message".into()],
            grants: vec![
                GrantPattern {
                    ritual: "classify-message".into(),
                    reagent: "model".into(),
                    action: "*".into(),
                    on: BTreeMap::new(),
                    into: BTreeMap::new(),
                },
                GrantPattern {
                    ritual: "inbox-triage".into(),
                    reagent: "mail".into(),
                    action: "search".into(),
                    on: BTreeMap::from([("folder".into(), "Inbox".into())]),
                    into: BTreeMap::new(),
                },
                GrantPattern {
                    ritual: "inbox-triage".into(),
                    reagent: "mail".into(),
                    action: "read".into(),
                    on: BTreeMap::from([("folder".into(), "Inbox".into())]),
                    into: BTreeMap::new(),
                },
            ],
            rpc: vec!["invoke".into(), "wait".into()],
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    let inv = signed_call(
        &h.core,
        &maria,
        "invoke",
        json!({"target": "inbox-triage", "args": {"apply": true, "hold": false}, "model": "mock/keyword"}),
    )
    .unwrap();
    let sid = inv["summon"].as_str().unwrap().to_string();
    let _done = signed_call(
        &h.core,
        &maria,
        "wait",
        json!({"summon": sid, "timeout_ms": 10000}),
    )
    .unwrap();

    let audit = signed_call(&h.core, &kash, "audit_list", json!({})).unwrap();
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "org.denied"
                && e["actor"] == "operator:maria"
                && e["target"] == "mail.move"),
        "expected org.denied for mail.move in audit: {audit}"
    );
}

#[test]
fn narrowed_parent_stops_running_familiar() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    struct NarrowAfterFirstCall {
        on_first: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }
    impl crate::io::Io for NarrowAfterFirstCall {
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
            root: Option<&str>,
            operation: &str,
            args: &Value,
            auth: &reagent::Authority,
        ) -> Result<Value, reagent::Fail> {
            let res = crate::io::Live.call(root, operation, args, auth)?;
            if let Some(f) = self.on_first.lock().unwrap().take() {
                f();
            }
            Ok(res)
        }
    }

    let (h, _mail_temp) = Home::triage();
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();
    let scribe = keys::generate();

    let def: Ritual = serde_json::from_value(json!({
        "ritual": "two-step-mail",
        "mana": {"requests": 0, "time": "1m"},
        "requires": [
            {"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}},
            {"reagent": "mail", "action": "locate"}
        ],
        "steps": [
            {"id": "s0", "operation": "mail.search", "arguments": {"folder": "Inbox", "newest": 1}},
            {"id": "s1", "operation": "mail.locate", "arguments": {"message": "001"}}
        ],
        "return": {"ok": true}
    }))
    .unwrap();
    let grants: Vec<Grant> = def
        .requires
        .iter()
        .flat_map(ritual::Requirement::atoms)
        .collect();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    let mail_scope = Scope {
        rituals: vec!["two-step-mail".into()],
        grants: vec![GrantPattern {
            ritual: "two-step-mail".into(),
            reagent: "mail".into(),
            action: "*".into(),
            on: BTreeMap::new(),
            into: BTreeMap::new(),
        }],
        rpc: vec!["invoke".into()],
    };
    let maria_c = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        mail_scope.clone(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();

    let scribe_c = make_charter(
        &root,
        &maria,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Hosted,
        "maria",
        Some(maria_c.hash()),
        Scope {
            rituals: vec!["two-step-mail".into()],
            grants: mail_scope.grants,
            rpc: Vec::new(),
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": scribe_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    let maria_c2 = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        Scope::default(),
        2,
    );
    let core_for_cb = h.core.clone();
    let io = Arc::new(NarrowAfterFirstCall {
        on_first: Mutex::new(Some(Box::new(move || {
            // Between step 1 and step 2, Kash narrows Maria's scope to empty.
            signed_call(
                &core_for_cb,
                &kash,
                "org_admit",
                json!({"charter": maria_c2}),
            )
            .unwrap();
        }))),
    });

    let sid = new_id("s");
    h.core.insert_summon(
        &sid,
        None,
        &def.ritual,
        1,
        &ritual::content_hash(&def),
        None,
        &json!({}),
        &def.mana,
        None,
    );
    let mut run = Run {
        pact_call: false,
        job_claim: None,
        core: h.core.clone(),
        id: sid.clone(),
        root_id: sid.clone(),
        fence_prefix: String::new(),
        def,
        inputs: json!({}),
        model_override: None,
        settings_override: BTreeMap::new(),
        meters: vec![Arc::new(Meter::new(&Mana {
            requests: Some(0),
            tool_calls: None,
            items: None,
            tokens: None,
            cost: None,
            time: Some("1m".into()),
            cleanup_time: None,
        }))],
        selected: Arc::new(Mutex::new(HashSet::from(["001".to_string()]))),
        cancel: Arc::new(AtomicBool::new(false)),
        grants: Arc::new(grants),
        depth: 0,
        io,
        models_used: Arc::new(Mutex::new(BTreeSet::new())),
        root_ritual: "two-step-mail".into(),
        principal: principal::PrincipalId::Familiar("scribe".into()),
        on_behalf: None,
        done: 0,
        total: 0,
        finally_report: None,
    };

    let finished = run.execute();
    assert_eq!(
        finished.outcome,
        Outcome::Failed,
        "expected Failed after parent scope narrowed mid-run, got: {:?}",
        finished.outcome
    );

    let entries = h.core.audit_list(json!({})).unwrap();
    assert!(
        entries
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "org.denied"
                && e["actor"] == "familiar:scribe"
                && e["target"] == "mail.locate"),
        "expected org.denied for mail.locate in audit: {entries}"
    );
}

#[test]
fn pending_org_changes_nothing() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);

    h.start_server();
    let sock = h.root.join("run/core.sock");
    let reply = unsigned_socket_call(&sock, "rituals", json!({}));
    assert!(
        reply.get("result").is_some(),
        "unsigned rituals should work while org mode is pending: {reply}"
    );
}

#[test]
fn role_bindings_grant_nothing_when_active() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();

    // Bind maria to the built-in admin role in RBAC before org activation.
    h.core
        .dispatch(
            "operator_add",
            json!({"name": "maria", "role": "admin", "key": maria.public().text()}),
        )
        .unwrap();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    // Charter maria with empty (member) scope.
    let maria_c = make_charter(
        &root,
        &kash,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(kash_c.hash()),
        template("member").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();
    // Explicitly re-bind maria to admin in rbac_actor_roles to prove bindings are ignored.
    h.core
        .dispatch(
            "rbac_actor_bind",
            json!({"actor_id": "operator:maria", "role": "admin"}),
        )
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    let err = signed_call(
        &h.core,
        &maria,
        "grant",
        json!({"ritual": "r1", "scopes": []}),
    )
    .unwrap_err();
    assert_eq!(err.code, "not_authorized");

    let dec = h.core.authorize_reagent(
        Some(&h.core.actor_context_for("operator:maria")),
        "mail.locate",
        super::rbac::PermissionAction::Read,
    );
    assert!(
        matches!(dec, super::rbac::RbacDecision::Deny { .. }),
        "expected RBAC admin role binding to grant nothing in active org mode, got: {dec:?}"
    );
}

#[test]
fn expired_parent_charter_refuses_child() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let maria = keys::generate();
    let scribe = keys::generate();

    h.inscribe_def(
        json!({
            "ritual": "repo-status",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {}, "right": {"ok": true}}}],
            "return": {"ok": true}
        }),
        false,
    );

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();

    // Maria's charter expires in 150ms; Scribe's charter never expires.
    let maria_c = Charter::sign(
        &kash,
        Charter {
            v: 1,
            org: root.public().id(),
            name: "maria".into(),
            kind: Kind::Summoner,
            key: maria.public().text(),
            custody: Custody::Device,
            parent: "kash".into(),
            parent_charter: Some(kash_c.hash()),
            scope: Scope {
                rituals: vec!["repo-status".into()],
                ..Scope::default()
            },
            issued: now_ms(),
            expires: Some(now_ms() + 150),
            seq: 1,
            signer: String::new(),
            sig: String::new(),
        },
    );
    h.core
        .dispatch("org_admit", json!({"charter": maria_c}))
        .unwrap();

    let scribe_c = make_charter(
        &root,
        &maria,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Hosted,
        "maria",
        Some(maria_c.hash()),
        Scope {
            rituals: vec!["repo-status".into()],
            ..Scope::default()
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": scribe_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    // Before Maria's charter expires, Scribe is allowed.
    assert!(h
        .core
        .org_allows("familiar:scribe", super::org::OrgPerm::Ritual("repo-status"))
        .is_ok());

    // Wait for Maria's charter to expire.
    std::thread::sleep(std::time::Duration::from_millis(200));

    // Scribe's own charter has no expiry, but its parent's charter expired -> refused naming maria.
    let err = h
        .core
        .org_allows("familiar:scribe", super::org::OrgPerm::Ritual("repo-status"))
        .unwrap_err();
    assert!(
        err.contains("maria") && err.contains("expired"),
        "expected expired maria error, got: {err}"
    );

    let rpc_err = signed_call(
        &h.core,
        &scribe,
        "invoke",
        json!({"target": "repo-status", "args": {}}),
    )
    .unwrap_err();
    assert_eq!(rpc_err.code, "not_authorized");
    assert!(rpc_err.message.contains("maria"));
}

#[test]
fn org_state_read_error_fails_closed() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let codex = keys::generate();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c}))
        .unwrap();
    let codex_c = make_charter(
        &root,
        &kash,
        "codex",
        Kind::Familiar,
        &codex,
        Custody::Hosted,
        "kash",
        Some(kash_c.hash()),
        Scope {
            rituals: vec!["repo-status".into()],
            ..Scope::default()
        },
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": codex_c}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    // Break org_state reads by renaming the table.
    h.core
        .db
        .lock()
        .unwrap()
        .execute("ALTER TABLE org_state RENAME TO org_state_missing", [])
        .unwrap();

    // 1. org_mode() returns Err (not Off).
    assert!(h.core.org_mode().is_err());

    // 2. org_allows fails closed.
    assert!(h
        .core
        .org_allows("operator:kash", super::org::OrgPerm::Rpc("grant"))
        .is_err());

    // 3. Operator signed RPC fails closed.
    let op_err = signed_call(&h.core, &kash, "rituals", json!({})).unwrap_err();
    assert_eq!(op_err.code, "not_authorized");

    // 4. Familiar signed RPC fails closed.
    let fam_err = signed_call(&h.core, &codex, "rituals", json!({})).unwrap_err();
    assert_eq!(fam_err.code, "not_authorized");

    // 5. Reagent guard fails closed.
    let dec = h.core.authorize_reagent(
        Some(&h.core.actor_context_for("operator:kash")),
        "mail.locate",
        super::rbac::PermissionAction::Read,
    );
    assert!(
        matches!(dec, super::rbac::RbacDecision::Deny { .. }),
        "expected Deny when org_state read fails, got: {dec:?}"
    );

    // 6. operator_new fails closed.
    let new_err = h
        .core
        .dispatch("operator_new", json!({"name": "alice", "role": "admin"}))
        .unwrap_err();
    assert_eq!(new_err.code, "storage_failed");

    // 7. Unsigned local-socket request fails closed.
    h.start_server();
    let sock = h.root.join("run/core.sock");
    let reply = unsigned_socket_call(&sock, "rituals", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "not_authorized");
}

#[test]
fn activate_refuses_without_admin_summoner() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let bob = keys::generate();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    // Only summoner has the reviewer template (no rpc '*').
    let bob_c = make_charter(
        &root,
        &root,
        "bob",
        Kind::Summoner,
        &bob,
        Custody::Device,
        "root",
        None,
        template("reviewer").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": bob_c}))
        .unwrap();

    let err = h.core.dispatch("org_activate", json!({})).unwrap_err();
    assert_eq!(err.exit, 5);
    assert_eq!(err.code, "state_conflict");
    assert!(
        err.message.contains("rpc `*`"),
        "expected missing rpc `*` capability in error, got: {}",
        err.message
    );
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);

    // An expired admin summoner also cannot satisfy activation.
    let exp_admin = keys::generate();
    let exp_c = Charter::sign(
        &root,
        Charter {
            v: 1,
            org: root.public().id(),
            name: "temp-admin".into(),
            kind: Kind::Summoner,
            key: exp_admin.public().text(),
            custody: Custody::Device,
            parent: "root".into(),
            parent_charter: None,
            scope: template("admin").unwrap(),
            issued: now_ms(),
            expires: Some(now_ms() + 100),
            seq: 1,
            signer: String::new(),
            sig: String::new(),
        },
    );
    h.core
        .dispatch("org_admit", json!({"charter": exp_c}))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(140));
    let err2 = h.core.dispatch("org_activate", json!({})).unwrap_err();
    assert_eq!(err2.exit, 5);
    assert_eq!(err2.code, "state_conflict");
}

#[test]
fn admit_refuses_narrowing_last_admin() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    let kash2 = keys::generate();

    h.core
        .dispatch("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let kash_c1 = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    h.core
        .dispatch("org_admit", json!({"charter": kash_c1}))
        .unwrap();
    h.core.dispatch("org_activate", json!({})).unwrap();

    // Narrowing the only admin to reviewer must be refused (exit 5).
    let kash_narrow = make_charter(
        &root,
        &root,
        "kash",
        Kind::Summoner,
        &kash,
        Custody::Device,
        "root",
        None,
        template("reviewer").unwrap(),
        2,
    );
    let err = signed_call(&h.core, &kash, "org_admit", json!({"charter": kash_narrow})).unwrap_err();
    assert_eq!(err.exit, 5);
    assert_eq!(err.code, "state_conflict");
    assert!(
        err.message.contains("rpc `*`"),
        "expected rpc `*` in error, got: {}",
        err.message
    );

    // Once a second admin is admitted, narrowing kash succeeds.
    let kash2_c1 = make_charter(
        &root,
        &root,
        "kash2",
        Kind::Summoner,
        &kash2,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    signed_call(&h.core, &kash, "org_admit", json!({"charter": kash2_c1})).unwrap();
    signed_call(&h.core, &kash, "org_admit", json!({"charter": kash_narrow})).unwrap();

    // Now kash2 is the last admin; narrowing kash2 must be refused.
    let kash2_narrow = make_charter(
        &root,
        &root,
        "kash2",
        Kind::Summoner,
        &kash2,
        Custody::Device,
        "root",
        None,
        template("reviewer").unwrap(),
        2,
    );
    let err2 = signed_call(&h.core, &kash2, "org_admit", json!({"charter": kash2_narrow})).unwrap_err();
    assert_eq!(err2.exit, 5);
    assert_eq!(err2.code, "state_conflict");
}

fn admit_root_summoner(h: &Home, root: &Keypair, name: &str, key: &Keypair, scope: Scope, seq: u64) {
    let charter = make_charter(root, root, name, Kind::Summoner, key, Custody::Device, "root", None, scope, seq);
    h.call("org_admit", json!({"charter":charter})).unwrap();
}

#[test]
fn org_mutations_commit_with_their_audit() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let init = json!({"root_key":root.public().text()});
    let charter = make_charter(
        &root, &root, "admin", Kind::Summoner, &admin, Custody::Device,
        "root", None, template("admin").unwrap(), 1,
    );
    let fault = |action| h.core.db.lock().unwrap().execute_batch(&format!(
        "CREATE TRIGGER fail_org_audit BEFORE INSERT ON audit_log WHEN NEW.action='{action}'
         BEGIN SELECT RAISE(FAIL, 'test: org audit write failed'); END;"
    )).unwrap();
    let repair = || h.core.db.lock().unwrap().execute_batch("DROP TRIGGER fail_org_audit").unwrap();
    fault("org.init");
    assert_eq!(h.call("org_init", init.clone()).unwrap_err().code, "storage_failed");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Off);
    assert!(!h.core.paths.config.join("root.pub").exists());
    repair();
    h.call("org_init", init).unwrap();

    fault("org.admit");
    assert_eq!(h.call("org_admit", json!({"charter":charter})).unwrap_err().code, "storage_failed");
    assert!(h.core.org_chain("admin").is_err());
    assert_eq!(h.call("operator_list", json!({})).unwrap(), json!([]));
    repair();
    h.call("org_admit", json!({"charter":charter})).unwrap();

    fault("org.activate");
    assert_eq!(h.call("org_activate", json!({})).unwrap_err().code, "storage_failed");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);
    repair();
    h.call("org_activate", json!({})).unwrap();
    for action in ["org.init","org.admit","org.activate"] {
        assert_eq!(h.call("audit_list", json!({"action":action})).unwrap().as_array().unwrap().len(), 1);
    }
}

#[test]
fn active_org_sessions_require_ownership_and_charter_model_authority() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let reader = keys::generate();
    h.call("org_init", json!({"root_key":root.public().text()})).unwrap();
    admit_root_summoner(&h, &root, "admin", &admin, template("admin").unwrap(), 1);
    let reader_scope = |actions: &[&str]| Scope {
        rituals: vec!["*".into()],
        grants: actions.iter().map(|action| GrantPattern {
            ritual: "*".into(), reagent: "model".into(), action: (*action).into(),
            on: BTreeMap::new(), into: BTreeMap::new(),
        }).collect(),
        rpc: vec!["session_open".into(), "session_bid".into(), "session_get".into(), "session_inscribe".into()],
    };
    admit_root_summoner(&h, &root, "reader", &reader, reader_scope(&["call"]), 1);
    h.call("org_activate", json!({})).unwrap();
    let session = signed_call(&h.core, &reader, "session_open", json!({
        "model":"mock/keyword","mana":{"requests":1},
    })).unwrap();
    let sid = &session["session"];
    assert_eq!(session["owner"], "operator:reader");
    let bid = json!({"session":sid,"prompt":"receipt"});
    assert_eq!(signed_call(&h.core, &admin, "session_bid", bid.clone()).unwrap_err().exit, 4);
    let err = signed_call(&h.core, &reader, "session_bid", bid.clone()).unwrap_err();
    assert_eq!(err.exit, 4);
    assert!(err.message.contains("model.mock/keyword"), "{err:?}");
    assert_eq!(signed_call(&h.core, &reader, "session_get", json!({"session":sid})).unwrap()["used_requests"], 0);

    let charter = make_charter(
        &root, &root, "reader", Kind::Summoner, &reader, Custody::Device, "root", None,
        reader_scope(&["call", "mock/keyword"]), 2,
    );
    signed_call(&h.core, &admin, "org_admit", json!({"charter":charter})).unwrap();
    assert_eq!(signed_call(&h.core, &reader, "session_bid", bid).unwrap()["turn"], 1);
    let err = signed_call(&h.core, &reader, "session_inscribe", json!({
        "session":sid,"ritual":"draft",
    })).unwrap_err();
    assert_eq!(err.exit, 4);
    assert!(h.core.load_ritual("draft", None).unwrap().is_none());
}

#[test]
fn org_grants_require_both_the_charter_scope_and_the_reviewed_hash() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let reviewer = keys::generate();
    let file = h.root.join("reviewed.yaml");
    let definition = |step| json!({
        "ritual":"reviewed","reagents":{"mail":{"select":["search"]}},
        "requires":[{"reagent":"mail","action":"search","on":{"folder":"Inbox"}}],
        "steps":[{"id":step,"operation":"mail.search","arguments":{"folder":"Inbox"}}],
    });
    std::fs::write(&file, definition("first").to_string()).unwrap();
    let initial = h.call("inscribe", json!({"path":file})).unwrap();
    h.call("org_init", json!({"root_key":root.public().text()})).unwrap();
    admit_root_summoner(&h, &root, "admin", &admin, template("admin").unwrap(), 1);
    admit_root_summoner(&h, &root, "reviewer", &reviewer, Scope {
        rituals: vec!["reviewed".into()],
        grants: vec![GrantPattern {
            ritual: "reviewed".into(), reagent: "mail".into(), action: "search".into(),
            on: BTreeMap::from([("folder".into(),"Inbox".into())]), into: BTreeMap::new(),
        }],
        rpc: vec!["grant".into(),"grant_confirm".into()],
    }, 1);
    h.call("org_activate", json!({})).unwrap();
    let grant = |folder| json!({
        "ritual":"reviewed","scopes":[{"reagent":"mail","select":["search"]}],"on":{"folder":folder}
    });
    assert_eq!(signed_call(&h.core, &reviewer, "grant", grant("Other")).unwrap_err().exit, 4);
    let granted = signed_call(&h.core, &reviewer, "grant", grant("Inbox")).unwrap();
    assert_eq!(granted["hash"], initial["hash"]);
    std::fs::write(&file, definition("second").to_string()).unwrap();
    // Operators cannot read host paths via `inscribe FILE` (N15); owner updates it.
    assert_eq!(
        signed_call(&h.core, &admin, "inscribe", json!({"path":file,"replace":true}))
            .unwrap_err()
            .exit,
        4
    );
    let replaced = h.call("inscribe", json!({"path":file,"replace":true})).unwrap();
    let hash = replaced["hash"].as_str().unwrap();
    assert!(h.core.grants_for("reviewed", hash).unwrap().is_empty());
    let confirm = |hash: &Value| signed_call(&h.core, &reviewer, "grant_confirm", json!({
        "ritual":"reviewed","expected_hash":hash,
    }));
    assert_eq!(confirm(&initial["hash"]).unwrap_err().exit, 5);
    assert_eq!(confirm(&replaced["hash"]).unwrap()["confirmed"].as_array().unwrap().len(), 1);
    assert_eq!(h.core.grants_for("reviewed", hash).unwrap().len(), 1);
}

#[test]
fn org_mode_admin_summoner_can_export_audit_and_dataset_to_host_file() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let auditor = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()})).unwrap();
    admit_root_summoner(&h, &root, "admin", &admin, template("admin").unwrap(), 1);
    admit_root_summoner(&h, &root, "auditor", &auditor, template("auditor").unwrap(), 1);
    h.call("org_activate", json!({})).unwrap();

    let audit_file = h.root.join("audit-out.json");
    let dataset_file = h.root.join("dataset-out.jsonl");

    // Org-mode admin summoner (whose operators.role is `summoner`, with rpc `*`) succeeds.
    signed_call(&h.core, &admin, "audit_export", json!({"file": audit_file})).unwrap();
    assert!(audit_file.exists());
    signed_call(&h.core, &admin, "dataset_export", json!({"file": dataset_file})).unwrap();
    assert!(dataset_file.exists());

    // Org-mode non-admin auditor is still refused host file writes.
    let audit_file_2 = h.root.join("audit-denied.json");
    let err = signed_call(&h.core, &auditor, "audit_export", json!({"file": audit_file_2})).unwrap_err();
    assert_eq!(err.exit, 4);
    assert!(!audit_file_2.exists());
}

#[test]
fn org_mode_refuses_operator_add_and_cross_table_summoner_key_collision() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let fam = keys::generate();
    let extra = keys::generate();

    // Register a familiar before org_init.
    h.call("familiar_add", json!({"name": "scout", "key": fam.public().text()})).unwrap();

    h.call("org_init", json!({"root_key": root.public().text()})).unwrap();
    // operator_add is refused once org mode is Initialized.
    let err = h
        .call("operator_add", json!({"name": "rogue", "role": "admin", "key": extra.public().text()}))
        .unwrap_err();
    assert_eq!(err.exit, 2);

    admit_root_summoner(&h, &root, "admin", &admin, template("admin").unwrap(), 1);

    // Admitting a summoner charter with a familiar's key is refused (prevents operator shadowing).
    let colliding = make_charter(
        &root,
        &root,
        "hijack",
        Kind::Summoner,
        &fam,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let err2 = h.call("org_admit", json!({"charter": colliding})).unwrap_err();
    assert_eq!(err2.exit, 5);
}
