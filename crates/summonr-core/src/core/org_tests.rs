use super::test_home::{
    grant_pat, make_charter, scope, signed_call_core, Home, HookAfterFirstOp, OrgFixture,
};
use super::*;
use crate::charter::{Charter, Custody, Kind};
use crate::keys::{self, Keypair};
use crate::scope::{template, Scope};
use std::os::unix::net::UnixStream;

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

#[test]
fn init_pins_root_and_is_pending() {
    let h = Home::new("");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Off);
    let root = keys::generate();
    let out = h
        .call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    assert_eq!(out["status"], "pending");
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);
    let pinned = std::fs::read_to_string(h.root.join("config/root.pub")).unwrap();
    assert_eq!(pinned.trim(), root.public().text());
}

#[test]
fn admit_top_level_summoner_signed_by_root() {
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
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
    let out = h.call("org_admit", json!({"charter": c})).unwrap();
    assert_eq!(out["name"], "kash");
    assert_eq!(out["seq"], 1);
    assert_eq!(out["hash"], c.hash());

    let row = h
        .core
        .principal_row(&principal::PrincipalId::Operator("kash".into()))
        .unwrap()
        .unwrap();
    assert_eq!(row.charter_name.as_deref(), Some("kash"));
    assert_eq!(row.key.as_deref(), Some(kash.public().text().as_str()));
    assert_eq!(row.parent.as_deref(), Some("owner"));
}

#[test]
fn admit_familiar_signed_by_its_summoner() {
    let org = OrgFixture::new_named("", "kash");
    let (_codex, _) = org.admit_familiar("codex", scope(&["repo-status", "commit-work"], &[], vec![]));

    let row = org
        .home
        .core
        .principal_row(&principal::PrincipalId::Familiar("codex".into()))
        .unwrap()
        .unwrap();
    assert_eq!(row.parent.as_deref(), Some("operator:kash"));
    assert_eq!(row.scope.rituals, vec!["repo-status", "commit-work"]);

    let eff = org
        .home
        .core
        .effective_principal(&principal::PrincipalId::Familiar("codex".into()))
        .unwrap();
    assert_eq!(eff.chain.len(), 2);
    assert_eq!(eff.chain[0].0, "codex");
    assert_eq!(eff.chain[1].0, "kash");

    let tree = org.home.call("org_tree", json!({})).unwrap();
    assert_eq!(tree["nodes"].as_array().unwrap().len(), 2);
}

#[test]
fn admit_attaches_charter_to_existing_familiar_with_same_key() {
    let h = Home::new("");
    let codex = keys::generate();

    // Pre-existing familiar before org init.
    h.call(
        "familiar_add",
        json!({"name": "codex", "key": codex.public().text()}),
    )
    .unwrap();

    let org = OrgFixture::from_home_named(h, "kash");
    let codex_c = make_charter(
        &org.root,
        &org.admin,
        "codex",
        Kind::Familiar,
        &codex,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        scope(&["repo-status"], &[], vec![]),
        1,
    );
    org.admit_charter(codex_c);

    let row = org
        .home
        .core
        .principal_row(&principal::PrincipalId::Familiar("codex".into()))
        .unwrap()
        .unwrap();
    assert_eq!(row.parent.as_deref(), Some("operator:kash"));
}

#[test]
fn admit_attaches_charter_to_existing_familiar_with_different_key_is_conflict() {
    let h = Home::new("");
    let codex_old = keys::generate();
    let codex_new = keys::generate();

    h.call(
        "familiar_add",
        json!({"name": "codex", "key": codex_old.public().text()}),
    )
    .unwrap();
    let org = OrgFixture::from_home_named(h, "kash");

    let bad = make_charter(
        &org.root,
        &org.admin,
        "codex",
        Kind::Familiar,
        &codex_new,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        Scope::default(),
        1,
    );
    let err = org
        .home
        .call("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict");
}

#[test]
fn admit_refuses_wrong_signer() {
    let org = OrgFixture::new_named("", "kash");
    let maria = keys::generate();
    let scribe = keys::generate();

    let maria_c = make_charter(
        &org.root,
        &org.root,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let maria_hash = org.admit_charter(maria_c);

    // Scribe claims parent=maria, but is signed by sibling kash.
    let bad = make_charter(
        &org.root,
        &org.admin,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Device,
        "maria",
        Some(maria_hash),
        Scope::default(),
        1,
    );
    let err = org
        .home
        .call("org_admit", json!({"charter": bad}))
        .unwrap_err();
    assert_eq!(err.code, "not_authenticated");
}

#[test]
fn admit_refuses_wider_scope() {
    let h = Home::new("");
    let root = keys::generate();
    let maria = keys::generate();
    let scribe = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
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
        scope(&["repo-*"], &[], vec![]),
        1,
    );
    h.call("org_admit", json!({"charter": maria_c})).unwrap();

    let bad = make_charter(
        &root,
        &maria,
        "scribe",
        Kind::Familiar,
        &scribe,
        Custody::Device,
        "maria",
        Some(maria_c.hash()),
        scope(&["commit-work"], &[], vec![]),
        1,
    );
    let err = h.call("org_admit", json!({"charter": bad})).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.contains("commit-work"),
        "expected message from Scope::contains, got: {}",
        err.message
    );
}

#[test]
fn admit_refuses_stale_seq() {
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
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
    h.call("org_admit", json!({"charter": c2})).unwrap();

    // Same seq (2) is conflict.
    let err_eq = h.call("org_admit", json!({"charter": c2})).unwrap_err();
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
    let err_lt = h.call("org_admit", json!({"charter": c1})).unwrap_err();
    assert_eq!(err_lt.code, "state_conflict");
}

#[test]
fn admit_refuses_custody_hosted_for_summoner() {
    let h = Home::new("");
    let root = keys::generate();
    let kash = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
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
    let err = h.call("org_admit", json!({"charter": bad})).unwrap_err();
    assert_eq!(err.code, "invalid_input");
}

#[test]
fn activate_refuses_unchartered_principals() {
    let h = Home::new("");
    let orphan = keys::generate();

    h.call(
        "familiar_add",
        json!({"name": "orphan-bot", "key": orphan.public().text()}),
    )
    .unwrap();
    let org = OrgFixture::from_home_named(h, "kash");

    let err = org.home.call("org_activate", json!({})).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.contains("orphan-bot"),
        "expected unchartered principal name in error, got: {}",
        err.message
    );
    assert_eq!(
        org.home.core.org_mode().unwrap(),
        super::org::OrgMode::Initialized
    );

    // Once chartered, activation succeeds.
    let orphan_c = make_charter(
        &org.root,
        &org.admin,
        "orphan-bot",
        Kind::Familiar,
        &orphan,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        Scope::default(),
        1,
    );
    org.admit_charter(orphan_c);
    let ok = org.home.call("org_activate", json!({})).unwrap();
    assert_eq!(ok["status"], "active");
    assert_eq!(
        org.home.core.org_mode().unwrap(),
        super::org::OrgMode::Active
    );
}

#[test]
fn operator_new_refused_once_initialized() {
    let h = Home::new("");
    let root = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    let err = h
        .call("operator_new", json!({"name": "alice", "template": "admin"}))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
}

#[test]
fn active_org_refuses_unsigned() {
    let org = OrgFixture::new_named("", "kash");
    org.activate();

    org.home.start_server();
    let sock = org.home.root.join("run/core.sock");

    // Unsigned ping is still allowed.
    let ping = unsigned_socket_call(&sock, "ping", json!({}));
    assert!(ping.get("result").is_some(), "expected ping ok: {ping}");

    // Unsigned rituals is refused even though rbac.enforce is false.
    let reply = unsigned_socket_call(&sock, "rituals", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "not_authorized");

    // Audited as rbac.unsigned_refused.
    let audit = org
        .home
        .signed_call(&org.admin, "audit_list", json!({}))
        .unwrap();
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
    let org = OrgFixture::new_named("", "kash");
    let (maria, maria_hash) = org.admit_summoner("maria", scope(&["repo-*"], &["invoke"], vec![]));
    let (dana, _) = org.admit_summoner_under(
        "maria",
        &maria,
        &maria_hash,
        "dana",
        scope(&["repo-status"], &["invoke"], vec![]),
    );
    org.activate();

    // Dana tries an RPC outside her own scope -> refused naming dana.
    let err = org
        .home
        .signed_call(&dana, "grant", json!({"ritual": "repo-status", "scopes": []}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized");
    assert!(
        err.message.contains("limited by dana"),
        "expected dana in error, got: {}",
        err.message
    );

    // Kash narrows Maria's rpc scope to empty; Dana now fails naming maria.
    let maria_c2 = make_charter(
        &org.root,
        &org.admin,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        Scope::default(),
        2,
    );
    org.admit_charter(maria_c2);

    let err2 = org
        .home
        .signed_call(&dana, "invoke", json!({"target": "repo-status", "args": {}}))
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
    let org = OrgFixture::new_named("", "kash");
    for name in ["repo-status", "commit-work"] {
        org.home.inscribe_pure(name);
    }
    let (codex, _) = org.admit_familiar("codex", scope(&["repo-status"], &[], vec![]));
    org.activate();

    // repo-status is allowed.
    let ok = org
        .home
        .signed_call(&codex, "invoke", json!({"target": "repo-status", "args": {}}))
        .unwrap();
    assert!(ok["summon"].is_string());

    // commit-work is refused.
    let err = org
        .home
        .signed_call(&codex, "invoke", json!({"target": "commit-work", "args": {}}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized");
    assert!(err.message.contains("limited by codex"));
}

#[test]
fn reagent_grant_outside_chain_refused() {
    let (h, _mail_temp) = Home::triage();
    let org = OrgFixture::from_home_named(h, "kash");

    // Maria may invoke inbox-triage and search/read Inbox, but NOT mail.move.
    let (maria, _) = org.admit_summoner(
        "maria",
        scope(
            &["inbox-triage", "classify-message"],
            &["invoke", "wait"],
            vec![
                grant_pat("classify-message", "model", "*", &[]),
                grant_pat("inbox-triage", "mail", "search", &[("folder", "Inbox")]),
                grant_pat("inbox-triage", "mail", "read", &[("folder", "Inbox")]),
            ],
        ),
    );
    org.activate();

    let inv = org
        .home
        .signed_call(
            &maria,
            "invoke",
            json!({"target": "inbox-triage", "args": {"apply": true, "hold": false}, "model": "mock/keyword"}),
        )
        .unwrap();
    let sid = inv["summon"].as_str().unwrap().to_string();
    let _done = org
        .home
        .signed_call(&maria, "wait", json!({"summon": sid, "timeout_ms": 10000}))
        .unwrap();

    let audit = org
        .home
        .signed_call(&org.admin, "audit_list", json!({}))
        .unwrap();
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
    let (h, _mail_temp) = Home::triage();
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

    let org = OrgFixture::from_home_named(h, "kash");
    let mail_grant = grant_pat("two-step-mail", "mail", "*", &[]);
    let (maria, maria_hash) = org.admit_summoner(
        "maria",
        scope(&["two-step-mail"], &["invoke"], vec![mail_grant.clone()]),
    );
    let (_scribe, _) = org.admit_familiar_under(
        "maria",
        &maria,
        &maria_hash,
        "scribe",
        scope(&["two-step-mail"], &[], vec![mail_grant]),
    );
    org.activate();

    let maria_c2 = make_charter(
        &org.root,
        &org.admin,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        Scope::default(),
        2,
    );
    let core_for_cb = org.home.core.clone();
    let kash = org.admin;
    let io = HookAfterFirstOp::new(move || {
        // Between step 1 and step 2, Kash narrows Maria's scope to empty.
        signed_call_core(&core_for_cb, &kash, "org_admit", json!({"charter": maria_c2})).unwrap();
    });

    let sid = new_id("s");
    org.home.core.insert_summon(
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
        core: org.home.core.clone(),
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
        writable_roots: Arc::new(Vec::new()),
        depth: 0,
        io,
        models_used: Arc::new(Mutex::new(BTreeSet::new())),
        root_ritual: "two-step-mail".into(),
        principal: principal::PrincipalId::Familiar("scribe".into()),
        on_behalf: None,
        done: 0,
        total: 0,
        finally_report: None,
        input_tainted: HashSet::new(),
        control_tainted: false,
        caller_abstained: false,
        model_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        step_work_mark: 0,
        steps_nesting: 0,
        output_model_tainted: false,
        pure_loops: Vec::new(),
        body_abstained: false,
        body_abstain_marked: false,
        input_abstain: HashSet::new(),
        input_partial_failure: HashSet::new(),
        input_secret: HashSet::new(),
        secret_control: false,
        output_secret_tainted: false,
        partial_failure_control: false,
        body_partial_failure: false,
        body_partial_failure_sticky: false,
        abstain_control: false,
        abstain_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        partial_failure_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        partial_failure_step_mark: 0,
        abstain_step_mark: 0,
        read_evidence: Default::default(),
        flow: Default::default(),
    };

    let finished = run.execute();
    assert_eq!(
        finished.outcome,
        Outcome::Failed,
        "expected Failed after parent scope narrowed mid-run, got: {:?}",
        finished.outcome
    );

    let _owner = super::principal::PrincipalGuard::enter(super::principal::PrincipalId::Owner);
    let entries = org.home.core.audit_list(json!({})).unwrap();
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
    let h = Home::new("");
    let root = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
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
    let h = Home::new("");
    let maria = keys::generate();

    // Bind maria to the built-in admin role in RBAC before org activation.
    h.call(
        "operator_add",
        json!({"name": "maria", "template": "admin", "key": maria.public().text()}),
    )
    .unwrap();

    let org = OrgFixture::from_home_named(h, "kash");
    // Charter maria with empty (member) scope.
    let maria_c = make_charter(
        &org.root,
        &org.admin,
        "maria",
        Kind::Summoner,
        &maria,
        Custody::Device,
        "kash",
        Some(org.admin_hash.clone()),
        template("member").unwrap(),
        1,
    );
    org.admit_charter(maria_c);
    org.activate();

    let err = org
        .home
        .signed_call(&maria, "grant", json!({"ritual": "r1", "scopes": []}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized");

    let need = crate::reagent::need("mail", "locate", &[], &[]);
    let op_err = org.home.core.authorize(
        &principal::PrincipalId::Operator("maria".into()),
        &principal::Act::Op {
            ritual: "r1",
            need: &need,
            effect: "read",
        },
    );
    assert!(
        op_err.is_err(),
        "expected empty member charter to deny reagent op in active org mode, got: {op_err:?}"
    );
}

#[test]
fn expired_parent_charter_refuses_child() {
    let org = OrgFixture::new_named("", "kash");
    org.home.inscribe_pure("repo-status");
    let maria = keys::generate();

    // Maria's charter expires in 150ms; Scribe's charter never expires.
    let maria_c = Charter::sign(
        &org.admin,
        Charter {
            v: 1,
            org: org.root.public().id(),
            name: "maria".into(),
            kind: Kind::Summoner,
            key: maria.public().text(),
            custody: Custody::Device,
            parent: "kash".into(),
            parent_charter: Some(org.admin_hash.clone()),
            scope: scope(&["repo-status"], &[], vec![]),
            issued: now_ms(),
            expires: Some(now_ms() + 150),
            seq: 1,
            signer: String::new(),
            sig: String::new(),
        },
    );
    let maria_hash = org.admit_charter(maria_c);
    let (scribe, _) = org.admit_familiar_under(
        "maria",
        &maria,
        &maria_hash,
        "scribe",
        scope(&["repo-status"], &[], vec![]),
    );
    org.activate();

    let scribe_id = principal::PrincipalId::Familiar("scribe".into());
    let run_status = principal::Act::Run {
        ritual: "repo-status",
    };

    // Before Maria's charter expires, Scribe is allowed.
    assert!(org.home.core.authorize(&scribe_id, &run_status).is_ok());

    // Wait for Maria's charter to expire.
    std::thread::sleep(std::time::Duration::from_millis(200));

    // Scribe's own charter has no expiry, but its parent's charter expired -> refused naming maria.
    let err = org.home.core.authorize(&scribe_id, &run_status).unwrap_err();
    assert_eq!(err.code, "not_authorized");
    assert!(
        err.message.contains("maria") && err.message.contains("expired"),
        "expected expired maria error, got: {}",
        err.message
    );

    let rpc_err = org
        .home
        .signed_call(&scribe, "invoke", json!({"target": "repo-status", "args": {}}))
        .unwrap_err();
    assert_eq!(rpc_err.code, "not_authorized");
    assert!(rpc_err.message.contains("maria"));
}

#[test]
fn org_state_read_error_fails_closed() {
    let org = OrgFixture::new_named("", "kash");
    let (codex, _) = org.admit_familiar("codex", scope(&["repo-status"], &[], vec![]));
    org.activate();

    // Break org_state reads by renaming the table.
    org.home
        .core
        .db
        .lock()
        .unwrap()
        .execute("ALTER TABLE org_state RENAME TO org_state_missing", [])
        .unwrap();

    // 1. org_mode() returns Err (not Off).
    assert!(org.home.core.org_mode().is_err());

    // 2. Core::authorize fails closed for operator RPC.
    let grant_err = org
        .home
        .core
        .authorize(
            &principal::PrincipalId::Operator("kash".into()),
            &principal::Act::Rpc { method: "grant" },
        )
        .unwrap_err();
    assert_eq!(grant_err.code, "not_authorized");

    // 3. Operator signed RPC fails closed.
    let op_err = org
        .home
        .signed_call(&org.admin, "rituals", json!({}))
        .unwrap_err();
    assert_eq!(op_err.code, "not_authorized");

    // 4. Familiar signed RPC fails closed.
    let fam_err = org
        .home
        .signed_call(&codex, "rituals", json!({}))
        .unwrap_err();
    assert_eq!(fam_err.code, "not_authorized");

    // 5. Reagent guard fails closed.
    let need = crate::reagent::need("mail", "locate", &[], &[]);
    let op_err = org.home.core.authorize(
        &principal::PrincipalId::Operator("kash".into()),
        &principal::Act::Op {
            ritual: "r1",
            need: &need,
            effect: "read",
        },
    );
    assert!(
        op_err.is_err(),
        "expected Deny when org_state read fails, got: {op_err:?}"
    );

    // 6. operator_new fails closed.
    let new_err = org
        .home
        .call("operator_new", json!({"name": "alice", "template": "admin"}))
        .unwrap_err();
    assert_eq!(new_err.code, "storage_failed");

    // 7. Unsigned local-socket request fails closed.
    org.home.start_server();
    let sock = org.home.root.join("run/core.sock");
    let reply = unsigned_socket_call(&sock, "rituals", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "not_authorized");
}

#[test]
fn activate_refuses_without_admin_summoner() {
    let h = Home::new("");
    let root = keys::generate();
    let bob = keys::generate();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();

    // Only summoner has the reviewer template (no rpc '*').
    admit_root_summoner(&h, &root, "bob", &bob, template("reviewer").unwrap(), 1);

    let err = h.call("org_activate", json!({})).unwrap_err();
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
    h.call("org_admit", json!({"charter": exp_c})).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(140));
    let err2 = h.call("org_activate", json!({})).unwrap_err();
    assert_eq!(err2.exit, 5);
    assert_eq!(err2.code, "state_conflict");
}

#[test]
fn admit_refuses_narrowing_last_admin() {
    let org = OrgFixture::new_named("", "kash");
    let kash2 = keys::generate();
    org.activate();

    // Narrowing the only admin to reviewer must be refused (exit 5).
    let kash_narrow = make_charter(
        &org.root,
        &org.root,
        "kash",
        Kind::Summoner,
        &org.admin,
        Custody::Device,
        "root",
        None,
        template("reviewer").unwrap(),
        2,
    );
    let err = org
        .home
        .signed_call(&org.admin, "org_admit", json!({"charter": kash_narrow}))
        .unwrap_err();
    assert_eq!(err.exit, 5);
    assert_eq!(err.code, "state_conflict");
    assert!(
        err.message.contains("rpc `*`"),
        "expected rpc `*` in error, got: {}",
        err.message
    );

    // Once a second admin is admitted, narrowing kash succeeds.
    let kash2_c1 = make_charter(
        &org.root,
        &org.root,
        "kash2",
        Kind::Summoner,
        &kash2,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    org.home
        .signed_call(&org.admin, "org_admit", json!({"charter": kash2_c1}))
        .unwrap();
    org.home
        .signed_call(&org.admin, "org_admit", json!({"charter": kash_narrow}))
        .unwrap();

    // Now kash2 is the last admin; narrowing kash2 must be refused.
    let kash2_narrow = make_charter(
        &org.root,
        &org.root,
        "kash2",
        Kind::Summoner,
        &kash2,
        Custody::Device,
        "root",
        None,
        template("reviewer").unwrap(),
        2,
    );
    let err2 = org
        .home
        .signed_call(&kash2, "org_admit", json!({"charter": kash2_narrow}))
        .unwrap_err();
    assert_eq!(err2.exit, 5);
    assert_eq!(err2.code, "state_conflict");
}

fn admit_root_summoner(
    h: &Home,
    root: &Keypair,
    name: &str,
    key: &Keypair,
    scope: Scope,
    seq: u64,
) {
    let charter = make_charter(
        root,
        root,
        name,
        Kind::Summoner,
        key,
        Custody::Device,
        "root",
        None,
        scope,
        seq,
    );
    h.call("org_admit", json!({"charter": charter})).unwrap();
}

#[test]
fn org_mutations_commit_with_their_audit() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let init = json!({"root_key": root.public().text()});
    let charter = make_charter(
        &root,
        &root,
        "admin",
        Kind::Summoner,
        &admin,
        Custody::Device,
        "root",
        None,
        template("admin").unwrap(),
        1,
    );
    let fault = |action| {
        h.core
            .db
            .lock()
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER fail_org_audit BEFORE INSERT ON audit_log WHEN NEW.action='{action}'
         BEGIN SELECT RAISE(FAIL, 'test: org audit write failed'); END;"
            ))
            .unwrap();
    };
    let repair = || {
        h.core
            .db
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_org_audit")
            .unwrap();
    };
    fault("org.init");
    assert_eq!(
        h.call("org_init", init.clone()).unwrap_err().code,
        "storage_failed"
    );
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Off);
    assert!(!h.core.paths.config.join("root.pub").exists());
    repair();
    h.call("org_init", init).unwrap();

    fault("org.admit");
    assert_eq!(
        h.call("org_admit", json!({"charter": charter}))
            .unwrap_err()
            .code,
        "storage_failed"
    );
    assert_eq!(h.call("org_tree", json!({})).unwrap()["nodes"], json!([]));
    assert!(h
        .core
        .effective_principal(&principal::PrincipalId::Operator("admin".into()))
        .is_err());
    assert_eq!(h.call("operator_list", json!({})).unwrap(), json!([]));
    repair();
    h.call("org_admit", json!({"charter": charter})).unwrap();

    fault("org.activate");
    assert_eq!(
        h.call("org_activate", json!({})).unwrap_err().code,
        "storage_failed"
    );
    assert_eq!(h.core.org_mode().unwrap(), super::org::OrgMode::Initialized);
    repair();
    h.call("org_activate", json!({})).unwrap();
    for action in ["org.init", "org.admit", "org.activate"] {
        assert_eq!(
            h.call("audit_list", json!({"action": action}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn active_org_sessions_require_ownership_and_charter_model_authority() {
    let org = OrgFixture::new_named("", "admin");
    let reader = keys::generate();
    let reader_scope = |actions: &[&str]| {
        scope(
            &["*"],
            &["session_open", "session_bid", "session_get", "session_inscribe"],
            actions
                .iter()
                .map(|action| grant_pat("*", "model", action, &[]))
                .collect(),
        )
    };
    admit_root_summoner(&org.home, &org.root, "reader", &reader, reader_scope(&["call"]), 1);
    org.activate();
    let session = org
        .home
        .signed_call(
            &reader,
            "session_open",
            json!({"model": "mock/keyword", "mana": {"requests": 1}}),
        )
        .unwrap();
    let sid = &session["session"];
    assert_eq!(session["owner"], "operator:reader");
    let bid = json!({"session": sid, "prompt": "receipt"});
    assert_eq!(
        org.home
            .signed_call(&org.admin, "session_bid", bid.clone())
            .unwrap_err()
            .exit,
        4
    );
    let err = org
        .home
        .signed_call(&reader, "session_bid", bid.clone())
        .unwrap_err();
    assert_eq!(err.exit, 4);
    assert!(err.message.contains("model.mock/keyword"), "{err:?}");
    assert_eq!(
        org.home
            .signed_call(&reader, "session_get", json!({"session": sid}))
            .unwrap()["used_requests"],
        0
    );

    let charter = make_charter(
        &org.root,
        &org.root,
        "reader",
        Kind::Summoner,
        &reader,
        Custody::Device,
        "root",
        None,
        reader_scope(&["call", "mock/keyword"]),
        2,
    );
    org.home
        .signed_call(&org.admin, "org_admit", json!({"charter": charter}))
        .unwrap();
    assert_eq!(
        org.home
            .signed_call(&reader, "session_bid", bid)
            .unwrap()["turn"],
        1
    );
    let err = org
        .home
        .signed_call(
            &reader,
            "session_inscribe",
            json!({"session": sid, "ritual": "draft"}),
        )
        .unwrap_err();
    assert_eq!(err.exit, 4);
    assert!(org.home.core.load_ritual("draft", None).unwrap().is_none());
}

#[test]
fn org_grants_require_both_the_charter_scope_and_the_reviewed_hash() {
    let h = Home::new("");
    let file = h.root.join("reviewed.yaml");
    let definition = |step| {
        json!({
            "ritual": "reviewed",
            "reagents": {"mail": {"select": ["search"]}},
            "requires": [{"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}}],
            "steps": [{"id": step, "operation": "mail.search", "arguments": {"folder": "Inbox"}}],
        })
    };
    std::fs::write(&file, definition("first").to_string()).unwrap();
    let initial = h.call("inscribe", json!({"path": file})).unwrap();
    let org = OrgFixture::from_home_named(h, "admin");
    let (reviewer, _) = org.admit_summoner(
        "reviewer",
        scope(
            &["reviewed"],
            &["grant", "grant_confirm"],
            vec![grant_pat("reviewed", "mail", "search", &[("folder", "Inbox")])],
        ),
    );
    org.activate();
    let grant = |folder| {
        json!({
            "ritual": "reviewed",
            "scopes": [{"reagent": "mail", "select": ["search"]}],
            "on": {"folder": folder}
        })
    };
    assert_eq!(
        org.home
            .signed_call(&reviewer, "grant", grant("Other"))
            .unwrap_err()
            .exit,
        4
    );
    let granted = org
        .home
        .signed_call(&reviewer, "grant", grant("Inbox"))
        .unwrap();
    assert_eq!(granted["hash"], initial["hash"]);
    std::fs::write(&file, definition("second").to_string()).unwrap();
    // Operators cannot read host paths via `inscribe FILE` (N15); owner updates it.
    assert_eq!(
        org.home
            .signed_call(&org.admin, "inscribe", json!({"path": file, "replace": true}))
            .unwrap_err()
            .exit,
        4
    );
    let replaced = org
        .home
        .call("inscribe", json!({"path": file, "replace": true}))
        .unwrap();
    let hash = replaced["hash"].as_str().unwrap();
    assert!(org.home.core.grants_for("reviewed", hash).unwrap().is_empty());
    let confirm = |hash: &Value| {
        org.home.signed_call(
            &reviewer,
            "grant_confirm",
            json!({"ritual": "reviewed", "expected_hash": hash}),
        )
    };
    assert_eq!(confirm(&initial["hash"]).unwrap_err().exit, 5);
    assert_eq!(
        confirm(&replaced["hash"]).unwrap()["confirmed"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(org.home.core.grants_for("reviewed", hash).unwrap().len(), 1);
}

#[test]
fn org_mode_admin_summoner_can_export_audit_and_dataset_to_host_file() {
    let org = OrgFixture::new_named("", "admin");
    let (auditor, _) = org.admit_summoner("auditor", template("auditor").unwrap());
    org.activate();

    let audit_file = org.home.root.join("audit-out.json");
    let dataset_file = org.home.root.join("dataset-out.jsonl");

    // Org-mode admin summoner (whose operators.role is `summoner`, with rpc `*`) succeeds.
    org.home
        .signed_call(&org.admin, "audit_export", json!({"file": audit_file}))
        .unwrap();
    assert!(audit_file.exists());
    org.home
        .signed_call(&org.admin, "dataset_export", json!({"file": dataset_file}))
        .unwrap();
    assert!(dataset_file.exists());

    // Org-mode non-admin auditor is still refused host file writes.
    let audit_file_2 = org.home.root.join("audit-denied.json");
    let err = org
        .home
        .signed_call(&auditor, "audit_export", json!({"file": audit_file_2}))
        .unwrap_err();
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
    h.call(
        "familiar_add",
        json!({"name": "scout", "key": fam.public().text()}),
    )
    .unwrap();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    // operator_add is refused once org mode is Initialized.
    let err = h
        .call(
            "operator_add",
            json!({"name": "rogue", "template": "admin", "key": extra.public().text()}),
        )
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
    let err2 = h
        .call("org_admit", json!({"charter": colliding}))
        .unwrap_err();
    assert_eq!(err2.exit, 5);
}

#[test]
fn org_admit_recharter_summoner_preserves_narrowed_pacts_and_providers() {
    let h = Home::new("");
    let root = keys::generate();
    let admin = keys::generate();
    let ops = keys::generate();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    admit_root_summoner(&h, &root, "admin", &admin, template("admin").unwrap(), 1);
    admit_root_summoner(&h, &root, "ops", &ops, template("admin").unwrap(), 1);

    // Narrow operator:ops local_scope.pacts and local_scope.providers.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:ops",
            "local_scope": {
                "pacts": ["readonly"],
                "providers": ["local"],
            },
        }),
    )
    .unwrap();
    let before = h
        .call("scope_show", json!({"principal": "operator:ops"}))
        .unwrap();
    assert_eq!(before["local_scope"]["pacts"], json!(["readonly"]));
    assert_eq!(before["local_scope"]["providers"], json!(["local"]));

    // Re-chartering ops at seq 2 with admin template must NOT escalate pacts/providers to ["*"].
    admit_root_summoner(&h, &root, "ops", &ops, template("admin").unwrap(), 2);
    let after = h
        .call("scope_show", json!({"principal": "operator:ops"}))
        .unwrap();
    assert_eq!(
        after["local_scope"]["pacts"],
        json!(["readonly"]),
        "re-chartering summoner must preserve narrowed pacts"
    );
    assert_eq!(
        after["local_scope"]["providers"],
        json!(["local"]),
        "re-chartering summoner must preserve narrowed providers"
    );

    // Narrowing pacts to empty [] must also stay empty across re-charter.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:ops",
            "local_scope": {
                "pacts": [],
                "providers": [],
            },
        }),
    )
    .unwrap();
    admit_root_summoner(&h, &root, "ops", &ops, template("admin").unwrap(), 3);
    let after_empty = h
        .call("scope_show", json!({"principal": "operator:ops"}))
        .unwrap();
    assert_eq!(after_empty["local_scope"]["pacts"], json!([]));
    assert_eq!(after_empty["local_scope"]["providers"], json!([]));

    // Re-chartering with a charter that revokes pact_call and attune.probe clears them.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:ops",
            "local_scope": {
                "pacts": ["readonly"],
                "providers": ["local"],
            },
        }),
    )
    .unwrap();
    admit_root_summoner(&h, &root, "ops", &ops, template("auditor").unwrap(), 4);
    let after_revoke = h
        .call("scope_show", json!({"principal": "operator:ops"}))
        .unwrap();
    assert_eq!(after_revoke["local_scope"]["pacts"], json!([]));
    assert_eq!(after_revoke["local_scope"]["providers"], json!([]));
}
