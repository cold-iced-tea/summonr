//! Signed requests: verification, separation between familiars, signed replies.
use super::test_home::{repo, Home};
use super::*;
use crate::envelope::{new_nonce, open_reply, seal_request};
use crate::keys::Keypair;

struct Agent {
    key: Keypair,
}

fn agent(h: &Home, name: &str, allow: &[&str]) -> Agent {
    Agent {
        key: h.familiar_with_key(name, allow),
    }
}

/// Send one signed request through the core and open its signed reply.
fn signed_at(h: &Home, a: &Agent, method: &str, params: Value, ts: i64, nonce: &str) -> Result<Value, RpcErr> {
    h.signed_call_at(&a.key, method, params, ts, nonce)
}

fn signed(h: &Home, a: &Agent, method: &str, params: Value) -> Result<Value, RpcErr> {
    h.signed_call(&a.key, method, params)
}

fn receipt(h: &Home, a: &Agent, extra: Value) -> Value {
    let mut p = json!({"target":"total-receipt","args":{"text":"{\"amounts_minor\":[100,25]}"}});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    let started = signed(h, a, "invoke", p).unwrap();
    signed(h, a, "wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    started
}

/// The demo triage, with its classifier pinned by the owner to the mock model:
/// a signed agent may not choose the model itself.
fn mock_triage() -> (Home, crate::store::test_support::TempDir) {
    let (h, mail) = Home::triage();
    let text = std::fs::read_to_string(repo("tests/fixtures/rituals/classify-message.yaml")).unwrap();
    let mocked: String = text
        .lines()
        .map(|l| if l.starts_with("model:") { "model: mock/keyword".to_string() } else { l.to_string() })
        .collect::<Vec<_>>()
        .join("\n");
    let file = h.root.join("classify-message.yaml");
    std::fs::write(&file, mocked).unwrap();
    std::fs::copy(repo("tests/fixtures/rituals/rules.md"), h.root.join("rules.md")).unwrap();
    h.inscribe(&file, true);
    // The parent pins its child at inscription, so inscribe it again.
    h.inscribe(&repo("tests/fixtures/rituals/inbox-triage.yaml"), true);
    let hash = h.core.load_ritual("inbox-triage", None).unwrap().unwrap().1;
    h.call("grant_confirm", json!({"ritual":"inbox-triage","expected_hash":hash})).unwrap();
    (h, mail)
}

fn home() -> Home {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    h
}

#[test]
fn familiar_without_attune_grant_refused() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    for params in [
        json!({"model": "ollama/m"}),
        json!({"model": "ollama/m", "familiar": "owner"}),
    ] {
        let error = signed(&h, &a, "attune.probe", params).unwrap_err();
        assert_eq!(error.exit, 4, "{error:?}");
        assert_eq!(error.message, "familiar `alpha` may not attune provider `ollama`");
    }
    assert_eq!(h.call("list", json!({"scope": "ended"})).unwrap(), json!([]));
}

#[test]
fn signed_invoke_records_familiar() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let started = receipt(&h, &a, json!({}));
    let id = started["summon"].as_str().unwrap();
    assert_eq!(
        h.core.summon_principal_of(id),
        Some(crate::core::principal::PrincipalId::Familiar("alpha".into()))
    );
    let got = signed(&h, &a, "get", json!({"summon": id})).unwrap();
    assert_eq!(got["result"]["total_minor"], 125, "{got}");
}

#[test]
fn b_cannot_get_wait_or_cancel_a_run() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let b = agent(&h, "beta", &["total-receipt"]);
    let id = receipt(&h, &a, json!({}))["summon"].as_str().unwrap().to_string();
    let missing = signed(&h, &b, "get", json!({"summon": "s-missing"})).unwrap_err();
    for (method, params) in [
        ("get", json!({"summon": id})),
        ("wait", json!({"summon": id, "timeout_ms": 100})),
        ("cancel", json!({"summon": id})),
    ] {
        let e = signed(&h, &b, method, params).unwrap_err();
        assert_eq!(e.code, "not_found", "{method}");
        assert_eq!(e.message, missing.message.replace("s-missing", &id), "{method}: same answer as a missing run");
    }
    // The owner still sees it.
    assert!(h.call("get", json!({"summon": id})).is_ok());
}

#[test]
fn petitions_are_scoped_to_owner() {
    let (h, _mail) = mock_triage();
    let a = agent(&h, "alpha", &["inbox-triage", "classify-message"]);
    let b = agent(&h, "beta", &["inbox-triage", "classify-message"]);
    let started = signed(&h, &a, "invoke", json!({"target":"inbox-triage","args":{"count":1,"apply":true}})).unwrap();
    signed(&h, &a, "wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    assert_eq!(h.petitions(), 1);
    let mine = signed(&h, &a, "petitions", json!({"status": "all"})).unwrap();
    assert_eq!(mine.as_array().unwrap().len(), 1, "{mine}");
    assert_eq!(mine[0]["status"], "pending");
    let theirs = signed(&h, &b, "petitions", json!({"status": "all"})).unwrap();
    assert_eq!(theirs, json!([]));
}

#[test]
fn petition_list_names_the_summons_familiar() {
    let (h, _mail) = mock_triage();
    let a = agent(&h, "alpha", &["inbox-triage", "classify-message"]);
    let fam_run = signed(
        &h,
        &a,
        "invoke",
        json!({"target": "inbox-triage", "args": {"count": 1, "apply": true}}),
    )
    .unwrap();
    signed(
        &h,
        &a,
        "wait",
        json!({"summon": fam_run["summon"], "timeout_ms": 10000}),
    )
    .unwrap();

    let owner_run = h.run(json!({"target": "inbox-triage", "args": {"count": 1, "apply": true}}));

    let listed = h.call("petitions", json!({"status": "pending"})).unwrap();
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    let fam_petition = rows
        .iter()
        .find(|p| p["summon"] == fam_run["summon"])
        .expect("familiar run petition");
    assert_eq!(fam_petition["familiar"], "familiar:alpha", "{fam_petition}");
    let owner_petition = rows
        .iter()
        .find(|p| p["summon"] == owner_run["id"])
        .expect("owner run petition");
    assert!(
        owner_petition.as_object().unwrap().contains_key("familiar"),
        "familiar key must be present: {owner_petition}"
    );
    assert_eq!(owner_petition["familiar"], Value::Null, "{owner_petition}");
}

#[test]
fn idempotency_is_per_familiar() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let b = agent(&h, "beta", &["total-receipt"]);
    let one = receipt(&h, &a, json!({"idempotency_key": "job-1"}));
    let again = receipt(&h, &a, json!({"idempotency_key": "job-1"}));
    let other = receipt(&h, &b, json!({"idempotency_key": "job-1"}));
    assert_eq!(one["summon"], again["summon"]);
    assert_ne!(one["summon"], other["summon"]);
}

#[test]
fn unallowed_ritual_is_not_found_everywhere() {
    let h = home();
    h.inscribe(&repo("tests/fixtures/rituals/classify-message.yaml"), false);
    let a = agent(&h, "alpha", &["total-receipt"]);
    let listed = signed(&h, &a, "rituals", json!({})).unwrap();
    let names: Vec<&str> = listed.as_array().unwrap().iter().map(|r| r["ritual"].as_str().unwrap()).collect();
    assert_eq!(names, ["total-receipt"]);
    for (method, params) in [
        ("contract", json!({"name": "classify-message"})),
        ("rehearse", json!({"target": "classify-message"})),
        ("invoke", json!({"target": "classify-message", "args": {"text": "x"}})),
    ] {
        assert_eq!(signed(&h, &a, method, params).unwrap_err().code, "not_found", "{method}");
    }
    let path = repo("tests/fixtures/rituals/total-receipt.yaml");
    let err = signed(&h, &a, "invoke", json!({"target":path})).unwrap_err();
    assert_eq!((err.code.as_str(), err.exit), ("missing_permissions", 4));
}

#[test]
fn new_familiar_sees_no_rituals() {
    let h = home();
    let a = agent(&h, "alpha", &[]);
    assert_eq!(signed(&h, &a, "rituals", json!({})).unwrap(), json!([]));
}

#[test]
fn owner_only_methods_refused() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    for method in ["grant", "grant_confirm", "grant_list", "inscribe", "petition_decide", "familiar_new", "familiar_allow", "peer_add", "assay", "drill", "glean", "job_create", "shutdown", "list", "identity"] {
        let e = signed(&h, &a, method, json!({})).unwrap_err();
        assert_eq!(e.code, "not_authorized", "{method}");
    }
    let operator = h.call("operator_new", json!({"name":"administrator","template":"admin"})).unwrap();
    let admin = Agent { key: crate::keys::load(Path::new(operator["key_file"].as_str().unwrap())).unwrap() };
    for actor in [&a, &admin] {
        for method in ["proposal_list", "proposal_show", "proposal_accept", "proposal_reject"] {
            let e = signed(&h, actor, method, json!({})).unwrap_err();
            assert_eq!(e.code, "not_authorized", "{method}");
        }
    }
}

#[test]
fn signed_only_mode_refuses_new_proposals_without_queuing_them() {
    let h = Home::new("core:\n  owner_channel: key\n");
    let drafter = agent(&h, "drafter", &[]);
    let params = json!({
        "definition": "ritual: draft\nsteps:\n  - {id: trim, operation: data.trim, arguments: {text: sample}}\n"
    });
    signed(&h, &drafter, "compile", params.clone()).unwrap();
    let refused = signed(&h, &drafter, "propose_ritual", params).unwrap_err();
    assert_eq!(refused.code, "not_authorized");
    assert!(refused.message.contains("local proposal review is unavailable in signed-only mode"));
    let rows: i64 = h.core.db.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM ritual_proposals", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn signed_proposals_use_scoped_children_and_hold_the_reviewed_version() {
    let h = Home::new("");
    let leaf = |text: &str| json!({
        "ritual": "leaf",
        "steps": [{"id":"trim", "operation":"data.trim", "arguments":{"text":text}}],
        "return": {"text":"${steps.trim.output}"},
    });
    h.inscribe_def(leaf("first"), false);
    let drafter = agent(&h, "drafter", &["leaf"]);
    let outsider = agent(&h, "outsider", &[]);
    let definition = "ritual: draft\nsteps:\n  - {id: child, ritual: leaf}\n";
    let params = || json!({"definition": definition});
    let compiled = signed(&h, &drafter, "compile", params()).unwrap();
    let proposed = signed(&h, &drafter, "propose_ritual", params()).unwrap();
    assert_eq!(proposed["hash"], compiled["hash"]);
    assert_eq!(proposed.as_object().unwrap().len(), 4);
    let compile_error = signed(&h, &outsider, "compile", params()).unwrap_err();
    let proposal_error = signed(&h, &outsider, "propose_ritual", params()).unwrap_err();
    assert_eq!(proposal_error.message, compile_error.message);
    let id = json!({"id": proposed["id"]});
    let leaf_hash = h.core.load_ritual("leaf", None).unwrap().unwrap().1;
    let shown = h.call("proposal_show", id.clone()).unwrap();
    assert_eq!(shown["submitter"], "familiar:drafter");
    assert_eq!(shown["review"]["children"], json!([{"name":"leaf","version":1,"hash":leaf_hash}]));

    h.inscribe_def(leaf("replacement"), true);
    assert_eq!(signed(&h, &drafter, "propose_ritual", params()).unwrap(), proposed);
    assert_eq!(h.call("proposal_accept", id).unwrap()["hash"], proposed["hash"]);
    let stored = h.call("ritual_read", json!({"name":"draft"})).unwrap();
    assert_eq!(stored["definition"], compiled["definition"]);
    assert_eq!(stored["grants"], json!([]));
    let visible = signed(&h, &drafter, "rituals", json!({})).unwrap();
    assert!(!visible.as_array().unwrap().iter().any(|ritual| ritual["ritual"] == "draft"));
}

#[test]
fn smuggled_caller_ignored() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let id = receipt(&h, &a, json!({"caller": ""}))["summon"].as_str().unwrap().to_string();
    assert_eq!(
        h.core.summon_principal_of(&id),
        Some(crate::core::principal::PrincipalId::Familiar("alpha".into()))
    );
}

#[test]
fn agent_restrictions_apply() {
    let (h, _mail) = Home::triage();
    let a = agent(&h, "alpha", &["inbox-triage"]);
    let e = signed(&h, &a, "invoke", json!({"target":"inbox-triage","model":"mock/keyword","args":{"count":1,"hold":false}})).unwrap_err();
    assert_eq!(e.code, "not_authorized", "user_only input: {}", e.message);
    let e = signed(&h, &a, "invoke", json!({"target":"inbox-triage","record":"/tmp/nope.json"})).unwrap_err();
    assert_eq!(e.code, "not_authorized", "arbitrary host record path: {}", e.message);
}

#[test]
fn refusal_is_generic_and_logged() {
    let h = home();
    let stranger = Agent { key: crate::keys::generate() };
    let e = signed(&h, &stranger, "rituals", json!({})).unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str(), e.exit), ("not_authenticated", crate::envelope::UNBOUND_REFUSAL, 4));
    assert!(h.core.last_refusal().unwrap().contains("unknown"), "{:?}", h.core.last_refusal());
}

#[test]
fn clock_skew_reason_logged() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let e = signed_at(&h, &a, "rituals", json!({}), now_ms() - 300_000, &new_nonce()).unwrap_err();
    assert_eq!(e.code, "not_authenticated");
    assert!(h.core.last_refusal().unwrap().contains("clock skew"), "{:?}", h.core.last_refusal());
}

#[test]
fn replay_after_restart_refused() {
    let h = Home::new("");
    h.call("familiar_new", json!({"name": "alpha"})).unwrap();
    let key = crate::keys::load(&h.core.paths.config.join("familiars/alpha.key")).unwrap();
    let nonce = new_nonce();
    let ts = now_ms();
    h.signed_call_at(&key, "rituals", json!({}), ts, &nonce).unwrap();
    // A restarted core still remembers the nonce.
    let h = h.restart();
    let e = h
        .signed_call_at(&key, "rituals", json!({}), ts, &nonce)
        .unwrap_err();
    assert_eq!(e.code, "not_authenticated");
    assert!(h.core.last_refusal().unwrap().contains("replay"), "{:?}", h.core.last_refusal());
}

#[test]
fn replies_verify_with_core_key() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let nonce = new_nonce();
    let frame = seal_request(&a.key, &h.core.key.public().id(), "rituals", &json!({}), now_ms(), &nonce);
    let reply = h.core.handle_signed(&frame);
    assert!(open_reply(&reply, &crate::keys::generate().public(), &nonce).is_err(), "only the core's key verifies its replies");
    assert!(open_reply(&reply, &h.core.key.public(), &nonce).is_ok());
}

#[test]
fn revoked_familiar_refused_next_request() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    assert!(signed(&h, &a, "rituals", json!({})).is_ok());
    h.call("familiar_revoke", json!({"name": "alpha"})).unwrap();
    assert_eq!(signed(&h, &a, "rituals", json!({})).unwrap_err().code, "not_authenticated");
}

#[test]
fn no_private_key_material_outside_key_files() {
    let (h, _mail) = mock_triage();
    let a = agent(&h, "alpha", &["inbox-triage", "classify-message"]);
    let started = signed(&h, &a, "invoke", json!({"target":"inbox-triage","args":{"count":1,"apply":true}})).unwrap();
    signed(&h, &a, "wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    let _ = signed(&h, &Agent { key: crate::keys::generate() }, "rituals", json!({}));
    let secrets: Vec<String> = ["core.key", "familiars/alpha.key"]
        .iter()
        .map(|f| std::fs::read_to_string(h.core.paths.config.join(f)).unwrap())
        .map(|pem| pem.lines().filter(|l| !l.starts_with("-----")).collect())
        .collect();
    let mut stack = vec![h.root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.extension().is_some_and(|e| e == "key") {
                continue;
            }
            let bytes = std::fs::read(&p).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("PRIVATE KEY"), "{}", p.display());
            for s in &secrets {
                assert!(!text.contains(s.as_str()), "secret key material in {}", p.display());
            }
        }
    }
}

#[test]
fn run_records_show_the_familiar() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let id = receipt(&h, &a, json!({}))["summon"].as_str().unwrap().to_string();
    assert_eq!(h.call("get", json!({"summon": id})).unwrap()["familiar"], "familiar:alpha");
    let ended = h.call("list", json!({"scope": "ended"})).unwrap();
    assert_eq!(ended[0]["familiar"], "familiar:alpha", "{ended}");
}

// ------------------------------------------------------ final-review fixes

#[test]
fn signed_caller_cannot_choose_model_settings_or_version() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let args = json!({"text": "{\"amounts_minor\":[1]}"});
    for (method, extra) in [
        ("invoke", json!({"model": "ollama/elsewhere"})),
        ("invoke", json!({"settings": {"temperature": 1}})),
        ("invoke", json!({"version": 1})),
        ("invoke", json!({"record": "/tmp/x.json"})),
        ("rehearse", json!({"model": "ollama/elsewhere"})),
    ] {
        let mut p = json!({"target": "total-receipt", "args": args});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        let e = signed(&h, &a, method, p).unwrap_err();
        assert_eq!(e.code, "not_authorized", "{method} {extra}: {}", e.message);
    }
    // What an agent may send still works, including the cwd MCP adds.
    let ok = signed(&h, &a, "invoke", json!({"target": "total-receipt", "args": args, "cwd": "/home/someone",
        "expected_hash": null, "idempotency_key": "k", "limits": {"requests": 0}}));
    assert!(ok.is_ok(), "{ok:?}");
}

#[test]
fn signed_wait_longer_than_300s_refused() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let id = receipt(&h, &a, json!({}))["summon"].clone();
    let e = signed(&h, &a, "wait", json!({"summon": id, "timeout_ms": 300_001})).unwrap_err();
    assert_eq!(e.code, "invalid_input", "{}", e.message);
    assert!(signed(&h, &a, "wait", json!({"summon": id, "timeout_ms": 300_000})).is_ok());
}

#[test]
fn refusal_log_names_the_claimed_key() {
    let h = home();
    let stranger = Agent { key: crate::keys::generate() };
    let _ = signed(&h, &stranger, "rituals", json!({}));
    let id = stranger.key.public().id();
    let logged = h.core.last_refusal().unwrap();
    assert!(logged.contains(&format!("claimed key {}", &id[..16])), "{logged}");
}

#[test]
fn signed_fence_list_isolates_familiars() {
    let h = home();
    let alpha = agent(&h, "alpha", &["total-receipt"]);
    let beta = agent(&h, "beta", &["total-receipt"]);
    let a_id = receipt(&h, &alpha, json!({}))["summon"].as_str().unwrap().to_string();
    let b_id = receipt(&h, &beta, json!({}))["summon"].as_str().unwrap().to_string();
    let own_id = h
        .call("invoke", json!({"target": "total-receipt", "args": {"text": "{\"amounts_minor\":[1]}"}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();

    for (sid, step) in [(&a_id, "s-a"), (&b_id, "s-b"), (&own_id, "s-own")] {
        let _ = h.core.fence_acquire(sid, step, "file.write", "write", &json!({"path": "x"})).unwrap();
    }

    let alpha_fences = signed(&h, &alpha, "fence_list", json!({})).unwrap();
    let alpha_arr = alpha_fences.as_array().unwrap();
    assert_eq!(alpha_arr.len(), 1, "{alpha_fences}");
    assert_eq!(alpha_arr[0]["summon"], a_id);

    let alpha_cross = signed(&h, &alpha, "fence_list", json!({"summon": b_id})).unwrap();
    assert_eq!(alpha_cross.as_array().unwrap().len(), 0, "{alpha_cross}");
}

/// `guarded` (allowed) echoes a user-only input; `hidden` (not allowed)
/// returns a secret, and is fit to be a touchstone for `guarded`.
fn drill_home() -> (Home, Agent) {
    let h = home();
    h.inscribe_def(
        json!({"ritual": "guarded",
               "inputs": {"scope": {"type": "string", "default": "public", "user_only": true}},
               "steps": [{"id": "s", "operation": "data.trim", "arguments": {"text": "${inputs.scope}"}}],
               "reagents": {"data": {"select": ["trim"]}},
               "return": {"scope": "${steps.s.output}"}}),
        false,
    );
    h.inscribe_def(
        json!({"ritual": "hidden",
               "inputs": {"scope": {"type": "string"}},
               "steps": [{"id": "s", "operation": "data.trim", "arguments": {"text": "owner-secret-42"}}],
               "reagents": {"data": {"select": ["trim"]}},
               "return": {"scope": "${steps.s.output}"}}),
        false,
    );
    let a = agent(&h, "alpha", &["guarded"]);
    (h, a)
}

fn drill_case(inputs: Value) -> Value {
    json!({"drill": "d", "ritual": "guarded",
           "cases": [{"id": "c1", "inputs": inputs, "expect": {"outcome": "returned"}}]})
}

#[test]
fn a_familiar_drill_is_its_own_run_and_keeps_user_only_inputs() {
    let (h, a) = drill_home();
    let e = signed(&h, &a, "drill_inline", json!({"ritual": "guarded", "cases": drill_case(json!({"scope": "private"}))}));
    let msg = format!("{e:?}");
    assert!(msg.contains("only the user can change"), "{msg}");
    let ok = signed(&h, &a, "drill_inline", json!({"ritual": "guarded", "cases": drill_case(json!({}))})).unwrap();
    assert_eq!(ok["passed"], 1, "{ok}");
    // The drill's run is the familiar's, not the owner's.
    let owner: Option<String> = h.core.db.lock().unwrap()
        .query_row("SELECT familiar FROM summons ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(owner.as_deref(), Some("familiar:alpha"));
}

#[test]
fn a_familiar_drill_cannot_pick_a_version_or_a_hidden_touchstone() {
    let (h, a) = drill_home();
    let e = signed(&h, &a, "drill_inline", json!({"ritual": "guarded", "version": 1, "cases": drill_case(json!({}))})).unwrap_err();
    assert_eq!(e.code, "not_authorized", "{}", e.message);
    let mut cases = drill_case(json!({}));
    cases["touchstone"] = json!("hidden");
    cases["cases"][0]["expect"] = json!({"outcome": "returned"});
    let e = signed(&h, &a, "drill_inline", json!({"ritual": "guarded", "cases": cases})).unwrap_err();
    assert_eq!(e.code, "not_found", "{}", e.message);
    assert!(!e.message.contains("owner-secret"), "{}", e.message);
}

#[test]
fn a_familiar_drills_a_draft_that_calls_only_its_allowed_rituals() {
    let (h, a) = drill_home();
    let draft = |child: &str| {
        json!({"ritual": "wrapper",
               "steps": [{"id": "c", "ritual": child}],
               "return": {"scope": "${steps.c.output.scope}"}})
        .to_string()
    };
    let cases = json!({"drill": "d", "ritual": "wrapper",
        "cases": [{"id": "c1", "inputs": {}, "expect": {"outcome": "returned", "result": {"scope": "public"}}}]});
    let ok = signed(&h, &a, "drill_draft", json!({"definition": draft("guarded"), "cases": cases})).unwrap();
    assert_eq!(ok["passed"], 1, "{ok}");
    let owner: Option<String> = h.core.db.lock().unwrap()
        .query_row("SELECT familiar FROM summons WHERE ritual='wrapper' ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(owner.as_deref(), Some("familiar:alpha"));
    // A ritual the familiar may not run is as absent from a draft as anywhere.
    let e = signed(&h, &a, "drill_draft", json!({"definition": draft("hidden"), "cases": cases})).unwrap_err();
    assert!(!format!("{e:?}").contains("owner-secret"), "{e:?}");
    assert!(e.message.contains("hidden"), "{}", e.message);
    assert!(h.call("contract", json!({"name": "wrapper"})).is_err(), "a draft drill saves nothing");
}

#[test]
fn a_familiar_compile_sees_only_its_allowed_rituals() {
    let (h, a) = drill_home();
    let calling = |name: &str| {
        json!({"definition": {"ritual": "probe",
            "steps": [{"id": "x", "ritual": name, "arguments": {"scope": "a"}}],
            "return": {"v": "${steps.x.output}"}}})
    };
    let hidden = signed(&h, &a, "compile", calling("hidden")).unwrap_err();
    let missing = signed(&h, &a, "compile", calling("nosuch")).unwrap_err();
    assert_eq!(
        hidden.message.replace("hidden", "NAME"),
        missing.message.replace("nosuch", "NAME"),
        "a hidden ritual answers like a missing one"
    );
    // The owner still compiles against the whole grimoire.
    assert!(h.call("compile", calling("hidden")).is_ok());
}

#[test]
fn a_refusal_never_claims_to_answer_an_unverified_request() {
    // A replayed copy of a frame that ran is refused. The refusal must not be
    // bound to that frame's nonce, or anyone on the path could hand the
    // sender an authentic "not authenticated" for a request that ran.
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let nonce = new_nonce();
    let frame = seal_request(&a.key, &h.core.key.public().id(), "rituals", &json!({}), now_ms(), &nonce);
    assert!(open_reply(&h.core.handle_signed(&frame), &h.core.key.public(), &nonce).unwrap().is_ok());
    let refusal = h.core.handle_signed(&frame);
    let payload: Value = serde_json::from_slice(
        &base64::Engine::decode(&base64::engine::general_purpose::STANDARD, refusal["signed"]["payload"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_ne!(payload["in_reply_to"], json!(nonce), "{payload}");
    let e = open_reply(&refusal, &h.core.key.public(), &nonce).unwrap().unwrap_err();
    assert_eq!(e.code, "not_authenticated");
    assert!(e.message.contains("cannot say"), "{}", e.message);
}

#[test]
fn named_cassettes_belong_to_their_caller() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let b = agent(&h, "beta", &["total-receipt"]);
    receipt(&h, &a, json!({"cassette_record": "mine"}));
    // Another familiar can neither replay nor overwrite it.
    let p = json!({"target":"total-receipt","args":{"text":"{\"amounts_minor\":[9]}"},"cassette_replay":"mine","strict":true});
    assert_eq!(signed(&h, &b, "invoke", p).unwrap_err().exit, 3, "beta replayed alpha's cassette");
    receipt(&h, &b, json!({"cassette_record": "mine", "args": {"text": "{\"amounts_minor\":[9]}"}}));
    let started = signed(&h, &a, "invoke", json!({"target":"total-receipt","args":{"text":"{\"amounts_minor\":[100,25]}"},"cassette_replay":"mine","strict":true})).unwrap();
    let done = signed(&h, &a, "wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    assert_eq!(done["result"]["total_minor"], 125, "{done}");
    // The owner's names are the owner's.
    assert!(h.call("invoke", json!({"target":"total-receipt","args":{"text":"{\"amounts_minor\":[1]}"},"cassette_replay":"mine"})).is_err());
}

#[test]
fn data_bytes_ceiling_is_owner_config_only() {
    // 1. A ritual cannot declare a data_bytes/bytes ceiling in `mana:`.
    let bad_ritual = "\
language_version: 1
ritual: try-raise
reagents: {data: {select: [join]}}
mana: {requests: 0, data_bytes: 4194304}
steps:
  - id: big_join
    operation: data.join
    arguments: {values: ['a', 'b'], separator: ''}
return: {out: '${steps.big_join.output}'}
";
    let h_low = Home::new("limits: {data_bytes: 65536}\n");
    let err = h_low.call("compile", json!({"definition": bad_ritual})).unwrap_err();
    assert_eq!(err.code, "invalid_input", "{err:?}");

    // 2. A ritual that exceeds the owner's 64 KiB cap fails `invalid` naming
    //    the step, actual size, ceiling, and both fixes.
    let ritual = "\
language_version: 1
ritual: big-data
inputs: {chunk: {type: string}}
reagents: {data: {select: [join]}}
mana: {requests: 0}
steps:
  - id: big_join
    operation: data.join
    arguments: {values: ['${inputs.chunk}', '${inputs.chunk}'], separator: ''}
return: {out: '${steps.big_join.output}'}
";
    let path_low = h_low.core.paths.config.join("big-data.yaml");
    std::fs::write(&path_low, ritual).unwrap();
    h_low.call("inscribe", json!({"path": path_low.to_str().unwrap()})).unwrap();
    let a = agent(&h_low, "alpha", &["big-data"]);
    // 3. A familiar / MCP caller cannot pass `limits.data_bytes` or `data_bytes` on invoke.
    for (extra, expected_code) in [
        (json!({"limits": {"data_bytes": 4194304}}), "invalid_input"),
        (json!({"data_bytes": 4194304}), "not_authorized"),
    ] {
        let mut p = json!({"target": "big-data", "args": {"chunk": "x"}});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let err = signed(&h_low, &a, "invoke", p).unwrap_err();
        assert_eq!(err.code, expected_code, "{err:?}");
    }
    // Run over the 64 KiB cap as familiar.
    let chunk = "a".repeat(40_000);
    let started = signed(&h_low, &a, "invoke", json!({"target": "big-data", "args": {"chunk": chunk}})).unwrap();
    let done = signed(&h_low, &a, "wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    assert_eq!(done["outcome"], "invalid", "{done}");
    let msg = done["error"].as_str().unwrap_or("");
    assert!(msg.contains("step big_join"), "{msg}");
    assert!(msg.contains("80033"), "{msg}");
    assert!(msg.contains("65536"), "{msg}");
    assert!(msg.contains("return less"), "{msg}");
    assert!(msg.contains("limits.data_bytes"), "{msg}");

    // 4. Raising limits.data_bytes in owner config lets the exact same ritual succeed.
    let h_high = Home::new("limits: {data_bytes: 262144}\n");
    let path_high = h_high.core.paths.config.join("big-data.yaml");
    std::fs::write(&path_high, ritual).unwrap();
    h_high.call("inscribe", json!({"path": path_high.to_str().unwrap()})).unwrap();
    let started = h_high.call("invoke", json!({"target": "big-data", "args": {"chunk": chunk}})).unwrap();
    let done = h_high.call("wait", json!({"summon": started["summon"], "timeout_ms": 10000})).unwrap();
    assert_eq!(done["outcome"], "returned", "{done}");
    assert_eq!(done["result"]["out"].as_str().unwrap().len(), 80_000);
}

#[test]
fn run_id_prefix_respects_caller_boundary_and_refuses_ambiguity() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let b = agent(&h, "beta", &["total-receipt"]);
    let id_a = receipt(&h, &a, json!({}))["summon"].as_str().unwrap().to_string();
    let id_b = receipt(&h, &b, json!({}))["summon"].as_str().unwrap().to_string();
    let owner_started = h.call("invoke", json!({"target":"total-receipt","args":{"text":"{\"amounts_minor\":[1]}"}})).unwrap();
    let id_owner = owner_started["summon"].as_str().unwrap().to_string();
    h.call("wait", json!({"summon": id_owner, "timeout_ms": 10000})).unwrap();

    // Unique 8-hex prefix works with and without `s-` for its owner and for the core owner.
    let pref_with_s = &id_a[..10];
    let pref_no_s = &id_a[2..10];
    assert_eq!(signed(&h, &a, "get", json!({"summon": pref_with_s})).unwrap()["id"], id_a);
    assert_eq!(signed(&h, &a, "get", json!({"summon": pref_no_s})).unwrap()["id"], id_a);
    assert_eq!(signed(&h, &a, "wait", json!({"summon": pref_no_s, "timeout_ms": 1000})).unwrap()["id"], id_a);
    assert!(signed(&h, &a, "events", json!({"summon": pref_with_s})).unwrap().is_array());
    assert_eq!(h.call("get", json!({"summon": pref_with_s})).unwrap()["id"], id_a);
    assert_eq!(h.call("get", json!({"summon": pref_no_s})).unwrap()["id"], id_a);

    // Fewer than 8 hex characters is refused as not_found.
    let too_short = &id_a[..9];
    assert_eq!(h.call("get", json!({"summon": too_short})).unwrap_err().code, "not_found");

    // Threat: an agent caller cannot resolve another caller's or the owner's run by prefix.
    let missing = signed(&h, &b, "get", json!({"summon": "dead0000"})).unwrap_err();
    for target_prefix in [pref_with_s, pref_no_s, &id_owner[..10], &id_owner[2..10]] {
        let e = signed(&h, &b, "get", json!({"summon": target_prefix})).unwrap_err();
        assert_eq!(e.code, missing.code);
        assert_eq!(e.exit, missing.exit);
        assert_eq!(e.message.replace(target_prefix, "X"), missing.message.replace("dead0000", "X"));
    }
    // Prefix on fence_list / petitions for another caller returns [] without leaking.
    assert_eq!(signed(&h, &b, "fence_list", json!({"summon": pref_no_s})).unwrap(), json!([]));
    assert_eq!(signed(&h, &b, "petitions", json!({"summon": pref_no_s})).unwrap(), json!([]));

    // Threat: ambiguous prefix refuses and lists candidates, never guesses.
    // Insert two runs for alpha sharing `deadbeef`, and one each for alpha/beta sharing `cafebabe`.
    {
        let db = h.core.db.lock().unwrap();
        for (sid, fam) in [
            ("s-deadbeef000000000000000000000001", "familiar:alpha"),
            ("s-deadbeef000000000000000000000002", "familiar:alpha"),
            ("s-cafebabe000000000000000000000001", "familiar:alpha"),
            ("s-cafebabe000000000000000000000002", "familiar:beta"),
        ] {
            db.execute(
                "INSERT INTO summons (id, ritual, version, hash, model, status, outcome, started, ended, done, total, requests, tokens, inputs, essence, familiar)
                 VALUES (?1, 'total-receipt', 1, 'h', 'mock/keyword', 'ended', 'returned', 1, 2, 1, 1, 0, 0, '{}', '{}', ?2)",
                rusqlite::params![sid, fam],
            ).unwrap();
        }
    }
    // Alpha sees both `deadbeef` runs -> refused as ambiguous with candidates listed.
    let amb = signed(&h, &a, "get", json!({"summon": "deadbeef"})).unwrap_err();
    assert_eq!(amb.code, "invalid_input", "{amb:?}");
    assert!(amb.message.contains("s-deadbeef000000000000000000000001"), "{}", amb.message);
    assert!(amb.message.contains("s-deadbeef000000000000000000000002"), "{}", amb.message);
    // Beta sees NEITHER `deadbeef` run -> gets not_found, NOT ambiguous (no candidate leak!).
    let hidden = signed(&h, &b, "get", json!({"summon": "deadbeef"})).unwrap_err();
    assert_eq!(hidden.code, "not_found", "{hidden:?}");
    assert!(!hidden.message.contains("00000001"), "{}", hidden.message);
    // Same for fence_list: beta does not get an ambiguity error for alpha's runs.
    assert_eq!(signed(&h, &b, "fence_list", json!({"summon": "deadbeef"})).unwrap(), json!([]));
    // `cafebabe`: owner sees both -> ambiguous; alpha sees only its own; beta sees only its own.
    let owner_amb = h.call("get", json!({"summon": "s-cafebabe"})).unwrap_err();
    assert_eq!(owner_amb.code, "invalid_input", "{owner_amb:?}");
    assert!(owner_amb.message.contains("s-cafebabe000000000000000000000001"));
    assert!(owner_amb.message.contains("s-cafebabe000000000000000000000002"));
    assert_eq!(
        signed(&h, &a, "get", json!({"summon": "cafebabe"})).unwrap()["id"],
        "s-cafebabe000000000000000000000001"
    );
    assert_eq!(
        signed(&h, &b, "get", json!({"summon": "cafebabe"})).unwrap()["id"],
        "s-cafebabe000000000000000000000002"
    );
    // Sanity check: id_b still resolves by its own prefix for beta.
    assert_eq!(signed(&h, &b, "get", json!({"summon": &id_b[..10]})).unwrap()["id"], id_b);
}

#[test]
fn restricted_caller_suggestions_never_leak_foreign_summons_or_rituals() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    let b = agent(&h, "beta", &["total-receipt"]);

    // Seed owner, alpha (root + child), and beta summons directly in storage.
    let owner_id = "s-11111111000000000000000000000001";
    let alpha_root = "s-22222222000000000000000000000001";
    let alpha_child = "s-22222222aaaaaaaaaaaaaaaaaaaa0008";
    let beta_root = "s-33333333000000000000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        for (sid, parent, fam) in [
            (owner_id, None, None),
            (alpha_root, None, Some("familiar:alpha")),
            (alpha_child, Some(alpha_root), None),
            (beta_root, None, Some("familiar:beta")),
        ] {
            db.execute(
                "INSERT INTO summons (id, parent, ritual, version, hash, model, status, outcome, started, ended, done, total, requests, tokens, inputs, essence, familiar)
                 VALUES (?1, ?2, 'total-receipt', 1, 'h', 'mock/keyword', 'ended', 'returned', 1, 2, 1, 1, 0, 0, '{}', '{}', ?3)",
                rusqlite::params![sid, parent, fam],
            )
            .unwrap();
        }
    }

    // Signed familiar gets suggestions for its own root and child summons.
    let own_root_err = signed(&h, &a, "get", json!({"summon": "s-22222222000000000000000000000002"})).unwrap_err();
    assert_eq!(own_root_err.code, "not_found");
    assert!(own_root_err.message.contains("did you mean `s-22222222000000000000000000000001`?"), "{own_root_err:?}");

    let own_child_err = signed(&h, &a, "get", json!({"summon": "s-22222222aaaaaaaaaaaaaaaaaaaa0009"})).unwrap_err();
    assert_eq!(own_child_err.code, "not_found");
    assert!(own_child_err.message.contains("did you mean `s-22222222aaaaaaaaaaaaaaaaaaaa0008`?"), "{own_child_err:?}");

    // Signed familiar NEVER gets another familiar's or the owner's summon as a suggestion.
    let foreign_beta = signed(&h, &a, "get", json!({"summon": "s-33333333000000000000000000000002"})).unwrap_err();
    assert_eq!(foreign_beta.code, "not_found");
    assert!(!foreign_beta.message.contains("did you mean"), "{foreign_beta:?}");
    assert!(!foreign_beta.message.contains(beta_root), "{foreign_beta:?}");

    let foreign_owner = signed(&h, &a, "get", json!({"summon": "s-11111111000000000000000000000002"})).unwrap_err();
    assert_eq!(foreign_owner.code, "not_found");
    assert!(!foreign_owner.message.contains("did you mean"), "{foreign_owner:?}");
    assert!(!foreign_owner.message.contains(owner_id), "{foreign_owner:?}");

    // Beta also cannot see alpha's child summon.
    let beta_sees_alpha = signed(&h, &b, "get", json!({"summon": "s-22222222aaaaaaaaaaaaaaaaaaaa0009"})).unwrap_err();
    assert_eq!(beta_sees_alpha.code, "not_found");
    assert!(!beta_sees_alpha.message.contains("did you mean"), "{beta_sees_alpha:?}");

    // Unrestricted local owner still gets summon suggestions.
    let owner_err = h.call("get", json!({"summon": "s-11111111000000000000000000000002"})).unwrap_err();
    assert_eq!(owner_err.code, "not_found");
    assert!(owner_err.message.contains(&format!("did you mean `{owner_id}`?")), "{owner_err:?}");

    // Agent branch in drill_inline_as never leaks saved ritual names.
    let agent_drill = h
        .core
        .drill_inline_as(
            json!({"ritual": "total-receip", "cases": {"drill": "d", "ritual": "total-receip", "cases": []}}),
            Some("familiar:alpha"),
        )
        .err()
        .unwrap();
    assert_eq!(agent_drill.code, "not_found");
    assert!(!agent_drill.message.contains("did you mean"), "{agent_drill:?}");
    assert!(!agent_drill.message.contains("total-receipt"), "{agent_drill:?}");

    // Named-caller path in resolve never leaks saved ritual names (with or without version).
    {
        let _p = crate::core::principal::PrincipalGuard::enter(
            crate::core::principal::PrincipalId::Familiar("alpha".into()),
        );
        for version in [None, Some(2)] {
            let spec = crate::core::Spec {
                target: "total-receip".into(),
                version,
                cwd: h.core.paths.config.display().to_string(),
                caller: "familiar:alpha".into(),
                ..Default::default()
            };
            let err = h.core.resolve(&spec).err().unwrap();
            assert_eq!(err.code, "not_found");
            assert!(!err.message.contains("did you mean"), "{err:?}");
            assert!(!err.message.contains("total-receipt"), "{err:?}");
        }
    }

    // Unrestricted owner path in resolve suggests on missing ritual (even with version),
    // and reports missing version only when the ritual actually exists.
    let _p = crate::core::principal::PrincipalGuard::enter(
        crate::core::principal::PrincipalId::Owner,
    );
    for version in [None, Some(2)] {
        let spec = crate::core::Spec {
            target: "total-receip".into(),
            version,
            cwd: h.core.paths.config.display().to_string(),
            ..Default::default()
        };
        let err = h.core.resolve(&spec).err().unwrap();
        assert_eq!(err.code, "not_found");
        assert!(err.message.contains("did you mean `total-receipt`?"), "{err:?}");
    }
    let bad_ver = h
        .core
        .resolve(&crate::core::Spec {
            target: "total-receipt".into(),
            version: Some(99),
            cwd: h.core.paths.config.display().to_string(),
            ..Default::default()
        })
        .err()
        .unwrap();
    assert_eq!(bad_ver.code, "not_found");
    assert_eq!(bad_ver.message, "ritual `total-receipt` has no version 99");
}

#[test]
fn r25_0002_dispatch_as_rejects_unlisted_rpc_methods() {
    let h = home();
    let _a = agent(&h, "alpha", &["total-receipt"]);
    for method in ["grant", "audit_list", "inscribe", "totally_unlisted_method"] {
        let err = h
            .core
            .dispatch_as("familiar:alpha", method, json!({}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "method `{method}` must be refused: {err:?}");
        assert!(
            err.message.contains("not available to signed familiars"),
            "unexpected error for `{method}`: {err:?}"
        );
    }
}

#[test]
fn r25_0002_nonce_seen_enforces_cap_and_saturating_expiry() {
    let h = home();
    let now = 1_000_000;
    assert!(!h.core.nonce_seen_with_cap("k1", "n1", now, 2));
    assert!(!h.core.nonce_seen_with_cap("k1", "n2", now, 2));
    // At cap: distinct nonce must be rejected fail-closed.
    assert!(h.core.nonce_seen_with_cap("k1", "n3", now, 2));
    // Extreme timestamp must not overflow.
    assert!(!h.core.nonce_seen_with_cap("k1", "n-max", i64::MAX, 10));
}

#[test]
fn r25_0002_refused_rate_limits_audit_flood() {
    let h = home();
    let stranger = Agent { key: crate::keys::generate() };
    let total = (crate::core::signed::REFUSAL_AUDIT_BURST as usize) + 25;
    for _ in 0..total {
        let _ = signed(&h, &stranger, "rituals", json!({}));
    }
    let rows = h
        .call("audit_list", json!({"action": "auth.refused", "limit": 200}))
        .unwrap();
    let count = rows.as_array().unwrap().len();
    assert_eq!(
        count,
        crate::core::signed::REFUSAL_AUDIT_BURST as usize,
        "unauthenticated refusal audit rows must be rate-limited"
    );
}

#[test]
fn r25_0002_refused_sanitizes_ansi_and_bidi_in_claimed_key() {
    let h = home();
    let bad_frame = json!({
        "signed": {
            "v": 1,
            "key": "\x1b[31m\u{202E}evilkey1234567890",
            "aud": h.core.key.public().id(),
            "nonce": "n1",
            "ts": crate::util::now_ms(),
            "method": "rituals",
            "params": {},
        },
        "sig": "invalid"
    });
    let _ = h.core.handle_signed(&bad_frame);
    let logged = h.core.last_refusal().unwrap();
    assert!(!logged.contains('\x1b'), "ANSI ESC leaked: {logged:?}");
    assert!(!logged.contains('\u{202E}'), "BiDi override leaked: {logged:?}");
    assert!(logged.contains("evilkey123456789"), "printable key chars should remain: {logged:?}");
}

#[test]
fn r25_0002_handle_signed_rejects_conflicting_key_roles() {
    let h = home();
    let a = agent(&h, "alpha", &["total-receipt"]);
    // Also register the same key as a ward so it holds conflicting roles (familiar + ward).
    h.core.db.lock().unwrap().execute(
        "INSERT INTO wards (name, key, key_id, created) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params!["w-conflict", a.key.public().text(), a.key.public().id(), 1i64],
    ).unwrap();
    let res = signed(&h, &a, "rituals", json!({}));
    assert!(res.is_err(), "conflicting key roles must be refused");
    let logged = h.core.last_refusal().unwrap();
    assert!(
        logged.contains("conflicting key roles"),
        "expected conflicting key roles refusal, got: {logged:?}"
    );
}

#[test]
fn p1_one_key_at_its_nonce_cap_does_not_lock_out_other_keys() {
    let h = home();
    let alpha = agent(&h, "alpha", &["total-receipt"]);
    let beta = agent(&h, "beta", &["total-receipt"]);
    // Fill alpha's live nonces to the cap, as ~280 frames a second would.
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        {
            let mut ins = tx
                .prepare("INSERT INTO nonces (key_id, nonce, expires) VALUES (?1, ?2, ?3)")
                .unwrap();
            for n in 0..super::signed::MAX_ACTIVE_NONCES {
                ins.execute(params![alpha.key.public().id(), format!("flood-{n}"), i64::MAX]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    // As after a restart: the core recounts its live nonces per key.
    h.core.reload_nonce_counts(now_ms());
    // The flooding key is refused fail-closed ...
    assert!(signed(&h, &alpha, "rituals", json!({})).is_err(), "alpha is at its own cap");
    // ... but another key's real signed request still goes through.
    let listed = signed(&h, &beta, "rituals", json!({}))
        .expect("one key exhausting its nonce cap must not block another key");
    assert!(listed.to_string().contains("total-receipt"), "{listed}");
    // A replayed nonce is still refused for beta.
    let (now, once) = (now_ms(), new_nonce());
    signed_at(&h, &beta, "rituals", json!({}), now, &once).unwrap();
    assert!(signed_at(&h, &beta, "rituals", json!({}), now, &once).is_err());
}

#[test]
fn p1_a_key_at_its_nonce_cap_does_not_slow_another_keys_requests() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let h = home();
    let alpha = agent(&h, "alpha", &["total-receipt"]);
    let beta = agent(&h, "beta", &["total-receipt"]);
    // beta's signed pings completed in `span`, with `flood` threads sending
    // alpha's refused frames the whole time.
    let pings = |flood: usize, span: Duration| -> usize {
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..flood {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = h.signed_call(&alpha.key, "ping", json!({}));
                    }
                });
            }
            let start = Instant::now();
            let mut done = 0;
            while start.elapsed() < span {
                signed(&h, &beta, "ping", json!({})).expect("beta's ping");
                done += 1;
            }
            stop.store(true, Ordering::Relaxed);
            done
        })
    };
    let span = Duration::from_millis(1500);
    // Baseline with the same number of busy threads, before alpha is capped
    // (its frames are accepted then), so CPU contention is alike.
    let baseline = pings(2, span);
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        {
            let mut ins = tx
                .prepare("INSERT INTO nonces (key_id, nonce, expires) VALUES (?1, ?2, ?3)")
                .unwrap();
            for n in 0..super::signed::MAX_ACTIVE_NONCES {
                ins.execute(params![alpha.key.public().id(), format!("flood-{n}"), i64::MAX]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    h.core.reload_nonce_counts(now_ms());
    assert!(signed(&h, &alpha, "ping", json!({})).is_err(), "alpha is at its cap");
    let flooded = pings(2, span);
    eprintln!("beta pings: baseline {baseline}, with alpha capped and flooding {flooded}");
    // Before the fix each refused frame swept and counted the table under
    // the database lock, and beta kept about 1-2% of its throughput.
    assert!(
        flooded * 2 >= baseline,
        "a key at its nonce cap slowed another key: {flooded} pings flooded vs {baseline} baseline"
    );
}
