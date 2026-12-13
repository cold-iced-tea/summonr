//! Pacts: storage, anchoring, transport, agreement, calls, holds, delivery
//! and acceptance between two cores.
use super::pacts::{append_own, store_received, StoreOutcome};
use super::test_home::{grant_pat, make_charter, scope, Home, OrgFixture};
use super::*;
use crate::pact::{self, Kind, Signed};

/// A pact row on `h` between `h`'s core (as caller) and `other` (callee),
/// stored directly, with the offer signed by `h`.
pub(super) fn seeded(h: &Home, other: &crate::keys::Keypair) -> (pact::Terms, String) {
    let yaml = format!(
        "pact: p\ncaller: {}\ncallee: {}\nritual: {{name: r, hash: {}}}\nceilings: {{deadline: 1h}}\nexpires: 2099-01-01\n",
        h.core.key.public().text(),
        other.public().text(),
        "a".repeat(64)
    );
    let t = pact::parse_terms(&yaml).unwrap();
    let id = pact::pact_id(&t);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created) VALUES (?1, 'p', 'b', 'caller', ?2, 'offered', 0)",
            params![id, pact::terms_bytes(&t)],
        )
        .unwrap();
    (t, id)
}

fn own(h: &Home, id: &str, kind: Kind, data: Value) -> Signed {
    let mut db = h.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    let s = append_own(&tx, &h.core.key, id, kind, None, data).unwrap();
    tx.commit().unwrap();
    s
}

fn received(h: &Home, id: &str, s: &Signed, by: &crate::keys::PublicKey) -> Result<StoreOutcome, RpcErr> {
    let mut db = h.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    let out = store_received(&tx, id, s, by);
    tx.commit().unwrap();
    out
}

fn count(h: &Home, sql: &str) -> i64 {
    h.core.db.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn own_entry_writes_epitaph_same_tx() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (t, id) = seeded(&h, &other);
    own(&h, &id, Kind::Offer, serde_json::to_value(&t).unwrap());
    assert_eq!(count(&h, "SELECT COUNT(*) FROM pact_entries"), 1);
    assert_eq!(count(&h, "SELECT COUNT(*) FROM epitaphs WHERE run LIKE 'pact:%'"), 1);
}

#[test]
fn pact_epitaph_has_no_content() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (_, id) = seeded(&h, &other);
    // Only the offer is a valid first entry; its content is the marker here.
    let marker = "unique-marker-7f3c";
    let mut db = h.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    append_own(&tx, &h.core.key, &id, Kind::Offer, None, json!({"note": marker})).unwrap();
    tx.commit().unwrap();
    let (link, body): (String, String) = db.query_row("SELECT link, body FROM epitaphs WHERE run LIKE 'pact:%'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert!(!link.contains(marker) && !body.contains(marker), "{body}");
    let b: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(b["kind"], "pact");
    assert_eq!(b["n"], 1);
}

#[test]
fn chain_verify_rechecks_pact_epitaphs() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (t, id) = seeded(&h, &other);
    own(&h, &id, Kind::Offer, serde_json::to_value(&t).unwrap());
    let ok = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(ok["ok"], true, "{ok}");
    h.core.db.lock().unwrap().execute("UPDATE pact_entries SET bytes = replace(bytes, '\"n\":1', '\"n\":1 ')", []).unwrap();
    let bad = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(bad["ok"], false, "{bad}");
    assert_eq!(bad["problem"]["seq"], 1);
}

#[test]
fn duplicate_received_is_idempotent() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (t, id) = seeded(&h, &other);
    let offer = pact::seal_entry(&other, &id, 1, crate::epitaph::ZEROS, Kind::Offer, None, 1, serde_json::to_value(&t).unwrap());
    assert!(matches!(received(&h, &id, &offer, &other.public()).unwrap(), StoreOutcome::Stored));
    assert!(matches!(received(&h, &id, &offer, &other.public()).unwrap(), StoreOutcome::Duplicate));
    assert_eq!(count(&h, "SELECT COUNT(*) FROM pact_entries"), 1);
}

#[test]
fn stale_received_reports_head() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (t, id) = seeded(&h, &other);
    let offer = own(&h, &id, Kind::Offer, serde_json::to_value(&t).unwrap());
    let agree = pact::seal_entry(&other, &id, 2, &offer.hash, Kind::Agree, None, 2, json!({}));
    received(&h, &id, &agree, &other.public()).unwrap();
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        append_own(&tx, &h.core.key, &id, Kind::Call, Some(1), json!({"inputs": {}})).unwrap();
        tx.commit().unwrap();
    }
    // The other side signs on top of the agree while this side's call is
    // already there: a different signer, so stale, not a fork.
    let late = pact::seal_entry(&other, &id, 3, &agree.hash, Kind::Deliver, Some(1), 3, json!({}));
    match received(&h, &id, &late, &other.public()) {
        Ok(StoreOutcome::Stale { head }) => assert_eq!(head, 3),
        other => panic!("{:?}", other.map(|_| ())),
    }
}

#[test]
fn fork_received_freezes_and_keeps_both() {
    let h = Home::new("");
    let other = crate::keys::generate();
    let (t, id) = seeded(&h, &other);
    let offer = own(&h, &id, Kind::Offer, serde_json::to_value(&t).unwrap());
    let agree = pact::seal_entry(&other, &id, 2, &offer.hash, Kind::Agree, None, 2, json!({"a": 1}));
    received(&h, &id, &agree, &other.public()).unwrap();
    let twin = pact::seal_entry(&other, &id, 2, &offer.hash, Kind::Agree, None, 2, json!({"a": 2}));
    let err = received(&h, &id, &twin, &other.public()).unwrap_err();
    assert_eq!(err.code, "state_conflict");
    assert_eq!(count(&h, "SELECT COUNT(*) FROM pact_forks"), 1);
    let state: String = h.core.db.lock().unwrap().query_row("SELECT state FROM pacts WHERE id=?1", params![id], |r| r.get(0)).unwrap();
    assert_eq!(state, "frozen");
}

// ------------------------------------------------------------ transport

pub(super) fn serve(h: &Home) -> String {
    h.start_server();
    for _ in 0..200 {
        if std::os::unix::net::UnixStream::connect(h.core.paths.socket()).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let paths = h.core.paths.clone();
    std::thread::spawn(move || crate::listen::serve(listener, paths));
    url
}

/// A is the caller, B the callee serving `listen`. Each pins the other as a
/// peer (`a`, `b`); B admits A as counterparty `a` when `admit`.
pub(super) fn pair(admit: bool) -> (Home, Home) {
    pair_with(admit, Home::new(""))
}

pub(super) fn pair_with(admit: bool, b: Home) -> (Home, Home) {
    let a = Home::new("");
    let url = serve(&b);
    a.call("peer_add", json!({"name": "b", "url": url, "key": b.core.key.public().text()})).unwrap();
    b.call("peer_add", json!({"name": "a", "url": "http://127.0.0.1:9", "key": a.core.key.public().text()})).unwrap();
    if admit {
        b.call("pact_admit", json!({"name": "a", "key": a.core.key.public().text()})).unwrap();
    }
    (a, b)
}

pub(super) fn stop(homes: &[&Home]) {
    for h in homes {
        h.core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn unadmitted_core_refused_generic() {
    let (a, b) = pair(false);
    let err = a.core.pact_send("b", "pact_sync", json!({"pact": "x", "after": 0})).unwrap_err();
    assert_eq!(err.code, "not_authenticated", "{}", err.message);
    stop(&[&a, &b]);
}

#[test]
fn counterparty_limited_to_pact_methods() {
    let (a, b) = pair(true);
    let err = a.core.pact_send("b", "invoke", json!({"target": "x"})).unwrap_err();
    assert_eq!(err.code, "not_authorized", "{}", err.message);
    let err = a.core.pact_send("b", "witness_head", json!({})).unwrap_err();
    assert_eq!(err.code, "not_authorized", "{}", err.message);
    stop(&[&a, &b]);
}

#[test]
fn key_cannot_be_familiar_and_counterparty() {
    let h = Home::new("");
    let k = crate::keys::generate().public().text();
    h.call("familiar_add", json!({"name": "f", "key": k})).unwrap();
    assert!(h.call("pact_admit", json!({"name": "c", "key": k})).is_err());
    let k2 = crate::keys::generate().public().text();
    h.call("pact_admit", json!({"name": "c2", "key": k2})).unwrap();
    assert!(h.call("familiar_add", json!({"name": "f2", "key": k2})).is_err());
}

#[test]
fn replayed_post_is_duplicate_not_fork() {
    let (a, b) = pair(true);
    // B holds a pact row with A as caller; A signs the offer and posts it twice.
    let yaml = format!(
        "pact: p\ncaller: {}\ncallee: {}\nritual: {{name: r, hash: {}}}\nceilings: {{deadline: 1h}}\nexpires: 2099-01-01\n",
        a.core.key.public().text(), b.core.key.public().text(), "a".repeat(64)
    );
    let t = pact::parse_terms(&yaml).unwrap();
    let id = pact::pact_id(&t);
    b.core.db.lock().unwrap().execute(
        "INSERT INTO pacts (id, name, peer, side, terms, state, created) VALUES (?1, 'p', 'a', 'callee', ?2, 'offered', 0)",
        params![id, pact::terms_bytes(&t)],
    ).unwrap();
    let offer = pact::seal_entry(&a.core.key, &id, 1, crate::epitaph::ZEROS, Kind::Offer, None, 1, serde_json::to_value(&t).unwrap());
    let first = a.core.pact_send("b", "pact_post", json!({"pact": id, "entry": offer})).unwrap();
    assert_eq!(first["stored"], "stored", "{first}");
    let again = a.core.pact_send("b", "pact_post", json!({"pact": id, "entry": offer})).unwrap();
    assert_eq!(again["stored"], "duplicate", "{again}");
    let synced = a.core.pact_send("b", "pact_sync", json!({"pact": id, "after": 0})).unwrap();
    assert_eq!(synced["entries"].as_array().unwrap().len(), 1);
    stop(&[&a, &b]);
}

#[test]
fn counterparty_cannot_touch_another_cores_pact() {
    let (a, b) = pair(true);
    let other = crate::keys::generate();
    let (_, id) = seeded(&b, &other); // B is caller, `other` callee: A is not a party
    let err = a.core.pact_send("b", "pact_sync", json!({"pact": id, "after": 0})).unwrap_err();
    assert_eq!(err.code, "not_found", "{}", err.message);
    stop(&[&a, &b]);
}

// ------------------------------------------------------------ offer and agree

pub(super) const MOVE_ONE: &str = "language_version: 1
ritual: move-one
description: Move the newest inbox message to Receipts; flags amounts over a threshold.
inputs:
  amount: {type: integer}
  threshold: {type: integer}
  note: {type: string, default: none}
reagents:
  mail: {select: [search, move, locate]}
  data: {select: [compare]}
requires:
  - {reagent: mail, action: search, on: {folder: Inbox}}
  - {reagent: mail, action: move, on: {folder: Inbox}, into: {folder: [Receipts]}}
  - {reagent: mail, action: locate}
mana: {requests: 0, tool_calls: 20, time: 30s}
steps:
  - id: over
    operation: data.compare
    arguments: {left: \"${inputs.amount}\", right: \"${inputs.threshold}\", operator: gt}
  - id: pick
    operation: mail.search
    arguments: {folder: Inbox, newest: 1}
  - id: each
    each: m in steps.pick.output
    steps:
      - id: commit
        operation: mail.move
        arguments: {message: \"${m.id}\", folder: Receipts}
        verify:
          observe: mail.locate
          arguments: {message: \"${m.id}\"}
          expect: {folder: Receipts}
return:
  amount: \"${inputs.amount}\"
output_schema:
  type: object
  required: [amount]
  properties:
    amount: {type: integer}
";

pub(super) const CHECK: &str = "language_version: 1
ritual: check-quote
inputs:
  delivery: {type: object}
reagents:
  data: {select: [compare]}
mana: {requests: 0, tool_calls: 2, time: 5s}
steps:
  - id: small
    operation: data.compare
    arguments: {left: \"${inputs.delivery.amount}\", right: 1000, operator: le}
return:
  accept: \"${steps.small.output}\"
  reason: amount checked against 1000
";

/// A callee home with one message in Inbox and `move-one` inscribed and granted.
pub(super) fn callee_home() -> Home {
    callee_home_with(MOVE_ONE)
}

/// As `callee_home`, with the commit step also held for the callee's owner.
pub(super) fn callee_home_holding() -> Home {
    callee_home_with(&MOVE_ONE.replace("        arguments: {message: \"${m.id}\", folder: Receipts}\n", "        arguments: {message: \"${m.id}\", folder: Receipts}\n        hold: true\n"))
}

pub(super) fn callee_home_with(source: &str) -> Home {
    let root = crate::store::test_support::TempDir::new("summonr-pact-mail");
    for f in ["Inbox", "Receipts"] {
        std::fs::create_dir_all(root.join("mail").join(f)).unwrap();
    }
    std::fs::write(root.join("mail/Inbox/001.eml"), "From: a@example.com\nSubject: order\n\nOrder 7").unwrap();
    let cfg = format!("mail_root: \"{}\"\n", root.join("mail").display());
    let h = Home::new_in(root, &cfg);
    let file = h.root.join("move-one.yaml");
    std::fs::write(&file, source).unwrap();
    h.inscribe(&file, false);
    h.call("grant", json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "all": true}], "on": {"folder": "Inbox"}, "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "select": ["locate"]}]})).unwrap();
    h
}

pub(super) fn move_one_hash(b: &Home) -> String {
    b.call("contract", json!({"name": "move-one"})).unwrap()["hash"].as_str().unwrap().to_string()
}

/// Terms for A (caller) and B (callee) over `move-one`, with `extra` lines.
pub(super) fn terms_file(dir: &Home, a: &Home, b: &Home, hash: &str, extra: &str) -> String {
    let check_hash = crate::ritual::content_hash(&crate::ritual::parse_file(CHECK).unwrap());
    let indented: String = CHECK.lines().map(|l| format!("      {l}\n")).collect();
    let yaml = format!(
        "pact: order-parts\ncaller: {}\ncallee: {}\nritual: {{name: move-one, hash: {hash}}}\nfixed: {{threshold: 1000}}\ninputs: [amount]\nceilings:\n  per_call: {{tool_calls: 20, time: 30s}}\n  total: {{calls: 5}}\n  deadline: 1h\nheld_by_caller:\n  - {{step: commit, when: \"${{steps.over.output}}\"}}\nchecks:\n  schema: true\n  ritual:\n    name: check-quote\n    hash: {check_hash}\n    source: |\n{indented}expires: 2099-01-01\n{extra}",
        a.core.key.public().text(),
        b.core.key.public().text(),
    );
    let path = dir.root.join(format!("{}.yaml", new_id("terms")));
    std::fs::write(&path, yaml).unwrap();
    path.to_str().unwrap().to_string()
}

pub(super) fn state(h: &Home, pact: &str) -> String {
    h.call("pact_show", json!({"pact": pact})).unwrap()["state"].as_str().unwrap().to_string()
}

/// A offers, B agrees, A syncs: an agreed pact named `order-parts` on both.
pub(super) fn agreed(extra: &str) -> (Home, Home) {
    agreed_with(extra, &[])
}

/// As `agreed`, with textual replacements applied to the terms first.
pub(super) fn agreed_with(extra: &str, swaps: &[(&str, &str)]) -> (Home, Home) {
    agreed_on(callee_home(), extra, swaps)
}

pub(super) fn agreed_on(b: Home, extra: &str, swaps: &[(&str, &str)]) -> (Home, Home) {
    let (a, b) = pair_with(true, b);
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), extra);
    let mut text = std::fs::read_to_string(&file).unwrap();
    for (from, to) in swaps {
        assert!(text.contains(from), "{from}");
        text = text.replace(from, to);
    }
    std::fs::write(&file, text).unwrap();
    a.call("pact_offer", json!({"peer": "b", "file": file})).unwrap();
    b.call("pact_agree", json!({"pact": "order-parts"})).unwrap();
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(state(&a, "order-parts"), "agreed");
    (a, b)
}

#[test]
fn offer_validation_errors() {
    let b = callee_home();
    let a = Home::new("");
    b.call("peer_add", json!({"name": "a", "url": "http://127.0.0.1:9", "key": a.core.key.public().text()})).unwrap();
    let hash = move_one_hash(&b);
    let offer = |file: String| b.call("pact_offer", json!({"peer": "a", "file": file}));
    let e = offer(terms_file(&b, &a, &b, &"c".repeat(64), "")).unwrap_err();
    assert!(e.message.contains("hash"), "{}", e.message);
    let read_held = terms_file(&b, &a, &b, &hash, "").replace("step: commit", "step: pick");
    let f = b.path("t1.yaml");
    std::fs::write(&f, std::fs::read_to_string(&read_held).unwrap().replace("step: commit", "step: pick")).unwrap();
    let e = offer(f.clone()).unwrap_err();
    assert!(e.message.contains("writes"), "{}", e.message);
    let text = std::fs::read_to_string(terms_file(&b, &a, &b, &hash, "")).unwrap();
    std::fs::write(&f, text.replace("${steps.over.output}", "${inputs.note}")).unwrap();
    let e = offer(f.clone()).unwrap_err();
    assert!(e.message.contains("boolean"), "{}", e.message);
    std::fs::write(&f, text.replace("inputs: [amount]", "inputs: []")).unwrap();
    let e = offer(f.clone()).unwrap_err();
    assert!(e.message.contains("amount"), "{}", e.message);
    std::fs::write(&f, text.replace("step: commit", "step: nowhere")).unwrap();
    assert!(offer(f).is_err());
}

#[test]
fn pact_agreement_rolls_back_thread_and_state_on_audit_failure() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    a.call("pact_offer", json!({"peer":"b","file":file})).unwrap();
    b.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_pact_audit BEFORE INSERT ON audit_log WHEN NEW.action='pact.agree'
         BEGIN SELECT RAISE(FAIL, 'test: pact audit failed'); END;",
    ).unwrap();
    let args = json!({"pact":"order-parts"});
    let first = b.call("pact_agree", args.clone());
    let failed_state = state(&b, "order-parts");
    let failed_count = count(&b, "SELECT COUNT(*) FROM pact_entries");
    let failed_epitaphs = count(&b, "SELECT COUNT(*) FROM epitaphs WHERE run LIKE 'pact:%'");
    b.core.db.lock().unwrap().execute_batch("DROP TRIGGER fail_pact_audit").unwrap();
    let retry = b.call("pact_agree", args);
    let audit = b.call("audit_list", json!({"action":"pact.agree"})).unwrap();
    stop(&[&a,&b]);
    assert_eq!(first.unwrap_err().code, "storage_failed");
    assert_eq!((failed_state.as_str(), failed_count, failed_epitaphs), ("offered",1,0));
    assert_eq!(retry.unwrap()["state"], "agreed");
    assert_eq!(audit.as_array().unwrap().len(), 1, "{audit}");
}

#[test]
fn caller_agreement_audit_failure_keeps_the_outbox_retryable() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&b, &a, &b, &move_one_hash(&b), "");
    b.call("pact_offer", json!({"peer":"a","file":file})).unwrap();
    a.call("pact_fetch", json!({"peer":"b"})).unwrap();
    a.call(
        "operator_add",
        json!({"name": "reviewer", "template": "reviewer", "key": crate::keys::generate().public().text()}),
    ).unwrap();
    a.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_pact_audit BEFORE INSERT ON audit_log WHEN NEW.action='pact.agree'
         BEGIN SELECT RAISE(FAIL, 'test: pact audit failed'); END;",
    ).unwrap();
    let first = a.core.dispatch_operator(
        "reviewer", Some("reviewer"), "pact_agree", json!({"pact":"order-parts"}),
    );
    let waiting = (state(&a, "order-parts"), count(&a, "SELECT COUNT(*) FROM pact_entries"),
        count(&a, "SELECT COUNT(*) FROM pact_outbox"));
    let remote = state(&b, "order-parts");
    a.core.db.lock().unwrap().execute_batch("DROP TRIGGER fail_pact_audit").unwrap();
    a.call("pact_poll", json!({})).unwrap();
    let synced = state(&a, "order-parts");
    let audit = a.call("audit_list", json!({"action":"pact.agree"})).unwrap();
    let remote_audit = b.call("audit_list", json!({"action":"pact.agree"})).unwrap();
    let remaining = count(&a, "SELECT COUNT(*) FROM pact_outbox");
    stop(&[&a,&b]);
    assert_eq!(first.unwrap_err().code, "storage_failed");
    assert_eq!((waiting.0.as_str(), waiting.1, waiting.2), ("offered",1,1));
    assert_eq!(remote, "agreed");
    assert_eq!(synced, "agreed");
    assert_eq!(remaining, 0);
    assert_eq!(audit.as_array().unwrap().len(), 1, "{audit}");
    assert_eq!(audit[0]["actor"], "operator:reviewer(reviewer)");
    assert_eq!(remote_audit.as_array().unwrap().len(), 1, "{remote_audit}");
}

#[test]
fn received_decline_rolls_back_and_keeps_the_outbox_on_audit_failure() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&b, &a, &b, &move_one_hash(&b), "");
    b.call("pact_offer", json!({"peer":"a","file":file})).unwrap();
    a.call("pact_fetch", json!({"peer":"b"})).unwrap();
    b.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_pact_audit BEFORE INSERT ON audit_log WHEN NEW.action='pact.decline'
         BEGIN SELECT RAISE(FAIL, 'test: peer audit failed'); END;",
    ).unwrap();
    let first = a.call("pact_decline", json!({"pact":"order-parts"}));
    let pending = count(&a, "SELECT COUNT(*) FROM pact_outbox");
    let peer_state = state(&b, "order-parts");
    let peer_entries = count(&b, "SELECT COUNT(*) FROM pact_entries");
    b.core.db.lock().unwrap().execute_batch("DROP TRIGGER fail_pact_audit").unwrap();
    let poll = a.call("pact_poll", json!({})).unwrap();
    let states = [state(&a, "order-parts"), state(&b, "order-parts")];
    let audit = b.call("audit_list", json!({"action":"pact.decline"})).unwrap();
    stop(&[&a,&b]);
    assert_eq!(first.unwrap_err().code, "storage_failed");
    assert_eq!((pending, peer_state.as_str(), peer_entries), (1,"offered",1));
    assert_eq!(poll["synced"], 1, "{poll}");
    assert_eq!(states, ["declined","declined"]);
    assert_eq!(audit.as_array().unwrap().len(), 1, "{audit}");
}

#[test]
fn agree_signed_by_other_side_only() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    let out = a.call("pact_offer", json!({"peer": "b", "file": file})).unwrap();
    assert_eq!(out["state"], "offered", "{out}");
    assert_eq!(state(&b, "order-parts"), "offered");
    assert!(a.call("pact_agree", json!({"pact": "order-parts"})).is_err());
    b.call("pact_agree", json!({"pact": "order-parts"})).unwrap();
    assert_eq!(state(&b, "order-parts"), "agreed");
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(state(&a, "order-parts"), "agreed");
    stop(&[&a, &b]);
}

#[test]
fn no_call_entry_before_agree() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    let id = a.call("pact_offer", json!({"peer": "b", "file": file})).unwrap()["id"].as_str().unwrap().to_string();
    let mut db = b.core.db.lock().unwrap();
    let tx = db.transaction().unwrap();
    assert!(append_own(&tx, &b.core.key, &id, Kind::Deliver, Some(1), json!({})).is_err());
    drop(tx);
    drop(db);
    stop(&[&a, &b]);
}

#[test]
fn callee_offer_fetched_by_caller() {
    let (a, b) = pair_with(true, callee_home());
    let file = terms_file(&b, &a, &b, &move_one_hash(&b), "");
    b.call("pact_offer", json!({"peer": "a", "file": file})).unwrap();
    let fetched = a.call("pact_fetch", json!({"peer": "b"})).unwrap();
    assert_eq!(fetched["fetched"], 1, "{fetched}");
    assert_eq!(state(&a, "order-parts"), "offered");
    assert!(b.call("pact_agree", json!({"pact": "order-parts"})).is_err(), "the offerer cannot agree");
    a.call("pact_agree", json!({"pact": "order-parts"})).unwrap();
    assert_eq!(state(&b, "order-parts"), "agreed");
    stop(&[&a, &b]);
}

#[test]
fn show_includes_both_rehearsals() {
    let (a, b) = agreed("");
    for h in [&a, &b] {
        let shown = h.call("pact_show", json!({"pact": "order-parts"})).unwrap();
        assert_eq!(shown["ritual"]["ritual"], "move-one", "{shown}");
        assert!(shown["ritual"]["effects"].as_array().is_some_and(|e| !e.is_empty()), "{shown}");
        assert_eq!(shown["acceptance"]["ritual"], "check-quote", "{shown}");
        assert!(shown["acceptance"]["source"].as_str().unwrap().contains("delivery"));
    }
    let listed = a.call("pact_list", json!({})).unwrap();
    assert_eq!(listed[0]["name"], "order-parts", "{listed}");
    stop(&[&a, &b]);
}

#[test]
fn peer_key_change_refuses_entries() {
    let (a, b) = agreed("");
    let url = a.call("peer_list", json!({})).unwrap()[0]["url"].as_str().unwrap().to_string();
    a.call("peer_remove", json!({"name": "b"})).unwrap();
    a.call("peer_add", json!({"name": "b", "url": url, "key": crate::keys::generate().public().text()})).unwrap();
    let shown = a.call("pact_show", json!({"pact": "order-parts"})).unwrap();
    assert!(shown["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("key")), "{shown}");
    let polled = a.call("pact_poll", json!({})).unwrap();
    assert!(polled["errors"].as_array().is_some_and(|e| !e.is_empty()), "{polled}");
    stop(&[&a, &b]);
}

// ------------------------------------------------------------ calls

/// The thread on `h`, decoded.
pub(super) fn entries(h: &Home, pact: &str) -> Vec<pact::Entry> {
    let id = h.call("pact_show", json!({"pact": pact})).unwrap()["id"].as_str().unwrap().to_string();
    super::pacts::thread_of(&h.core.db.lock().unwrap(), &id).unwrap().into_iter().map(|(e, _)| e).collect()
}

/// The run B started for call `n`, waited to its end.
pub(super) fn callee_run(b: &Home, n: i64) -> Value {
    let run: String = b.core.db.lock().unwrap().query_row("SELECT run FROM pact_calls WHERE call=?1", params![n], |r| r.get(0)).unwrap();
    b.call("wait", json!({"summon": run, "timeout_ms": 20000})).unwrap()
}

#[test]
fn call_starts_callee_run_as_pact_caller() {
    let (a, b) = agreed("");
    let out = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    assert_eq!(out["call"], 1, "{out}");
    let done = callee_run(&b, 1);
    assert_eq!(done["outcome"], "returned", "{done}");
    let caller: String = b.core.db.lock().unwrap().query_row("SELECT familiar FROM summons WHERE id=?1", params![done["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(caller, "pact:order-parts");
    stop(&[&a, &b]);
}

#[test]
fn call_runs_under_callee_grants_only() {
    let (a, b) = agreed("");
    b.call("revoke", json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "all": true}], "on": {"folder": "Inbox"}})).unwrap();
    // The caller holding a grant for the same ritual changes nothing.
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!(last.kind, Kind::Deliver, "{last:?}");
    assert_eq!(last.data["outcome"], "refused", "{last:?}");
    stop(&[&a, &b]);
}

#[test]
fn fixed_inputs_cannot_be_overridden() {
    let (a, b) = agreed("");
    let e = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1, "threshold": 0}})).unwrap_err();
    assert!(e.message.contains("threshold"), "{}", e.message);
    stop(&[&a, &b]);
}

#[test]
fn unknown_input_refused() {
    let (a, b) = agreed("");
    let e = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1, "bogus": 2}})).unwrap_err();
    assert!(e.message.contains("bogus"), "{}", e.message);
    stop(&[&a, &b]);
}

#[test]
fn per_call_limit_is_minimum() {
    // Ritual mana 20 tool calls, the pact's per-call 6, the callee's local 3.
    let (a, b) = agreed_with("", &[("per_call: {tool_calls: 20", "per_call: {tool_calls: 6")]);
    assert!(b.call("pact_limit", json!({"pact": "order-parts", "limits": {"tool_calls": 9}})).is_err(), "looser than the pact");
    b.call("pact_limit", json!({"pact": "order-parts", "limits": {"tool_calls": 3}})).unwrap();
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}})).unwrap();
    let done = callee_run(&b, 1);
    let mana: String = b.core.db.lock().unwrap().query_row("SELECT essence FROM summons WHERE id=?1", params![done["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    let mana: Value = serde_json::from_str(&mana).unwrap();
    assert_eq!(mana["tool_calls"], 3, "{mana}");
    stop(&[&a, &b]);
}

#[test]
fn total_calls_ceiling_refused_both_sides() {
    let (a, b) = agreed_with("", &[("total: {calls: 5}", "total: {calls: 1}")]);
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}})).unwrap();
    let e = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 2}})).unwrap_err();
    assert!(e.message.contains("calls"), "{}", e.message);
    // A caller that skips its own check is refused by the callee too.
    let row = a.core.pact_row("order-parts").unwrap();
    a.core.caller_append(&row, Kind::Call, Some(2), json!({"inputs": {"amount": 2}, "asked_by": ""})).unwrap();
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["outcome"].as_str()), (Kind::Deliver, Some("refused")), "{last:?}");
    stop(&[&a, &b]);
}

#[test]
fn familiar_needs_pact_allow() {
    let (a, b) = agreed("");
    a.call("familiar_add", json!({"name": "f", "key": crate::keys::generate().public().text()})).unwrap();
    let call = || a.core.dispatch_as("familiar:f", "pact_call", json!({"pact": "order-parts", "args": {"amount": 1}}));
    assert_eq!(call().unwrap_err().code, "not_found");
    let allowed = a.call("familiar_allow", json!({"name": "f", "rituals": [], "pacts": ["order-parts"]})).unwrap();
    let list: Vec<String> = serde_json::from_value(allowed["allowed"].clone()).unwrap();
    assert!(list.contains(&"pact:order-parts".to_string()), "{allowed}");
    assert_eq!(call().unwrap()["call"], 1);
    stop(&[&a, &b]);
}

#[test]
fn familiar_sees_only_own_calls() {
    let (a, b) = agreed("");
    a.call("familiar_add", json!({"name": "f", "key": crate::keys::generate().public().text()})).unwrap();
    a.call("familiar_add", json!({"name": "g", "key": crate::keys::generate().public().text()})).unwrap();
    a.call("familiar_allow", json!({"name": "f", "rituals": [], "pacts": ["order-parts"]})).unwrap();
    a.call("familiar_allow", json!({"name": "g", "rituals": [], "pacts": ["order-parts"]})).unwrap();
    a.core.dispatch_as("familiar:f", "pact_call", json!({"pact": "order-parts", "args": {"amount": 1}})).unwrap();
    a.core.dispatch_as("familiar:g", "pact_call", json!({"pact": "order-parts", "args": {"amount": 2}})).unwrap();
    let shown = a.core.dispatch_as("familiar:f", "pact_show", json!({"pact": "order-parts"})).unwrap();
    let calls = shown["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1, "{shown}");
    assert_eq!(calls[0]["asked_by"], "familiar:f");
    a.call("familiar_disallow", json!({"name": "f", "rituals": [], "pacts": ["order-parts"]})).unwrap();
    let listed = a.core.dispatch_as("familiar:f", "pact_list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 0, "unallowed pacts are hidden");
    stop(&[&a, &b]);
}

#[test]
fn pact_caller_is_agent() {
    assert!(super::signed::is_agent("pact:order-parts"));
}

// ------------------------------------------------------------ holds

fn inbox_count(b: &Home) -> usize {
    let mail = b.core.cfg.mail_root.clone().unwrap();
    std::fs::read_dir(std::path::Path::new(&mail).join("Inbox")).unwrap().count()
}

fn pending(h: &Home) -> Vec<Value> {
    h.call("petitions", json!({})).unwrap().as_array().unwrap().clone()
}

fn decide(h: &Home, id: &str, permit: bool) -> Result<Value, RpcErr> {
    h.call("petition_decide", json!({"ids": [id], "permit": permit}))
}

fn petition_status(h: &Home, id: &str) -> String {
    h.core.db.lock().unwrap().query_row("SELECT status FROM petitions WHERE id=?1", params![id], |r| r.get(0)).unwrap()
}

/// Make call 1 for `amount`, let B's run end, and let A see the delivery.
fn held_call(a: &Home, b: &Home, amount: i64) -> pact::Entry {
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": amount}})).unwrap();
    callee_run(b, 1);
    a.call("pact_poll", json!({})).unwrap();
    entries(b, "order-parts").into_iter().find(|e| e.kind == Kind::Deliver).expect("delivered")
}

#[test]
fn caller_hold_when_true_raises_caller_petition() {
    let (a, b) = agreed("");
    let delivered = held_call(&a, &b, 5000);
    let held = delivered.data["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{delivered:?}");
    assert_eq!(held[0]["needs_caller"], true);
    assert_eq!(held[0]["needs_callee"], false);
    assert_eq!(inbox_count(&b), 1, "nothing moved yet");
    let mine = pending(&a);
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!(mine[0]["operation"], "pact.decide");
    stop(&[&a, &b]);
}

#[test]
fn caller_hold_when_false_runs_unheld() {
    let (a, b) = agreed("");
    let delivered = held_call(&a, &b, 10);
    assert!(delivered.data["held"].as_array().unwrap().is_empty(), "{delivered:?}");
    assert_eq!(inbox_count(&b), 0, "moved");
    assert!(pending(&a).iter().all(|p| p["operation"] != "pact.decide"), "no held action for the caller");
    stop(&[&a, &b]);
}

#[test]
fn both_holds_need_both_permits() {
    let (a, b) = agreed_on(callee_home_holding(), "", &[]);
    held_call(&a, &b, 5000);
    let theirs = pending(&b);
    assert_eq!(theirs.len(), 1, "{theirs:?}");
    let out = decide(&b, theirs[0]["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(petition_status(&b, theirs[0]["id"].as_str().unwrap()), "pending", "{out}");
    assert_eq!(inbox_count(&b), 1, "waits for the caller too");
    let mine = pending(&a);
    decide(&a, mine[0]["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(inbox_count(&b), 0, "performed after the second permit");
    a.call("pact_poll", json!({})).unwrap();
    let settled = entries(&a, "order-parts").into_iter().find(|e| e.kind == Kind::Settle).expect("settled");
    assert_eq!(settled.data["state"], "applied", "{settled:?}");
    stop(&[&a, &b]);
}

#[test]
fn deny_from_either_is_final() {
    let (a, b) = agreed_on(callee_home_holding(), "", &[]);
    held_call(&a, &b, 5000);
    let mine = pending(&a);
    decide(&a, mine[0]["id"].as_str().unwrap(), false).unwrap();
    let theirs: Vec<String> = b.core.db.lock().unwrap().prepare("SELECT id FROM petitions").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(petition_status(&b, &theirs[0]), "denied");
    assert!(decide(&b, &theirs[0], true).is_err(), "a deny is final");
    assert_eq!(inbox_count(&b), 1);
    stop(&[&a, &b]);
}

#[test]
fn callee_owner_cannot_decide_caller_only_hold() {
    let (a, b) = agreed("");
    held_call(&a, &b, 5000);
    let theirs = pending(&b);
    let e = decide(&b, theirs[0]["id"].as_str().unwrap(), true).unwrap_err();
    assert_eq!(e.code, "not_authorized", "{}", e.message);
    assert_eq!(inbox_count(&b), 1);
    stop(&[&a, &b]);
}

#[test]
fn deadline_expires_without_caller_contact() {
    let (a, b) = agreed("");
    held_call(&a, &b, 5000);
    let theirs = pending(&b);
    let id = theirs[0]["id"].as_str().unwrap().to_string();
    // The caller is gone; the callee's own clock passes the deadline.
    b.core.expire_due(now_ms() + 2 * 3_600_000);
    assert_eq!(petition_status(&b, &id), "expired");
    assert_eq!(inbox_count(&b), 1, "never performed");
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["state"].as_str()), (Kind::Settle, Some("expired")), "{last:?}");
    a.call("pact_poll", json!({})).unwrap();
    let mine: String = a.core.db.lock().unwrap().query_row("SELECT status FROM petitions WHERE operation='pact.decide'", [], |r| r.get(0)).unwrap();
    assert_eq!(mine, "expired");
    assert!(entries(&a, "order-parts").iter().any(|e| e.kind == Kind::Settle));
    stop(&[&a, &b]);
}

#[test]
fn caller_hold_cannot_exceed_callee_grants() {
    let (a, b) = agreed("");
    held_call(&a, &b, 5000);
    b.call("revoke", json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "all": true}], "on": {"folder": "Inbox"}})).unwrap();
    let mine = pending(&a);
    decide(&a, mine[0]["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(inbox_count(&b), 1, "the callee's grants still bound the write");
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!(last.kind, Kind::Settle);
    assert_ne!(last.data["state"], "applied", "{last:?}");
    stop(&[&a, &b]);
}

// ------------------------------------------------------------ delivery

/// Restart B and point A at its new `listen` address.
fn restart_callee(a: &Home, b: Home) -> Home {
    let b = b.restart();
    let url = serve(&b);
    a.call("peer_remove", json!({"name": "b"})).unwrap();
    a.call("peer_add", json!({"name": "b", "url": url, "key": b.core.key.public().text()})).unwrap();
    b
}

#[test]
fn delivery_carries_verifiable_epitaph() {
    let (a, b) = agreed("");
    held_call(&a, &b, 10);
    let t = pact::parse_terms(&serde_json::to_string(&a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["terms"]).unwrap()).unwrap();
    let d = entries(&a, "order-parts").into_iter().find(|e| e.kind == Kind::Deliver).expect("the caller holds the delivery");
    pact::check_delivery_epitaph(&d.data, &b.core.key.public(), &t.ritual.hash).unwrap();
    let body: Value = serde_json::from_str(d.data["epitaph"]["body"].as_str().unwrap()).unwrap();
    assert!(body["fingerprints"]["inputs"].is_string(), "{body}");
    assert_eq!(d.data["outcome"], "returned");
    stop(&[&a, &b]);
}

#[test]
fn abstained_callee_is_delivered_as_abstained_with_no_result() {
    let source = MOVE_ONE
        .replace("mana: {requests: 0, tool_calls: 20, time: 30s}", "model: mock/keyword\nmana: {requests: 1, tool_calls: 20, time: 30s}")
        .replace("return:\n", "  - id: ask\n    model:\n      prompt: x\n      abstain_if: \"true\"\nreturn:\n");
    assert!(source.contains("abstain_if") && source.contains("mock/keyword"));
    let (a, b) = agreed_on(callee_home_with(&source), "", &[]);
    let delivered = held_call(&a, &b, 10);
    assert_eq!(callee_run(&b, 1)["outcome"], "abstained");
    assert_eq!(delivered.data["outcome"], "abstained", "{delivered:?}");
    assert!(delivered.data["result"].is_null(), "{delivered:?}");
    // The caller accepts it: the delivered outcome is the signed one.
    let d = entries(&a, "order-parts").into_iter().find(|e| e.kind == Kind::Deliver).expect("the caller holds the delivery");
    let t = pact::parse_terms(&serde_json::to_string(&a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["terms"]).unwrap()).unwrap();
    pact::check_delivery_epitaph(&d.data, &b.core.key.public(), &t.ritual.hash).unwrap();
    assert_eq!(state(&a, "order-parts"), "agreed");
    stop(&[&a, &b]);
}

#[test]
fn bad_epitaph_signature_rejected_by_caller() {
    let (a, b) = agreed("");
    held_call(&a, &b, 10);
    let id = a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["id"].as_str().unwrap().to_string();
    let forged = crate::epitaph::seal(&crate::keys::generate(), 1, crate::epitaph::ZEROS, &json!({"v": 1}));
    // Place call 2 on the thread so a Deliver for call 2 is lifecycle-valid,
    // then attach a forged epitaph to it.
    let head = entries(&b, "order-parts").pop().unwrap();
    let call2 = pact::seal_entry(&a.core.key, &id, head.n + 1, &head.hash, Kind::Call, Some(2), now_ms(), json!({"inputs": {"amount": 10}}));
    received(&b, &id, &call2, &a.core.key.public()).unwrap();
    {
        let mut db = b.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        append_own(&tx, &b.core.key, &id, Kind::Deliver, Some(2), json!({"outcome": "returned", "run": "s-x", "held": [],
            "epitaph": {"link": forged.link, "body": forged.body, "sig": forged.sig}})).unwrap();
        tx.commit().unwrap();
    }
    let polled = a.call("pact_poll", json!({})).unwrap();
    assert!(!polled["errors"].as_array().unwrap().is_empty(), "{polled}");
    assert_eq!(state(&a, "order-parts"), "frozen");
    let shown = a.call("pact_show", json!({"pact": "order-parts"})).unwrap();
    assert!(shown["warnings"].to_string().contains("epitaph"), "{shown}");
    assert_eq!(entries(&a, "order-parts").iter().filter(|e| e.kind == Kind::Deliver).count(), 1, "the forged delivery is not stored");
    stop(&[&a, &b]);
}

#[test]
fn interrupted_pact_run_delivered_failed_after_restart() {
    let (a, b) = agreed("");
    let id = b.call("pact_show", json!({"pact": "order-parts"})).unwrap()["id"].as_str().unwrap().to_string();
    let hash = move_one_hash(&b);
    let head = entries(&b, "order-parts").pop().unwrap();
    let call1 = pact::seal_entry(&a.core.key, &id, head.n + 1, &head.hash, Kind::Call, Some(1), now_ms(), json!({"inputs": {"amount": 10}}));
    received(&b, &id, &call1, &a.core.key.public()).unwrap();
    {
        let db = b.core.db.lock().unwrap();
        db.execute("INSERT INTO summons (id, ritual, version, hash, status, started, inputs, familiar) VALUES ('s-lost', 'move-one', 1, ?1, 'running', ?2, '{}', 'pact:order-parts')", params![hash, now_ms()]).unwrap();
        db.execute("INSERT INTO invocations (caller, key, request_hash, summon) VALUES ('pact:order-parts', ?1, 'x', 's-lost')", params![format!("pact:{id}:1")]).unwrap();
        db.execute("INSERT INTO pact_calls (pact, call, state, run, deadline) VALUES (?1, 1, 'running', 's-lost', ?2)", params![id, now_ms() + 3_600_000]).unwrap();
    }
    let b = restart_callee(&a, b);
    let d = entries(&b, "order-parts").into_iter().find(|e| e.kind == Kind::Deliver).expect("delivered on recovery");
    assert_eq!(d.data["outcome"], "failed", "{d:?}");
    assert_eq!(d.call, Some(1));
    stop(&[&a, &b]);
}

#[test]
fn held_petition_survives_callee_restart_and_settles() {
    let (a, b) = agreed("");
    held_call(&a, &b, 5000);
    let b = restart_callee(&a, b);
    let mine = pending(&a);
    decide(&a, mine[0]["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(inbox_count(&b), 0, "performed after the restart");
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["state"].as_str()), (Kind::Settle, Some("applied")), "{last:?}");
    stop(&[&a, &b]);
}

#[test]
fn poll_backs_off_when_idle() {
    use super::pacts::next_poll_ms;
    let mut t = 15_000;
    let mut seen = vec![];
    for _ in 0..6 {
        t = next_poll_ms(t, false);
        seen.push(t);
    }
    assert_eq!(seen, vec![30_000, 60_000, 120_000, 240_000, 300_000, 300_000]);
    assert_eq!(next_poll_ms(300_000, true), 15_000);
}

// ------------------------------------------------------------ acceptance

fn call_state(h: &Home, n: i64) -> String {
    h.core.db.lock().unwrap().query_row("SELECT state FROM pact_calls WHERE call=?1", params![n], |r| r.get(0)).unwrap()
}

fn acceptance_petitions(h: &Home) -> Vec<Value> {
    pending(h).into_iter().filter(|p| p["operation"] == "pact.accept").collect()
}

#[test]
fn checks_mode_accepts_on_pass() {
    let (a, b) = agreed("accept: checks\n");
    held_call(&a, &b, 10);
    assert_eq!(call_state(&a, 1), "accepted");
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["decided_by"].as_str()), (Kind::Accept, Some("checks")), "{last:?}");
    assert_eq!(call_state(&b, 1), "accepted");
    stop(&[&a, &b]);
}

#[test]
fn checks_mode_rejects_when_ritual_says_no() {
    let (a, b) = agreed_with("accept: checks\n", &[("fixed: {threshold: 1000}", "fixed: {threshold: 100000}")]);
    held_call(&a, &b, 1500);
    assert_eq!(call_state(&a, 1), "rejected");
    let last = entries(&a, "order-parts").pop().unwrap();
    assert_eq!(last.kind, Kind::Reject, "{last:?}");
    assert!(last.data["reason"].as_str().unwrap().contains("1000"), "{last:?}");
    stop(&[&a, &b]);
}

#[test]
fn owner_mode_raises_acceptance_petition() {
    let (a, b) = agreed("");
    held_call(&a, &b, 10);
    let asks = acceptance_petitions(&a);
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0]["because"]["checks"]["ritual"]["accept"], true, "{asks:?}");
    assert_eq!(call_state(&a, 1), "settled");
    a.call("pact_accept", json!({"pact": "order-parts", "call": 1})).unwrap();
    assert_eq!(call_state(&a, 1), "accepted");
    assert!(acceptance_petitions(&a).is_empty());
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["decided_by"].as_str()), (Kind::Accept, Some("owner")));
    stop(&[&a, &b]);
}

#[test]
fn owner_rejects_with_reason() {
    let (a, b) = agreed("");
    held_call(&a, &b, 10);
    a.call("pact_reject", json!({"pact": "order-parts", "call": 1, "reason": "late"})).unwrap();
    assert_eq!(call_state(&a, 1), "rejected");
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!((last.kind, last.data["reason"].as_str()), (Kind::Reject, Some("late")));
    stop(&[&a, &b]);
}

#[test]
fn only_owner_accepts() {
    let (a, b) = agreed("");
    held_call(&a, &b, 10);
    let e = a.core.dispatch_as("familiar:f", "pact_accept", json!({"pact": "order-parts", "call": 1})).unwrap_err();
    assert_eq!(e.code, "not_authorized");
    stop(&[&a, &b]);
}

#[test]
fn acceptance_waits_for_settle() {
    let (a, b) = agreed("");
    held_call(&a, &b, 5000);
    assert!(acceptance_petitions(&a).is_empty(), "a held action is still open");
    let decide_id = pending(&a)[0]["id"].as_str().unwrap().to_string();
    decide(&a, &decide_id, true).unwrap();
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(acceptance_petitions(&a).len(), 1);
    stop(&[&a, &b]);
}

#[test]
fn oversized_or_malformed_result_rejected_cleanly() {
    let (a, b) = agreed("");
    let t = pact::parse_terms(&serde_json::to_string(&a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["terms"]).unwrap()).unwrap();
    let schema = json!({"type": "object", "required": ["amount"], "properties": {"amount": {"type": "integer"}}});
    let big = json!("x".repeat(1 << 20));
    let checks = a.core.acceptance_checks(&t, Some(&schema), &big);
    assert_eq!(checks["accept"], false, "{}", &checks.to_string()[..200]);
    let checks = a.core.acceptance_checks(&t, Some(&schema), &json!({"amount": "ten"}));
    assert_eq!(checks["accept"], false);
    assert!(checks["reason"].as_str().unwrap().contains("schema") || checks["reason"].as_str().unwrap().contains("amount"), "{checks}");
    stop(&[&a, &b]);
}

#[test]
fn failed_delivery_skips_acceptance() {
    let (a, b) = agreed("");
    b.call("revoke", json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "all": true}], "on": {"folder": "Inbox"}})).unwrap();
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(call_state(&a, 1), "closed");
    assert!(acceptance_petitions(&a).is_empty());
    stop(&[&a, &b]);
}

#[test]
fn returned_delivery_without_epitaph_freezes() {
    let (a, b) = agreed("");
    let id = a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["id"].as_str().unwrap().to_string();
    let head = entries(&b, "order-parts").pop().unwrap();
    let call1 = pact::seal_entry(&a.core.key, &id, head.n + 1, &head.hash, Kind::Call, Some(1), now_ms(), json!({"inputs": {"amount": 1}}));
    received(&b, &id, &call1, &a.core.key.public()).unwrap();
    {
        let mut db = b.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        append_own(&tx, &b.core.key, &id, Kind::Deliver, Some(1), json!({"outcome": "returned", "result": {"amount": 1}, "held": []})).unwrap();
        tx.commit().unwrap();
    }
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(state(&a, "order-parts"), "frozen");
    stop(&[&a, &b]);
}

// ------------------------------------------------------------ revise, end, verify

fn pact_id_of(h: &Home, name: &str) -> String {
    h.call("pact_show", json!({"pact": name})).unwrap()["id"].as_str().unwrap().to_string()
}

#[test]
fn revision_supersedes_and_old_calls_finish() {
    let (a, b) = agreed("");
    let old = pact_id_of(&a, "order-parts");
    held_call(&a, &b, 5000); // call 1 stays open on a caller hold
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), &format!("revises: {old}\n"));
    let text = std::fs::read_to_string(&file).unwrap().replace("total: {calls: 5}", "total: {calls: 7}");
    std::fs::write(&file, text).unwrap();
    let rev = a.call("pact_offer", json!({"peer": "b", "file": file, "name": "order-parts-2"})).unwrap();
    b.call("pact_agree", json!({"pact": rev["id"]})).unwrap();
    assert_eq!(state(&b, &old), "superseded");
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(state(&a, &old), "superseded");
    assert_eq!(state(&a, "order-parts-2"), "agreed");
    assert!(a.call("pact_call", json!({"pact": old, "args": {"amount": 1}})).is_err(), "no new calls on the old pact");
    // The call already open on the old pact still finishes.
    let mine = pending(&a).into_iter().find(|p| p["operation"] == "pact.decide").unwrap();
    decide(&a, mine["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(inbox_count(&b), 0);
    a.call("pact_poll", json!({})).unwrap();
    assert!(entries(&a, &old).iter().any(|e| e.kind == Kind::Settle), "settled after the end");
    stop(&[&a, &b]);
}

#[test]
fn revision_must_name_same_cores() {
    let (a, b) = agreed("");
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), &format!("revises: {}\n", "d".repeat(64)));
    let e = a.call("pact_offer", json!({"peer": "b", "file": file, "name": "x"})).unwrap_err();
    assert!(e.message.contains("revises"), "{}", e.message);
    stop(&[&a, &b]);
}

#[test]
fn ended_pact_refuses_calls() {
    let (a, b) = agreed("");
    a.call("pact_end", json!({"pact": "order-parts", "reason": "done"})).unwrap();
    assert_eq!(state(&a, "order-parts"), "ended");
    assert_eq!(state(&b, "order-parts"), "ended");
    assert!(a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}})).is_err());
    stop(&[&a, &b]);
}

#[test]
fn expired_pact_refuses_calls() {
    let (a, b) = agreed_with("", &[("expires: 2099-01-01", "expires: 2001-01-01")]);
    let e = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}})).unwrap_err();
    assert!(e.message.contains("expired"), "{}", e.message);
    stop(&[&a, &b]);
}

#[test]
fn export_verifies_on_other_side_identically() {
    let (a, b) = agreed("accept: checks\n");
    held_call(&a, &b, 10);
    a.call("pact_poll", json!({})).unwrap();
    let fa = a.path("a.json");
    let fb = b.path("b.json");
    a.call("pact_export", json!({"pact": "order-parts", "file": fa})).unwrap();
    b.call("pact_export", json!({"pact": "order-parts", "file": fb})).unwrap();
    let ea: Value = serde_json::from_str(&std::fs::read_to_string(&fa).unwrap()).unwrap();
    let eb: Value = serde_json::from_str(&std::fs::read_to_string(&fb).unwrap()).unwrap();
    assert_eq!(ea["entries"], eb["entries"], "both hold the same thread");
    let checked = b.call("pact_verify", json!({"file": fa})).unwrap();
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["epitaphs_checked"], 1, "{checked}");
    let history = a.call("pact_history", json!({"pact": "order-parts"})).unwrap();
    assert!(history["entries"].as_array().unwrap().iter().all(|e| e["verified"] == true), "{history}");
    stop(&[&a, &b]);
}

#[test]
fn verify_export_flags_fork() {
    let (a, b) = agreed("");
    let f = a.path("a.json");
    a.call("pact_export", json!({"pact": "order-parts", "file": f})).unwrap();
    let mut export: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    let id = pact_id_of(&a, "order-parts");
    let first: pact::Signed = serde_json::from_value(export["entries"][0].clone()).unwrap();
    // A second offer by the same core on the same (empty) start.
    let twin = pact::seal_entry(&a.core.key, &id, 1, crate::epitaph::ZEROS, Kind::Offer, None, 7, json!({"other": true}));
    assert_ne!(twin.hash, first.hash);
    export["entries"].as_array_mut().unwrap().push(serde_json::to_value(&twin).unwrap());
    std::fs::write(&f, export.to_string()).unwrap();
    let checked = b.call("pact_verify", json!({"file": f})).unwrap();
    assert_eq!(checked["ok"], false, "{checked}");
    assert_eq!(checked["forks"].as_array().unwrap().len(), 1, "{checked}");
    stop(&[&a, &b]);
}

#[test]
fn verify_never_trusts_file_keys() {
    let (a, b) = agreed("");
    let f = a.path("a.json");
    a.call("pact_export", json!({"pact": "order-parts", "file": f})).unwrap();
    let stranger = Home::new("");
    let e = stranger.call("pact_verify", json!({"file": f})).unwrap_err();
    assert!(e.message.contains("pin"), "{}", e.message);
    stop(&[&a, &b]);
}

#[test]
fn anonymous_agent_cannot_use_pacts() {
    let (a, b) = agreed("");
    for (method, params) in [
        ("pact_list", json!({"caller": "agent"})),
        ("pact_show", json!({"pact": "order-parts", "caller": "agent"})),
        ("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}, "caller": "agent"})),
    ] {
        let e = a.call(method, params).unwrap_err();
        assert_eq!(e.code, "not_authorized", "{method}: {}", e.message);
    }
    stop(&[&a, &b]);
}

#[test]
fn multiple_queued_outbox_entries_flush_in_order_without_fork() {
    let (a, b) = agreed("");
    let real_url: String = a.core.db.lock().unwrap().query_row("SELECT url FROM peers WHERE name='b'", [], |r| r.get(0)).unwrap();
    // Point peer b to an unreachable port so two calls queue in pact_outbox.
    a.core.db.lock().unwrap().execute("UPDATE peers SET url='http://127.0.0.1:9' WHERE name='b'", []).unwrap();
    let c1 = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    let c2 = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 20}})).unwrap();
    assert_eq!(c1["state"], "queued");
    assert_eq!(c2["state"], "queued");
    // Restore peer b URL and poll: both queued calls must flush sequentially without a fork.
    a.core.db.lock().unwrap().execute("UPDATE peers SET url=?1 WHERE name='b'", params![real_url]).unwrap();
    let polled = a.call("pact_poll", json!({})).unwrap();
    assert_eq!(polled["synced"], 1, "{polled}");
    assert_eq!(state(&a, "order-parts"), "agreed");
    assert_eq!(state(&b, "order-parts"), "agreed");
    let forks_b: i64 = b.core.db.lock().unwrap().query_row("SELECT COUNT(*) FROM pact_forks", [], |r| r.get(0)).unwrap();
    assert_eq!(forks_b, 0, "honest queued flushes must never fork");
    stop(&[&a, &b]);
}

#[test]
fn expired_or_denied_hold_closes_without_acceptance_even_under_checks() {
    let (a, b) = agreed("accept: checks\n");
    held_call(&a, &b, 5000);
    let mine = pending(&a);
    assert_eq!(mine.len(), 1);
    decide(&a, mine[0]["id"].as_str().unwrap(), false).unwrap();
    a.call("pact_poll", json!({})).unwrap();
    assert_eq!(call_state(&a, 1), "closed", "denied hold must close, never accept");
    assert_eq!(call_state(&b, 1), "closed", "callee call must also close");
    assert!(!entries(&a, "order-parts").iter().any(|e| matches!(e.kind, Kind::Accept | Kind::Reject)));
    stop(&[&a, &b]);
}

#[test]
fn removed_peer_on_callee_refuses_further_entries() {
    let (a, b) = agreed("");
    b.call("peer_remove", json!({"name": "a"})).unwrap();
    let res = a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap_err();
    assert_eq!(res.code, "not_authorized", "{res:?}");
    stop(&[&a, &b]);
}

#[test]
fn multiparty_pact_with_witness_and_callee_push() {
    let a = Home::new("");
    let b = callee_home();
    let w = Home::new("");
    let url_a = serve(&a);
    let url_b = serve(&b);
    let url_w = serve(&w);

    for (me, peer, url, other) in [
        (&a, "b", &url_b, &b),
        (&a, "w", &url_w, &w),
        (&b, "a", &url_a, &a),
        (&b, "w", &url_w, &w),
        (&w, "a", &url_a, &a),
        (&w, "b", &url_b, &b),
    ] {
        me.call("peer_add", json!({"name": peer, "url": url, "key": other.core.key.public().text()})).unwrap();
        me.call("pact_admit", json!({"name": peer, "key": other.core.key.public().text()})).unwrap();
    }

    let hash = b.call("contract", json!({"name": "move-one"}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let f = terms_file(
        &a,
        &a,
        &b,
        &hash,
        &format!("witnesses:\n  - {}\n", w.core.key.public().text()),
    );
    a.call("pact_offer", json!({"peer": "b", "file": f})).unwrap();
    b.call("pact_agree", json!({"pact": "order-parts"})).unwrap();

    // Callee push delivers `Agree` to both caller `a` and witness `w` without polling.
    for _ in 0..40 {
        if state(&a, "order-parts") == "agreed" && state(&w, "order-parts") == "agreed" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(state(&a, "order-parts"), "agreed");
    assert_eq!(state(&w, "order-parts"), "agreed");

    // C4: a full caller call + callee delivery must propagate to the witness too.
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    callee_run(&b, 1);
    for _ in 0..80 {
        a.call("pact_poll", json!({})).unwrap();
        if entries(&w, "order-parts").len() >= 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(entries(&w, "order-parts").len() >= 4, "witness got {} entries", entries(&w, "order-parts").len());
    stop(&[&a, &b, &w]);
}

#[test]
fn callee_reaction_error_does_not_wedge_or_fork_caller() {
    let (a, b) = agreed("");
    b.core.db.lock().unwrap().execute_batch("ALTER TABLE pact_calls RENAME TO pact_calls_x").unwrap();
    // Storing succeeds even though the callee's reaction fails.
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    b.core.db.lock().unwrap().execute_batch("ALTER TABLE pact_calls_x RENAME TO pact_calls").unwrap();
    let polled = a.call("pact_poll", json!({})).unwrap();
    assert!(polled["errors"].as_array().unwrap().is_empty(), "{polled}");
    // A second call succeeds cleanly with no fork.
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 11}})).unwrap();
    assert_eq!(state(&a, "order-parts"), "agreed");
    assert_eq!(state(&b, "order-parts"), "agreed");
    stop(&[&a, &b]);
}

#[test]
fn pushed_delivery_enforces_epitaph_check_and_freezes_on_forgery() {
    let (a, b) = agreed("");
    a.call("pact_admit", json!({"name": "b", "key": b.core.key.public().text()})).unwrap();
    let ua = serve(&a);
    b.call("peer_remove", json!({"name": "a"})).unwrap();
    b.call("peer_add", json!({"name": "a", "url": ua, "key": a.core.key.public().text()})).unwrap();
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}})).unwrap();
    callee_run(&b, 1);
    a.call("pact_poll", json!({})).unwrap();
    let id = a.call("pact_show", json!({"pact": "order-parts"})).unwrap()["id"].as_str().unwrap().to_string();
    let forged = crate::epitaph::seal(&crate::keys::generate(), 1, crate::epitaph::ZEROS, &json!({"v": 1}));
    // Place Call 2 on both cores without executing a real run, then push a
    // forged Deliver for Call 2 from `b` to `a`.
    let head = entries(&a, "order-parts").pop().unwrap();
    let call2 = pact::seal_entry(&a.core.key, &id, head.n + 1, &head.hash, Kind::Call, Some(2), now_ms(), json!({"inputs": {"amount": 11}}));
    received(&b, &id, &call2, &a.core.key.public()).unwrap();
    {
        let mut db = a.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        let mut e = pact::open_entry(&call2, &a.core.key.public()).unwrap();
        e.hash = call2.hash.clone();
        tx.execute("INSERT INTO pact_entries (pact, n, bytes, sig, hash, by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, e.n, call2.bytes, call2.sig, call2.hash, e.by]).unwrap();
        tx.commit().unwrap();
    }
    let s = {
        let mut db = b.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        let s = append_own(&tx, &b.core.key, &id, Kind::Deliver, Some(2), json!({
            "outcome": "returned", "run": "s-x", "held": [], "result": {"amount": 11},
            "epitaph": {"link": forged.link, "body": forged.body, "sig": forged.sig},
        })).unwrap();
        tx.commit().unwrap();
        s
    };
    let pushed = b.core.pact_send("a", "pact_post", json!({"pact": id, "entry": s}));
    assert!(pushed.is_err(), "forged pushed delivery must be rejected");
    assert_eq!(state(&a, "order-parts"), "frozen");
    assert!(!entries(&a, "order-parts").iter().any(|e| e.kind == Kind::Deliver && e.data["run"] == "s-x"));
    stop(&[&a, &b]);
}

#[test]
fn verify_thread_rejects_illegal_call_lifecycle() {
    let ck = crate::keys::Keypair::from_secret(&[1; 32]);
    let bk = crate::keys::Keypair::from_secret(&[2; 32]);
    let yaml = format!(
        "pact: p\ncaller: {}\ncallee: {}\nritual: {{name: r, hash: {}}}\nceilings: {{deadline: 1h}}\nexpires: 2099-01-01\n",
        ck.public().text(), bk.public().text(), "a".repeat(64));
    let t = pact::parse_terms(&yaml).unwrap();
    let id = pact::pact_id(&t);
    let mut list = vec![pact::seal_entry(&ck, &id, 1, crate::epitaph::ZEROS, Kind::Offer, None, 1, serde_json::to_value(&t).unwrap())];
    let prev = list.last().unwrap().hash.clone();
    list.push(pact::seal_entry(&bk, &id, 2, &prev, Kind::Agree, None, 2, json!({})));
    let prev = list.last().unwrap().hash.clone();
    // Accept for call 9 which was never called must be rejected.
    list.push(pact::seal_entry(&ck, &id, 3, &prev, Kind::Accept, Some(9), 3, json!({"decided_by": "owner"})));
    let export = json!({"terms": t, "entries": list});
    assert!(pact::verify_thread(&export, &ck.public(), &bk.public()).is_err());
}

#[test]
fn chain_verify_catches_stale_hash_column_and_bad_countersignature_and_odd_merkle() {
    // Odd Merkle root is not ambiguous.
    let h = |c: &str| c.repeat(64);
    let three = vec![h("a"), h("b"), h("c")];
    let four = vec![h("a"), h("b"), h("c"), h("c")];
    assert_ne!(crate::epitaph::merkle_root(&three), crate::epitaph::merkle_root(&four));
    let proof = crate::epitaph::merkle_proof(&four, 3).unwrap();
    assert!(!crate::epitaph::verify_merkle_proof(&h("c"), &crate::epitaph::merkle_root(&three), &proof));
    // All 3 leaves in the odd tree still verify against the 3-leaf root.
    let r3 = crate::epitaph::merkle_root(&three);
    for (i, leaf) in three.iter().enumerate() {
        let p = crate::epitaph::merkle_proof(&three, i).unwrap();
        assert!(crate::epitaph::verify_merkle_proof(leaf, &r3, &p));
    }

    // Invalid countersignature fails chain_verify.
    let b = Home::new("");
    b.inscribe(&super::test_home::repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    b.run(json!({"target": "total-receipt", "args": {"text": "{\"amounts_minor\":[1]}"}}));
    let wk = crate::keys::generate();
    b.call("peer_add", json!({"name": "w", "url": "http://127.0.0.1:9", "key": wk.public().text()})).unwrap();
    let head = b.call("chain_head", json!({})).unwrap();
    b.core.db.lock().unwrap().execute(
        "INSERT INTO witnessings (peer, seq, hash, time, sig) VALUES ('w', ?1, ?2, 1, 'AAAA')",
        params![head["seq"].as_i64().unwrap(), head["hash"].as_str().unwrap()],
    ).unwrap();
    let v = b.call("chain_verify", json!({})).unwrap();
    assert_eq!(v["ok"], false, "{v}");

    // Rewritten head with stale `hash` column also fails chain_verify.
    b.core.db.lock().unwrap().execute("DELETE FROM witnessings", []).unwrap();
    {
        let db = b.core.db.lock().unwrap();
        let (seq, run, link, body): (i64, String, String, String) = db
            .query_row("SELECT seq, run, link, body FROM epitaphs ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        let l: Value = serde_json::from_str(&link).unwrap();
        let mut bd: Value = serde_json::from_str(&body).unwrap();
        let new_end = bd["ended"].as_i64().unwrap() + 1;
        bd["ended"] = json!(new_end);
        db.execute("UPDATE summons SET ended=?2 WHERE id=?1", params![run, new_end]).unwrap();
        let s = crate::epitaph::seal(&b.core.key, seq, l["prev"].as_str().unwrap(), &bd);
        db.execute("UPDATE epitaphs SET link=?2, body=?3, sig=?4 WHERE seq=?1", params![seq, s.link, s.body, s.sig]).unwrap();
    }
    let v2 = b.call("chain_verify", json!({})).unwrap();
    assert_eq!(v2["ok"], false, "{v2}");
    assert!(v2["problem"]["reason"].as_str().unwrap().contains("hash column"), "{v2}");
}

#[test]
fn malformed_local_pact_limits_refuse_dispatch() {
    let (a, b) = agreed("");
    for (i, local) in ["{broken", r#"{"time":"tomorrow"}"#, r#"{"cost":"cheap"}"#].into_iter().enumerate() {
        b.core.db.lock().unwrap().execute("UPDATE pacts SET local_limits=?1", [local]).unwrap();
        let number = i as i64 + 1;
        a.call("pact_call", json!({"pact":"order-parts","args":{"amount":number}})).unwrap();
        let last = entries(&b, "order-parts").pop().unwrap();
        assert_eq!(last.kind, Kind::Deliver, "{last:?}");
        assert_eq!(last.data["outcome"], "refused", "{last:?}");
        assert!(last.data["error"].as_str().unwrap().contains("local limits"), "{last:?}");
    }
    stop(&[&a, &b]);
}

#[test]
fn a_running_call_reserves_the_shared_pact_budget() {
    let (a, b) = agreed_with("", &[("total: {calls: 5}", "total: {calls: 5, tool_calls: 3}")]);
    let row = b.core.pact_row("order-parts").unwrap();
    b.core.db.lock().unwrap().execute(
        "INSERT INTO pact_calls (pact,call,state,deadline) VALUES (?1,99,'running',?2)",
        params![row.id, now_ms() + 30000],
    ).unwrap();
    a.call("pact_call", json!({"pact":"order-parts","args":{"amount":1}})).unwrap();
    let last = entries(&b, "order-parts").pop().unwrap();
    assert_eq!(last.kind, Kind::Deliver, "{last:?}");
    assert_eq!(last.data["outcome"], "refused", "{last:?}");
    assert!(last.data["error"].as_str().unwrap().contains("in-flight"), "{last:?}");
    stop(&[&a, &b]);
}

#[test]
fn a_pact_call_uses_only_the_remaining_total_and_reports_actual_tool_charges() {
    let (a, b) = agreed_with("", &[("total: {calls: 5}", "total: {calls: 5, tool_calls: 5}")]);
    a.call("pact_call", json!({"pact":"order-parts","args":{"amount":1}})).unwrap();
    let first = callee_run(&b, 1);
    assert_eq!(first["mana"]["tool_calls"], 5);
    // The run row can end just before the signed delivery is committed.
    let until = Instant::now() + Duration::from_secs(2);
    let delivered = loop {
        if let Some(entry) = entries(&b, "order-parts").into_iter()
            .find(|e| e.kind == Kind::Deliver && e.call == Some(1))
        {
            break entry;
        }
        assert!(Instant::now() < until, "call 1 did not deliver");
        std::thread::sleep(Duration::from_millis(10));
    };
    // search, move and its verification; the pure compare is free.
    assert_eq!(delivered.data["usage"]["tool_calls"], 3, "{delivered:?}");
    a.call("pact_call", json!({"pact":"order-parts","args":{"amount":1}})).unwrap();
    let second = callee_run(&b, 2);
    assert_eq!(second["mana"]["tool_calls"], 2);
    // The inbox is empty now: the search fits, and there is nothing to move.
    assert_eq!(second["outcome"], "returned", "{second}");
    stop(&[&a, &b]);
}

/// Build a callee home with `move-one` inscribed/granted and extra config YAML.
fn callee_home_with_cfg(extra_cfg: &str) -> Home {
    let root = crate::store::test_support::TempDir::new("summonr-pact-mail");
    for f in ["Inbox", "Receipts"] {
        std::fs::create_dir_all(root.join("mail").join(f)).unwrap();
    }
    std::fs::write(
        root.join("mail/Inbox/001.eml"),
        "From: a@example.com\nSubject: order\n\nOrder 7",
    )
    .unwrap();
    let cfg = format!("mail_root: \"{}\"\n{extra_cfg}", root.join("mail").display());
    let h = Home::new_in(root, &cfg);
    let file = h.root.join("move-one.yaml");
    std::fs::write(&file, MOVE_ONE).unwrap();
    h.inscribe(&file, false);
    h.call(
        "grant",
        json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "all": true}], "on": {"folder": "Inbox"}, "hold": "never"}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "move-one", "scopes": [{"reagent": "mail", "select": ["locate"]}]}),
    )
    .unwrap();
    h
}

fn poll_until_call_state(a: &Home, call: i64, want: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = a.call("pact_poll", json!({}));
        let st = call_state(a, call);
        if st == want {
            return;
        }
        assert!(
            Instant::now() < until,
            "call {call} did not reach state `{want}` (currently `{st}`)"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for a pact call's callee run to finish and return its summon details,
/// plus `(principal_id, on_behalf)` from `summons`.
fn callee_run_principals(b: &Home, call: i64) -> (Value, Option<String>, Option<String>) {
    let run = callee_run(b, call);
    let summon_id = run["id"].as_str().unwrap();
    let (principal_id, on_behalf) = b.summon_principals(summon_id);
    (run, principal_id, on_behalf)
}

#[test]
fn pact_callee_runs_in_org_and_rbac_mode() {
    use super::principal::{Act, PrincipalId};

    // 1. RBAC mode (`rbac.enforce: true`): owner agrees pact, callee runs as
    //    `pact:order-parts` with `on_behalf = owner`, succeeds on pinned
    //    `move-one`, and refuses a different ritual.
    {
        let b = callee_home_with_cfg("core:\n  owner_channel: key\n");
        // Inscribe a second ritual that the pact does NOT pin.
        b.inscribe_pure("other-ritual");

        let (a, b) = agreed_on(b, "", &[]);
        let agreed_by: Option<String> = b
            .core
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT agreed_by FROM pacts WHERE name='order-parts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(agreed_by.as_deref(), Some("owner"));

        a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}}))
            .unwrap();
        let (run, principal_id, on_behalf) = callee_run_principals(&b, 1);
        assert_eq!(run["outcome"], "returned", "{run}");
        assert_eq!(principal_id.as_deref(), Some("pact:order-parts"));
        assert_eq!(on_behalf.as_deref(), Some("owner"));

        // Request for another ritual is refused for `pact:order-parts`.
        let err = b
            .core
            .authorize(
                &PrincipalId::Pact("order-parts".into()),
                &Act::Run { ritual: "other-ritual" },
            )
            .expect_err("pact must not run an unpinned ritual in RBAC mode");
        assert_eq!(err.code, "not_authorized");
        stop(&[&a, &b]);
    }

    // 2. Org mode (`OrgMode::Active`): chartered operator agrees pact within
    //    scope, callee runs as `pact:order-parts` with `on_behalf = operator:alice`,
    //    succeeds on pinned `move-one`, and refuses a different ritual.
    {
        let org = OrgFixture::from_home(callee_home_with_cfg(""));
        org.home.inscribe_pure("other-ritual");
        org.admit_summoner(
            "alice",
            scope(
                &["move-one"],
                &["pact_agree", "invoke"],
                vec![
                    grant_pat("move-one", "mail", "*", &[("folder", "Inbox")]),
                    grant_pat("move-one", "mail", "locate", &[]),
                ],
            ),
        );
        org.activate();

        let (a, b) = pair_with(true, org.home);
        let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
        a.call("pact_offer", json!({"peer": "b", "file": file}))
            .unwrap();
        b.core
            .dispatch_operator(
                "alice",
                Some("summoner"),
                "pact_agree",
                json!({"pact": "order-parts"}),
            )
            .unwrap();
        a.call("pact_poll", json!({})).unwrap();
        assert_eq!(state(&a, "order-parts"), "agreed");

        let agreed_by: Option<String> = b
            .core
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT agreed_by FROM pacts WHERE name='order-parts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(agreed_by.as_deref(), Some("operator:alice"));

        a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}}))
            .unwrap();
        let (run, principal_id, on_behalf) = callee_run_principals(&b, 1);
        assert_eq!(run["outcome"], "returned", "{run}");
        assert_eq!(principal_id.as_deref(), Some("pact:order-parts"));
        assert_eq!(on_behalf.as_deref(), Some("operator:alice"));

        // Request for another ritual is refused for `pact:order-parts`.
        let err = b
            .core
            .authorize(
                &PrincipalId::Pact("order-parts".into()),
                &Act::Run { ritual: "other-ritual" },
            )
            .expect_err("pact must not run an unpinned ritual in org mode");
        assert_eq!(err.code, "not_authorized");
        stop(&[&a, &b]);
    }
}

#[test]
fn pact_agree_refused_beyond_agreer_scope() {
    // 1. Org mode: operator whose charter does NOT cover the pinned ritual is
    //    refused at `pact_agree`; operator whose charter covers the ritual but
    //    NOT its standing grants is also refused.
    {
        let org = OrgFixture::from_home(callee_home_with_cfg(""));
        // Operator with pact_agree RPC, but ritual scope is `other-only`.
        org.admit_summoner(
            "wrong-ritual",
            scope(&["other-only"], &["pact_agree", "pact_offer"], vec![]),
        );
        // Operator with `move-one` in rituals, but only `mail.search` (missing `mail.move`/`mail.locate`).
        org.admit_summoner(
            "narrow-grant",
            scope(
                &["move-one"],
                &["pact_agree"],
                vec![grant_pat("move-one", "mail", "search", &[("folder", "Inbox")])],
            ),
        );
        org.activate();

        let (a, b) = pair_with(true, org.home);
        let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
        a.call("pact_offer", json!({"peer": "b", "file": file}))
            .unwrap();

        let e1 = b
            .core
            .dispatch_operator(
                "wrong-ritual",
                Some("summoner"),
                "pact_agree",
                json!({"pact": "order-parts"}),
            )
            .expect_err("operator outside ritual scope must be refused pact_agree");
        assert_eq!(e1.code, "not_authorized", "{e1:?}");
        assert_eq!(state(&b, "order-parts"), "offered");

        let e2 = b
            .core
            .dispatch_operator(
                "narrow-grant",
                Some("summoner"),
                "pact_agree",
                json!({"pact": "order-parts"}),
            )
            .expect_err("operator outside grant scope must be refused pact_agree");
        assert_eq!(e2.code, "not_authorized", "{e2:?}");
        assert_eq!(state(&b, "order-parts"), "offered");

        // Callee-offered pact by an operator outside scope must also be refused.
        let callee_file = terms_file(&b, &a, &b, &move_one_hash(&b), "");
        let e3 = b
            .core
            .dispatch_operator(
                "wrong-ritual",
                Some("summoner"),
                "pact_offer",
                json!({"peer": "a", "file": callee_file}),
            )
            .expect_err("operator outside ritual scope must be refused callee pact_offer");
        assert_eq!(e3.code, "not_authorized", "{e3:?}");

        stop(&[&a, &b]);
    }

    // 2. Single-owner mode: Reviewer operator (allowed `pact_agree`, NOT
    //    allowed `invoke`/`rehearse`) is refused agreeing a callee pact.
    {
        let (a, b) = pair_with(true, callee_home());
        b.call(
            "operator_add",
            json!({"name": "rev", "template": "reviewer", "key": crate::keys::generate().public().text()}),
        )
        .unwrap();
        let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
        a.call("pact_offer", json!({"peer": "b", "file": file}))
            .unwrap();
        let err = b
            .core
            .dispatch_operator(
                "rev",
                Some("reviewer"),
                "pact_agree",
                json!({"pact": "order-parts"}),
            )
            .expect_err("reviewer without Run authority must be refused callee pact_agree");
        assert_eq!(err.code, "not_authorized", "{err:?}");
        assert_eq!(state(&b, "order-parts"), "offered");
        stop(&[&a, &b]);
    }
}

#[test]
fn pact_agreer_narrowed_after_agree_refuses_next_run_and_op() {
    use super::principal::{Act, PrincipalId};
    use crate::charter::{Custody, Kind as CKind};

    let org = OrgFixture::from_home(callee_home_with_cfg(""));
    let (alice_key, _) = org.admit_summoner(
        "alice",
        scope(
            &["move-one"],
            &["pact_agree", "invoke"],
            vec![
                grant_pat("move-one", "mail", "*", &[("folder", "Inbox")]),
                grant_pat("move-one", "mail", "locate", &[]),
            ],
        ),
    );
    org.activate();

    let (a, b) = pair_with(true, org.home);
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    a.call("pact_offer", json!({"peer": "b", "file": file}))
        .unwrap();
    b.core
        .dispatch_operator(
            "alice",
            Some("summoner"),
            "pact_agree",
            json!({"pact": "order-parts"}),
        )
        .unwrap();
    a.call("pact_poll", json!({})).unwrap();

    let _ck = super::principal::CounterpartyKeyGuard::enter(a.core.key.public());
    let pact_principal = PrincipalId::Pact("order-parts".into());
    let move_need = crate::reagent::need("mail", "move", &[("folder", "Inbox")], &[]);

    // Before narrowing: both Run and Op are allowed.
    b.core
        .authorize(&pact_principal, &Act::Run { ritual: "move-one" })
        .expect("pact Run should be allowed before narrowing agreer");
    b.core
        .authorize(
            &pact_principal,
            &Act::Op {
                ritual: "move-one",
                need: &move_need,
                effect: "write",
            },
        )
        .expect("pact Op should be allowed before narrowing agreer");

    // Narrow alice's charter (seq 2): keep `move-one` in rituals, but drop `mail.move`.
    let narrow_c2 = make_charter(
        &org.root,
        &org.admin,
        "alice",
        CKind::Summoner,
        &alice_key,
        Custody::Device,
        "org-admin",
        Some(org.admin_hash.clone()),
        scope(
            &["move-one"],
            &["pact_agree", "invoke"],
            vec![grant_pat("move-one", "mail", "search", &[("folder", "Inbox")])],
        ),
        2,
    );
    b.call("org_admit", json!({"charter": narrow_c2})).unwrap();

    // Next Op for `mail.move` is refused inside Core::authorize!
    let op_err = b
        .core
        .authorize(
            &pact_principal,
            &Act::Op {
                ritual: "move-one",
                need: &move_need,
                effect: "write",
            },
        )
        .expect_err("pact Op must be refused after narrowing agreer's grants");
    assert_eq!(op_err.code, "not_authorized", "{op_err:?}");

    // Narrow alice's charter further (seq 3): drop `move-one` from rituals.
    let narrow_c3 = make_charter(
        &org.root,
        &org.admin,
        "alice",
        CKind::Summoner,
        &alice_key,
        Custody::Device,
        "org-admin",
        Some(org.admin_hash),
        scope(&["other-only"], &["pact_agree"], vec![]),
        3,
    );
    b.call("org_admit", json!({"charter": narrow_c3})).unwrap();

    // Next Run is refused inside Core::authorize!
    let run_err = b
        .core
        .authorize(&pact_principal, &Act::Run { ritual: "move-one" })
        .expect_err("pact Run must be refused after narrowing agreer's rituals");
    assert_eq!(run_err.code, "not_authorized", "{run_err:?}");

    // And a real pact call now delivers `refused`.
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}}))
        .unwrap();
    let delivered = entries(&b, "order-parts")
        .into_iter()
        .find(|e| e.kind == Kind::Deliver && e.call == Some(1))
        .expect("call 1 should deliver refusal");
    assert_eq!(delivered.data["outcome"], "refused", "{delivered:?}");
    stop(&[&a, &b]);
}

#[test]
fn pact_acceptance_runs_as_caller() {
    let (a, b) = agreed("accept: checks\n");
    a.call("familiar_new", json!({"name": "buyer"})).unwrap();
    a.call(
        "familiar_allow",
        json!({"name": "buyer", "rituals": [], "pacts": ["order-parts"]}),
    )
    .unwrap();
    // Familiar `buyer` makes the pact call.
    a.core
        .dispatch_as(
            "familiar:buyer",
            "pact_call",
            json!({"pact": "order-parts", "args": {"amount": 10}}),
        )
        .unwrap();
    let _ = callee_run(&b, 1);
    poll_until_call_state(&a, 1, "accepted");

    // The acceptance ritual (`check-quote`) on caller `a` must record
    // `principal_id = "familiar:buyer"` and `familiar = "familiar:buyer"` (never `pact:order-parts`).
    let (principal_id, familiar): (Option<String>, Option<String>) = a
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, familiar FROM summons WHERE ritual='check-quote' ORDER BY started DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("acceptance ritual summon should exist");
    assert_eq!(principal_id.as_deref(), Some("familiar:buyer"));
    assert_eq!(familiar.as_deref(), Some("familiar:buyer"));

    // Refused case: if `buyer` is revoked before acceptance runs on a second
    // call, the acceptance ritual is refused (and call is rejected, never
    // falling back to owner).
    let pact_id = a.core.pact_row("order-parts").unwrap().id;
    a.core
        .dispatch_as(
            "familiar:buyer",
            "pact_call",
            json!({"pact": "order-parts", "args": {"amount": 20}}),
        )
        .unwrap();
    let _ = callee_run(&b, 2);
    // Revoke `buyer` before `a` polls and runs `maybe_accept`.
    a.call("familiar_revoke", json!({"name": "buyer"})).unwrap();
    poll_until_call_state(&a, 2, "rejected");

    // Verify `maybe_accept` refuses a call whose `asked_by` is NULL, and
    // `run_acceptance` refuses when no principal is bound on the thread.
    {
        let db = a.core.db.lock().unwrap();
        // Remove the Reject entry for call 2 so `maybe_accept` sees it as delivered-unsettled.
        db.execute(
            "DELETE FROM pact_entries WHERE pact=?1 AND n=(SELECT MAX(n) FROM pact_entries WHERE pact=?1)",
            params![pact_id],
        )
        .unwrap();
        db.execute(
            "UPDATE pact_calls SET state='delivered', asked_by=NULL WHERE pact=?1 AND call=2",
            params![pact_id],
        )
        .unwrap();
    }
    let null_err = a
        .core
        .maybe_accept(&pact_id, 2)
        .expect_err("maybe_accept must refuse NULL asked_by");
    assert_eq!(null_err.code, "not_authorized", "{null_err:?}");
    let err = a
        .core
        .run_acceptance(
            &super::pacts::terms_of(&a.core.db.lock().unwrap(), &pact_id).unwrap(),
            &json!({"amount": 10}),
        )
        .expect_err("run_acceptance without a bound principal must refuse");
    assert!(err.contains("principal"), "unexpected error: {err}");
    stop(&[&a, &b]);
}

#[test]
fn operator_pact_call_acceptance_runs_as_operator_and_sends_asked_by() {
    let (a, b) = agreed("accept: checks\n");
    a.call(
        "operator_add",
        json!({"name": "alice", "template": "admin", "key": crate::keys::generate().public().text()}),
    )
    .unwrap();

    // Operator `alice` makes the pact call.
    a.core
        .dispatch_operator(
            "alice",
            Some("admin"),
            "pact_call",
            json!({"pact": "order-parts", "args": {"amount": 10}}),
        )
        .unwrap();
    let _ = callee_run(&b, 1);
    poll_until_call_state(&a, 1, "accepted");

    // Callee received `asked_by = "operator:alice"` in the Call entry.
    let call_entry = entries(&b, "order-parts")
        .into_iter()
        .find(|e| e.kind == Kind::Call && e.call == Some(1))
        .expect("callee should have Call entry for call 1");
    assert_eq!(
        call_entry.data["asked_by"].as_str(),
        Some("operator:alice"),
        "operator name must reach peer in Call.asked_by: {call_entry:?}"
    );

    // Caller's acceptance ritual ran as `operator:alice` (never `pact:order-parts` or `owner`).
    let (principal_id, familiar): (Option<String>, Option<String>) = a
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, familiar FROM summons WHERE ritual='check-quote' ORDER BY started DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("acceptance ritual summon should exist");
    assert_eq!(principal_id.as_deref(), Some("operator:alice"));
    assert_eq!(familiar.as_deref(), Some("operator:alice"));
    stop(&[&a, &b]);
}

#[test]
fn pact_operator_agreer_revoke_refuses_run_pure_op_and_model_meet() {
    use super::principal::{Act, PrincipalId};
    use crate::charter::{Custody, Kind as CKind};

    let org = OrgFixture::from_home(callee_home_with_cfg(""));
    let (alice_key, _) = org.admit_summoner(
        "alice",
        scope(
            &["move-one"],
            &["pact_agree", "invoke"],
            vec![
                grant_pat("move-one", "mail", "*", &[("folder", "Inbox")]),
                grant_pat("move-one", "mail", "locate", &[]),
                grant_pat("move-one", "model", "*", &[]),
            ],
        ),
    );
    org.activate();

    let (a, b) = pair_with(true, org.home);
    let file = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    a.call("pact_offer", json!({"peer": "b", "file": file}))
        .unwrap();
    b.core
        .dispatch_operator(
            "alice",
            Some("summoner"),
            "pact_agree",
            json!({"pact": "order-parts"}),
        )
        .unwrap();
    a.call("pact_poll", json!({})).unwrap();

    let _ck = super::principal::CounterpartyKeyGuard::enter(a.core.key.public());
    let pact_principal = PrincipalId::Pact("order-parts".into());
    let pure_need = crate::reagent::need("data", "merge", &[], &[]);

    // 1. Before narrowing/revoking: Model and pure Op are allowed.
    b.core
        .authorize(
            &pact_principal,
            &Act::Model {
                ritual: "move-one",
                model: "mock/keyword",
            },
        )
        .expect("pact Model should be allowed when agreer charter grants model.call");
    b.core
        .authorize(
            &pact_principal,
            &Act::Op {
                ritual: "move-one",
                need: &pure_need,
                effect: "pure",
            },
        )
        .expect("pact pure Op should be allowed while agreer is live");

    // 2. Narrow alice's charter to drop `model.call`: Act::Model meet refuses.
    let narrow_c2 = make_charter(
        &org.root,
        &org.admin,
        "alice",
        CKind::Summoner,
        &alice_key,
        Custody::Device,
        "org-admin",
        Some(org.admin_hash),
        scope(
            &["move-one"],
            &["pact_agree", "invoke"],
            vec![
                grant_pat("move-one", "mail", "*", &[("folder", "Inbox")]),
                grant_pat("move-one", "mail", "locate", &[]),
            ],
        ),
        2,
    );
    b.call("org_admit", json!({"charter": narrow_c2})).unwrap();
    let model_err = b
        .core
        .authorize(
            &pact_principal,
            &Act::Model {
                ritual: "move-one",
                model: "mock/keyword",
            },
        )
        .expect_err("pact Model must be refused when agreer charter drops model.call");
    assert_eq!(model_err.code, "not_authorized", "{model_err:?}");

    // 3. Revoke operator-agreer `alice`: Run, pure Op, Model, and real pact_call are all refused.
    b.core
        .dispatch_operator(
            "org-admin",
            Some("summoner"),
            "operator_revoke",
            json!({"name": "alice"}),
        )
        .unwrap();

    let run_err = b
        .core
        .authorize(&pact_principal, &Act::Run { ritual: "move-one" })
        .expect_err("pact Run must be refused after operator-agreer revoke");
    assert_eq!(run_err.code, "not_authorized", "{run_err:?}");

    let pure_err = b
        .core
        .authorize(
            &pact_principal,
            &Act::Op {
                ritual: "move-one",
                need: &pure_need,
                effect: "pure",
            },
        )
        .expect_err("pact pure Op must be refused after operator-agreer revoke");
    assert_eq!(pure_err.code, "not_authorized", "{pure_err:?}");

    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 10}}))
        .unwrap();
    let delivered = entries(&b, "order-parts")
        .into_iter()
        .find(|e| e.kind == Kind::Deliver && e.call == Some(1))
        .expect("call 1 should deliver refusal after agreer revoke");
    assert_eq!(delivered.data["outcome"], "refused", "{delivered:?}");
    stop(&[&a, &b]);
}

#[test]
fn bb_r7_0001_pact_offer_requires_owner_presence() {
    use crate::presence::test_vectors::TestSkKey;
    use crate::presence::{
        write_policy_atomic, PolicySource, PresencePolicy, SSH_SK_USER_PRESENCE_REQD,
    };

    let (a, b) = pair_with(true, callee_home());
    let key = TestSkKey::from_seed([7u8; 32], "ssh:summonr");
    let policy_path = b.root.join("presence-policy");
    let policy = PresencePolicy {
        version: 1,
        core_ids: vec![b.core.key.public().id()],
        keys: vec![key.enrolled(false, true)],
    };
    write_policy_atomic(&policy_path, &policy).unwrap();
    b.core
        .set_presence_policy_source(PolicySource::for_test(policy_path, false));

    let file = terms_file(&b, &a, &b, &move_one_hash(&b), "");
    let offer_params = json!({"peer": "a", "file": file});

    // Without owner presence proof, callee pact_offer MUST be refused.
    let err = b
        .call("pact_offer", offer_params.clone())
        .expect_err("callee pact_offer must require owner presence when enrolled");
    assert_eq!(err.exit, 4, "{err:?}");
    assert_eq!(err.data["presence_required"], json!(true), "{err:?}");
    assert_eq!(count(&b, "SELECT COUNT(*) FROM pacts"), 0);

    // With a valid owner presence proof, callee pact_offer succeeds.
    let ch = b
        .call(
            "presence_challenge",
            json!({"method": "pact_offer", "params": offer_params}),
        )
        .unwrap();
    let sig = key.sign(
        crate::presence::PRESENCE_NAMESPACE,
        ch["payload"].as_str().unwrap().as_bytes(),
        SSH_SK_USER_PRESENCE_REQD,
        1,
    );
    let mut authed = offer_params;
    authed["_presence"] = json!({"nonce": ch["nonce"], "signature": sig});
    let out = b.call("pact_offer", authed).unwrap();
    assert_eq!(out["side"], "callee", "{out}");
    assert_eq!(out["state"], "offered", "{out}");

    // Remote caller can now fetch and agree.
    a.call("pact_fetch", json!({"peer": "b"})).unwrap();
    a.call("pact_agree", json!({"pact": "order-parts"})).unwrap();
    assert_eq!(state(&b, "order-parts"), "agreed");
    stop(&[&a, &b]);
}

#[test]
fn bb_r7_0002_pact_limit_monotonicity_visibility_and_stricter_cleanup_time() {
    let (a, b) = agreed_with("", &[("per_call: {tool_calls: 20", "per_call: {tool_calls: 6")]);

    // 1. Tighten local limits including cleanup_time.
    b.call(
        "pact_limit",
        json!({"pact": "order-parts", "limits": {"tool_calls": 3, "cleanup_time": "2s"}}),
    )
    .unwrap();

    // 2. Wiping tightened limits via `limits: {}` or loosening any field MUST fail.
    let wipe_err = b
        .call("pact_limit", json!({"pact": "order-parts", "limits": {}}))
        .expect_err("empty limits must not wipe existing tightened local_limits");
    assert_eq!(wipe_err.code, "invalid_input", "{wipe_err:?}");

    let loose_tc = b
        .call(
            "pact_limit",
            json!({"pact": "order-parts", "limits": {"tool_calls": 4, "cleanup_time": "2s"}}),
        )
        .expect_err("loosening tool_calls must be refused");
    assert_eq!(loose_tc.code, "invalid_input", "{loose_tc:?}");

    let loose_ct = b
        .call(
            "pact_limit",
            json!({"pact": "order-parts", "limits": {"tool_calls": 3, "cleanup_time": "5s"}}),
        )
        .expect_err("loosening cleanup_time must be refused");
    assert_eq!(loose_ct.code, "invalid_input", "{loose_ct:?}");

    // 3. Further tightening succeeds and `stricter()` preserves b.cleanup_time on dispatch.
    b.call(
        "pact_limit",
        json!({"pact": "order-parts", "limits": {"tool_calls": 2, "cleanup_time": "1s"}}),
    )
    .unwrap();
    a.call("pact_call", json!({"pact": "order-parts", "args": {"amount": 1}}))
        .unwrap();
    let done = callee_run(&b, 1);
    let mana_raw: String = b
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT essence FROM summons WHERE id=?1",
            params![done["id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let mana: Value = serde_json::from_str(&mana_raw).unwrap();
    assert_eq!(mana["tool_calls"], 2, "{mana}");
    assert_eq!(mana["cleanup_time"], "1000ms", "{mana}");

    // 4. Scoped operators cannot list, limit, end, or decline Owner's pacts.
    let op_sec = crate::keys::Keypair::from_secret(&[11u8; 32]);
    b.call(
        "operator_add",
        json!({"name": "sec-op", "template": "security_admin", "key": op_sec.public().text()}),
    )
    .unwrap();
    // Narrow sec-op to pact_limit/pact_list without audit_* so it does not have SeeAll.
    b.call(
        "scope_set",
        json!({
            "principal": "operator:sec-op",
            "scope": {
                "rituals": ["*"],
                "grants": [],
                "rpc": ["pact_list", "pact_limit"],
            }
        }),
    )
    .unwrap();
    let op_rev = crate::keys::Keypair::from_secret(&[12u8; 32]);
    b.call(
        "operator_add",
        json!({"name": "rev-op", "template": "reviewer", "key": op_rev.public().text()}),
    )
    .unwrap();
    // Narrow rev-op to pact_end/pact_decline/pact_list without audit_* so it does not have SeeAll.
    b.call(
        "scope_set",
        json!({
            "principal": "operator:rev-op",
            "scope": {
                "rituals": ["*"],
                "grants": [],
                "rpc": ["pact_list", "pact_end", "pact_decline"],
            }
        }),
    )
    .unwrap();

    let listed = b
        .core
        .dispatch_operator("sec-op", Some("security_admin"), "pact_list", json!({}))
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 0, "scoped operator must not list Owner's pacts: {listed}");

    let lim_err = b
        .core
        .dispatch_operator(
            "sec-op",
            Some("security_admin"),
            "pact_limit",
            json!({"pact": "order-parts", "limits": {"tool_calls": 1, "cleanup_time": "1s"}}),
        )
        .expect_err("scoped operator must not pact_limit Owner's pact");
    assert_eq!(lim_err.code, "not_found", "{lim_err:?}");

    let end_err = b
        .core
        .dispatch_operator(
            "rev-op",
            Some("reviewer"),
            "pact_end",
            json!({"pact": "order-parts"}),
        )
        .expect_err("scoped operator must not pact_end Owner's pact");
    assert_eq!(end_err.code, "not_found", "{end_err:?}");

    // Offer a second pact from `a` to `b`, then ensure `rev-op` cannot decline it.
    let file2 = terms_file(&a, &a, &b, &move_one_hash(&b), "");
    let text2 = std::fs::read_to_string(&file2)
        .unwrap()
        .replace("pact: order-parts", "pact: order-parts-2");
    std::fs::write(&file2, text2).unwrap();
    a.call("pact_offer", json!({"peer": "b", "file": file2})).unwrap();
    assert_eq!(state(&b, "order-parts-2"), "offered");

    let dec_err = b
        .core
        .dispatch_operator(
            "rev-op",
            Some("reviewer"),
            "pact_decline",
            json!({"pact": "order-parts-2"}),
        )
        .expect_err("scoped operator must not pact_decline an invisible offered pact");
    assert_eq!(dec_err.code, "not_found", "{dec_err:?}");
    assert_eq!(state(&b, "order-parts-2"), "offered");
    stop(&[&a, &b]);
}

#[test]
fn r25_0003_unattested_non_refused_deliver_outcomes_freeze_pact() {
    for bad_outcome in [json!("failed"), json!("denied"), json!("canceled"), Value::Null] {
        let (a, b) = agreed("");
        let row = a.core.pact_row("order-parts").unwrap();
        // Append Call #1 on both sides by sending a real call or appending on `a` directly.
        a.core
            .db
            .tx(|tx| {
                let s = append_own(
                    tx,
                    &a.core.key,
                    &row.id,
                    Kind::Call,
                    Some(1),
                    json!({"inputs": {"amount": 1}, "asked_by": ""}),
                )?;
                Ok(s)
            })
            .unwrap();
        let head = entries(&a, "order-parts").pop().unwrap();
        let forged = pact::seal_entry(
            &b.core.key,
            &row.id,
            head.n + 1,
            &head.hash,
            Kind::Deliver,
            Some(1),
            crate::util::now_ms(),
            json!({"outcome": bad_outcome}),
        );
        let err = received(&a, &row.id, &forged, &b.core.key.public()).unwrap_err();
        assert_eq!(err.code, "state_conflict", "outcome={bad_outcome:?} must be refused: {err:?}");
        assert!(
            err.message.contains("frozen"),
            "outcome={bad_outcome:?} must freeze pact: {err:?}"
        );
        assert_eq!(state(&a, "order-parts"), "frozen");
        assert!(
            !entries(&a, "order-parts")
                .iter()
                .any(|e| e.kind == Kind::Deliver),
            "unattested delivery for outcome={bad_outcome:?} must not be stored"
        );
        stop(&[&a, &b]);
    }
}

#[test]
fn r25_0003_frozen_pact_rejects_duplicate_entry_consistently() {
    let (a, b) = agreed("");
    let row = a.core.pact_row("order-parts").unwrap();
    let existing_signed = {
        let db = a.core.db.lock().unwrap();
        crate::core::pacts::thread_of(&db, &row.id)
            .unwrap()
            .pop()
            .unwrap()
            .1
    };
    a.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE pacts SET state='frozen' WHERE id=?1", [&row.id])
        .unwrap();
    let err = a
        .core
        .db
        .tx(|tx| store_received(tx, &row.id, &existing_signed, &b.core.key.public()))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict", "{err:?}");
    assert!(err.message.contains("frozen"), "{err:?}");
    stop(&[&a, &b]);
}

#[test]
fn r25_0003_sequence_number_overflow_fails_closed() {
    let (a, b) = agreed("");
    let row = a.core.pact_row("order-parts").unwrap();
    let max_entry = pact::seal_entry(
        &b.core.key,
        &row.id,
        i64::MAX,
        &entries(&a, "order-parts").last().unwrap().hash,
        Kind::Agree,
        None,
        crate::util::now_ms(),
        json!({}),
    );
    a.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pact_entries (pact, n, bytes, sig, hash, by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                row.id,
                i64::MAX,
                max_entry.bytes,
                max_entry.sig,
                max_entry.hash,
                b.core.key.public().id()
            ],
        )
        .unwrap();
    let err = a
        .core
        .db
        .tx(|tx| append_own(tx, &a.core.key, &row.id, Kind::End, None, json!({})))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict", "{err:?}");
    assert!(err.message.contains("overflow"), "{err:?}");
    stop(&[&a, &b]);
}
