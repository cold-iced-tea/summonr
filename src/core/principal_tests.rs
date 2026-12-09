//! Principal ids and request identity across unsigned, signed, agent.sock, and pact channels.
use super::agent_socket::ResolvedAgents;
use super::principal::{
    authorize_calls, current_principal, last_entered_principal, last_ward_principal,
    peer_is_core_owner, reset_authorize_calls, reset_last_entered_principal, reset_ward_principal,
    Act, CounterpartyKeyGuard, PrincipalGuard, PrincipalId,
};
use super::test_home::{repo, Home};
use super::*;
use crate::charter::{Charter, Custody, Kind};
use crate::envelope::{new_nonce, open_reply, seal_request};
use crate::keys::{self, Keypair};
use crate::pact::{Ceilings, Pinned, Terms, Totals};
use crate::ritual::{Grant, Mana};
use crate::scope::{GrantPattern, Scope};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::net::UnixStream;
use std::path::Path;

fn last_dispatched(h: &Home) -> Option<(String, Option<PrincipalId>)> {
    h.core.dispatch_principals.lock().unwrap().last().cloned()
}

fn clear_dispatched(h: &Home) {
    h.core.dispatch_principals.lock().unwrap().clear();
}

#[test]
fn principal_id_round_trips() {
    let cases = [
        (PrincipalId::Owner, "owner"),
        (PrincipalId::Agent, "agent"),
        (PrincipalId::Operator("alice".into()), "operator:alice"),
        (PrincipalId::Familiar("builder".into()), "familiar:builder"),
        (PrincipalId::Pact("order-parts".into()), "pact:order-parts"),
    ];
    for (id, text) in cases {
        assert_eq!(id.to_string(), text);
        assert_eq!(PrincipalId::parse(text), Some(id));
    }
    for invalid in [
        "",
        "local:uid=1000:pid=5",
        "local:owner",
        "familiar:",
        "operator:",
        "pact:",
        "owner:extra",
        "agent:extra",
        "unknown:foo",
    ] {
        assert_eq!(
            PrincipalId::parse(invalid),
            None,
            "expected None for {invalid:?}"
        );
    }
}

#[test]
fn current_principal_without_guard_is_none() {
    assert_eq!(current_principal(), None);
    let h = Home::new("");
    let err = h.core.dispatch("rituals", json!({})).unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4, "{err:?}");
}

#[test]
fn principal_guard_nests_and_restores() {
    assert_eq!(current_principal(), None);
    {
        let _outer = PrincipalGuard::enter(PrincipalId::Familiar("f".into()));
        assert_eq!(
            current_principal(),
            Some(PrincipalId::Familiar("f".into()))
        );
        {
            let _inner = PrincipalGuard::enter(PrincipalId::Operator("op".into()));
            assert_eq!(
                current_principal(),
                Some(PrincipalId::Operator("op".into()))
            );
        }
        assert_eq!(
            current_principal(),
            Some(PrincipalId::Familiar("f".into()))
        );
    }
    assert_eq!(current_principal(), None);
}

#[cfg(target_os = "linux")]
#[test]
fn peer_is_core_owner_accepts_same_uid_socketpair() {
    let (a, _b) = UnixStream::pair().expect("socketpair");
    assert!(peer_is_core_owner(&a));
}

#[test]
fn unsigned_socket_from_other_uid_is_refused() {
    let h = Home::new("");

    // `ping` is allowed from another uid through the production handler.
    let ping = h
        .core
        .handle_unsigned_request(false, &json!({"method": "ping", "params": {}}), None)
        .expect("ping returns a reply");
    assert!(ping.is_ok(), "ping should succeed: {ping:?}");

    // Any other method — including `subscribe` — is refused with not_authorized (exit 4).
    for method in [
        "subscribe",
        "rituals",
        "identity",
        "list",
        "chain_verify",
        "audit_verify",
    ] {
        let err = h
            .core
            .handle_unsigned_request(false, &json!({"method": method, "params": {}}), None)
            .expect("refused request returns a reply")
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "method `{method}`: {err:?}");
        assert_eq!(err.exit, 4, "method `{method}`: {err:?}");
    }

    // Same uid as the core owner succeeds.
    let ok = h
        .core
        .handle_unsigned_request(true, &json!({"method": "rituals", "params": {}}), None)
        .expect("rituals returns a reply");
    assert!(ok.is_ok(), "owner uid should succeed: {ok:?}");
}

#[test]
fn unsigned_owner_declaring_agent_is_agent() {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);

    clear_dispatched(&h);
    let res = h
        .core
        .handle_unsigned_request(
            true,
            &json!({
                "method": "rehearse",
                "params": {
                    "target": "total-receipt",
                    "args": {"text": "{\"amounts_minor\":[100,25]}"},
                    "caller": "agent"
                }
            }),
            None,
        )
        .expect("rehearse returns a reply");
    assert!(res.is_ok(), "rehearse as agent should succeed: {res:?}");
    assert_eq!(
        last_dispatched(&h),
        Some(("rehearse".into(), Some(PrincipalId::Agent)))
    );
    assert_eq!(current_principal(), None);

    // Without caller or with empty caller, the unsigned owner socket runs as Owner.
    clear_dispatched(&h);
    let res = h
        .core
        .handle_unsigned_request(true, &json!({"method": "rituals", "params": {}}), None)
        .expect("rituals returns a reply");
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(
        last_dispatched(&h),
        Some(("rituals".into(), Some(PrincipalId::Owner)))
    );

    clear_dispatched(&h);
    let res = h
        .core
        .handle_unsigned_request(
            true,
            &json!({
                "method": "rehearse",
                "params": {
                    "target": "total-receipt",
                    "args": {"text": "{\"amounts_minor\":[100,25]}"},
                    "caller": ""
                }
            }),
            None,
        )
        .expect("rehearse returns a reply");
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(
        last_dispatched(&h),
        Some(("rehearse".into(), Some(PrincipalId::Owner)))
    );
}

#[test]
fn unsigned_caller_claiming_familiar_or_pact_is_refused() {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);

    for claim in [
        json!("familiar:builder"),
        json!("pact:order-parts"),
        json!("operator:alice"),
        json!("owner"),
        json!(123),
    ] {
        let err = h
            .core
            .handle_unsigned_request(
                true,
                &json!({
                    "method": "rehearse",
                    "params": {
                        "target": "total-receipt",
                        "args": {"text": "{\"amounts_minor\":[100,25]}"},
                        "caller": claim
                    }
                }),
                None,
            )
            .expect("refused request returns a reply")
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "caller {claim}: {err:?}");
        assert_eq!(err.exit, 4, "caller {claim}: {err:?}");
    }
}

#[test]
fn tether_cancel_runs_as_the_waiters_principal() {
    let h = Home::new(
        "commands:\n  nap: {program: /bin/sleep, args: ['5'], cwd: /tmp, effect: read}\n",
    );
    h.inscribe_def(
        json!({
            "ritual": "wait-park",
            "requires": [{"reagent": "cmd", "action": "read", "on": {"command": "nap"}}],
            "steps": [{
                "id": "nap",
                "operation": "cmd.read",
                "arguments": {"command": "nap", "params": {}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "wait-park",
            "scopes": [{"reagent": "cmd", "select": ["read"]}],
            "on": {"command": "nap"}
        }),
    )
    .unwrap();

    let started = h.call("invoke", json!({"target": "wait-park"})).unwrap();
    let sid = started["summon"].as_str().unwrap().to_string();

    let (mut server_stream, client_stream) = UnixStream::pair().expect("socketpair");
    let dropper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(client_stream);
    });

    clear_dispatched(&h);
    let waited = h
        .core
        .handle_unsigned_request(
            true,
            &json!({
                "method": "wait",
                "params": {
                    "summon": sid,
                    "timeout_ms": 5000,
                    "cancel_on_drop": true,
                    "caller": "agent"
                }
            }),
            Some(&mut server_stream),
        )
        .expect("wait returns a reply")
        .expect("wait should complete after tether cancels");
    dropper.join().unwrap();

    assert_eq!(waited["outcome"], "cancelled", "{waited}");
    let log = h.core.dispatch_principals.lock().unwrap().clone();
    assert!(
        log.contains(&("cancel".to_string(), Some(PrincipalId::Agent))),
        "expected tether cancel to run as Agent, got {log:?}"
    );
    assert_eq!(current_principal(), None);
}

#[test]
fn signed_familiar_and_agent_socket_resolve_same_principal() {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    h.call("familiar_new", json!({"name": "f"})).unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "f", "rituals": ["total-receipt"]}),
    )
    .unwrap();
    let key_file = h.core.paths.config.join("familiars/f.key");
    let key = crate::keys::load(&key_file).unwrap();

    // 1. Signed frame from familiar `f`.
    clear_dispatched(&h);
    let nonce = new_nonce();
    let frame = seal_request(
        &key,
        &h.core.key.public().id(),
        "rituals",
        &json!({}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&frame);
    let opened = open_reply(&reply, &h.core.key.public(), &nonce)
        .expect("signed reply should verify")
        .expect("rituals should succeed for familiar");
    assert!(opened.is_array());
    let signed_principal = last_dispatched(&h).and_then(|(_, p)| p);
    assert_eq!(signed_principal, Some(PrincipalId::Familiar("f".into())));
    assert_eq!(current_principal(), None);

    // 2. agent.sock request mapped to familiar `f`.
    let mut by_uid = HashMap::new();
    by_uid.insert(1001, ("summonr-agent".to_string(), "f".to_string()));
    let resolved = ResolvedAgents {
        gid: 999,
        group: "summonr-agents".to_string(),
        dir: h.root.join("agents"),
        by_uid,
    };
    clear_dispatched(&h);
    let res = h
        .core
        .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": "rituals", "params": {}}));
    assert!(res.is_ok(), "agent.sock rituals should succeed: {res:?}");
    let socket_principal = last_dispatched(&h).and_then(|(_, p)| p);
    assert_eq!(socket_principal, Some(PrincipalId::Familiar("f".into())));
    assert_eq!(signed_principal, socket_principal);
    assert_eq!(current_principal(), None);
}

#[test]
fn signed_operator_sets_operator_principal() {
    let h = Home::new("");
    h.call("operator_new", json!({"name": "alice", "template": "auditor"}))
        .unwrap();
    let key_file = h.core.paths.config.join("operators/alice.key");
    let key = crate::keys::load(&key_file).unwrap();

    clear_dispatched(&h);
    let nonce = new_nonce();
    let frame = seal_request(
        &key,
        &h.core.key.public().id(),
        "rituals",
        &json!({}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&frame);
    let opened = open_reply(&reply, &h.core.key.public(), &nonce)
        .expect("signed reply should verify")
        .expect("rituals should succeed for operator");
    assert!(opened.is_array());
    assert_eq!(
        last_dispatched(&h),
        Some(("rituals".into(), Some(PrincipalId::Operator("alice".into()))))
    );
    assert_eq!(current_principal(), None);
}

#[test]
fn dispatch_counterparty_sets_pact_principal() {
    let h = Home::new("");
    let key = crate::keys::Keypair::from_secret(&[7u8; 32]).public();
    h.call(
        "pact_admit",
        json!({"name": "acme-supplier", "key": key.text()}),
    )
    .unwrap();

    reset_last_entered_principal();
    let res = h
        .core
        .dispatch_counterparty("acme-supplier", &key, "pact_offers", json!({}));
    assert!(res.is_ok(), "pact_offers should succeed: {res:?}");
    assert_eq!(
        last_entered_principal(),
        Some(PrincipalId::Pact("acme-supplier".into()))
    );
    assert_eq!(current_principal(), None);
}

// ---------------------------------------------------------------------------
// Task 2: Baseline enumeration of pre-authorize checks (built by reading the
// old code in signed.rs, operators.rs, rbac.rs, org.rs, server.rs, core.rs,
// resolve.rs, and pacts/calls.rs — never by calling Core::authorize).
// Task 9 compares Core::authorize against this ledger after Task 4 deletes
// the old checks.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BaselineMode {
    SingleOwner,
    Rbac,
    Org,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BaselinePrincipal {
    Owner,
    Agent,
    FamiliarAllowed,
    FamiliarOther,
    OperatorAdmin,
    OperatorAuthor,
    OperatorPolicyAuthor,
    OperatorAgentRunner,
    OperatorSecurityAdmin,
    OperatorReviewer,
    OperatorAuditor,
    OperatorSummoner,
    PactPinned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BaselineDecision {
    pub mode: BaselineMode,
    pub principal: BaselinePrincipal,
    pub act_or_method: &'static str,
    pub allowed: bool,
    pub source: &'static str,
}

/// Every existing allow/refuse decision the old code makes before Task 4
/// removes the duplicated gates. Known bugs fixed by the principal tree
/// (N1-N15, hunt #6, hunt #8) are captured with their *old* behaviour so
/// Task 9 can assert that every diff between `authorize` and this table is
/// an intentional listed fix.
pub(super) const BASELINE_AUTH_DECISIONS: &[BaselineDecision] = &[
    // --- Owner on unsigned core.sock (server.rs:30-53) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "rpc:rituals", allowed: true, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "rpc:inscribe", allowed: true, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "rpc:grant", allowed: true, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "rpc:petition_decide", allowed: true, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "op:file.read", allowed: true, source: "rbac.rs:380" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "read_path", allowed: true, source: "inscribe.rs" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:ping", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:identity", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:chain_verify", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:audit_verify", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:rituals", allowed: false, source: "server.rs:35-53" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:ping", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::Owner, act_or_method: "unsigned_rpc:rituals", allowed: false, source: "server.rs:35-53" },

    // --- Agent (`caller: "agent"`, signed.rs:36-38, core.rs:1252,1781, resolve.rs:284-297) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:rituals", allowed: true, source: "mcp.rs:572" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:invoke", allowed: true, source: "mcp.rs:629" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:rehearse", allowed: true, source: "mcp.rs:583" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:propose_ritual", allowed: true, source: "mcp.rs:735" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:attune.probe", allowed: true, source: "mcp.rs:699" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:pact_list", allowed: false, source: "core.rs:1781" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:pact_show", allowed: false, source: "core.rs:1781" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:pact_call", allowed: false, source: "core.rs:1781" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "rpc:pact_call_status", allowed: false, source: "core.rs:1781" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "user_only_input_change", allowed: false, source: "resolve.rs:284-297" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Agent, act_or_method: "cassette_record_or_replay", allowed: false, source: "core.rs:1252" },

    // --- Familiar (signed.rs:8-12, 215-432) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:ping", allowed: true, source: "signed.rs:215" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:rituals", allowed: true, source: "signed.rs:8-12" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:invoke", allowed: true, source: "signed.rs:8-12" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:pact_call", allowed: true, source: "signed.rs:8-12" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:attune.probe", allowed: true, source: "signed.rs:8-12" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:inscribe", allowed: false, source: "signed.rs:219" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:grant", allowed: false, source: "signed.rs:219" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:petition_decide", allowed: false, source: "signed.rs:219" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "run:exact_allowed", allowed: true, source: "signed.rs:248" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "run:wildcard_prefix_hunt6", allowed: false, source: "signed.rs:248" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarOther, act_or_method: "run:unlisted", allowed: false, source: "signed.rs:248" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "pact:allowed", allowed: true, source: "signed.rs:416" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "attune:allowed", allowed: true, source: "signed.rs:390" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "op:file.read", allowed: true, source: "rbac.rs:380" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "op:file.read_without_rbac_role", allowed: false, source: "rbac.rs:397-405" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "run:charter_allowed", allowed: true, source: "signed.rs:333" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "op:charter_granted", allowed: true, source: "rbac.rs:522" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "op:pure", allowed: true, source: "rbac.rs:505" },

    // --- OperatorRole::allows & is_read_only (operators.rs:49-241) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:inscribe", allowed: true, source: "operators.rs:101" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:grant", allowed: true, source: "operators.rs:101" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:petition_decide", allowed: true, source: "operators.rs:101" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:proposal_accept", allowed: false, source: "signed.rs:89-94" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:rituals", allowed: true, source: "operators.rs:102" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:audit_list", allowed: true, source: "operators.rs:102" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:grant_list", allowed: true, source: "operators.rs:102" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:invoke", allowed: false, source: "operators.rs:102" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:grant", allowed: false, source: "operators.rs:102" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "rpc:inscribe", allowed: true, source: "operators.rs:107" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "rpc:rehearse", allowed: true, source: "operators.rs:109" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "rpc:invoke", allowed: false, source: "operators.rs:103-124" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "rpc:grant", allowed: false, source: "operators.rs:103-124" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "rpc:invoke", allowed: true, source: "operators.rs:129" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "rpc:inscribe", allowed: false, source: "operators.rs:125-146" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "rpc:grant", allowed: false, source: "operators.rs:125-146" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "rpc:inscribe", allowed: true, source: "operators.rs:151" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "rpc:invoke", allowed: true, source: "operators.rs:154" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "rpc:grant", allowed: false, source: "operators.rs:147-185" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:grant", allowed: true, source: "operators.rs:190" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:reliquary_inscribe", allowed: true, source: "operators.rs:215" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:inscribe", allowed: false, source: "operators.rs:186-224" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:invoke", allowed: false, source: "operators.rs:186-224" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "rpc:petition_decide", allowed: true, source: "operators.rs:229" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "rpc:pact_agree", allowed: true, source: "operators.rs:230" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "rpc:invoke", allowed: false, source: "operators.rs:225-238" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "rpc:rituals", allowed: false, source: "operators.rs:239" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "read_path_n15_old_gap", allowed: true, source: "operators.rs:580" },

    // --- RBAC built-in reagent rows (rbac.rs:183-216, 370-459) ---
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:186" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "op:reagent.write", allowed: true, source: "rbac.rs:186" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:189" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "op:reagent.write", allowed: false, source: "rbac.rs:189-190" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:194" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "op:reagent.write", allowed: true, source: "rbac.rs:195" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:199" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "op:reagent.write", allowed: false, source: "rbac.rs:199" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "op:reagent.read", allowed: false, source: "rbac.rs:203-204" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "op:reagent.write", allowed: false, source: "rbac.rs:203-204" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "op:pure_n8_old_gap", allowed: false, source: "rbac.rs:370-459" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:206" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "op:reagent.write", allowed: true, source: "rbac.rs:207" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "op:reagent.read", allowed: true, source: "rbac.rs:213" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "op:reagent.write", allowed: false, source: "rbac.rs:212-213" },

    // --- Org mode operator checks (operators.rs:455-505, org.rs:286-328) ---
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "rpc:read_only_unchecked_n5_old_gap", allowed: true, source: "operators.rs:460" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "rpc:charter_allowed", allowed: true, source: "operators.rs:461" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "rpc:charter_denied", allowed: false, source: "operators.rs:461" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "grant:org_authorize_grants", allowed: true, source: "org.rs:311-328" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "op:pure", allowed: true, source: "rbac.rs:505" },

    // --- Pact callee runs (pacts/calls.rs:288-379, rbac.rs:370-555) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::PactPinned, act_or_method: "run:pinned_ritual", allowed: true, source: "pacts/calls.rs:361-368" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::PactPinned, act_or_method: "op:reagent.read_n3_old_gap", allowed: false, source: "rbac.rs:397-405" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::PactPinned, act_or_method: "op:reagent.read_n3_old_gap", allowed: false, source: "rbac.rs:490" },

    // --- authorize_model and model.* rows (rbac.rs:335-368) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "model:model.call", allowed: true, source: "rbac.rs:361-382" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "model:model.call", allowed: true, source: "rbac.rs:361-382" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "model:model.call", allowed: true, source: "rbac.rs:186,353-366" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "model:model.call", allowed: true, source: "rbac.rs:195,353-366" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "model:model.call", allowed: true, source: "rbac.rs:207,353-366" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorPolicyAuthor, act_or_method: "model:model.call", allowed: false, source: "rbac.rs:189-190,362" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "model:model.call", allowed: false, source: "rbac.rs:199,362" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "model:model.call", allowed: false, source: "rbac.rs:203-204,362" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "model:model.call", allowed: false, source: "rbac.rs:212-213,362" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "model:charter_granted", allowed: true, source: "rbac.rs:354-360" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "model:charter_denied", allowed: false, source: "rbac.rs:354-360" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "model:charter_granted", allowed: true, source: "rbac.rs:354-360" },

    // --- Operator pact_call and attune.probe (operators.rs:98-241) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:pact_call", allowed: true, source: "operators.rs:101" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:attune.probe", allowed: true, source: "operators.rs:101" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "rpc:pact_call", allowed: false, source: "operators.rs:147-185" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuthor, act_or_method: "rpc:attune.probe", allowed: false, source: "operators.rs:147-185" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAgentRunner, act_or_method: "rpc:pact_call", allowed: false, source: "operators.rs:125-146" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:pact_call", allowed: false, source: "operators.rs:186-224" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorReviewer, act_or_method: "rpc:pact_call", allowed: false, source: "operators.rs:225-238" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAuditor, act_or_method: "rpc:pact_call", allowed: false, source: "operators.rs:102" },

    // --- Liveness denials (familiars.rs:400,417; operators.rs:421; org.rs:246-275; pacts/calls.rs:158,308-311) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::FamiliarOther, act_or_method: "liveness:revoked_or_expired_familiar", allowed: false, source: "familiars.rs:400,417" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "liveness:revoked_operator", allowed: false, source: "operators.rs:421" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "liveness:org_chain_not_live", allowed: false, source: "org.rs:246-275" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "liveness:org_chain_not_live", allowed: false, source: "org.rs:246-275" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::PactPinned, act_or_method: "liveness:pact_not_agreed_or_expired", allowed: false, source: "pacts/calls.rs:308-311" },

    // --- Org-mode familiar pact/attune after org_admit overwrite (N6, org.rs:655,678) ---
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "pact:after_org_admit_n6_old_gap", allowed: false, source: "org.rs:655,678" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "attune:after_org_admit_n6_old_gap", allowed: false, source: "org.rs:655,678" },

    // --- grant_confirm, open-target, and floor-lowering grants (local owner only, grants.rs:456-464,485-491,576-592) ---
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "rpc:grant_confirm", allowed: true, source: "grants.rs:576-580" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:grant_confirm", allowed: false, source: "grants.rs:576-580" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "rpc:grant_confirm", allowed: false, source: "grants.rs:576-580" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "rpc:grant_confirm", allowed: true, source: "grants.rs:576-581" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::Owner, act_or_method: "grant:open_targets_or_lower_floor", allowed: true, source: "grants.rs:456-464" },
    BaselineDecision { mode: BaselineMode::SingleOwner, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "grant:open_targets_or_lower_floor", allowed: false, source: "grants.rs:456-464" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorSecurityAdmin, act_or_method: "grant:open_targets_or_lower_floor", allowed: false, source: "grants.rs:456-464" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "grant:open_targets_or_lower_floor", allowed: false, source: "grants.rs:456-464" },

    // --- propose_ritual under rbac.enforce (hunt #7, proposals.rs:111-113, server.rs:47-48) ---
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Owner, act_or_method: "rpc:propose_ritual_hunt7", allowed: false, source: "server.rs:47-48" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:propose_ritual_hunt7", allowed: false, source: "proposals.rs:111-113" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::OperatorAdmin, act_or_method: "rpc:propose_ritual_hunt7", allowed: false, source: "proposals.rs:111-113" },

    // --- Org operator ritual check on invoke/job_work vs rehearse/revive (N4, operators.rs:465-495) ---
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "run:invoke_charter_checked", allowed: true, source: "operators.rs:466-494" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "run:job_work_charter_checked", allowed: true, source: "operators.rs:466-494" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "run:rehearse_unchecked_n4_old_gap", allowed: true, source: "operators.rs:466" },
    BaselineDecision { mode: BaselineMode::Org, principal: BaselinePrincipal::OperatorSummoner, act_or_method: "run:revive_unchecked_n4_old_gap", allowed: true, source: "operators.rs:466" },

    // --- RBAC-mode rows for familiars and agents (server.rs:30-53, rbac.rs:374-406) ---
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Agent, act_or_method: "unsigned_rpc:rituals", allowed: false, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Agent, act_or_method: "unsigned_rpc:invoke", allowed: false, source: "server.rs:30-53" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::Agent, act_or_method: "unsigned_rpc:ping", allowed: true, source: "server.rs:36-39" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "rpc:rituals", allowed: true, source: "signed.rs:8-12" },
    BaselineDecision { mode: BaselineMode::Rbac, principal: BaselinePrincipal::FamiliarAllowed, act_or_method: "model:without_rbac_role", allowed: false, source: "rbac.rs:361-405" },
];

#[test]
fn baseline_enumeration_is_well_formed() {
    assert!(!BASELINE_AUTH_DECISIONS.is_empty());
    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org] {
        assert!(
            BASELINE_AUTH_DECISIONS.iter().any(|d| d.mode == mode),
            "baseline missing mode {mode:?}"
        );
    }
    for kind in [
        BaselinePrincipal::Owner,
        BaselinePrincipal::Agent,
        BaselinePrincipal::FamiliarAllowed,
        BaselinePrincipal::OperatorAdmin,
        BaselinePrincipal::PactPinned,
    ] {
        assert!(
            BASELINE_AUTH_DECISIONS.iter().any(|d| d.principal == kind),
            "baseline missing principal {kind:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Task 2: Core::authorize tests
// ---------------------------------------------------------------------------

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

pub(super) fn file_read_grant(root: &str) -> Grant {
    Grant {
        reagent: "file".into(),
        action: "read_text".into(),
        on: BTreeMap::from([("root".into(), root.into())]),
        into: BTreeMap::new(),
        ..Default::default()
    }
}

pub(super) fn data_pure_grant() -> Grant {
    Grant {
        reagent: "data".into(),
        action: "merge".into(),
        on: BTreeMap::new(),
        into: BTreeMap::new(),
        ..Default::default()
    }
}

/// Insert a live agreed callee pact pinning `ritual_name` (latest saved version)
/// directly into `pacts` and return the caller counterparty's keypair so tests
/// can drive counterparty requests and `CounterpartyKeyGuard`.
pub(super) fn insert_agreed_pact(
    h: &Home,
    pact_name: &str,
    ritual_name: &str,
    expires: &str,
    ceilings: Ceilings,
) -> Keypair {
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name=?1 ORDER BY version DESC LIMIT 1",
            params![ritual_name],
            |r| r.get(0),
        )
        .expect("ritual must be inscribed before inserting pact");
    let peer_key = keys::generate();
    let terms = Terms {
        pact: pact_name.into(),
        caller: peer_key.public().text(),
        callee: h.core.key.public().text(),
        witnesses: Vec::new(),
        ritual: Pinned {
            name: ritual_name.into(),
            hash,
        },
        fixed: serde_json::Map::new(),
        inputs: Vec::new(),
        ceilings,
        held_by_caller: Vec::new(),
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: expires.into(),
        revises: None,
    };
    let terms_json = serde_json::to_string(&terms).unwrap();
    let id = format!("pact-id-{pact_name}");
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, state, terms, created, agreed_by) VALUES (?1, ?2, 'peer-a', 'callee', 'agreed', ?3, ?4, 'owner')",
            params![id, pact_name, terms_json, now_ms()],
        )
        .unwrap();
    peer_key
}

/// Build a test Home in the requested mode with:
/// - inscribed ritual `r-ok` with a standing `file.read` grant on `/work`
/// - familiar `fam` allowed `r-ok`, `pact:p-ok`, `attune:mock`
/// - operator `op` (author in single-owner/rbac; chartered summoner in org with
///   `rituals: ["r-ok"]`, `rpc: ["rituals", "invoke", "inscribe", "grant", "pact_call", "attune.probe"]`,
///   `grants: [r-ok file.read on /work, r-ok model.*]`)
/// - agreed callee pact `p-ok` pinning `r-ok` with standing `file.read` grant on `/work`
pub(super) fn setup_mode_home(mode: BaselineMode) -> Home {
    let cfg = match mode {
        BaselineMode::Rbac => "core:\n  owner_channel: key\n",
        BaselineMode::SingleOwner | BaselineMode::Org => "",
    };
    let h = Home::new(cfg);
    h.inscribe_def(
        json!({
            "ritual": "r-ok",
            "mana": {"requests": 1, "time": "1m"},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": "/work"}}],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "r-ok",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/work"}
        }),
    )
    .unwrap();

    insert_agreed_pact(
        &h,
        "p-ok",
        "r-ok",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );

    if mode == BaselineMode::Org {
        let root = keys::generate();
        let admin_key = keys::generate();
        let op_key = keys::generate();
        let fam_key = keys::generate();
        h.call("org_init", json!({"root_key": root.public().text()}))
            .unwrap();
        let admin_c = make_charter(
            &root,
            &root,
            "org-admin",
            Kind::Summoner,
            &admin_key,
            Custody::Device,
            "root",
            None,
            crate::scope::template("admin").unwrap(),
            1,
        );
        let admin_hash = h
            .call("org_admit", json!({"charter": admin_c}))
            .unwrap()["hash"]
            .as_str()
            .unwrap()
            .to_string();

        let op_scope = Scope {
            rituals: vec!["r-ok".into()],
            grants: vec![
                GrantPattern {
                    ritual: "r-ok".into(),
                    reagent: "file".into(),
                    action: "read_text".into(),
                    on: BTreeMap::from([("root".into(), "/work".into())]),
                    into: BTreeMap::new(),
                },
                GrantPattern {
                    ritual: "r-ok".into(),
                    reagent: "model".into(),
                    action: "*".into(),
                    on: BTreeMap::new(),
                    into: BTreeMap::new(),
                },
            ],
            rpc: vec![
                "rituals".into(),
                "invoke".into(),
                "inscribe".into(),
                "grant".into(),
                "pact_call".into(),
                "attune.probe".into(),
            ],
        };
        let op_c = make_charter(
            &root,
            &admin_key,
            "op",
            Kind::Summoner,
            &op_key,
            Custody::Device,
            "org-admin",
            Some(admin_hash.clone()),
            op_scope.clone(),
            1,
        );
        let op_hash = h
            .call("org_admit", json!({"charter": op_c}))
            .unwrap()["hash"]
            .as_str()
            .unwrap()
            .to_string();

        let fam_c = make_charter(
            &root,
            &op_key,
            "fam",
            Kind::Familiar,
            &fam_key,
            Custody::Hosted,
            "op",
            Some(op_hash),
            op_scope,
            1,
        );
        h.call("org_admit", json!({"charter": fam_c})).unwrap();
        // Keep pact: and attune: entries on the familiar principal (N6).
        {
            let db = h.core.db.lock().unwrap();
            let mut row = super::principal::principal_row_in(&db, "familiar:fam").unwrap().unwrap();
            row.local_scope.pacts = vec!["p-ok".into()];
            row.local_scope.providers = vec!["mock".into()];
            db.execute(
                "UPDATE principals SET local_scope_json=?1 WHERE id='familiar:fam'",
                params![serde_json::to_string(&row.local_scope).unwrap()],
            )
            .unwrap();
        }
        h.call("org_activate", json!({})).unwrap();
    } else {
        h.call("familiar_new", json!({"name": "fam"})).unwrap();
        {
            let db = h.core.db.lock().unwrap();
            let mut row = super::principal::principal_row_in(&db, "familiar:fam").unwrap().unwrap();
            row.scope.rituals = vec!["r-ok".into()];
            row.local_scope.pacts = vec!["p-ok".into()];
            row.local_scope.providers = vec!["mock".into()];
            db.execute(
                "UPDATE principals SET scope_json=?1, local_scope_json=?2 WHERE id='familiar:fam'",
                params![
                    serde_json::to_string(&row.scope).unwrap(),
                    serde_json::to_string(&row.local_scope).unwrap(),
                ],
            )
            .unwrap();
        }
        h.call("operator_new", json!({"name": "op", "template": "author"}))
            .unwrap();
    }

    h
}

#[derive(Clone, Copy, Debug)]
enum MatrixAct {
    Rpc,
    Run,
    Save,
    Grant,
    Op,
    Model,
    Pact,
    Attune,
    ReadPath,
}

#[derive(Clone, Copy, Debug)]
enum MatrixPrincipal {
    Owner,
    Agent,
    Familiar,
    Operator,
    Pact,
}

#[test]
fn authorize_matrix() {
    let modes = [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org];
    let principals = [
        MatrixPrincipal::Owner,
        MatrixPrincipal::Agent,
        MatrixPrincipal::Familiar,
        MatrixPrincipal::Operator,
        MatrixPrincipal::Pact,
    ];
    let acts = [
        MatrixAct::Rpc,
        MatrixAct::Run,
        MatrixAct::Save,
        MatrixAct::Grant,
        MatrixAct::Op,
        MatrixAct::Model,
        MatrixAct::Pact,
        MatrixAct::Attune,
        MatrixAct::ReadPath,
    ];

    // Expected allow/deny table for the fixture in `setup_mode_home`.
    // Each cell encodes the Task 2 brief + fix-1 rules verbatim.
    let expected = |mode: BaselineMode, p: MatrixPrincipal, a: MatrixAct| -> bool {
        #[allow(clippy::match_same_arms)]
        match (p, a) {
            // Owner: allows every act in every mode.
            (MatrixPrincipal::Owner, _) => true,

            // Agent: Rpc allowed for agent methods ("rituals"); ReadPath, Pact,
            // Save, and Grant refused (fix-1 #6); Run, Op, Model, Attune allowed.
            (
                MatrixPrincipal::Agent,
                MatrixAct::ReadPath | MatrixAct::Pact | MatrixAct::Save | MatrixAct::Grant,
            ) => false,
            (MatrixPrincipal::Agent, _) => true,

            // Familiar: Rpc in SIGNED_METHODS, Run/Save via allowed or charter,
            // Pact/Attune via allowed in every mode, Op/Model allowed (charter in org),
            // Grant and ReadPath refused.
            (MatrixPrincipal::Familiar, MatrixAct::Grant | MatrixAct::ReadPath) => false,
            (MatrixPrincipal::Familiar, _) => true,

            // Operator:
            // - ReadPath always refused (N15).
            // - Outside org mode: `op` has role `author`, which allows Rpc("rituals"),
            //   Run, Save, Grant (non-floor-lowering read atom; decision left to Rpc per fix-1 #5),
            //   Op(file.read_text), Model, and refuses Pact, Attune.
            // - In org mode: `op` has charter covering r-ok, file.read_text on /work, model.*,
            //   and rpc including rituals/invoke/inscribe/grant/pact_call/attune.probe.
            (MatrixPrincipal::Operator, MatrixAct::ReadPath) => false,
            (MatrixPrincipal::Operator, MatrixAct::Pact | MatrixAct::Attune) => {
                mode == BaselineMode::Org
            }
            (MatrixPrincipal::Operator, _) => true,

            // Pact: Rpc ("rituals") refused (only counterparty wire RPCs allowed);
            // Run (pinned ritual), Op (within standing grants & limits), Model allowed;
            // everything else refused. Works in all three modes (fixes N3).
            (MatrixPrincipal::Pact, MatrixAct::Run | MatrixAct::Op | MatrixAct::Model) => true,
            (MatrixPrincipal::Pact, _) => false,
        }
    };

    let grant_atom = file_read_grant("/work");
    let atoms = [grant_atom.clone()];
    let host_path = Path::new("/etc/hosts");

    for mode in modes {
        let h = setup_mode_home(mode);
        for p in principals {
            let principal_id = match p {
                MatrixPrincipal::Owner => PrincipalId::Owner,
                MatrixPrincipal::Agent => PrincipalId::Agent,
                MatrixPrincipal::Familiar => PrincipalId::Familiar("fam".into()),
                MatrixPrincipal::Operator => PrincipalId::Operator("op".into()),
                MatrixPrincipal::Pact => PrincipalId::Pact("p-ok".into()),
            };
            for a in acts {
                let act = match a {
                    MatrixAct::Rpc => Act::Rpc { method: "rituals" },
                    MatrixAct::Run => Act::Run { ritual: "r-ok" },
                    MatrixAct::Save => Act::Save { ritual: "r-ok" },
                    MatrixAct::Grant => Act::Grant {
                        ritual: "r-ok",
                        atoms: &atoms,
                    },
                    MatrixAct::Op => Act::Op {
                        ritual: "r-ok",
                        need: &grant_atom,
                        effect: "read",
                    },
                    MatrixAct::Model => Act::Model {
                        ritual: "r-ok",
                        model: "mock/keyword",
                    },
                    MatrixAct::Pact => Act::Pact { name: "p-ok" },
                    MatrixAct::Attune => Act::Attune { provider: "mock" },
                    MatrixAct::ReadPath => Act::ReadPath { path: host_path },
                };
                let got = h.core.authorize(&principal_id, &act);
                let want = expected(mode, p, a);
                assert_eq!(
                    got.is_ok(),
                    want,
                    "mode={mode:?} principal={principal_id} act={a:?}: expected allow={want}, got {got:?}"
                );
                if let Err(err) = got {
                    assert_eq!(err.code, "not_authorized", "mode={mode:?} principal={principal_id} act={a:?}: {err:?}");
                    assert_eq!(err.exit, 4, "mode={mode:?} principal={principal_id} act={a:?}: {err:?}");
                }
            }
        }
    }

    // Also verify Agent refuses owner-only and pact_* RPCs.
    let h = setup_mode_home(BaselineMode::SingleOwner);
    for denied in ["inscribe", "grant", "revoke", "petition_decide", "pact_list", "pact_call", "shutdown"] {
        let err = h
            .core
            .authorize(&PrincipalId::Agent, &Act::Rpc { method: denied })
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "agent rpc `{denied}`: {err:?}");
    }
    // And Familiar refuses non-SIGNED_METHODS RPCs.
    for denied in ["inscribe", "grant", "revoke", "petition_decide", "operator_new", "list", "shutdown"] {
        let err = h
            .core
            .authorize(&PrincipalId::Familiar("fam".into()), &Act::Rpc { method: denied })
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "familiar rpc `{denied}`: {err:?}");
    }
}

#[test]
fn org_reads_are_charter_checked() {
    let h = Home::new("");
    let root = keys::generate();
    let admin_key = keys::generate();
    let reader_key = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    let admin_hash = h
        .call("org_admit", json!({"charter": admin_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    // Charter allows ONLY `rituals`, NOT other read-only methods like `list` or `audit_list`.
    let reader_c = make_charter(
        &root,
        &admin_key,
        "narrow-reader",
        Kind::Summoner,
        &reader_key,
        Custody::Device,
        "org-admin",
        Some(admin_hash),
        Scope {
            rituals: Vec::new(),
            grants: Vec::new(),
            rpc: vec!["rituals".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": reader_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    let who = PrincipalId::Operator("narrow-reader".into());
    assert!(h.core.authorize(&who, &Act::Rpc { method: "rituals" }).is_ok());
    for denied_read in ["list", "audit_list", "operator_list", "org_tree", "get"] {
        let err = h
            .core
            .authorize(&who, &Act::Rpc { method: denied_read })
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "N5: read `{denied_read}` must be charter-checked: {err:?}");
    }
}

#[test]
fn pure_op_needs_no_principal_check_in_any_mode() {
    let pure_need = data_pure_grant();
    let pure_act = Act::Op {
        ritual: "any-ritual",
        need: &pure_need,
        effect: "pure",
    };

    // Single-owner and RBAC: even an auditor (no reagent perms) and a familiar
    // with empty allowed list are allowed to run pure ops.
    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac] {
        let h = setup_mode_home(mode);
        h.call("operator_new", json!({"name": "aud", "template": "auditor"}))
            .unwrap();
        h.call("familiar_new", json!({"name": "empty-fam"}))
            .unwrap();
        for who in [
            PrincipalId::Owner,
            PrincipalId::Agent,
            PrincipalId::Operator("aud".into()),
            PrincipalId::Familiar("empty-fam".into()),
        ] {
            assert!(
                h.core.authorize(&who, &pure_act).is_ok(),
                "N8: mode={mode:?} principal={who} should allow pure op"
            );
        }
        // Pact on its pinned ritual allows pure op too.
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-ok".into()),
                &Act::Op {
                    ritual: "r-ok",
                    need: &pure_need,
                    effect: "pure",
                }
            )
            .is_ok());
    }

    // Org mode: even a summoner/familiar with empty grants & rituals can run pure ops.
    let h = Home::new("");
    let root = keys::generate();
    let admin_key = keys::generate();
    let member_key = keys::generate();
    let fam_key = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    let admin_hash = h
        .call("org_admit", json!({"charter": admin_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let member_c = make_charter(
        &root,
        &admin_key,
        "mem",
        Kind::Summoner,
        &member_key,
        Custody::Device,
        "org-admin",
        Some(admin_hash),
        Scope::default(),
        1,
    );
    let member_hash = h
        .call("org_admit", json!({"charter": member_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let fam_c = make_charter(
        &root,
        &member_key,
        "mem-fam",
        Kind::Familiar,
        &fam_key,
        Custody::Hosted,
        "mem",
        Some(member_hash),
        Scope::default(),
        1,
    );
    h.call("org_admit", json!({"charter": fam_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    for who in [
        PrincipalId::Operator("mem".into()),
        PrincipalId::Familiar("mem-fam".into()),
    ] {
        assert!(
            h.core.authorize(&who, &pure_act).is_ok(),
            "N8: org mode principal={who} should allow pure op"
        );
    }
}

#[test]
fn operator_cannot_read_host_path() {
    let act = Act::ReadPath {
        path: Path::new("/tmp/ritual.yaml"),
    };
    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org] {
        let h = setup_mode_home(mode);
        let who = if mode == BaselineMode::Org {
            PrincipalId::Operator("org-admin".into())
        } else {
            h.call("operator_new", json!({"name": "adm", "template": "admin"}))
                .unwrap();
            PrincipalId::Operator("adm".into())
        };
        let err = h.core.authorize(&who, &act).unwrap_err();
        assert_eq!(err.code, "not_authorized", "N15: mode={mode:?} {who} must not read host path");
        assert_eq!(err.exit, 4);
        assert!(h.core.authorize(&PrincipalId::Owner, &act).is_ok());
    }
}

#[test]
fn familiar_pattern_allowed_matches_children() {
    let h = Home::new("");
    h.call("familiar_new", json!({"name": "deployer"})).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let mut row = super::principal::principal_row_in(&db, "familiar:deployer").unwrap().unwrap();
        row.scope.rituals = vec!["deploy*".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='familiar:deployer'",
            params![serde_json::to_string(&row.scope).unwrap()],
        )
        .unwrap();
    }

    let who = PrincipalId::Familiar("deployer".into());
    assert!(h.core.authorize(&who, &Act::Run { ritual: "deploy-x" }).is_ok());
    assert!(h.core.authorize(&who, &Act::Save { ritual: "deploy-y" }).is_ok());
    assert!(h.core.authorize(&who, &Act::Run { ritual: "deploy" }).is_ok());
    let err = h
        .core
        .authorize(&who, &Act::Run { ritual: "other-x" })
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "hunt #6: {err:?}");
}

#[test]
fn grant_path_normalized() {
    let h = setup_mode_home(BaselineMode::Org);
    let who = PrincipalId::Operator("op".into());

    // Charter grants file.read_text on `/work`. Trailing slash and double slash
    // must normalize to `/work` and be covered (hunt #8).
    for equivalent in ["/work", "/work/", "//work", "///work//"] {
        let need = file_read_grant(equivalent);
        assert!(
            h.core
                .authorize(
                    &who,
                    &Act::Op {
                        ritual: "r-ok",
                        need: &need,
                        effect: "read",
                    }
                )
                .is_ok(),
            "hunt #8: expected `{equivalent}` to match `/work`"
        );
        assert!(
            h.core
                .authorize(
                    &who,
                    &Act::Grant {
                        ritual: "r-ok",
                        atoms: std::slice::from_ref(&need),
                    }
                )
                .is_ok(),
            "hunt #8: expected Act::Grant `{equivalent}` to match `/work`"
        );
    }

    // Sibling prefix or dot/parent traversal must still be refused.
    for denied in ["/work-other", "/work/.", "/work/../etc", "/etc"] {
        let need = file_read_grant(denied);
        assert!(
            h.core
                .authorize(
                    &who,
                    &Act::Op {
                        ritual: "r-ok",
                        need: &need,
                        effect: "read",
                    }
                )
                .is_err(),
            "hunt #8: expected `{denied}` to be refused"
        );
    }
}

#[test]
fn revoked_or_expired_familiar_denied_everything() {
    let grant_atom = file_read_grant("/work");
    let pure_atom = data_pure_grant();
    let atoms = [grant_atom.clone()];
    let path = Path::new("/tmp/x");

    let check_all_denied = |h: &Home, who: &PrincipalId, label: &str| {
        let acts: [(&str, Act<'_>); 10] = [
            ("rpc", Act::Rpc { method: "rituals" }),
            ("run", Act::Run { ritual: "r-ok" }),
            ("save", Act::Save { ritual: "r-ok" }),
            ("grant", Act::Grant { ritual: "r-ok", atoms: &atoms }),
            ("op_read", Act::Op { ritual: "r-ok", need: &grant_atom, effect: "read" }),
            ("op_pure", Act::Op { ritual: "r-ok", need: &pure_atom, effect: "pure" }),
            ("model", Act::Model { ritual: "r-ok", model: "mock/keyword" }),
            ("pact", Act::Pact { name: "p-ok" }),
            ("attune", Act::Attune { provider: "mock" }),
            ("read_path", Act::ReadPath { path }),
        ];
        for (name, act) in acts {
            let err = h.core.authorize(who, &act).unwrap_err();
            assert_eq!(err.code, "not_authorized", "{label} must deny {name}: {err:?}");
            assert_eq!(err.exit, 4);
        }
    };

    // Revoked familiar
    let h_rev = setup_mode_home(BaselineMode::SingleOwner);
    h_rev.call("familiar_revoke", json!({"name": "fam"})).unwrap();
    check_all_denied(&h_rev, &PrincipalId::Familiar("fam".into()), "revoked familiar");

    // Expired familiar
    let h_exp = setup_mode_home(BaselineMode::SingleOwner);
    h_exp
        .core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE principals SET expires=1 WHERE id='familiar:fam'", [])
        .unwrap();
    check_all_denied(&h_exp, &PrincipalId::Familiar("fam".into()), "expired familiar");
}

#[test]
fn pact_authorizes_pinned_ritual_and_denies_other() {
    let grant_ok = file_read_grant("/work");
    let grant_other = file_read_grant("/etc");

    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org] {
        let h = setup_mode_home(mode);
        let who = PrincipalId::Pact("p-ok".into());
        assert!(h.core.authorize(&who, &Act::Run { ritual: "r-ok" }).is_ok());
        assert!(h.core.authorize(&who, &Act::Run { ritual: "r-other" }).is_err());
        assert!(h
            .core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &grant_ok,
                    effect: "read",
                }
            )
            .is_ok());
        assert!(h
            .core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &grant_other,
                    effect: "read",
                }
            )
            .is_err());
        assert!(h
            .core
            .authorize(
                &who,
                &Act::Model {
                    ritual: "r-ok",
                    model: "mock/keyword",
                }
            )
            .is_ok());
        assert!(h
            .core
            .authorize(
                &who,
                &Act::Model {
                    ritual: "r-other",
                    model: "mock/keyword",
                }
            )
            .is_err());
    }
}

// ---------------------------------------------------------------------------
// Task 2 fix round 1 tests (items 1-6, 8, 9)
// ---------------------------------------------------------------------------

#[test]
fn operator_refused_proposals_outside_org_and_owner_only_grants() {
    // Item 1: admin operator is refused proposal_* outside Active org mode,
    // allowed inside Active org mode when charter allows it; every operator
    // (including admin) is refused grant_confirm, open-target grants, and
    // floor-lowering grants in every mode.
    let write_lower = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: false,
    };
    let write_open = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Always,
        open_targets: true,
    };
    let write_safe = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Always,
        open_targets: false,
    };

    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org] {
        let h = setup_mode_home(mode);
        let admin = if mode == BaselineMode::Org {
            PrincipalId::Operator("org-admin".into())
        } else {
            h.call("operator_new", json!({"name": "adm", "template": "admin"}))
                .unwrap();
            PrincipalId::Operator("adm".into())
        };

        for method in [
            "proposal_list",
            "proposal_show",
            "proposal_accept",
            "proposal_reject",
        ] {
            let res = h.core.authorize(&admin, &Act::Rpc { method });
            assert_eq!(
                res.is_ok(),
                mode == BaselineMode::Org,
                "mode={mode:?} admin rpc `{method}`: {res:?}"
            );
        }

        // grant_confirm is allowed for an org operator whose charter grants it,
        // and refused for operators outside org mode (ruling 2 / grants.rs:576-581).
        let res = h
            .core
            .authorize(&admin, &Act::Rpc { method: "grant_confirm" });
        assert_eq!(
            res.is_ok(),
            mode == BaselineMode::Org,
            "mode={mode:?} grant_confirm: {res:?}"
        );

        // Floor-lowering and open-target grant atoms are refused for every operator.
        for atom in [&write_lower, &write_open] {
            let err = h
                .core
                .authorize(
                    &admin,
                    &Act::Grant {
                        ritual: "r-ok",
                        atoms: std::slice::from_ref(atom),
                    },
                )
                .unwrap_err();
            assert_eq!(err.code, "not_authorized", "mode={mode:?} atom {atom:?}: {err:?}");
        }

        // A write atom with hold: Always and open_targets: false is allowed for admin.
        assert!(
            h.core
                .authorize(
                    &admin,
                    &Act::Grant {
                        ritual: "r-ok",
                        atoms: std::slice::from_ref(&write_safe),
                    },
                )
                .is_ok(),
            "mode={mode:?} safe hold=always write grant should be allowed for admin"
        );

        // Owner is still allowed grant_confirm, open_targets, and floor-lowering.
        assert!(h
            .core
            .authorize(&PrincipalId::Owner, &Act::Rpc { method: "grant_confirm" })
            .is_ok());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Owner,
                &Act::Grant {
                    ritual: "r-ok",
                    atoms: &[write_lower.clone(), write_open.clone()],
                },
            )
            .is_ok());
    }
}

#[test]
fn org_op_checks_charter_coverage_of_run_grant_like_org_limit_grants() {
    // Task 5 fix 2 (named change from Task 2): Act::Op in Active org mode now
    // matches the old `org_limit_grants` decision — it checks charter coverage
    // of the run's own grant (`need`) for the step ritual without requiring a
    // DB standing grant or doing a latest-version `load_ritual` lookup.
    //
    // Charter has `on {root: /work/a}`, standing grant in DB has `under: /work`:
    // - A run grant `root: /work/a` IS covered by the charter -> allowed
    //   (was Err("not_authorized") under Task 2's standing-grant lookup).
    // - A wider run grant `under: /work` is NOT covered by the charter ->
    //   refused with `not_authorized` for both operator and familiar.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "r-under",
            "mana": {"requests": 0, "time": "1m"},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"under": "/work"}}],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "r-under",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"under": "/work"}
        }),
    )
    .unwrap();

    let root = keys::generate();
    let admin_key = keys::generate();
    let op_key = keys::generate();
    let fam_key = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    let admin_hash = h
        .call("org_admit", json!({"charter": admin_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let narrow_scope = Scope {
        rituals: vec!["r-under".into()],
        grants: vec![GrantPattern {
            ritual: "r-under".into(),
            reagent: "file".into(),
            action: "read_text".into(),
            on: BTreeMap::from([("root".into(), "/work/a".into())]),
            into: BTreeMap::new(),
        }],
        rpc: vec!["invoke".into()],
    };
    let op_c = make_charter(
        &root,
        &admin_key,
        "narrow-op",
        Kind::Summoner,
        &op_key,
        Custody::Device,
        "org-admin",
        Some(admin_hash),
        narrow_scope.clone(),
        1,
    );
    let op_hash = h
        .call("org_admit", json!({"charter": op_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let fam_c = make_charter(
        &root,
        &op_key,
        "narrow-fam",
        Kind::Familiar,
        &fam_key,
        Custody::Hosted,
        "narrow-op",
        Some(op_hash),
        narrow_scope,
        1,
    );
    h.call("org_admit", json!({"charter": fam_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    let need_a = file_read_grant("/work/a");
    let act_covered = Act::Op {
        ritual: "r-under",
        need: &need_a,
        effect: "read",
    };
    let need_under = Grant {
        reagent: "file".into(),
        action: "read_text".into(),
        on: BTreeMap::from([("under".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: false,
    };
    let act_wider = Act::Op {
        ritual: "r-under",
        need: &need_under,
        effect: "read",
    };
    for who in [
        PrincipalId::Operator("narrow-op".into()),
        PrincipalId::Familiar("narrow-fam".into()),
    ] {
        assert!(
            h.core.authorize(&who, &act_covered).is_ok(),
            "{who} must be allowed when charter root:/work/a covers the run grant root:/work/a (old org_limit_grants semantics)"
        );
        let err = h.core.authorize(&who, &act_wider).unwrap_err();
        assert_eq!(
            err.code, "not_authorized",
            "{who} must be refused when charter root:/work/a does not cover the run grant under:/work"
        );
    }

    // When the charter covers the run's grant (`root: /work` on `r-ok`), the op succeeds.
    let h_ok = setup_mode_home(BaselineMode::Org);
    let need_ok = file_read_grant("/work");
    assert!(h_ok
        .core
        .authorize(
            &PrincipalId::Operator("op".into()),
            &Act::Op {
                ritual: "r-ok",
                need: &need_ok,
                effect: "read",
            }
        )
        .is_ok());
}

#[test]
fn pact_op_and_model_allowed_in_pinned_child_ritual() {
    // Item 3: pact Op/Model accepts any ritual in the pinned ritual's call tree.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "p-child",
            "mana": {"requests": 1, "time": "1m"},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": "/work"}}],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "p-parent",
            "mana": {"requests": 1, "time": "1m"},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": "/work"}}],
            "steps": [{
                "id": "call-child",
                "ritual": "p-child",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "p-parent",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/work"}
        }),
    )
    .unwrap();
    insert_agreed_pact(
        &h,
        "p-tree",
        "p-parent",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );

    let who = PrincipalId::Pact("p-tree".into());
    let need = file_read_grant("/work");
    // Child ritual op & model are allowed.
    assert!(h
        .core
        .authorize(
            &who,
            &Act::Op {
                ritual: "p-child",
                need: &need,
                effect: "read",
            }
        )
        .is_ok());
    assert!(h
        .core
        .authorize(
            &who,
            &Act::Model {
                ritual: "p-child",
                model: "mock/keyword",
            }
        )
        .is_ok());
    // Unrelated ritual is still refused.
    assert!(h
        .core
        .authorize(
            &who,
            &Act::Op {
                ritual: "p-unrelated",
                need: &need,
                effect: "read",
            }
        )
        .is_err());
    // Run accepts the pinned root and its pinned call-tree children, and refuses unrelated rituals (Minor 2).
    assert!(h.core.authorize(&who, &Act::Run { ritual: "p-parent" }).is_ok());
    assert!(h.core.authorize(&who, &Act::Run { ritual: "p-child" }).is_ok());
    assert!(h.core.authorize(&who, &Act::Run { ritual: "p-unrelated" }).is_err());
}

#[test]
fn pact_identity_callee_only_peer_checked_and_unified_naming() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let need = file_read_grant("/work");
    let pure_need = data_pure_grant();
    let atoms = [need.clone()];
    let path = Path::new("/tmp/x");

    // 1. A caller-side row is never used by authorize_pact.
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let peer_key = keys::generate();
    let caller_terms = Terms {
        pact: "caller-only".into(),
        caller: h.core.key.public().text(),
        callee: peer_key.public().text(),
        witnesses: Vec::new(),
        ritual: Pinned {
            name: "r-ok".into(),
            hash,
        },
        fixed: serde_json::Map::new(),
        inputs: Vec::new(),
        ceilings: Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
        held_by_caller: Vec::new(),
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: "2099-01-01".into(),
        revises: None,
    };
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, state, terms, created) VALUES ('caller-id', 'caller-only', 'peer-a', 'caller', 'agreed', ?1, ?2)",
            params![serde_json::to_string(&caller_terms).unwrap(), now_ms()],
        )
        .unwrap();
    assert!(h
        .core
        .authorize(
            &PrincipalId::Pact("caller-only".into()),
            &Act::Run { ritual: "r-ok" }
        )
        .is_err());
    // Also pact id is not accepted where pact name is required.
    assert!(h
        .core
        .authorize(
            &PrincipalId::Pact("pact-id-p-ok".into()),
            &Act::Run { ritual: "r-ok" }
        )
        .is_err());

    // 2. Key-based counterparty verification on rehearse/Run/Op/Model: wrong key
    // is refused, matching key succeeds.
    let p_ok_caller_key = {
        let db = h.core.db.lock().unwrap();
        let terms = super::pacts::terms_of(&db, "pact-id-p-ok").unwrap();
        crate::keys::PublicKey::parse(&terms.caller).unwrap()
    };
    h.call(
        "pact_admit",
        json!({"name": "peer-a", "key": p_ok_caller_key.text()}),
    )
    .unwrap();
    let wrong_key = keys::generate();
    {
        let _wrong = CounterpartyKeyGuard::enter(wrong_key.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-ok".into()),
                &Act::Rpc { method: "pact_rehearse" }
            )
            .is_err());
    }
    {
        let _right = CounterpartyKeyGuard::enter(p_ok_caller_key);
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-ok".into()),
                &Act::Rpc { method: "pact_rehearse" }
            )
            .is_ok());
    }

    // 3. Unagreed and expired pacts are denied rehearse, Run, Op, Model, and all non-wire acts.
    insert_agreed_pact(
        &h,
        "p-unagreed",
        "r-ok",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    h.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE pacts SET state='offered' WHERE name='p-unagreed'", [])
        .unwrap();
    insert_agreed_pact(
        &h,
        "p-expired",
        "r-ok",
        "2020-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    for pact_name in ["p-unagreed", "p-expired"] {
        let who = PrincipalId::Pact(pact_name.into());
        let acts: [Act<'_>; 10] = [
            Act::Rpc { method: "pact_rehearse" },
            Act::Run { ritual: "r-ok" },
            Act::Save { ritual: "r-ok" },
            Act::Grant { ritual: "r-ok", atoms: &atoms },
            Act::Op { ritual: "r-ok", need: &need, effect: "read" },
            Act::Op { ritual: "r-ok", need: &pure_need, effect: "pure" },
            Act::Model { ritual: "r-ok", model: "mock/keyword" },
            Act::Pact { name: pact_name },
            Act::Attune { provider: "mock" },
            Act::ReadPath { path },
        ];
        for act in acts {
            assert!(
                h.core.authorize(&who, &act).is_err(),
                "{pact_name} must be denied {act:?}"
            );
        }
    }

    // 4. Drive BOTH a real counterparty entry through `thread.rs:dispatch_counterparty`
    // AND a real callee run through `calls.rs:start_call` (via `receive`), and assert
    // both produce the exact same `PrincipalId::Pact("p-real")`.
    let real_peer = insert_agreed_pact(
        &h,
        "p-real",
        "r-ok",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    h.call(
        "pact_admit",
        json!({"name": "real-peer", "key": real_peer.public().text()}),
    )
    .unwrap();
    h.call(
        "peer_add",
        json!({"name": "real-peer", "url": "http://127.0.0.1:1", "key": real_peer.public().text()}),
    )
    .unwrap();
    let real_terms = super::pacts::terms_of(&h.core.db.lock().unwrap(), "pact-id-p-real").unwrap();
    let real_id = crate::pact::pact_id(&real_terms);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE pacts SET id=?1 WHERE name='p-real'",
            params![real_id],
        )
        .unwrap();
    let e1 = crate::pact::seal_entry(
        &real_peer,
        &real_id,
        1,
        crate::epitaph::ZEROS,
        crate::pact::Kind::Offer,
        None,
        now_ms(),
        serde_json::to_value(&real_terms).unwrap(),
    );
    let e2 = crate::pact::seal_entry(
        &h.core.key,
        &real_id,
        2,
        &e1.hash,
        crate::pact::Kind::Agree,
        None,
        now_ms(),
        json!({}),
    );
    {
        let db = h.core.db.lock().unwrap();
        for (n, s, by) in [
            (1i64, &e1, real_peer.public().id()),
            (2i64, &e2, h.core.key.public().id()),
        ] {
            db.execute(
                "INSERT INTO pact_entries (pact, n, bytes, sig, hash, by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![real_id, n, s.bytes, s.sig, s.hash, by],
            )
            .unwrap();
        }
    }
    // Entry point A: counterparty request via thread.rs (`dispatch_counterparty`).
    reset_last_entered_principal();
    let sync_res = h.core.dispatch_counterparty(
        "real-peer",
        &real_peer.public(),
        "pact_sync",
        json!({"pact": real_id, "after": 0}),
    );
    assert!(sync_res.is_ok(), "pact_sync should succeed: {sync_res:?}");
    let counterparty_principal = last_entered_principal();

    // Entry point B: callee run via calls.rs (`start_call` triggered by `receive` on Kind::Call).
    let e3_call = crate::pact::seal_entry(
        &real_peer,
        &real_id,
        3,
        &e2.hash,
        crate::pact::Kind::Call,
        Some(1),
        now_ms(),
        json!({"inputs": {}, "asked_by": "owner"}),
    );
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    h.core
        .receive(&real_id, &e3_call, &real_peer.public())
        .expect("receive Kind::Call should trigger start_call");
    let callee_familiar: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT s.familiar FROM summons s JOIN pact_calls pc ON pc.run = s.id WHERE pc.pact=?1 AND pc.call=1",
            params![real_id],
            |r| r.get(0),
        )
        .expect("callee run should be recorded in summons");
    let callee_run_principal = PrincipalId::parse(&callee_familiar);
    assert_eq!(counterparty_principal, Some(PrincipalId::Pact("p-real".into())));
    assert_eq!(callee_run_principal, counterparty_principal);
}

#[test]
fn operator_grant_act_outside_org_preserves_auditor_and_reviewer_flows() {
    // Item 5: outside org, operator Act::Grant returns Ok after liveness +
    // floor/open-target check so auditor's grant_list is not emptied and
    // reviewer can permit an authority.grant petition.
    let h = setup_mode_home(BaselineMode::Rbac);
    h.call("operator_new", json!({"name": "aud", "template": "auditor"}))
        .unwrap();
    h.call("operator_new", json!({"name": "rev", "template": "reviewer"}))
        .unwrap();

    // Existing grant with hold: Never and open_targets: true (granted by owner)
    // must NOT be falsely blocked when auditor lists grants via Act::Grant.
    let existing_write = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: true,
    };
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-ok', ?1, ?2, ?3)",
            params![serde_json::to_string(&existing_write).unwrap(), now_ms(), hash],
        )
        .unwrap();

    let aud = PrincipalId::Operator("aud".into());
    assert!(h.core.authorize(&aud, &Act::Rpc { method: "grant_list" }).is_ok());
    assert!(h
        .core
        .authorize(
            &aud,
            &Act::Grant {
                ritual: "r-ok",
                atoms: &[file_read_grant("/work"), existing_write],
            }
        )
        .is_ok());

    let rev = PrincipalId::Operator("rev".into());
    assert!(h
        .core
        .authorize(&rev, &Act::Rpc { method: "petition_decide" })
        .is_ok());
    assert!(h
        .core
        .authorize(
            &rev,
            &Act::Grant {
                ritual: "r-ok",
                atoms: &[file_read_grant("/work")],
            }
        )
        .is_ok());
}

#[test]
fn agent_and_pact_act_rules() {
    // Item 6: Agent refuses Pact, Save, Grant; Pact Act::Rpc allows exactly
    // pact_post, pact_sync, pact_offer, pact_offers, pact_rehearse.
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let need = file_read_grant("/work");
    let atoms = [need.clone()];
    for refused in [
        Act::Pact { name: "p-ok" },
        Act::Save { ritual: "r-ok" },
        Act::Grant { ritual: "r-ok", atoms: &atoms },
        Act::ReadPath { path: Path::new("/tmp/x") },
    ] {
        let err = h.core.authorize(&PrincipalId::Agent, &refused).unwrap_err();
        assert_eq!(err.code, "not_authorized", "Agent must refuse {refused:?}");
    }

    let p_ok_caller = {
        let db = h.core.db.lock().unwrap();
        let terms = super::pacts::terms_of(&db, "pact-id-p-ok").unwrap();
        crate::keys::PublicKey::parse(&terms.caller).unwrap()
    };
    h.call(
        "pact_admit",
        json!({"name": "peer-a", "key": p_ok_caller.text()}),
    )
    .unwrap();
    let _key = CounterpartyKeyGuard::enter(p_ok_caller);

    let pact = PrincipalId::Pact("p-ok".into());
    for allowed in [
        "pact_post",
        "pact_sync",
        "pact_offer",
        "pact_offers",
        "pact_rehearse",
    ] {
        assert!(
            h.core.authorize(&pact, &Act::Rpc { method: allowed }).is_ok(),
            "Pact must allow Rpc `{allowed}`"
        );
    }
    for denied in [
        "rituals",
        "invoke",
        "grant",
        "inscribe",
        "pact_list",
        "pact_call",
        "pact_agree",
        "ping",
    ] {
        let err = h
            .core
            .authorize(&pact, &Act::Rpc { method: denied })
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "Pact must refuse Rpc `{denied}`");
    }
}

#[test]
fn grant_path_normalization_consistent_across_floors_and_non_file_reagents() {
    // Item 8:
    // 1. A stored grant with root `/work/` covers a need for `/work`, and its
    //    `hold: always` floor applies to that step via `effect_floor`.
    let stored = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work/".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Always,
        open_targets: false,
    };
    let need = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: false,
    };
    assert!(stored.covers(&need));
    assert!(stored.same_scope(&need));
    // Also verify `into` root and under normalization in Grant::covers.
    let into_stored = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("root".into(), "/work/".into())]),
        ..Default::default()
    };
    let into_need = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("root".into(), "//work".into())]),
        ..Default::default()
    };
    assert!(into_stored.covers(&into_need));
    let into_under = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("under".into(), "/work/".into())]),
        ..Default::default()
    };
    let into_under_norm = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("under".into(), "/work".into())]),
        ..Default::default()
    };
    let into_under_sub = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("under".into(), "/work/sub".into())]),
        ..Default::default()
    };
    let into_root_sub = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::new(),
        into: BTreeMap::from([("root".into(), "/work/sub".into())]),
        ..Default::default()
    };
    assert!(into_under.covers(&into_under_norm));
    assert!(!into_under_norm.covers(&into_under_sub));
    assert!(!into_under_norm.covers(&into_root_sub));
    assert_eq!(
        crate::ritual::intersect_grants(std::slice::from_ref(&stored), std::slice::from_ref(&need))
            .len(),
        1
    );
    let mut step_scopes = HashMap::new();
    step_scopes.insert(
        "w".to_string(),
        (
            BTreeMap::from([("root".into(), "/work".into())]),
            BTreeMap::new(),
        ),
    );
    assert_eq!(
        super::grants::effect_floor(
            std::slice::from_ref(&stored),
            "w",
            "file.write_text",
            "write",
            &step_scopes,
        ),
        Some(crate::ritual::Floor::Always),
        "stored grant with root `/work/` must apply its hold:always floor to step `/work`"
    );

    // 2. `.` and `..` are still refused.
    for bad in ["/work/.", "/work/./sub", "/work/../etc"] {
        let bad_need = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: BTreeMap::from([("root".into(), bad.into())]),
            into: BTreeMap::new(),
            ..Default::default()
        };
        assert!(!stored.covers(&bad_need), "`{bad}` must be refused");
    }

    // 3. A non-file reagent whose `root` starts with `/` is NOT normalized or
    //    falsely denied when stored and needed values match verbatim.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "r-http",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let http_grant = Grant {
        reagent: "http".into(),
        action: "get".into(),
        on: BTreeMap::from([("root".into(), "/v1/".into())]),
        into: BTreeMap::new(),
        ..Default::default()
    };
    assert!(http_grant.covers(&http_grant));
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-http' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-http', ?1, ?2, ?3)",
            params![serde_json::to_string(&http_grant).unwrap(), now_ms(), hash],
        )
        .unwrap();
    insert_agreed_pact(
        &h,
        "p-http",
        "r-http",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    assert!(
        h.core
            .authorize(
                &PrincipalId::Pact("p-http".into()),
                &Act::Op {
                    ritual: "r-http",
                    need: &http_grant,
                    effect: "read",
                }
            )
            .is_ok(),
        "non-file reagent with `root: /v1/` must not be normalized or falsely denied"
    );
}

#[test]
fn authorize_matrix_all_operator_roles_and_rpcs() {
    // Cover every named operator template and every RPC method (plus proposal_* and grant_confirm).
    let h = Home::new("core:\n  owner_channel: key\n");
    let templates = [
        ("r-admin", "admin"),
        ("r-auditor", "auditor"),
        ("r-pa", "policy_author"),
        ("r-runner", "agent_runner"),
        ("r-author", "author"),
        ("r-sec", "security_admin"),
        ("r-rev", "reviewer"),
        ("r-sum", "summoner"),
        ("r-member", "member"),
    ];
    for (name, tpl) in templates {
        h.call("operator_new", json!({"name": name, "template": tpl}))
            .unwrap();
    }

    let all_methods = [
        "ping", "identity", "rituals", "ritual_read", "contract", "tools", "get", "wait",
        "events", "list", "petitions", "fence_list", "familiar_list", "peer_list", "pool_list",
        "pool_draws", "operator_list", "org_tree", "scope_show", "pact_list", "pact_show",
        "pact_history", "pact_call_status", "reliquary_list", "reliquary_show", "rite_list",
        "rite_show", "rite_events", "epitaph_get", "epitaph_export", "epitaph_prove",
        "chain_head", "chain_verify", "audit_list", "audit_verify", "audit_export",
        "witness_list", "witness_compare", "job_status", "job_item", "session_list",
        "session_get",
        "grant_list", "inscribe", "compile", "rehearse", "drill", "drill_inline", "drill_draft",
        "assay", "assay_compare", "glean", "experiment_sweep", "experiment_judge",
        "experiment_weigh", "reliquary_publish", "reliquary_retract", "reliquary_export",
        "rite_rehearse", "invoke", "cancel", "revive", "recast", "rite_start", "rite_advance",
        "session_open", "session_close", "session_soul", "session_bind", "session_imbue",
        "session_bid", "session_lethe", "session_inscribe", "job_create", "job_work",
        "job_retry", "grant", "revoke", "ritual_remove", "familiar_new", "familiar_add",
        "familiar_register_grant", "familiar_allow", "familiar_disallow", "familiar_revoke",
        "peer_add", "peer_remove", "operator_new", "operator_add", "operator_revoke",
        "scope_set", "pact_admit", "pact_unadmit", "pact_limit",
        "reliquary_add_peer", "reliquary_remove_peer", "reliquary_inscribe", "reliquary_import",
        "witness_accept", "witness_drop", "witness_to", "witness_tsa", "fence_resolve",
        "audit_prune", "petition_decide", "pact_agree", "pact_decline", "pact_accept",
        "pact_reject", "pact_end", "rite_falsify", "rite_assert",
        "proposal_list", "proposal_show", "proposal_accept", "proposal_reject",
        "grant_confirm", "pact_call", "attune.probe",
    ];

    for (name, tpl) in templates {
        let who = PrincipalId::Operator(name.into());
        let expected_scope = crate::scope::template(tpl).unwrap();
        for method in all_methods {
            let owner_only = method == "grant_confirm"
                || matches!(
                    method,
                    "proposal_list" | "proposal_show" | "proposal_accept" | "proposal_reject"
                );
            let want = !owner_only && expected_scope.allows_rpc(method);
            let got = h.core.authorize(&who, &Act::Rpc { method });
            assert_eq!(
                got.is_ok(),
                want,
                "template={tpl} method={method}: expected {want}, got {got:?}"
            );
        }
    }
}

#[test]
fn revoked_operator_denied_everything() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    h.call("operator_revoke", json!({"name": "op"})).unwrap();
    let who = PrincipalId::Operator("op".into());
    let need = file_read_grant("/work");
    let pure_need = data_pure_grant();
    let atoms = [need.clone()];
    let path = Path::new("/tmp/x");
    let acts: [Act<'_>; 10] = [
        Act::Rpc { method: "rituals" },
        Act::Run { ritual: "r-ok" },
        Act::Save { ritual: "r-ok" },
        Act::Grant { ritual: "r-ok", atoms: &atoms },
        Act::Op { ritual: "r-ok", need: &need, effect: "read" },
        Act::Op { ritual: "r-ok", need: &pure_need, effect: "pure" },
        Act::Model { ritual: "r-ok", model: "mock/keyword" },
        Act::Pact { name: "p-ok" },
        Act::Attune { provider: "mock" },
        Act::ReadPath { path },
    ];
    for act in acts {
        let err = h.core.authorize(&who, &act).unwrap_err();
        assert_eq!(err.code, "not_authorized", "revoked operator must be denied {act:?}");
    }
}

#[test]
fn org_operator_run_rehearse_or_revive_needs_charter_ritual() {
    // Item 9: in org mode, operator Run (used by rehearse/revive/invoke)
    // requires OrgPerm::Ritual even when RPC `rehearse` or `revive` is allowed.
    let h = setup_mode_home(BaselineMode::Org);
    let who = PrincipalId::Operator("op".into());
    assert!(h.core.authorize(&who, &Act::Run { ritual: "r-ok" }).is_ok());
    let err = h
        .core
        .authorize(&who, &Act::Run { ritual: "r-not-in-charter" })
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

#[test]
fn org_operator_effective_scope_meets_ancestor_chain() {
    // Narrowing a parent summoner's scope in `principals` immediately restricts
    // its child summoner's effective scope via the chain meet.
    let h = setup_mode_home(BaselineMode::Org);
    let who = PrincipalId::Operator("op".into());
    assert!(h.core.authorize(&who, &Act::Rpc { method: "invoke" }).is_ok());
    // Narrow parent `org-admin`'s rpc scope to `["rituals"]` only.
    {
        let db = h.core.db.lock().unwrap();
        let mut parent = super::principal::principal_row_in(&db, "operator:org-admin")
            .unwrap()
            .unwrap();
        parent.scope.rpc = vec!["rituals".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='operator:org-admin'",
            params![serde_json::to_string(&parent.scope).unwrap()],
        )
        .unwrap();
    }
    assert!(h.core.authorize(&who, &Act::Rpc { method: "rituals" }).is_ok());
    let err = h
        .core
        .authorize(&who, &Act::Rpc { method: "invoke" })
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

// ---------------------------------------------------------------------------
// Task 2 fix round 2 tests (items 1-5)
// ---------------------------------------------------------------------------

#[test]
fn pact_rpc_counterparty_protocol_rules() {
    // Item 1:
    // - pact_offer (with no pact row) and pact_offers require only an admitted counterparty.
    // - pact_post and pact_sync require an admitted counterparty whose key is a party
    //   to the named pact (any side: callee, caller, witness; any state: including offered).
    // - non-party key is refused on post and sync.
    // - pact_rehearse on an unagreed pact is refused.
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let peer_a = keys::generate();
    let stranger = keys::generate();
    let witness = keys::generate();
    h.call(
        "pact_admit",
        json!({"name": "admitted-a", "key": peer_a.public().text()}),
    )
    .unwrap();
    h.call(
        "pact_admit",
        json!({"name": "admitted-stranger", "key": stranger.public().text()}),
    )
    .unwrap();
    h.call(
        "pact_admit",
        json!({"name": "admitted-witness", "key": witness.public().text()}),
    )
    .unwrap();

    // 1. offer with NO pact row is allowed for an admitted counterparty; refused without admission.
    {
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("brand-new-offer".into()),
                &Act::Rpc { method: "pact_offer" }
            )
            .is_ok());
        // 2. offers is allowed for an admitted counterparty.
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("admitted-a".into()),
                &Act::Rpc { method: "pact_offers" }
            )
            .is_ok());
    }
    let unadmitted = keys::generate();
    {
        let _k = CounterpartyKeyGuard::enter(unadmitted.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("brand-new-offer".into()),
                &Act::Rpc { method: "pact_offer" }
            )
            .is_err());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("unadmitted".into()),
                &Act::Rpc { method: "pact_offers" }
            )
            .is_err());
    }

    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Helper to insert a pact row with arbitrary side, state, caller, callee, witnesses.
    let insert_row = |id: &str, name: &str, side: &str, state: &str, caller: &str, callee: &str, witnesses: Vec<String>| {
        let terms = Terms {
            pact: name.into(),
            caller: caller.into(),
            callee: callee.into(),
            witnesses,
            ritual: Pinned {
                name: "r-ok".into(),
                hash: hash.clone(),
            },
            fixed: serde_json::Map::new(),
            inputs: Vec::new(),
            ceilings: Ceilings {
                per_call: Mana::default(),
                total: Totals::default(),
                deadline: "2099-01-01".into(),
            },
            held_by_caller: Vec::new(),
            accept: crate::pact::AcceptMode::Owner,
            checks: crate::pact::Checks::default(),
            expires: "2099-01-01".into(),
            revises: None,
        };
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO pacts (id, name, peer, side, state, terms, created) VALUES (?1, ?2, 'peer-label', ?3, ?4, ?5, ?6)",
                params![id, name, side, state, serde_json::to_string(&terms).unwrap(), now_ms()],
            )
            .unwrap();
    };

    // 3. post (agree/decline) on an `offered` pact is allowed; rehearse on it is refused.
    insert_row(
        "id-offered",
        "p-offered",
        "callee",
        "offered",
        &peer_a.public().text(),
        &h.core.key.public().text(),
        vec![],
    );
    {
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-offered".into()),
                &Act::Rpc { method: "pact_post" }
            )
            .is_ok());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-offered".into()),
                &Act::Rpc { method: "pact_sync" }
            )
            .is_ok());
        // rehearse on an unexpired offered callee pact is allowed for a party key
        // (needed before Agree in callee-offered pacts, ruling 1).
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-offered".into()),
                &Act::Rpc { method: "pact_rehearse" }
            )
            .is_ok());
    }
    // rehearse on an offered pact with a non-party key is refused with not_found
    // (anti-oracle, checked before revealing state).
    {
        let _k = CounterpartyKeyGuard::enter(stranger.public());
        assert_eq!(
            h.core
                .authorize(
                    &PrincipalId::Pact("p-offered".into()),
                    &Act::Rpc { method: "pact_rehearse" }
                )
                .unwrap_err()
                .code,
            "not_found"
        );
    }
    // rehearse on an expired offered pact is refused even for a party key.
    {
        let yaml = format!(
            "pact: p-offered-expired\ncaller: {}\ncallee: {}\nritual: {{name: r-ok, hash: {hash}}}\nceilings: {{deadline: 1h}}\nexpires: 2000-01-01\n",
            peer_a.public().text(),
            h.core.key.public().text(),
        );
        let t = crate::pact::parse_terms(&yaml).unwrap();
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO pacts (id, name, peer, side, terms, state, created)
                 VALUES ('id-offered-expired', 'p-offered-expired', 'admitted-a', 'callee', ?1, 'offered', 0)",
                params![crate::pact::terms_bytes(&t)],
            )
            .unwrap();
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        assert_eq!(
            h.core
                .authorize(
                    &PrincipalId::Pact("p-offered-expired".into()),
                    &Act::Rpc { method: "pact_rehearse" }
                )
                .unwrap_err()
                .code,
            "not_authorized"
        );
    }

    // 4. post and sync on caller-side and witness pacts are allowed for a party key.
    insert_row(
        "id-caller-side",
        "p-caller-side",
        "caller",
        "agreed",
        &h.core.key.public().text(),
        &peer_a.public().text(),
        vec![witness.public().text()],
    );
    insert_row(
        "id-witness-side",
        "p-witness-side",
        "witness",
        "agreed",
        &peer_a.public().text(),
        &stranger.public().text(),
        vec![h.core.key.public().text()],
    );
    {
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        for (pact, method) in [
            ("p-caller-side", "pact_post"),
            ("p-caller-side", "pact_sync"),
            ("p-witness-side", "pact_post"),
            ("p-witness-side", "pact_sync"),
        ] {
            assert!(
                h.core
                    .authorize(&PrincipalId::Pact(pact.into()), &Act::Rpc { method })
                    .is_ok(),
                "{pact} {method} must be allowed for party key"
            );
        }
    }
    // Witness key on caller-side pact is also a party.
    {
        let _k = CounterpartyKeyGuard::enter(witness.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-caller-side".into()),
                &Act::Rpc { method: "pact_sync" }
            )
            .is_ok());
    }

    // 5. A non-party admitted key is refused on post and sync.
    {
        let _k = CounterpartyKeyGuard::enter(stranger.public());
        for method in ["pact_post", "pact_sync"] {
            assert!(
                h.core
                    .authorize(&PrincipalId::Pact("p-offered".into()), &Act::Rpc { method })
                    .is_err(),
                "non-party key must be refused on {method}"
            );
        }
    }
}

#[test]
fn pact_peer_check_is_key_based_not_name_based() {
    // Item 2: compare connection key against terms' other party key (`other_key`),
    // never names across tables.
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let real_caller = insert_agreed_pact(
        &h,
        "p-keycheck",
        "r-ok",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    // Give the pact row peer label `"label-in-pacts"`, while admitting the same
    // key under a completely different counterparty name `"label-in-counterparties"`.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE pacts SET peer='label-in-pacts' WHERE name='p-keycheck'",
            [],
        )
        .unwrap();
    h.call(
        "pact_admit",
        json!({"name": "label-in-counterparties", "key": real_caller.public().text()}),
    )
    .unwrap();

    // Also admit a DIFFERENT key under the exact same label `"label-in-pacts"`.
    let impostor = keys::generate();
    h.call(
        "pact_admit",
        json!({"name": "label-in-pacts", "key": impostor.public().text()}),
    )
    .unwrap();

    // 1. Different labels with the matching key are ALLOWED.
    {
        let _k = CounterpartyKeyGuard::enter(real_caller.public());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-keycheck".into()),
                &Act::Rpc { method: "pact_rehearse" }
            )
            .is_ok());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-keycheck".into()),
                &Act::Rpc { method: "pact_post" }
            )
            .is_ok());
        assert!(h
            .core
            .authorize(
                &PrincipalId::Pact("p-keycheck".into()),
                &Act::Run { ritual: "r-ok" }
            )
            .is_ok());
    }

    // 2. Same name (`label-in-pacts`) with a different key is REFUSED.
    {
        let _k = CounterpartyKeyGuard::enter(impostor.public());
        for act in [
            Act::Rpc { method: "pact_rehearse" },
            Act::Rpc { method: "pact_post" },
            Act::Run { ritual: "r-ok" },
        ] {
            assert!(
                h.core
                    .authorize(&PrincipalId::Pact("p-keycheck".into()), &act)
                    .is_err(),
                "impostor key with same peer label must be refused on {act:?}"
            );
        }
    }
}

#[test]
fn path_target_run_is_owner_only() {
    // Item 3: Act::Run with a file-path target is refused for every principal except Owner.
    let h = setup_mode_home(BaselineMode::SingleOwner);
    h.call("operator_new", json!({"name": "adm", "template": "admin"}))
        .unwrap();
    h.call("familiar_new", json!({"name": "wild-fam"})).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let mut row = super::principal::principal_row_in(&db, "familiar:wild-fam").unwrap().unwrap();
        row.scope.rituals = vec!["*".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='familiar:wild-fam'",
            params![serde_json::to_string(&row.scope).unwrap()],
        )
        .unwrap();
    }

    for target in ["/tmp/ritual.yaml", "./ritual.yaml", "ritual.yaml", "dir/r"] {
        let act = Act::Run { ritual: target };
        assert!(
            h.core.authorize(&PrincipalId::Owner, &act).is_ok(),
            "Owner must be allowed path target `{target}`"
        );
        for non_owner in [
            PrincipalId::Agent,
            PrincipalId::Operator("adm".into()),
            PrincipalId::Familiar("wild-fam".into()),
            PrincipalId::Pact("p-ok".into()),
        ] {
            let err = h.core.authorize(&non_owner, &act).unwrap_err();
            assert_eq!(
                err.code, "not_authorized",
                "{non_owner} must be refused path target `{target}`"
            );
        }
    }
}

#[test]
fn org_operator_grant_confirm_requires_charter() {
    // Ruling 2: operators may call grant_confirm in Active org mode only when
    // their charter grants OrgPerm::Rpc("grant_confirm"), and never outside org mode.
    let h = setup_mode_home(BaselineMode::Org);
    // org-admin has template("admin") (rpc: ["*"]) -> allowed.
    assert!(h
        .core
        .authorize(
            &PrincipalId::Operator("org-admin".into()),
            &Act::Rpc {
                method: "grant_confirm",
            },
        )
        .is_ok());
    // op has charter rpc: ["invoke", "grant"] (no "grant_confirm") -> refused.
    let err = h
        .core
        .authorize(
            &PrincipalId::Operator("op".into()),
            &Act::Rpc {
                method: "grant_confirm",
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4);
}

#[test]
fn operator_regrant_with_defaulted_effective_atom_not_falsely_refused() {
    // Item 5 minor: an operator re-granting an existing write grant without an
    // explicit --hold (handler defaults the effective atom's hold and open_targets
    // from eff_prior per grants.rs:442-455) must not be falsely refused.
    let h = setup_mode_home(BaselineMode::Rbac);
    h.call("operator_new", json!({"name": "sec", "template": "security_admin"}))
        .unwrap();
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Case A: owner previously granted hold=Always, open_targets=false on /work.
    let existing_always = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Always,
        open_targets: false,
    };
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-ok', ?1, ?2, ?3)",
            params![serde_json::to_string(&existing_always).unwrap(), now_ms(), hash],
        )
        .unwrap();

    let sec = PrincipalId::Operator("sec".into());
    // Effective atom after handler defaulting (hold=Always, open_targets=false) -> allowed.
    assert!(h
        .core
        .authorize(
            &sec,
            &Act::Grant {
                ritual: "r-ok",
                atoms: std::slice::from_ref(&existing_always),
            }
        )
        .is_ok());

    // Explicitly lowering hold Always -> Never -> refused.
    let lowered = Grant {
        hold: crate::ritual::Floor::Never,
        ..existing_always
    };
    assert!(h
        .core
        .authorize(
            &sec,
            &Act::Grant {
                ritual: "r-ok",
                atoms: std::slice::from_ref(&lowered),
            }
        )
        .is_err());

    // Case B: owner previously granted hold=Never, open_targets=true on /work/open.
    // Re-granting without explicit flags inherits eff_prior (hold=Never, open_targets=true) -> allowed.
    let existing_open = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work/open".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: true,
    };
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-ok', ?1, ?2, ?3)",
            params![serde_json::to_string(&existing_open).unwrap(), now_ms(), hash],
        )
        .unwrap();
    assert!(h
        .core
        .authorize(
            &sec,
            &Act::Grant {
                ritual: "r-ok",
                atoms: std::slice::from_ref(&existing_open),
            }
        )
        .is_ok());
}

// ---------------------------------------------------------------------------
// Task 3: Migration 16 — runs, jobs, rites, and pacts record their principals
// ---------------------------------------------------------------------------

#[test]
fn migration_backfills_run_principals() {
    let dir = crate::store::test_support::TempDir::new("summonr-mig16");
    let root = dir.to_path_buf();
    let p = Paths {
        runtime: root.join("run"),
        state: root.join("state"),
        config: root.join("config"),
    };
    drop(Core::open(p.clone()).unwrap());

    // Rewind the database to schema 15 (before migration 16 columns existed)
    // and populate legacy summons, jobs, rites, and pacts rows.
    {
        let db = rusqlite::Connection::open(p.db()).unwrap();
        for (table, col) in [
            ("summons", "principal_id"),
            ("summons", "on_behalf"),
            ("jobs", "creator"),
            ("rites", "starter"),
            ("pacts", "agreed_by"),
        ] {
            let has_col: bool = {
                let mut stmt = db.prepare(&format!("PRAGMA table_info({table})")).unwrap();
                let found = stmt
                    .query_map([], |r| r.get::<_, String>(1))
                    .unwrap()
                    .filter_map(Result::ok)
                    .any(|c| c == col);
                found
            };
            if has_col {
                db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {col};"))
                    .unwrap();
            }
        }
        db.pragma_update(None, "user_version", 15i64).unwrap();

        let cases: &[(&str, Option<&str>)] = &[
            ("s-fam", Some("familiar:a")),
            ("s-op", Some("operator:b")),
            ("s-pact", Some("pact:c")),
            ("s-empty", Some("")),
            ("s-null", None),
            ("s-bare", Some("legacy-bot")),
            ("s-invalid", Some("NOT_A_VALID_FAMILIAR!")),
        ];
        for (id, familiar) in cases {
            db.execute(
                "INSERT INTO summons (id, ritual, version, hash, status, started, familiar)
                 VALUES (?1, 'r', 1, 'h', 'ended', 1, ?2)",
                params![id, familiar],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO jobs (name, spec, created) VALUES ('old-job', '{}', 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated)
             VALUES ('rite-old', 'old-rite', 'h', '{}', '{}', 'active', 1, 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created)
             VALUES ('pact-old', 'old-pact', 'peer', 'caller', '{}', 'active', 1)",
            [],
        )
        .unwrap();
    }

    let c = Core::open(p.clone()).unwrap();
    let mig_log = last_migration_16_log();
    assert!(
        mig_log.as_deref().is_some_and(|m| m.contains("1 summon(s)")),
        "expected migration 16 log line to report 1 unparseable summon, got: {mig_log:?}"
    );
    let db = c.db.lock().unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, super::SCHEMA_VERSION, "schema should migrate to current version");

    let expected: &[(&str, Option<&str>)] = &[
        ("s-fam", Some("familiar:a")),
        ("s-op", Some("operator:b")),
        ("s-pact", Some("pact:c")),
        ("s-empty", Some("owner")),
        ("s-null", Some("owner")),
        ("s-bare", Some("familiar:legacy-bot")),
        ("s-invalid", None),
    ];
    for (id, want_principal) in expected {
        let (got_principal, got_on_behalf): (Option<String>, Option<String>) = db
            .query_row(
                "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            got_principal.as_deref(),
            *want_principal,
            "summon {id} principal_id mismatch"
        );
        assert_eq!(
            got_on_behalf, None,
            "summon {id} on_behalf must be NULL after backfill"
        );
    }

    let job_creator: Option<String> = db
        .query_row("SELECT creator FROM jobs WHERE name='old-job'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(job_creator, None, "existing jobs.creator must stay NULL");

    let rite_starter: Option<String> = db
        .query_row("SELECT starter FROM rites WHERE id='rite-old'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rite_starter, None, "existing rites.starter must stay NULL");

    let pact_agreed_by: Option<String> = db
        .query_row("SELECT agreed_by FROM pacts WHERE id='pact-old'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        pact_agreed_by.as_deref(),
        Some("owner"),
        "existing pacts.agreed_by must be backfilled to owner"
    );
}

#[test]
fn new_run_records_principal() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "echo-p",
            "reagents": {"data": {"select": ["merge"]}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {"ok": true}, "right": {}}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("familiar_new", json!({"name": "f"})).unwrap();
    h.call("familiar_allow", json!({"name": "f", "rituals": ["echo-p"]}))
        .unwrap();

    let started = {
        let _guard = PrincipalGuard::enter(PrincipalId::Familiar("f".into()));
        h.core
            .dispatch(
                "invoke",
                json!({"target": "echo-p", "caller": "familiar:f"}),
            )
            .unwrap()
    };
    let sid = started["summon"].as_str().unwrap().to_string();
    h.call("wait", json!({"summon": &sid, "timeout_ms": 10_000}))
        .unwrap();

    let (principal_id, on_behalf): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![&sid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(principal_id.as_deref(), Some("familiar:f"));
    assert_eq!(on_behalf, None);
}

#[test]
fn job_and_rite_record_principal_and_refuse_without_principal() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "work-p",
            "reagents": {"data": {"select": ["merge"]}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {"ok": true}, "right": {}}}],
            "return": {"ok": true}
        }),
        false,
    );

    let job_manifest = json!({
        "job": "j-no-principal",
        "ritual": "work-p",
        "items": [{"id": "1", "version": "v1", "args": {}}]
    });

    // Without a PrincipalGuard active, job_create must refuse (not_authorized),
    // never silently defaulting to owner.
    let err = h.core.job_create(job_manifest.clone()).unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4);

    // With a PrincipalGuard active, job_create records the creating principal.
    {
        let _guard = PrincipalGuard::enter(PrincipalId::Operator("alice".into()));
        h.core
            .job_create(json!({
                "job": "j-with-principal",
                "ritual": "work-p",
                "items": [{"id": "1", "version": "v1", "args": {}}]
            }))
            .unwrap();
    }
    let creator: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT creator FROM jobs WHERE name='j-with-principal'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(creator.as_deref(), Some("operator:alice"));

    // Write a minimal rite file for rite_start tests.
    let rite_path = h.root.join("minimal.rite.yaml");
    std::fs::write(
        &rite_path,
        "rite: minimal-p\nstages:\n  - id: s1\n    ritual: work-p\n",
    )
    .unwrap();

    // Without a PrincipalGuard active, rite_start must refuse (not_authorized).
    let err = h
        .core
        .rite_start(json!({"file": rite_path.to_str().unwrap()}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4);

    // With a PrincipalGuard active, rite_start records the starting principal
    // (owner-only for host file paths per N15; non-owner is refused).
    {
        let _guard = PrincipalGuard::enter(PrincipalId::Familiar("f".into()));
        let err = h
            .core
            .rite_start(json!({"file": rite_path.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "{err:?}");
        assert_eq!(err.exit, 4);
    }
    let started = {
        let _guard = PrincipalGuard::enter(PrincipalId::Owner);
        h.core
            .rite_start(json!({"file": rite_path.to_str().unwrap()}))
            .unwrap()
    };
    let rite_id = started["id"].as_str().unwrap();
    let starter: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT starter FROM rites WHERE id=?1",
            params![rite_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(starter.as_deref(), Some("owner"));
}

#[test]
fn pact_run_under_rbac_enforce_does_not_inherit_local_owner_roles() {
    let h = Home::new("core:\n  owner_channel: key\n");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    h.inscribe_def(
        json!({
            "ritual": "pact-write",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": out_dir.to_str().unwrap()}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": out_dir.to_str().unwrap(), "path": "p.txt", "text": "nope"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "pact-write",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": out_dir.to_str().unwrap()}
        }),
    )
    .unwrap();

    let _actor = audit::ActorGuard::enter("local:uid=1000:pid=4242".into());
    let spec: Spec = serde_json::from_value(json!({
        "target": "pact-write",
        "caller": "pact:partner"
    }))
    .unwrap();
    let mut r = {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        h.core.resolve(&spec).unwrap()
    };
    r.principal = PrincipalId::Pact("partner".into());
    let (_, run, _) = h.core.make_run(r, None, None, None);
    let fin = h.core.complete(run, false);
    assert_eq!(
        fin.outcome,
        Outcome::Failed,
        "pact run with peer-cred actor must not inherit local:owner's RBAC roles: {:?}",
        fin.error
    );
    assert!(
        fin.error
            .as_deref()
            .is_some_and(|e| e.contains("not permitted to invoke `file.write_text`")),
        "expected RBAC denial error, got {:?}",
        fin.error
    );
    let audit = h.call("audit_list", json!({})).unwrap();
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "rbac.reagent_denied"
                && e["target"] == "file.write_text"
                && e["outcome"] == "denied"),
        "expected rbac.reagent_denied in audit_log: {audit}"
    );
    assert!(!out_dir.join("p.txt").exists());
}

#[test]
fn familiar_run_under_rbac_enforce_org_off_records_familiar_principal() {
    let h = Home::new("core:\n  owner_channel: key\n");
    h.inscribe_def(
        json!({
            "ritual": "fam-rbac",
            "reagents": {"data": {"select": ["merge"]}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {"ok": true}, "right": {}}}],
            "return": {"ok": true}
        }),
        false,
    );

    h.call("familiar_new", json!({"name": "f"})).unwrap();
    h.call("familiar_allow", json!({"name": "f", "rituals": ["fam-rbac"]}))
        .unwrap();

    let _actor = audit::ActorGuard::enter("agent:uid=1000:pid=99".into());
    let _principal = PrincipalGuard::enter(PrincipalId::Familiar("f".into()));
    let spec: Spec = serde_json::from_value(json!({
        "target": "fam-rbac",
        "caller": "familiar:f"
    }))
    .unwrap();
    let r = h.core.resolve(&spec).unwrap();
    let (_, run, _) = h.core.make_run(r, None, None, None);
    assert_eq!(run.principal, PrincipalId::Familiar("f".into()));
}

#[test]
fn revive_records_reviver_and_on_behalf_and_keeps_original_rbac_context() {
    let h = Home::new("core:\n  owner_channel: key\n");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    h.inscribe_def(
        json!({
            "ritual": "bob-write",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": out_dir.to_str().unwrap()}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": out_dir.to_str().unwrap(), "path": "bob.txt", "text": "from-bob"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "bob-write",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": out_dir.to_str().unwrap()},
            "hold": "never"
        }),
    )
    .unwrap();
    // Only operator:bob has admin; local:owner has no RBAC roles.
    h.call("operator_new", json!({"name": "bob", "template": "agent_runner"}))
        .unwrap();

    let (_, hash, _) = h.core.load_ritual("bob-write", Some(1)).unwrap().unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, inputs, essence, familiar, principal_id)
             VALUES ('s-bob-orig', 'bob-write', 1, ?1, 'ended', 'cancelled', 1, 2, '{}', '{}', 'operator:bob', 'operator:bob')",
            params![hash],
        )
        .unwrap();

    let revived = {
        let _actor = audit::ActorGuard::enter("local:owner".into());
        let _principal = PrincipalGuard::enter(PrincipalId::Owner);
        h.core
            .dispatch("revive", json!({"summon": "s-bob-orig"}))
            .unwrap()
    };
    let new_sid = revived["summon"].as_str().unwrap().to_string();
    let waited = h
        .call("wait", json!({"summon": &new_sid, "timeout_ms": 10_000}))
        .unwrap();
    assert_eq!(
        waited["outcome"], "returned",
        "revive must preserve operator:bob's RBAC context: {waited}"
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("bob.txt")).unwrap(),
        "from-bob"
    );

    let (principal_id, on_behalf): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![&new_sid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(principal_id.as_deref(), Some("owner"));
    assert_eq!(on_behalf.as_deref(), Some("operator:bob"));
}

#[test]
fn resolve_refuses_missing_principal_before_loading_missing_ritual() {
    let h = Home::new("");
    let spec: Spec = serde_json::from_value(json!({
        "target": "does-not-exist"
    }))
    .unwrap();
    let Err(err) = h.core.resolve(&spec) else {
        panic!("expected resolve without principal to fail");
    };
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4);
}

// =========================================================================
// Task 4: One gate in dispatch
// =========================================================================

#[test]
fn dispatch_checks_every_method_once() {
    let h = Home::new("");
    let aud_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "aud", "template": "auditor", "key": aud_key.public().text()}),
    )
    .unwrap();

    let auditor_scope = crate::scope::template("auditor").unwrap();
    for &(method, _) in super::presence::RPC_GATES {
        reset_authorize_calls();
        let _principal = PrincipalGuard::enter(PrincipalId::Operator("aud".into()));
        let res = h.core.dispatch(method, json!({}));
        if !auditor_scope.allows_rpc(method) {
            let err = res.expect_err(&format!(
                "auditor calling write method `{method}` must be refused by the gate"
            ));
            assert_eq!(
                err.code, "not_authorized",
                "auditor calling write method `{method}` must be refused by the gate: {err:?}"
            );
            assert_eq!(err.exit, 4, "method `{method}`");
        }
        assert_eq!(
            authorize_calls(),
            1,
            "authorize must run exactly once for `{method}`"
        );
    }
}

#[test]
fn operator_rpc_rule_is_identical_on_every_path() {
    let h = Home::new("");
    let roles = [
        ("op-auditor", "auditor"),
        ("op-author", "author"),
        ("op-sec", "security_admin"),
        ("op-admin", "admin"),
    ];
    for (name, tpl) in roles {
        let key = keys::generate();
        h.call(
            "operator_add",
            json!({"name": name, "template": tpl, "key": key.public().text()}),
        )
        .unwrap();
    }

    let methods = [
        "rituals",
        "audit_list",
        "grant",
        "grant_confirm",
        "revoke",
        "inscribe",
        "invoke",
        "proposal_list",
        "shutdown",
    ];
    for (name, tpl) in roles {
        for method in methods {
            let via_op = h
                .core
                .dispatch_operator(name, Some(tpl), method, json!({}));
            let via_direct = {
                let _p = PrincipalGuard::enter(PrincipalId::Operator(name.into()));
                h.core.dispatch(method, json!({}))
            };
            let op_denied = matches!(&via_op, Err(e) if e.code == "not_authorized");
            let direct_denied = matches!(&via_direct, Err(e) if e.code == "not_authorized");
            assert_eq!(
                op_denied, direct_denied,
                "operator `{name}` ({tpl}) on `{method}`: dispatch_operator={via_op:?} vs dispatch={via_direct:?}"
            );
        }
    }
}

#[test]
fn handle_signed_clears_stale_thread_principal() {
    let h = Home::new("");
    let ward_key = keys::generate();
    h.call(
        "witness_accept",
        json!({"name": "ward-a", "key": ward_key.public().text()}),
    )
    .unwrap();

    // Bind Owner on the calling thread, then invoke handle_signed on a non-rebinding
    // branch (ward request) and verify the stale Owner principal is not inherited
    // by dispatch_as when caller is non-familiar, and is restored after handle_signed.
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);

    // Non-familiar dispatch_as must clear the stale Owner principal, never inherit it.
    let err = h
        .core
        .dispatch_as("not-a-familiar", "rituals", json!({}))
        .unwrap_err();
    assert_eq!(
        err.code, "not_authorized",
        "dispatch_as with non-familiar caller must not inherit Owner: {err:?}"
    );

    // Ward frame through handle_signed clears Owner inside dispatch_ward and restores it on return.
    reset_ward_principal();
    let nonce = crate::envelope::new_nonce();
    let frame = crate::envelope::seal_request(
        &ward_key,
        &h.core.key.public().id(),
        "witness_head",
        &json!({}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&frame);
    let opened = crate::envelope::open_reply(&reply, &h.core.key.public(), &nonce).unwrap();
    assert!(opened.is_ok(), "ward witness_head should succeed: {opened:?}");
    assert_eq!(
        last_ward_principal(),
        Some(None),
        "dispatch_ward must observe None principal, never stale Owner"
    );
    assert_eq!(current_principal(), Some(PrincipalId::Owner));

    // Unverified frame through handle_signed is refused and does not leak Owner.
    let rogue_key = keys::generate();
    let nonce2 = crate::envelope::new_nonce();
    let frame2 = crate::envelope::seal_request(
        &rogue_key,
        &h.core.key.public().id(),
        "rituals",
        &json!({}),
        now_ms(),
        &nonce2,
    );
    let reply2 = h.core.handle_signed(&frame2);
    assert!(
        matches!(
            crate::envelope::open_reply(&reply2, &h.core.key.public(), &nonce2),
            Err(_) | Ok(Err(_))
        ),
        "rogue frame must be refused"
    );
    assert_eq!(current_principal(), Some(PrincipalId::Owner));
}

#[test]
fn counterparty_post_and_sync_refuse_unresolvable_pact_without_peer_fallback() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let peer_key = keys::generate();
    h.call(
        "pact_admit",
        json!({"name": "acme-peer", "key": peer_key.public().text()}),
    )
    .unwrap();
    // Insert a real pact whose name happens to equal the peer label "acme-peer"
    // so a fallback to peer_name would falsely resolve this pact.
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let yaml = format!(
        "pact: acme-peer\ncaller: {}\ncallee: {}\nritual: {{name: r-ok, hash: {hash}}}\nceilings: {{deadline: 1h}}\nexpires: 2099-01-01\n",
        peer_key.public().text(),
        h.core.key.public().text(),
    );
    let t = crate::pact::parse_terms(&yaml).unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created)
             VALUES ('id-acme', 'acme-peer', 'acme-peer', 'callee', ?1, 'agreed', 0)",
            params![crate::pact::terms_bytes(&t)],
        )
        .unwrap();

    for (method, params) in [
        ("pact_post", json!({"pact": "no-such-pact", "entry": {}})),
        ("pact_sync", json!({"pact": "no-such-pact", "after": 0})),
    ] {
        reset_last_entered_principal();
        let err = h
            .core
            .dispatch_counterparty("acme-peer", &peer_key.public(), method, params)
            .unwrap_err();
        assert!(
            matches!(err.code.as_str(), "not_found" | "not_authorized"),
            "{method} with unresolvable pact must be refused, got {err:?}"
        );
        assert_ne!(
            last_entered_principal(),
            Some(PrincipalId::Pact("acme-peer".into())),
            "{method} must never fall back to peer label as PrincipalId::Pact"
        );
    }
}

#[test]
fn grant_issuing_rpc_passes_through_act_rpc_gate() {
    let h = setup_mode_home(BaselineMode::Rbac);
    let author_key = keys::generate();
    let sec_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "g-author", "template": "author", "key": author_key.public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "g-sec", "template": "security_admin", "key": sec_key.public().text()}),
    )
    .unwrap();

    let grant_params = json!({
        "ritual": "r-ok",
        "scopes": [{"reagent": "file", "select": ["read_text"]}],
        "on": {"root": "/work"}
    });

    // Author is refused `grant` by the Act::Rpc gate, called exactly once,
    // and rbac.denied audit detail carries the operator's role.
    reset_authorize_calls();
    let err = h
        .core
        .dispatch_operator(
            "g-author",
            Some("author"),
            "grant",
            grant_params.clone(),
        )
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(authorize_calls(), 1);
    let audit = h.call("audit_list", json!({"action": "rbac.denied"})).unwrap();
    assert!(
        audit.as_array().unwrap().iter().any(|e| {
            e["actor"] == "operator:g-author(author)"
                && e["target"] == "grant"
                && e["detail"]["template"] == "author"
        }),
        "expected rbac.denied with role detail: {audit}"
    );

    // SecurityAdmin passes the Act::Rpc gate and Act::Grant check for `grant` (2 authorize calls).
    reset_authorize_calls();
    let ok = h
        .core
        .dispatch_operator(
            "g-sec",
            Some("security_admin"),
            "grant",
            grant_params,
        );
    assert!(ok.is_ok(), "security_admin grant should pass: {ok:?}");
    assert_eq!(authorize_calls(), 2);
}

#[test]
fn org_active_operator_refused_read_rpc_not_in_charter() {
    // Ruling 3 (N5): in Active org mode, read-only RPCs are charter-checked.
    let h = setup_mode_home(BaselineMode::Org);
    // `op` in setup_mode_home(Org) has charter rpc: ["rituals", "invoke", "inscribe",
    // "grant", "pact_call", "attune.probe"] (no "audit_list" or "grant_list").
    for read_method in ["audit_list", "grant_list"] {
        reset_authorize_calls();
        let _p = PrincipalGuard::enter(PrincipalId::Operator("op".into()));
        let err = h.core.dispatch(read_method, json!({})).unwrap_err();
        assert_eq!(
            err.code, "not_authorized",
            "Active-org operator without `{read_method}` in charter must be refused (N5): {err:?}"
        );
        assert_eq!(err.exit, 4);
        assert_eq!(authorize_calls(), 1);
    }
}

#[test]
fn familiar_org_denied_audit_records_familiar_actor_on_signed_and_agent_sock() {
    // Fix 1 Important #1: a chain-dead familiar's denial over a signed frame
    // and over agent.sock records `org.denied` with actor `familiar:NAME`,
    // both for a `Core::dispatch` method (`rituals`) and a self-gated
    // `dispatch_as` arm (`compile`).
    let h = Home::new("");
    let root = keys::generate();
    let admin_key = keys::generate();
    let fam_key = keys::generate();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    // Add a familiar row that has no org charter (so its org chain is not live).
    h.call(
        "familiar_add",
        json!({"name": "unchartered", "key": fam_key.public().text()}),
    )
    .unwrap();

    // 1. Signed frame: `rituals` (Core::dispatch) and `compile` (dispatch_as self-gated arm).
    for (method, params) in [
        ("rituals", json!({})),
        ("compile", json!({"yaml": "ritual: x\nsteps: []\n"})),
    ] {
        let nonce = new_nonce();
        let frame = seal_request(
            &fam_key,
            &h.core.key.public().id(),
            method,
            &params,
            now_ms(),
            &nonce,
        );
        let reply = h.core.handle_signed(&frame);
        let opened = open_reply(&reply, &h.core.key.public(), &nonce).unwrap();
        let err = opened.unwrap_err();
        assert_eq!(err.code, "not_authorized", "signed {method}: {err:?}");
    }

    let audit_after_signed = h.call("audit_list", json!({"action": "org.denied"})).unwrap();
    let signed_entries = audit_after_signed.as_array().unwrap();
    for method in ["rituals", "compile"] {
        assert!(
            signed_entries.iter().any(|e| {
                e["actor"] == "familiar:unchartered"
                    && e["target"] == method
                    && e["outcome"] == "denied"
            }),
            "signed {method} must audit org.denied as familiar:unchartered: {audit_after_signed}"
        );
    }

    // 2. agent.sock: `rituals` and `compile` also record actor `familiar:unchartered`.
    let mut by_uid = HashMap::new();
    by_uid.insert(4242u32, ("agentuser".to_string(), "unchartered".to_string()));
    let resolved = ResolvedAgents {
        gid: 999,
        group: "summonr-agents".to_string(),
        dir: h.root.join("agents"),
        by_uid,
    };
    let before_count = signed_entries.len();
    for (method, params) in [
        ("rituals", json!({})),
        ("compile", json!({"yaml": "ritual: x\nsteps: []\n"})),
    ] {
        let err = h
            .core
            .handle_agent_request_as_uid(&resolved, 4242, &json!({"method": method, "params": params}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "agent.sock {method}: {err:?}");
    }
    let audit_after_sock = h.call("audit_list", json!({"action": "org.denied"})).unwrap();
    let new_entries = &audit_after_sock.as_array().unwrap()[before_count..];
    for method in ["rituals", "compile"] {
        assert!(
            new_entries.iter().any(|e| {
                e["actor"] == "familiar:unchartered"
                    && e["target"] == method
                    && e["outcome"] == "denied"
            }),
            "agent.sock {method} must audit org.denied as familiar:unchartered: {audit_after_sock}"
        );
    }
}

#[test]
fn pact_rehearse_refuses_caller_side_and_returns_not_found_for_non_party_or_missing() {
    // Fix 1 Important #2 & Minor #4:
    // - pact_rehearse requires side='callee' (caller-side pact is refused with not_found).
    // - non-party or non-existent pact returns not_found (checked before revealing state).
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let peer_a = keys::generate();
    let stranger = keys::generate();
    h.call(
        "pact_admit",
        json!({"name": "peer-a", "key": peer_a.public().text()}),
    )
    .unwrap();
    h.call(
        "pact_admit",
        json!({"name": "stranger", "key": stranger.public().text()}),
    )
    .unwrap();
    let hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-ok' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Caller-side agreed pact where peer_a is callee and this core is caller.
    let caller_terms = Terms {
        pact: "p-caller-only".into(),
        caller: h.core.key.public().text(),
        callee: peer_a.public().text(),
        witnesses: Vec::new(),
        ritual: Pinned {
            name: "r-ok".into(),
            hash: hash.clone(),
        },
        fixed: serde_json::Map::new(),
        inputs: Vec::new(),
        ceilings: Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "2099-01-01".into(),
        },
        held_by_caller: Vec::new(),
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: "2099-01-01".into(),
        revises: None,
    };
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, state, terms, created)
             VALUES ('id-caller-only', 'p-caller-only', 'peer-a', 'caller', 'agreed', ?1, 0)",
            params![serde_json::to_string(&caller_terms).unwrap()],
        )
        .unwrap();

    // Callee-side declined pact (bad state) to verify party membership is checked
    // before revealing state.
    let declined_terms = Terms {
        pact: "p-closed".into(),
        caller: peer_a.public().text(),
        callee: h.core.key.public().text(),
        witnesses: Vec::new(),
        ritual: Pinned {
            name: "r-ok".into(),
            hash,
        },
        fixed: serde_json::Map::new(),
        inputs: Vec::new(),
        ceilings: Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "2099-01-01".into(),
        },
        held_by_caller: Vec::new(),
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: "2099-01-01".into(),
        revises: None,
    };
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO pacts (id, name, peer, side, state, terms, created)
             VALUES ('id-closed', 'p-closed', 'peer-a', 'callee', 'declined', ?1, 0)",
            params![serde_json::to_string(&declined_terms).unwrap()],
        )
        .unwrap();

    // 1. Admitted party rehearsing a caller-side pact is refused with not_found.
    {
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        let err = h
            .core
            .authorize(
                &PrincipalId::Pact("p-caller-only".into()),
                &Act::Rpc {
                    method: "pact_rehearse",
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "not_found", "caller-side pact must be refused: {err:?}");
    }

    // 2. Non-existent pact answers not_found.
    {
        let _k = CounterpartyKeyGuard::enter(peer_a.public());
        let err = h
            .core
            .authorize(
                &PrincipalId::Pact("no-such-pact".into()),
                &Act::Rpc {
                    method: "pact_rehearse",
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "not_found", "missing pact must answer not_found: {err:?}");
    }

    // 3. Non-party key on a declined callee pact gets not_found (does not reveal "declined").
    {
        let _k = CounterpartyKeyGuard::enter(stranger.public());
        let err = h
            .core
            .authorize(
                &PrincipalId::Pact("p-closed".into()),
                &Act::Rpc {
                    method: "pact_rehearse",
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "not_found", "non-party must get not_found: {err:?}");
        assert!(
            !err.message.contains("declined"),
            "non-party error must not reveal pact state: {}",
            err.message
        );
    }
}

#[test]
fn chain_dead_familiar_can_still_ping() {
    // Fix 1 Important #3: an active familiar whose org chain is not live still pings OK.
    let h = Home::new("");
    let root = keys::generate();
    let admin_key = keys::generate();
    let fam_key = keys::generate();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();
    h.call(
        "familiar_add",
        json!({"name": "ping-fam", "key": fam_key.public().text()}),
    )
    .unwrap();

    // Direct authorize + signed frame ping both succeed.
    assert!(h
        .core
        .authorize(
            &PrincipalId::Familiar("ping-fam".into()),
            &Act::Rpc { method: "ping" }
        )
        .is_ok());
    let nonce = new_nonce();
    let frame = seal_request(
        &fam_key,
        &h.core.key.public().id(),
        "ping",
        &json!({}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&frame);
    let opened = open_reply(&reply, &h.core.key.public(), &nonce).unwrap();
    assert!(opened.is_ok(), "chain-dead familiar ping must succeed: {opened:?}");
}

#[test]
fn refused_auditor_never_consumes_owner_presence_challenge() {
    use crate::presence::test_vectors::TestSkKey;
    use crate::presence::{
        write_policy_atomic, PolicySource, PresencePolicy, PRESENCE_NAMESPACE,
        SSH_SK_USER_PRESENCE_REQD,
    };

    let h = setup_mode_home(BaselineMode::SingleOwner);
    let aud_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "aud-p", "template": "auditor", "key": aud_key.public().text()}),
    )
    .unwrap();

    // Enroll owner presence key.
    let sk = TestSkKey::from_seed([11u8; 32], "ssh:owner-sk");
    let policy_path = h.root.join("presence-policy");
    let policy = PresencePolicy {
        version: 1,
        core_ids: vec![h.core.key.public().id()],
        keys: vec![sk.enrolled(false, true)],
    };
    write_policy_atomic(&policy_path, &policy).unwrap();
    h.core
        .set_presence_policy_source(PolicySource::for_test(policy_path, false));

    let grant_params = json!({
        "ritual": "r-ok",
        "scopes": [{"reagent": "file", "select": ["read_text"]}],
        "on": {"root": "/work/sub"}
    });

    // Owner requests a one-time challenge and signs it.
    let ch = h
        .call(
            "presence_challenge",
            json!({"method": "grant", "params": grant_params}),
        )
        .unwrap();
    let sig = sk.sign(
        PRESENCE_NAMESPACE,
        ch["payload"].as_str().unwrap().as_bytes(),
        SSH_SK_USER_PRESENCE_REQD,
        1,
    );
    let proof = json!({"nonce": ch["nonce"], "signature": sig});

    let mut with_proof = grant_params.clone();
    with_proof["_presence"] = proof.clone();

    // Auditor calls `grant` WITH the owner's signed proof attached:
    // must get role refusal + rbac.denied audit, NO presence.verified row,
    // and the owner's challenge must remain usable.
    let err = h
        .core
        .dispatch_operator(
            "aud-p",
            Some("auditor"),
            "grant",
            with_proof.clone(),
        )
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "expected role refusal, got {err:?}");
    assert!(
        err.message.contains("auditor"),
        "expected role refusal message, got {}",
        err.message
    );

    let rbac_audit = h.call("audit_list", json!({"action": "rbac.denied"})).unwrap();
    assert!(
        rbac_audit.as_array().unwrap().iter().any(|e| {
            e["actor"] == "operator:aud-p(auditor)" && e["target"] == "grant"
        }),
        "expected rbac.denied audit for auditor: {rbac_audit}"
    );
    let presence_audit = h
        .call("audit_list", json!({"action": "presence.verified"}))
        .unwrap();
    assert!(
        presence_audit.as_array().unwrap().is_empty(),
        "refused auditor must not write presence.verified: {presence_audit}"
    );

    // The owner's challenge is still intact and usable by the owner.
    let ok = h.call("grant", with_proof);
    assert!(
        ok.is_ok(),
        "owner's pending challenge must still be usable after auditor refusal: {ok:?}"
    );
}

#[test]
fn refused_familiar_never_consumes_owner_presence_challenge() {
    use crate::presence::test_vectors::TestSkKey;
    use crate::presence::{
        write_policy_atomic, PolicySource, PresencePolicy, PRESENCE_NAMESPACE,
        SSH_SK_USER_PRESENCE_REQD,
    };

    let h = setup_mode_home(BaselineMode::SingleOwner);

    // Enroll owner presence key.
    let sk = TestSkKey::from_seed([12u8; 32], "ssh:owner-sk-fam");
    let policy_path = h.root.join("presence-policy");
    let policy = PresencePolicy {
        version: 1,
        core_ids: vec![h.core.key.public().id()],
        keys: vec![sk.enrolled(false, true)],
    };
    write_policy_atomic(&policy_path, &policy).unwrap();
    h.core
        .set_presence_policy_source(PolicySource::for_test(policy_path, false));

    let grant_params = json!({
        "ritual": "r-ok",
        "scopes": [{"reagent": "file", "select": ["read_text"]}],
        "on": {"root": "/work/sub"}
    });

    let ch = h
        .call(
            "presence_challenge",
            json!({"method": "grant", "params": grant_params}),
        )
        .unwrap();
    let sig = sk.sign(
        PRESENCE_NAMESPACE,
        ch["payload"].as_str().unwrap().as_bytes(),
        SSH_SK_USER_PRESENCE_REQD,
        1,
    );
    let mut with_proof = grant_params.clone();
    with_proof["_presence"] = json!({"nonce": ch["nonce"], "signature": sig});

    // Familiar calls `grant` through dispatch_as with the owner's proof attached:
    // must be refused with not_authorized, write NO presence.verified row,
    // and leave the owner's challenge intact.
    let err = h
        .core
        .dispatch_as("familiar:fam", "grant", with_proof.clone())
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "expected not_authorized, got {err:?}");

    let presence_audit = h
        .call("audit_list", json!({"action": "presence.verified"}))
        .unwrap();
    assert!(
        presence_audit.as_array().unwrap().is_empty(),
        "refused familiar must not write presence.verified: {presence_audit}"
    );

    // The owner's challenge is still intact and usable by the owner.
    let ok = h.call("grant", with_proof);
    assert!(
        ok.is_ok(),
        "owner's pending challenge must still be usable after familiar refusal: {ok:?}"
    );
}

#[test]
fn chain_dead_familiar_contract_rehearse_invoke_audit_target_is_method() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "r-audit",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {}, "right": {"ok": true}}}],
            "return": {"ok": true}
        }),
        false,
    );
    let root = keys::generate();
    let admin_key = keys::generate();
    let fam_key = keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();
    h.call(
        "familiar_add",
        json!({"name": "dead-fam", "key": fam_key.public().text()}),
    )
    .unwrap();

    for (method, params) in [
        ("contract", json!({"name": "r-audit"})),
        ("rehearse", json!({"target": "r-audit"})),
        ("invoke", json!({"target": "r-audit"})),
    ] {
        let nonce = new_nonce();
        let frame = seal_request(
            &fam_key,
            &h.core.key.public().id(),
            method,
            &params,
            now_ms(),
            &nonce,
        );
        let reply = h.core.handle_signed(&frame);
        let opened = open_reply(&reply, &h.core.key.public(), &nonce).unwrap();
        assert_eq!(opened.unwrap_err().code, "not_authorized");
    }

    let audit = h.call("audit_list", json!({"action": "org.denied"})).unwrap();
    let entries = audit.as_array().unwrap();
    for method in ["contract", "rehearse", "invoke"] {
        assert!(
            entries.iter().any(|e| {
                e["actor"] == "familiar:dead-fam"
                    && e["target"] == method
                    && e["outcome"] == "denied"
            }),
            "chain-dead familiar `{method}` must audit with target == method: {audit}"
        );
    }
}

// =========================================================================
// Task 5: Runtime acts use the recorded principal
// =========================================================================

#[test]
fn familiar_same_decision_on_both_channels() {
    // Review Focus 1 + N2: a familiar reaching the core over a signed frame
    // and over agent.sock in RBAC mode gets identical decisions, with NO RBAC
    // role bound to any `local:` or `agent:` actor string.
    let h = Home::new("core:\n  owner_channel: key\n");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "fam-write",
            "inputs": {"name": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "${inputs.name}", "text": "ok"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "fam-write",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();

    let fam_key = keys::generate();
    h.call(
        "familiar_add",
        json!({
            "name": "f",
            "key": fam_key.public().text()
        }),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "f", "rituals": ["fam-write"]}),
    )
    .unwrap();

    // Channel 1: signed frame on core.sock.
    let nonce = new_nonce();
    let frame = seal_request(
        &fam_key,
        &h.core.key.public().id(),
        "invoke",
        &json!({"target": "fam-write", "args": {"name": "signed.txt"}}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&frame);
    let signed_started = open_reply(&reply, &h.core.key.public(), &nonce)
        .unwrap()
        .expect("signed invoke should start");
    let signed_sid = signed_started["summon"].as_str().unwrap();
    let signed_done = h
        .call("wait", json!({"summon": signed_sid, "timeout_ms": 10_000}))
        .unwrap();

    // Channel 2: agent.sock path (dispatch_as with agent: actor context).
    let agent_started = {
        let _actor = audit::ActorGuard::enter("agent:uid=1000:pid=4242".into());
        h.core
            .dispatch_as(
                "familiar:f",
                "invoke",
                json!({"target": "fam-write", "args": {"name": "agent.txt"}}),
            )
            .expect("agent.sock invoke should start")
    };
    let agent_sid = agent_started["summon"].as_str().unwrap();
    let agent_done = h
        .call("wait", json!({"summon": agent_sid, "timeout_ms": 10_000}))
        .unwrap();

    assert_eq!(signed_done["outcome"], "returned", "signed: {signed_done}");
    assert_eq!(agent_done["outcome"], "returned", "agent: {agent_done}");
    assert_eq!(signed_done["outcome"], agent_done["outcome"]);
    assert_eq!(
        std::fs::read_to_string(out_dir.join("signed.txt")).unwrap(),
        "ok"
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("agent.txt")).unwrap(),
        "ok"
    );

    // Refused case on both channels: a ritual not on `f`'s allow-list must be
    // refused identically over a signed frame and over agent.sock.
    h.inscribe_def(
        json!({
            "ritual": "fam-forbidden",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "d",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let nonce2 = new_nonce();
    let frame2 = seal_request(
        &fam_key,
        &h.core.key.public().id(),
        "invoke",
        &json!({"target": "fam-forbidden"}),
        now_ms(),
        &nonce2,
    );
    let reply2 = h.core.handle_signed(&frame2);
    let signed_err = open_reply(&reply2, &h.core.key.public(), &nonce2)
        .unwrap()
        .expect_err("signed invoke of non-allowed ritual must be refused");
    let agent_err = {
        let _actor = audit::ActorGuard::enter("agent:uid=1000:pid=4242".into());
        h.core
            .dispatch_as(
                "familiar:f",
                "invoke",
                json!({"target": "fam-forbidden"}),
            )
            .expect_err("agent.sock invoke of non-allowed ritual must be refused")
    };
    assert_eq!(signed_err.code, "not_found", "signed err: {signed_err:?}");
    assert_eq!(agent_err.code, "not_found", "agent err: {agent_err:?}");
    assert_eq!(signed_err.code, agent_err.code);
    assert_eq!(signed_err.message, agent_err.message);
}

struct HookAfterFirstOp {
    on_first: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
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

#[test]
fn revoked_principal_stops_run_at_next_operation() {
    // Review Focus 2: revoking the familiar between step 1 and step 2 stops
    // the in-flight run at step 2 with a not-authorized denial.
    let h = Home::new("");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "two-writes",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [
                {
                    "id": "s1",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "one.txt", "text": "1"}
                },
                {
                    "id": "s2",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "two.txt", "text": "2"}
                }
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "two-writes",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();

    let fam_key = keys::generate();
    h.call(
        "familiar_add",
        json!({
            "name": "ephemeral",
            "key": fam_key.public().text()
        }),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "ephemeral", "rituals": ["two-writes"]}),
    )
    .unwrap();

    let core_for_cb = h.core.clone();
    let io = std::sync::Arc::new(HookAfterFirstOp {
        on_first: std::sync::Mutex::new(Some(Box::new(move || {
            let _owner = PrincipalGuard::enter(PrincipalId::Owner);
            core_for_cb
                .dispatch("familiar_revoke", json!({"name": "ephemeral"}))
                .unwrap();
        }))),
    });

    let _principal = PrincipalGuard::enter(PrincipalId::Familiar("ephemeral".into()));
    let spec: Spec = serde_json::from_value(json!({
        "target": "two-writes",
        "caller": "familiar:ephemeral"
    }))
    .unwrap();
    let r = h.core.resolve(&spec).unwrap();
    let (_, run, _) = h.core.make_run(r, None, None, Some(io));
    let fin = h.core.complete(run, false);

    assert_eq!(
        fin.outcome,
        Outcome::Failed,
        "step 2 must fail: {:?}",
        fin.error
    );
    assert!(
        fin.error
            .as_deref()
            .is_some_and(|e| e.contains("not authorized")),
        "expected not authorized error on step 2, got: {:?}",
        fin.error
    );
    assert!(out_dir.join("one.txt").exists(), "step 1 should have run");
    assert!(
        !out_dir.join("two.txt").exists(),
        "step 2 must not execute after familiar revocation"
    );
}

#[test]
fn apply_refused_after_principal_revoked() {
    // Review Focus 3: hold a write as familiar `f`, revoke `f`, permit:
    // the apply is refused and the petition is marked stale with a reason.
    let h = Home::new("");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "fam-held",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "held.txt", "text": "nope"},
                "hold": true
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "fam-held",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        }),
    )
    .unwrap();

    let fam_key = keys::generate();
    h.call(
        "familiar_add",
        json!({
            "name": "f-rev",
            "key": fam_key.public().text()
        }),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "f-rev", "rituals": ["fam-held"]}),
    )
    .unwrap();

    let started = h
        .core
        .dispatch_as(
            "familiar:f-rev",
            "invoke",
            json!({"target": "fam-held"}),
        )
        .unwrap();
    let sid = started["summon"].as_str().unwrap();
    h.call("wait", json!({"summon": sid, "timeout_ms": 10_000}))
        .unwrap();
    let pets = h
        .call("petitions", json!({"status": "pending", "summon": sid}))
        .unwrap();
    let pid = pets[0]["id"].as_str().unwrap().to_string();

    // Revoke the familiar before the owner permits the held write.
    h.call("familiar_revoke", json!({"name": "f-rev"})).unwrap();

    let decided = h
        .call(
            "petition_decide",
            json!({"ids": [&pid], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        decided["decided"][0]["status"], "stale",
        "revoked principal's petition must be marked stale: {decided}"
    );
    assert!(
        decided["decided"][0]["result"]["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty()),
        "stale petition must record a reason: {decided}"
    );
    assert!(
        !out_dir.join("held.txt").exists(),
        "refused apply must not write target file"
    );
}

#[test]
fn owner_run_and_apply_use_same_principal() {
    // N2 for the owner: under rbac.enforce with NO `local:owner` or `local:uid`
    // RBAC bindings, both the run and the held-write apply authorize `Owner`.
    let h = Home::new("core:\n  owner_channel: key\n");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "owner-n2",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "owner.txt", "text": "owner-ok"},
                "hold": true
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "owner-n2",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        }),
    )
    .unwrap();

    // No RBAC binding for `local:owner` or `local:uid=...`.
    let started = {
        let _actor = audit::ActorGuard::enter("local:uid=1000:pid=9999".into());
        h.call("invoke", json!({"target": "owner-n2"})).unwrap()
    };
    let sid = started["summon"].as_str().unwrap();
    let done = h
        .call("wait", json!({"summon": sid, "timeout_ms": 10_000}))
        .unwrap();
    assert_eq!(done["outcome"], "returned", "{done}");

    let pets = h
        .call("petitions", json!({"status": "pending", "summon": sid}))
        .unwrap();
    let pid = pets[0]["id"].as_str().unwrap().to_string();

    let decided = h
        .call(
            "petition_decide",
            json!({"ids": [&pid], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        decided["decided"][0]["status"], "applied",
        "owner apply must succeed without local:owner RBAC binding: {decided}"
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("owner.txt")).unwrap(),
        "owner-ok"
    );
}

#[test]
fn apply_uses_step_ritual_for_grants_and_principal() {
    // Hunt #4: a child's held write is checked against the child's ritual for
    // both `held_grants` and `authorize`.
    let h = Home::new("");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "child-h4",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "child.txt", "text": "from-child"},
                "hold": true
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "parent-h4",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "sub",
                "ritual": "child-h4",
                "version": 1,
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    // Grant on parent only (NOT child yet).
    h.call(
        "grant",
        json!({
            "ritual": "parent-h4",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        }),
    )
    .unwrap();

    // Run 1: child has no standing grant of its own -> held_grants checks child-h4 -> fails.
    let s1 = h.call("invoke", json!({"target": "parent-h4"})).unwrap();
    h.call("wait", json!({"summon": s1["summon"], "timeout_ms": 10_000}))
        .unwrap();
    let pets1 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid1 = pets1[0]["id"].as_str().unwrap().to_string();
    let d1 = h
        .call(
            "petition_decide",
            json!({"ids": [&pid1], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        d1["decided"][0]["status"], "failed",
        "without child standing grant, held_grants on child-h4 must fail apply: {d1}"
    );
    assert_eq!(
        d1["decided"][0]["result"]["error"].as_str(),
        Some(format!("not authorized: no grant covers file.write_text on root={root}").as_str()),
        "unexpected error reason on first apply: {d1}"
    );
    assert!(!out_dir.join("child.txt").exists());

    // Now grant on child-h4 too -> owner apply succeeds.
    h.call(
        "grant",
        json!({
            "ritual": "child-h4",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        }),
    )
    .unwrap();

    let s2 = h.call("invoke", json!({"target": "parent-h4"})).unwrap();
    h.call("wait", json!({"summon": s2["summon"], "timeout_ms": 10_000}))
        .unwrap();
    let pets2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid2 = pets2[0]["id"].as_str().unwrap().to_string();
    let d2 = h
        .call(
            "petition_decide",
            json!({"ids": [&pid2], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        d2["decided"][0]["status"], "applied",
        "with child standing grant, apply must succeed: {d2}"
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("child.txt")).unwrap(),
        "from-child"
    );

    // Authorize half of hunt #4: in Active org mode, charter covers BOTH
    // parent-h4 and child-h4 when the run executes (so the child holds the
    // write), then is narrowed to cover ONLY parent-h4 (NOT child-h4).
    // Even though parent-h4 is covered by the charter and child-h4 has its
    // standing grant, apply must check `step_ritual = child-h4` and refuse
    // with `stale`.
    std::fs::remove_file(out_dir.join("child.txt")).unwrap();
    let org_root = keys::generate();
    let admin_key = keys::generate();
    let fam_key = keys::generate();
    h.call("org_init", json!({"root_key": org_root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &org_root,
        &org_root,
        "h4-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    let admin_hash = h
        .call("org_admit", json!({"charter": admin_c}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let both_scope = Scope {
        rituals: vec!["parent-h4".into(), "child-h4".into()],
        grants: vec![
            GrantPattern {
                ritual: "parent-h4".into(),
                reagent: "file".into(),
                action: "write_text".into(),
                on: BTreeMap::from([("root".into(), root.into())]),
                into: BTreeMap::new(),
            },
            GrantPattern {
                ritual: "child-h4".into(),
                reagent: "file".into(),
                action: "write_text".into(),
                on: BTreeMap::from([("root".into(), root.into())]),
                into: BTreeMap::new(),
            },
        ],
        rpc: vec!["invoke".into()],
    };
    let fam_c1 = make_charter(
        &org_root,
        &admin_key,
        "h4-fam",
        Kind::Familiar,
        &fam_key,
        Custody::Hosted,
        "h4-admin",
        Some(admin_hash.clone()),
        both_scope,
        1,
    );
    h.call("org_admit", json!({"charter": fam_c1})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    let s3 = {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("h4-fam".into()));
        h.core
            .dispatch("invoke", json!({"target": "parent-h4"}))
            .unwrap()
    };
    h.call("wait", json!({"summon": s3["summon"], "timeout_ms": 10_000}))
        .unwrap();
    let pets3 = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets3.as_array().unwrap().len(), 1, "{pets3}");
    let pid3 = pets3[0]["id"].as_str().unwrap().to_string();

    // Narrow h4-fam's charter to cover parent-h4 ONLY (dropping child-h4).
    let parent_only_scope = Scope {
        rituals: vec!["parent-h4".into()],
        grants: vec![GrantPattern {
            ritual: "parent-h4".into(),
            reagent: "file".into(),
            action: "write_text".into(),
            on: BTreeMap::from([("root".into(), root.into())]),
            into: BTreeMap::new(),
        }],
        rpc: vec!["invoke".into()],
    };
    let fam_c2 = make_charter(
        &org_root,
        &admin_key,
        "h4-fam",
        Kind::Familiar,
        &fam_key,
        Custody::Hosted,
        "h4-admin",
        Some(admin_hash),
        parent_only_scope,
        2,
    );
    h.call("org_admit", json!({"charter": fam_c2})).unwrap();

    let d3 = h
        .call(
            "petition_decide",
            json!({"ids": [&pid3], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        d3["decided"][0]["status"], "stale",
        "charter covering parent-h4 but not child-h4 must mark child apply stale: {d3}"
    );
    assert_eq!(
        d3["decided"][0]["result"]["error"].as_str(),
        Some("outside your scope: limited by h4-fam"),
        "expected org charter scope refusal on child-h4 apply: {d3}"
    );
    assert!(!out_dir.join("child.txt").exists());
}

#[test]
fn pact_call_run_authorizes_as_pact_principal() {
    // Carried from Task 1: a pact-poller-started run (`start_call` with no
    // active thread principal) binds `PrincipalId::Pact(name)` and authorizes
    // its runtime operations as `Pact(name)`.
    let h = Home::new("");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "pact-op",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "from-pact.txt", "text": "pact-ok"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "pact-op",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();

    let peer_key = insert_agreed_pact(
        &h,
        "p-poller",
        "pact-op",
        "2099-01-01",
        Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
    );
    let terms = super::pacts::terms_of(&h.core.db.lock().unwrap(), "pact-id-p-poller").unwrap();
    let real_id = crate::pact::pact_id(&terms);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE pacts SET id=?1 WHERE name='p-poller'",
            params![real_id],
        )
        .unwrap();
    let e1 = crate::pact::seal_entry(
        &peer_key,
        &real_id,
        1,
        crate::epitaph::ZEROS,
        crate::pact::Kind::Offer,
        None,
        now_ms(),
        serde_json::to_value(&terms).unwrap(),
    );
    let e2 = crate::pact::seal_entry(
        &h.core.key,
        &real_id,
        2,
        &e1.hash,
        crate::pact::Kind::Agree,
        None,
        now_ms(),
        json!({}),
    );
    {
        let db = h.core.db.lock().unwrap();
        for (n, s, by) in [
            (1i64, &e1, peer_key.public().id()),
            (2i64, &e2, h.core.key.public().id()),
        ] {
            db.execute(
                "INSERT INTO pact_entries (pact, n, bytes, sig, hash, by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![real_id, n, s.bytes, s.sig, s.hash, by],
            )
            .unwrap();
        }
    }

    // Simulate pact_poller: NO PrincipalGuard on this thread!
    let e3_call = crate::pact::seal_entry(
        &peer_key,
        &real_id,
        3,
        &e2.hash,
        crate::pact::Kind::Call,
        Some(1),
        now_ms(),
        json!({"inputs": {}, "asked_by": "owner"}),
    );
    assert_eq!(current_principal(), None);
    h.core
        .receive(&real_id, &e3_call, &peer_key.public())
        .expect("receive Kind::Call without thread principal must bind Pact(name)");

    let (run_id, principal_id): (String, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT s.id, s.principal_id FROM summons s JOIN pact_calls pc ON pc.run = s.id WHERE pc.pact=?1 AND pc.call=1",
            params![real_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("callee run should exist in summons");
    assert_eq!(principal_id.as_deref(), Some("pact:p-poller"));

    let waited = h
        .call("wait", json!({"summon": run_id, "timeout_ms": 10_000}))
        .unwrap();
    assert_eq!(waited["outcome"], "returned", "{waited}");
    assert_eq!(
        std::fs::read_to_string(out_dir.join("from-pact.txt")).unwrap(),
        "pact-ok"
    );

    // Negative case: an operation in a ritual outside the pact's pinned call
    // tree is refused when running as `PrincipalId::Pact("p-poller")` (whereas
    // `Owner` would succeed).
    h.inscribe_def(
        json!({
            "ritual": "pact-outside",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "outside.txt", "text": "nope"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "pact-outside",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();
    let outside_spec: Spec = serde_json::from_value(json!({"target": "pact-outside"})).unwrap();
    {
        let _pact_guard = PrincipalGuard::enter(PrincipalId::Pact("p-poller".into()));
        let Err(err) = h.core.resolve(&outside_spec) else {
            panic!("pact principal must be refused on ritual outside pinned root at run start");
        };
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains("pins `pact-op`, not `pact-outside`"), "{err:?}");
    }
    let mut r_out = {
        let _owner_guard = PrincipalGuard::enter(PrincipalId::Owner);
        h.core.resolve(&outside_spec).unwrap()
    };
    r_out.principal = PrincipalId::Pact("p-poller".into());
    let (_, run_out, _) = h.core.make_run(r_out, None, None, None);
    let fin_out = h.core.complete(run_out, false);
    assert_eq!(
        fin_out.outcome,
        Outcome::Failed,
        "pact principal must be refused on ritual outside pinned call tree: {:?}",
        fin_out.error
    );
    assert!(
        fin_out
            .error
            .as_deref()
            .is_some_and(|e| e.contains("call tree does not include `pact-outside`")),
        "expected pact call-tree refusal, got: {:?}",
        fin_out.error
    );
    assert!(!out_dir.join("outside.txt").exists());
}

#[test]
fn on_behalf_revocation_stops_revived_run_and_apply() {
    // When the owner revives an operator's run, `on_behalf` is checked on
    // every runtime act and at held-write apply; revoking the operator stops
    // the owner's revived run at the next operation.
    let h = Home::new("core:\n  owner_channel: key\n");
    let out_dir = h.root.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "behalf-two",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [
                {
                    "id": "s1",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "a.txt", "text": "a"}
                },
                {
                    "id": "s2",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "b.txt", "text": "b"}
                }
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "behalf-two",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never"
        }),
    )
    .unwrap();
    h.call("operator_new", json!({"name": "alice", "template": "agent_runner"}))
        .unwrap();

    let core_for_cb = h.core.clone();
    let io = std::sync::Arc::new(HookAfterFirstOp {
        on_first: std::sync::Mutex::new(Some(Box::new(move || {
            let _owner = PrincipalGuard::enter(PrincipalId::Owner);
            core_for_cb
                .dispatch("operator_revoke", json!({"name": "alice"}))
                .unwrap();
        }))),
    });

    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    let spec: Spec = serde_json::from_value(json!({"target": "behalf-two"})).unwrap();
    let mut r = h.core.resolve(&spec).unwrap();
    r.on_behalf = Some(PrincipalId::Operator("alice".into()));
    let (_, run, _) = h.core.make_run(r, None, None, Some(io));
    let fin = h.core.complete(run, false);

    assert_eq!(fin.outcome, Outcome::Failed, "step 2 must fail: {:?}", fin.error);
    assert!(
        fin.error
            .as_deref()
            .is_some_and(|e| e.contains("operator `alice` is not active")),
        "expected on_behalf revocation error, got {:?}",
        fin.error
    );
    assert!(out_dir.join("a.txt").exists());
    assert!(!out_dir.join("b.txt").exists());

    // Apply half: hold a write in an owner run with `on_behalf = Operator("bob")`,
    // then revoke `bob` before permitting. Apply must be refused and marked stale.
    h.inscribe_def(
        json!({
            "ritual": "behalf-held",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "h1",
                "operation": "file.write_text",
                "arguments": {"root": root, "path": "held.txt", "text": "held"},
                "hold": true
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "behalf-held",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        }),
    )
    .unwrap();
    h.call("operator_new", json!({"name": "bob", "template": "agent_runner"}))
        .unwrap();

    let held_spec: Spec = serde_json::from_value(json!({"target": "behalf-held"})).unwrap();
    let mut r_held = h.core.resolve(&held_spec).unwrap();
    r_held.on_behalf = Some(PrincipalId::Operator("bob".into()));
    let (_, run_held, _) = h.core.make_run(r_held, None, None, None);
    let fin_held = h.core.complete(run_held, false);
    assert_eq!(fin_held.outcome, Outcome::Returned, "{:?}", fin_held.error);

    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    let pid = pets[0]["id"].as_str().unwrap().to_string();

    h.call("operator_revoke", json!({"name": "bob"})).unwrap();
    let decided = h
        .call(
            "petition_decide",
            json!({"ids": [&pid], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        decided["decided"][0]["status"], "stale",
        "revoking on_behalf operator must mark held-write apply stale: {decided}"
    );
    assert!(
        decided["decided"][0]["result"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("operator `bob` is not active")),
        "expected on_behalf revocation reason on apply, got: {decided}"
    );
    assert!(!out_dir.join("held.txt").exists());
}

#[test]
fn migration_16_backfills_child_summon_and_petition_from_root_not_owner() {
    // C1: pre-16 DB with an operator-rooted 3-level chain
    // (root -> child -> grandchild) where the grandchild holds a write; after
    // migration 16, root, child, grandchild, and petition all take
    // `operator:alice` from the root summon (never `owner`). Also verifies
    // that a child of an unparseable root and an orphaned child stay NULL and
    // are counted in the migration 16 log line. Revoking `alice` makes permit
    // refuse and mark the petition stale with a reason.
    let dir = crate::store::test_support::TempDir::new("summonr-mig16-c1");
    let base = dir.to_path_buf();
    let p = Paths {
        runtime: base.join("run"),
        state: base.join("state"),
        config: base.join("config"),
    };
    let out_dir = base.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&p.config).unwrap();
    let root = out_dir.to_str().unwrap().to_string();
    std::fs::write(p.config.join("config.yaml"), "core:\n  owner_channel: key\n").unwrap();

    let (root_sid, child_sid, grandchild_sid, pet_id) = {
        let core = Core::open(p.clone()).unwrap();
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let grandchild_file = base.join("mig-grandchild.json");
        std::fs::write(
            &grandchild_file,
            serde_json::to_string(&json!({
                "ritual": "mig-grandchild",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "mig.txt", "text": "from-mig"},
                    "hold": true
                }],
                "return": {"ok": true}
            }))
            .unwrap(),
        )
        .unwrap();
        core.dispatch(
            "inscribe",
            json!({"path": grandchild_file.to_str().unwrap(), "replace": false}),
        )
        .unwrap();
        let child_file = base.join("mig-child.json");
        std::fs::write(
            &child_file,
            serde_json::to_string(&json!({
                "ritual": "mig-child",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "sub2",
                    "ritual": "mig-grandchild",
                    "version": 1,
                    "arguments": {}
                }],
                "return": {"ok": true}
            }))
            .unwrap(),
        )
        .unwrap();
        core.dispatch(
            "inscribe",
            json!({"path": child_file.to_str().unwrap(), "replace": false}),
        )
        .unwrap();
        let parent_file = base.join("mig-parent.json");
        std::fs::write(
            &parent_file,
            serde_json::to_string(&json!({
                "ritual": "mig-parent",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "sub",
                    "ritual": "mig-child",
                    "version": 1,
                    "arguments": {}
                }],
                "return": {"ok": true}
            }))
            .unwrap(),
        )
        .unwrap();
        core.dispatch(
            "inscribe",
            json!({"path": parent_file.to_str().unwrap(), "replace": false}),
        )
        .unwrap();
        for rname in ["mig-parent", "mig-child", "mig-grandchild"] {
            core.dispatch(
                "grant",
                json!({
                    "ritual": rname,
                    "scopes": [{"reagent": "file", "select": ["write_text"]}],
                    "on": {"root": root}
                }),
            )
            .unwrap();
        }
        core.dispatch("operator_new", json!({"name": "alice", "template": "agent_runner"}))
            .unwrap();

        let started = {
            let _actor = audit::ActorGuard::enter("operator:alice".into());
            let _op = PrincipalGuard::enter(PrincipalId::Operator("alice".into()));
            core.dispatch("invoke", json!({"target": "mig-parent"})).unwrap()
        };
        let root_sid = started["summon"].as_str().unwrap().to_string();
        core.dispatch("wait", json!({"summon": root_sid, "timeout_ms": 10_000}))
            .unwrap();
        let pets = core.dispatch("petitions", json!({"status": "pending"})).unwrap();
        assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
        let pet_id = pets[0]["id"].as_str().unwrap().to_string();
        let grandchild_sid = pets[0]["summon"].as_str().unwrap().to_string();
        assert_ne!(grandchild_sid, root_sid, "petition must belong to grandchild summon");

        // Roll schema back to pre-16 (drop migration 16 columns, user_version=15).
        let db = core.db.lock().unwrap();
        let child_sid: String = db
            .query_row("SELECT parent FROM summons WHERE id=?1", params![grandchild_sid], |r| r.get(0))
            .unwrap();
        assert_ne!(child_sid, root_sid, "grandchild's parent must be child, not root");
        let child_parent: String = db
            .query_row("SELECT parent FROM summons WHERE id=?1", params![child_sid], |r| r.get(0))
            .unwrap();
        assert_eq!(child_parent, root_sid, "child's parent must be root");

        for sid in [&child_sid, &grandchild_sid] {
            let fam: Option<String> = db
                .query_row("SELECT familiar FROM summons WHERE id=?1", params![sid], |r| r.get(0))
                .unwrap();
            assert_eq!(fam, None, "descendant summon {sid} must have familiar=NULL pre-16");
        }
        for (table, col) in [
            ("summons", "principal_id"),
            ("summons", "on_behalf"),
            ("petitions", "principal_id"),
            ("petitions", "on_behalf"),
            ("jobs", "creator"),
            ("rites", "starter"),
            ("pacts", "agreed_by"),
        ] {
            db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {col};"))
                .unwrap();
        }
        // Also insert an unparseable root, its child, and an orphaned child to
        // verify all 3 stay NULL and are counted in the migration 16 log line.
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, familiar, parent)
             VALUES ('s-bad-root', 'r', 1, 'h', 'ended', 1, 'NOT_A_VALID_FAMILIAR!', NULL)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, familiar, parent)
             VALUES ('s-bad-child', 'r', 1, 'h', 'ended', 1, NULL, 's-bad-root')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, started, familiar, parent)
             VALUES ('s-orphan-child', 'r', 1, 'h', 'ended', 1, NULL, 's-no-such-parent')",
            [],
        )
        .unwrap();
        db.pragma_update(None, "user_version", 15i64).unwrap();
        (root_sid, child_sid, grandchild_sid, pet_id)
    };

    // Reopen: migration 16 runs on the pre-16 DB.
    let core = Core::open(p).unwrap();
    let mig_log = last_migration_16_log();
    assert!(
        mig_log.as_deref().is_some_and(|m| m.contains("3 summon(s)")),
        "expected migration 16 log line to count unparseable root + its child + orphan (3 summon(s)), got: {mig_log:?}"
    );
    {
        let db = core.db.lock().unwrap();
        for (label, sid) in [
            ("root", &root_sid),
            ("child", &child_sid),
            ("grandchild", &grandchild_sid),
        ] {
            let pid: Option<String> = db
                .query_row("SELECT principal_id FROM summons WHERE id=?1", params![sid], |r| r.get(0))
                .unwrap();
            assert_eq!(pid.as_deref(), Some("operator:alice"), "{label} principal_id mismatch");
        }
        let pet_pid: Option<String> = db
            .query_row("SELECT principal_id FROM petitions WHERE id=?1", params![pet_id], |r| r.get(0))
            .unwrap();
        assert_eq!(pet_pid.as_deref(), Some("operator:alice"));

        for sid in ["s-bad-root", "s-bad-child", "s-orphan-child"] {
            let pid: Option<String> = db
                .query_row("SELECT principal_id FROM summons WHERE id=?1", params![sid], |r| r.get(0))
                .unwrap();
            assert_eq!(pid, None, "{sid} must remain NULL, never owner");
        }
    }

    // Revoke alice, then permit: apply must be refused and petition marked stale.
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    core.dispatch("operator_revoke", json!({"name": "alice"}))
        .unwrap();
    let decided = core
        .dispatch(
            "petition_decide",
            json!({"ids": [&pet_id], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        decided["decided"][0]["status"], "stale",
        "revoked operator's migrated child held write must be stale: {decided}"
    );
    assert!(
        decided["decided"][0]["result"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("operator `alice` is not active")),
        "expected operator revocation reason, got: {decided}"
    );
    assert!(!out_dir.join("mig.txt").exists());
}

#[test]
fn migration_16_normalizes_legacy_operator_with_role_suffix() {
    // I2: migration 16 normalizes legacy `operator:NAME(role)` values via
    // `normalize_actor_id` to `operator:NAME` for summons and petitions, so a
    // migrated legacy row authorizes as that operator.
    let dir = crate::store::test_support::TempDir::new("summonr-mig16-i2");
    let base = dir.to_path_buf();
    let p = Paths {
        runtime: base.join("run"),
        state: base.join("state"),
        config: base.join("config"),
    };
    let out_dir = base.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&p.config).unwrap();
    let root = out_dir.to_str().unwrap().to_string();
    std::fs::write(p.config.join("config.yaml"), "core:\n  owner_channel: key\n").unwrap();

    let (sid, pet_id) = {
        let core = Core::open(p.clone()).unwrap();
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let legacy_file = base.join("legacy-op-ritual.json");
        std::fs::write(
            &legacy_file,
            serde_json::to_string(&json!({
                "ritual": "legacy-op-ritual",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": root, "path": "legacy.txt", "text": "legacy-ok"},
                    "hold": true
                }],
                "return": {"ok": true}
            }))
            .unwrap(),
        )
        .unwrap();
        core.dispatch(
            "inscribe",
            json!({"path": legacy_file.to_str().unwrap(), "replace": false}),
        )
        .unwrap();
        core.dispatch(
            "grant",
            json!({
                "ritual": "legacy-op-ritual",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root}
            }),
        )
        .unwrap();
        core.dispatch("operator_new", json!({"name": "alice", "template": "agent_runner"}))
            .unwrap();

        let started = {
            let _actor = audit::ActorGuard::enter("operator:alice(agent_runner)".into());
            let _op = PrincipalGuard::enter(PrincipalId::Operator("alice".into()));
            core.dispatch("invoke", json!({"target": "legacy-op-ritual"}))
                .unwrap()
        };
        let sid = started["summon"].as_str().unwrap().to_string();
        core.dispatch("wait", json!({"summon": sid, "timeout_ms": 10_000}))
            .unwrap();
        let pets = core.dispatch("petitions", json!({"status": "pending"})).unwrap();
        let pet_id = pets[0]["id"].as_str().unwrap().to_string();

        // Roll schema back to pre-16 with a legacy `operator:alice(agent_runner)`
        // caller string in `summons.familiar`.
        drop(core);
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute("DELETE FROM epitaphs", []).unwrap();
        db.execute(
            "UPDATE summons SET familiar='operator:alice(agent_runner)' WHERE id=?1",
            params![sid],
        )
        .unwrap();
        for (table, col) in [
            ("summons", "principal_id"),
            ("summons", "on_behalf"),
            ("petitions", "principal_id"),
            ("petitions", "on_behalf"),
            ("jobs", "creator"),
            ("rites", "starter"),
            ("pacts", "agreed_by"),
        ] {
            db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {col};"))
                .unwrap();
        }
        db.pragma_update(None, "user_version", 15i64).unwrap();
        (sid, pet_id)
    };

    let core = Core::open(p).unwrap();
    {
        let db = core.db.lock().unwrap();
        let sum_pid: Option<String> = db
            .query_row("SELECT principal_id FROM summons WHERE id=?1", params![sid], |r| r.get(0))
            .unwrap();
        let pet_pid: Option<String> = db
            .query_row("SELECT principal_id FROM petitions WHERE id=?1", params![pet_id], |r| r.get(0))
            .unwrap();
        assert_eq!(sum_pid.as_deref(), Some("operator:alice"));
        assert_eq!(pet_pid.as_deref(), Some("operator:alice"));
    }

    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    let decided = core
        .dispatch(
            "petition_decide",
            json!({"ids": [&pet_id], "permit": true, "unbound": true}),
        )
        .unwrap();
    assert_eq!(
        decided["decided"][0]["status"], "applied",
        "normalized legacy operator row must authorize and apply: {decided}"
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("legacy.txt")).unwrap(),
        "legacy-ok"
    );
}

#[test]
fn acceptance_ritual_runs_as_asked_by_familiar_and_refuses_unbound_or_null() {
    // I3: `run_acceptance` refuses when no principal is bound (check answers
    // no), `maybe_accept` refuses NULL `asked_by`, and when `asked_by` is a
    // familiar, the acceptance ritual runs as that familiar.
    let h = Home::new("");
    let acc_json = json!({
        "ritual": "check-delivery",
        "inputs": {"delivery": {"type": "object"}},
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "ok",
            "operation": "data.merge",
            "arguments": {"left": {"accept": true}, "right": {"reason": "looks good"}}
        }],
        "return": {"accept": true, "reason": "looks good"}
    });
    h.inscribe_def(acc_json.clone(), false);
    let acc_source = serde_json::to_string(&acc_json).unwrap();
    let acc_def = crate::ritual::parse_file(&acc_source).unwrap();
    let acc_hash = crate::ritual::content_hash(&acc_def);

    let fam_key = keys::generate();
    h.call(
        "familiar_add",
        json!({"name": "acc-fam", "key": fam_key.public().text()}),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "acc-fam", "rituals": ["check-delivery"]}),
    )
    .unwrap();

    let callee_key = keys::generate();
    let terms = crate::pact::Terms {
        pact: "p-accept".into(),
        revises: None,
        caller: h.core.key.public().text(),
        callee: callee_key.public().text(),
        witnesses: vec![],
        ritual: crate::pact::Pinned {
            name: "remote-work".into(),
            hash: "0".repeat(64),
        },
        inputs: vec![],
        fixed: serde_json::Map::new(),
        held_by_caller: vec![],
        ceilings: Ceilings {
            per_call: Mana::default(),
            total: Totals::default(),
            deadline: "1h".into(),
        },
        expires: "2099-01-01".into(),
        checks: crate::pact::Checks {
            schema: false,
            ritual: Some(crate::pact::AcceptRitual {
                name: "check-delivery".into(),
                source: acc_source,
                hash: acc_hash,
            }),
        },
        accept: crate::pact::AcceptMode::Owner,
    };
    let pact_id = crate::pact::pact_id(&terms);

    // 1. `run_acceptance` with no bound principal must refuse (and
    //    `acceptance_checks` must answer `accept: false`).
    {
        let _clear = PrincipalGuard::clear();
        assert_eq!(current_principal(), None);
        let err = h
            .core
            .run_acceptance(&terms, &json!({"ok": true}))
            .expect_err("run_acceptance without a bound principal must refuse");
        assert!(!err.is_empty());
        let checks = h.core.acceptance_checks(&terms, None, &json!({"ok": true}));
        assert_eq!(checks["accept"], false, "unbound check must answer no: {checks}");
    }

    // Seed caller-side pact row and a Deliver entry for call 1 & call 2.
    let e_offer = crate::pact::seal_entry(
        &h.core.key,
        &pact_id,
        1,
        crate::epitaph::ZEROS,
        crate::pact::Kind::Offer,
        None,
        now_ms(),
        serde_json::to_value(&terms).unwrap(),
    );
    let e_deliv1 = crate::pact::seal_entry(
        &callee_key,
        &pact_id,
        2,
        &e_offer.hash,
        crate::pact::Kind::Deliver,
        Some(1),
        now_ms(),
        json!({"outcome": "returned", "result": {"ok": true}}),
    );
    let e_deliv2 = crate::pact::seal_entry(
        &callee_key,
        &pact_id,
        3,
        &e_deliv1.hash,
        crate::pact::Kind::Deliver,
        Some(2),
        now_ms(),
        json!({"outcome": "returned", "result": {"ok": true}}),
    );
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created)
             VALUES (?1, 'p-accept', 'peer-1', 'caller', ?2, 'agreed', ?3)",
            params![pact_id, serde_json::to_string(&terms).unwrap(), now_ms()],
        )
        .unwrap();
        for (n, s, by) in [
            (1i64, &e_offer, h.core.key.public().id()),
            (2i64, &e_deliv1, callee_key.public().id()),
            (3i64, &e_deliv2, callee_key.public().id()),
        ] {
            db.execute(
                "INSERT INTO pact_entries (pact, n, bytes, sig, hash, by)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![pact_id, n, s.bytes, s.sig, s.hash, by],
            )
            .unwrap();
        }
        // Call 1 has asked_by = NULL (must be refused).
        db.execute(
            "INSERT INTO pact_calls (pact, call, state, asked_by, deadline)
             VALUES (?1, 1, 'delivered', NULL, ?2)",
            params![pact_id, now_ms() + 60_000],
        )
        .unwrap();
        // Call 2 has asked_by = 'familiar:acc-fam' (must run as Familiar("acc-fam")).
        db.execute(
            "INSERT INTO pact_calls (pact, call, state, asked_by, deadline)
             VALUES (?1, 2, 'delivered', 'familiar:acc-fam', ?2)",
            params![pact_id, now_ms() + 60_000],
        )
        .unwrap();
    }

    // 2. `maybe_accept` with NULL `asked_by` must refuse.
    let null_err = h
        .core
        .maybe_accept(&pact_id, 1)
        .expect_err("maybe_accept must refuse NULL asked_by");
    assert_eq!(null_err.code, "not_authorized", "{null_err:?}");

    // 3. `maybe_accept` with `asked_by = familiar:acc-fam` runs the acceptance
    //    ritual as `Familiar("acc-fam")`.
    {
        let _clear = PrincipalGuard::clear();
        h.core
            .maybe_accept(&pact_id, 2)
            .expect("maybe_accept for familiar:acc-fam should succeed");
    }
    let acc_principal: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id FROM summons WHERE ritual='check-delivery' ORDER BY started DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("acceptance summon should be recorded");
    assert_eq!(
        acc_principal.as_deref(),
        Some("familiar:acc-fam"),
        "acceptance ritual must run as asked_by familiar"
    );
}

// ---------------------------------------------------------------------------
// Task 6: One save path, call-tree check at run start, Act::Grant, ReadPath
// ---------------------------------------------------------------------------

#[test]
fn every_save_path_checks_the_name() {
    let h = Home::new("");
    let root = crate::keys::generate();
    let op_denied_key = crate::keys::generate();
    let op_allowed_key = crate::keys::generate();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let all_save_rpcs = vec![
        "inscribe".into(),
        "session_inscribe".into(),
        "proposal_accept".into(),
        "reliquary_inscribe".into(),
        "reliquary_import".into(),
        "propose_ritual".into(),
    ];
    let admit = |name: &str, key: &crate::keys::Keypair, rituals: Vec<String>| {
        let charter = make_charter(
            &root,
            &root,
            name,
            Kind::Summoner,
            key,
            Custody::Device,
            "root",
            None,
            Scope {
                rituals,
                grants: vec![],
                rpc: all_save_rpcs.clone(),
            },
            1,
        );
        h.call("org_admit", json!({"charter": charter})).unwrap();
    };
    let admin_key = crate::keys::generate();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    admit("op-denied", &op_denied_key, vec!["allowed-only".into()]);
    admit("op-allowed", &op_allowed_key, vec!["target-*".into()]);
    h.call("org_activate", json!({})).unwrap();

    let denied = PrincipalId::Operator("op-denied".into());
    let allowed = PrincipalId::Operator("op-allowed".into());

    let make_def = |name: &str| -> crate::ritual::Ritual {
        let mut d: crate::ritual::Ritual = serde_json::from_value(json!({
            "language_version": 1,
            "ritual": name,
            "reagents": {"data": {"select": ["merge"]}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }))
        .unwrap();
        crate::ritual::prepare(&mut d, std::path::Path::new("."), &h.core.resolver()).unwrap();
        d
    };

    // 1. SaveSource::Inscribe (authorize called exactly once per call)
    let def_ins = make_def("target-inscribe");
    let eff_ins = crate::ritual::validate_with_cfg(
        &def_ins,
        &h.core.resolver(),
        &h.core.cfg,
        h.core.cfg.max_depth(),
    )
    .unwrap();
    reset_authorize_calls();
    assert_eq!(
        h.core
            .save_ritual_as(
                &denied,
                super::inscribe::SaveSource::Inscribe {
                    def: &def_ins,
                    replace: false,
                    effects: &eff_ins,
                    source_path: None,
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(authorize_calls(), 1);
    reset_authorize_calls();
    h.core
        .save_ritual_as(
            &allowed,
            super::inscribe::SaveSource::Inscribe {
                def: &def_ins,
                replace: false,
                effects: &eff_ins,
                source_path: None,
            },
        )
        .unwrap();
    assert_eq!(authorize_calls(), 1);

    // 2. SaveSource::Session (authorize called exactly once per call)
    let def_sess = make_def("target-session");
    let eff_sess = crate::ritual::validate_with_cfg(
        &def_sess,
        &h.core.resolver(),
        &h.core.cfg,
        h.core.cfg.max_depth(),
    )
    .unwrap();
    reset_authorize_calls();
    assert_eq!(
        h.core
            .save_ritual_as(
                &denied,
                super::inscribe::SaveSource::Session {
                    def: &def_sess,
                    replace: false,
                    effects: &eff_sess,
                    session_id: "sess-1",
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(authorize_calls(), 1);
    reset_authorize_calls();
    let sess_res = h
        .core
        .save_ritual_as(
            &allowed,
            super::inscribe::SaveSource::Session {
                def: &def_sess,
                replace: false,
                effects: &eff_sess,
                session_id: "sess-1",
            },
        )
        .unwrap();
    assert_eq!(authorize_calls(), 1);
    assert_eq!(sess_res["session"], "sess-1");

    // 3. SaveSource::Proposal (authorize called exactly once per call)
    let prop = h
        .call(
            "propose_ritual",
            json!({
                "definition": json!({
                    "ritual": "target-proposal",
                    "reagents": {"data": {"select": ["merge"]}},
                    "mana": {"requests": 0, "time": "1m"},
                    "steps": [{
                        "id": "s",
                        "operation": "data.merge",
                        "arguments": {"left": {}, "right": {"ok": true}}
                    }],
                    "return": {"ok": true}
                }).to_string()
            }),
        )
        .unwrap();
    let prop_id = prop["id"].as_str().unwrap();
    reset_authorize_calls();
    assert_eq!(
        h.core
            .save_ritual_as(&denied, super::inscribe::SaveSource::Proposal { id: prop_id })
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(authorize_calls(), 1);
    reset_authorize_calls();
    let prop_ok = h
        .core
        .save_ritual_as(
            &allowed,
            super::inscribe::SaveSource::Proposal { id: prop_id },
        )
        .unwrap();
    assert_eq!(authorize_calls(), 1);
    assert_eq!(prop_ok["status"], "accepted");

    // 4 & 5. SaveSource::ReliquaryInscribe and SaveSource::ReliquaryImport
    let make_pack = |name: &str| {
        let def = make_def(name);
        let hash = crate::ritual::content_hash(&def);
        let manifest = crate::reliquary::PackManifest {
            format: crate::reliquary::PACK_FORMAT_V1,
            name: name.into(),
            version: 1,
            author_key: h.core.key.public().text(),
            created: now_ms(),
            description: "test pack".into(),
            root: crate::reliquary::PackRitual::new(name.into(), 1, hash, def),
            children: vec![],
            evidence: vec![],
            retracted: None,
        };
        crate::reliquary::sign_pack(&h.core.key, manifest)
    };
    let pack_inscribe = make_pack("target-req-inscribe");
    reset_authorize_calls();
    assert_eq!(
        h.core
            .save_ritual_as(
                &denied,
                super::inscribe::SaveSource::ReliquaryInscribe {
                    pack: &pack_inscribe,
                    trusted: &h.core.key.public(),
                    replace: false,
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(authorize_calls(), 1);
    reset_authorize_calls();
    h.core
        .save_ritual_as(
            &allowed,
            super::inscribe::SaveSource::ReliquaryInscribe {
                pack: &pack_inscribe,
                trusted: &h.core.key.public(),
                replace: false,
            },
        )
        .unwrap();
    assert_eq!(authorize_calls(), 1);

    let pack_import = make_pack("target-req-import");
    reset_authorize_calls();
    assert_eq!(
        h.core
            .save_ritual_as(
                &denied,
                super::inscribe::SaveSource::ReliquaryImport {
                    pack: &pack_import,
                    trusted: &h.core.key.public(),
                    replace: false,
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(authorize_calls(), 1);
    reset_authorize_calls();
    h.core
        .save_ritual_as(
            &allowed,
            super::inscribe::SaveSource::ReliquaryImport {
                pack: &pack_import,
                trusted: &h.core.key.public(),
                replace: false,
            },
        )
        .unwrap();
    assert_eq!(authorize_calls(), 1);

    // Proposal `occupied` check uses `pattern_covers` over `principals.scope_json`.
    h.call("familiar_new", json!({"name": "occ-fam"})).unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "familiar:occ-fam",
            "scope": {"rituals": ["occupied-*"], "grants": [], "rpc": []}
        }),
    )
    .unwrap();
    let occ_prop = h
        .call(
            "propose_ritual",
            json!({
                "definition": json!({
                    "ritual": "occupied-one",
                    "reagents": {"data": {"select": ["merge"]}},
                    "mana": {"requests": 0, "time": "1m"},
                    "steps": [{
                        "id": "s",
                        "operation": "data.merge",
                        "arguments": {"left": {}, "right": {"ok": true}}
                    }],
                    "return": {"ok": true}
                }).to_string()
            }),
        )
        .unwrap();
    let occ_id = occ_prop["id"].as_str().unwrap();
    let occ_err = h
        .core
        .save_ritual_as(
            &PrincipalId::Owner,
            super::inscribe::SaveSource::Proposal { id: occ_id },
        )
        .unwrap_err();
    assert_eq!(occ_err.exit, 5, "pattern-covered name must be occupied: {occ_err:?}");
}

#[test]
fn run_checks_whole_call_tree() {
    // Single-owner mode: a familiar allowed `a` but not `a`'s child `b` is
    // refused at run start.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "grand-c",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "child-b",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "call-c",
                "ritual": "grand-c",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "root-a",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "call-b",
                "ritual": "child-b",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    // v2 of child-b no longer calls grand-c, and v2 of root-a pins child-b v2.
    h.inscribe_def(
        json!({
            "ritual": "child-b",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"v": 2}}
            }],
            "return": {"ok": true}
        }),
        true,
    );
    h.inscribe_def(
        json!({
            "ritual": "root-a",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "call-b",
                "ritual": "child-b",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        true,
    );

    h.call("familiar_new", json!({"name": "fam"})).unwrap();
    h.call("familiar_allow", json!({"name": "fam", "rituals": ["root-a"]}))
        .unwrap();

    let spec_v2 = Spec {
        target: "root-a".into(),
        version: Some(2),
        caller: "familiar:fam".into(),
        ..Default::default()
    };
    {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("fam".into()));
        let Err(err) = h.core.resolve(&spec_v2) else {
            panic!("missing child-b must refuse at run start");
        };
        assert_eq!(err.exit, 4, "missing child-b must refuse at run start: {err:?}");
    }

    // Allow child-b (still NOT grand-c): v2 succeeds, v1 still refused for grand-c!
    h.call("familiar_allow", json!({"name": "fam", "rituals": ["child-b"]}))
        .unwrap();
    {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("fam".into()));
        assert!(h.core.resolve(&spec_v2).is_ok(), "v2 only calls child-b, so fam should pass");
        let spec_v1 = Spec {
            target: "root-a".into(),
            version: Some(1),
            caller: "familiar:fam".into(),
            ..Default::default()
        };
        let Err(err) = h.core.resolve(&spec_v1) else {
            panic!("v1 calls grand-c which fam lacks");
        };
        assert_eq!(err.exit, 4, "v1 calls grand-c which fam lacks: {err:?}");
        assert!(err.message.contains("grand-c"), "refusal should name missing child: {err:?}");
    }

    // Active org mode also checks the whole call tree for chartered operators.
    h.call("familiar_revoke", json!({"name": "fam"})).unwrap();
    let root = crate::keys::generate();
    let admin_key = crate::keys::generate();
    let op_key = crate::keys::generate();
    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    let op_c = make_charter(
        &root,
        &root,
        "op-root-only",
        Kind::Summoner,
        &op_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["root-a".into()],
            grants: vec![],
            rpc: vec!["invoke".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": op_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();
    {
        let _g = PrincipalGuard::enter(PrincipalId::Operator("op-root-only".into()));
        let spec_org = Spec {
            target: "root-a".into(),
            version: Some(2),
            ..Default::default()
        };
        let Err(err) = h.core.resolve(&spec_org) else {
            panic!("org operator missing child-b in charter must be refused at run start");
        };
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(
            err.message.contains("child-b"),
            "org refusal must name missing child `child-b`: {err:?}"
        );
    }
}

#[test]
fn chartered_operator_grant_atoms_checked_in_org_mode() {
    let h = Home::new("");
    let root = crate::keys::generate();
    let op_key = crate::keys::generate();

    h.inscribe_def(
        json!({
            "ritual": "r-grant",
            "mana": {"requests": 0, "time": "1m"},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": "/allowed"}},
                {"reagent": "file", "action": "read_text", "on": {"root": "/denied"}}
            ],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let r_hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-grant' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_key = crate::keys::generate();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    let charter = make_charter(
        &root,
        &root,
        "op",
        Kind::Summoner,
        &op_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["r-grant".into()],
            grants: vec![GrantPattern {
                ritual: "r-grant".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: BTreeMap::from([("root".into(), "/allowed".into())]),
                into: BTreeMap::new(),
            }],
            rpc: vec![
                "grant".into(),
                "grant_confirm".into(),
                "revoke".into(),
                "grant_list".into(),
                "petition_decide".into(),
            ],
        },
        1,
    );
    h.call("org_admit", json!({"charter": charter})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    let call_op = |method: &str, params: Value| -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let req = seal_request(&op_key, &h.core.key.public().id(), method, &params, now_ms(), &nonce);
        let reply = h.core.handle_signed(&req);
        open_reply(&reply, &h.core.key.public(), &nonce).expect("reply should verify")
    };

    // 1. grant: denied atom refused, allowed atom succeeds.
    assert_eq!(
        call_op(
            "grant",
            json!({
                "ritual": "r-grant",
                "scopes": [{"reagent": "file", "select": ["read_text"]}],
                "on": {"root": "/denied"}
            }),
        )
        .unwrap_err()
        .exit,
        4
    );
    call_op(
        "grant",
        json!({
            "ritual": "r-grant",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/allowed"}
        }),
    )
    .unwrap();

    // Owner grants /denied too so we can test grant_list, revoke, grant_confirm.
    h.call(
        "grant",
        json!({
            "ritual": "r-grant",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/denied"}
        }),
    )
    .unwrap();

    // 2. grant_list filters out /denied row, keeps /allowed row.
    let listed = call_op("grant_list", json!({"ritual": "r-grant"})).unwrap();
    let rows = listed["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "expected only /allowed grant row: {listed}");
    assert_eq!(rows[0]["on"]["root"], "/allowed", "{listed}");

    // 3. revoke: /denied refused, /allowed succeeds.
    assert_eq!(
        call_op(
            "revoke",
            json!({
                "ritual": "r-grant",
                "scopes": [{"reagent": "file", "select": ["read_text"]}],
                "on": {"root": "/denied"}
            }),
        )
        .unwrap_err()
        .exit,
        4
    );
    call_op(
        "revoke",
        json!({
            "ritual": "r-grant",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/allowed"}
        }),
    )
    .unwrap();

    // 4. authority.grant permit: /denied refused (petition stays pending), /allowed succeeds.
    let insert_auth_pet = |root_dir: &str| -> String {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        h.core
            .propose(
                "",
                "r-grant",
                "authority",
                "authority.grant",
                "grant",
                &json!({
                    "reagent": "file",
                    "action": "read_text",
                    "on": {"root": root_dir},
                    "into": {},
                    "ritual_hash": r_hash,
                }),
                None,
                &[],
                &json!({"reason": "missing authority"}),
                &[],
                None,
                false,
                None,
                None,
                &[],
            )
            .unwrap()
    };
    let pid_denied = insert_auth_pet("/denied");
    let pid_allowed = insert_auth_pet("/allowed");

    let denied_dec = call_op(
        "petition_decide",
        json!({"ids": [&pid_denied], "permit": true}),
    );
    assert_eq!(
        denied_dec.unwrap_err().exit,
        4,
        "authority.grant permit outside charter must be refused"
    );
    let still_pending: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT status FROM petitions WHERE id=?1",
            params![&pid_denied],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(still_pending, "pending");

    let allowed_dec = call_op(
        "petition_decide",
        json!({"ids": [&pid_allowed], "permit": true}),
    )
    .unwrap();
    assert_eq!(allowed_dec["decided"][0]["status"], "applied");

    // 5. grant_confirm: update r-grant to v2 so /denied and /allowed are suspended.
    h.inscribe_def(
        json!({
            "ritual": "r-grant",
            "mana": {"requests": 0, "time": "1m"},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": "/allowed"}},
                {"reagent": "file", "action": "read_text", "on": {"root": "/denied"}}
            ],
            "steps": [{
                "id": "s2",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        true,
    );
    let v2_hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-grant' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        call_op(
            "grant_confirm",
            json!({"ritual": "r-grant", "expected_hash": v2_hash}),
        )
        .unwrap_err()
        .exit,
        4,
        "grant_confirm with suspended /denied atom must be refused"
    );

    // 5b. grant_confirm allow case: revoke /denied as owner so only /allowed is suspended,
    // then `op` can confirm it.
    h.call(
        "revoke",
        json!({
            "ritual": "r-grant",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": "/denied"}
        }),
    )
    .unwrap();
    let confirmed = call_op(
        "grant_confirm",
        json!({"ritual": "r-grant", "expected_hash": v2_hash}),
    )
    .expect("grant_confirm with only covered /allowed atom must succeed");
    assert_eq!(confirmed["approved"], true, "{confirmed}");
}

#[test]
fn operator_inscribe_file_refused() {
    let h = Home::new("");
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "alice", "template": "admin", "key": op_key.public().text()}),
    )
    .unwrap();

    let ritual_file = h.root.join("host-ritual.yaml");
    std::fs::write(
        &ritual_file,
        "ritual: host-r\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {ok: true}}\nreturn:\n  ok: true\n",
    )
    .unwrap();

    let call_op = |method: &str, params: Value| -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let req = seal_request(&op_key, &h.core.key.public().id(), method, &params, now_ms(), &nonce);
        let reply = h.core.handle_signed(&req);
        open_reply(&reply, &h.core.key.public(), &nonce).expect("reply should verify")
    };

    // Operator is refused `inscribe` from a host file path (N15).
    assert_eq!(
        call_op("inscribe", json!({"path": ritual_file.to_str().unwrap()}))
            .unwrap_err()
            .exit,
        4
    );

    // Owner is allowed `inscribe` from a host file path.
    h.call("inscribe", json!({"path": ritual_file.to_str().unwrap()}))
        .unwrap();

    let rite_file = h.root.join("host.rite.yaml");
    std::fs::write(
        &rite_file,
        "rite: host-rite\nstages:\n  - id: st1\n    ritual: host-r\n",
    )
    .unwrap();

    // Operator is refused `rite_start` from a host file path (N15).
    assert_eq!(
        call_op("rite_start", json!({"file": rite_file.to_str().unwrap()}))
            .unwrap_err()
            .exit,
        4
    );

    // Owner is allowed `rite_start` from a host file path.
    let started = h
        .call("rite_start", json!({"file": rite_file.to_str().unwrap()}))
        .unwrap();
    assert!(started["id"].is_string(), "{started}");
}

#[test]
fn grant_authorize_receives_effective_atoms() {
    let h = Home::new("");
    let sec_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "sec", "template": "security_admin", "key": sec_key.public().text()}),
    )
    .unwrap();
    h.inscribe_def(
        json!({
            "ritual": "r-eff",
            "mana": {"requests": 0, "time": "1m"},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": "/work"}}],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );

    // Owner grants file.write_text with hold: Never and open_targets: true.
    h.call(
        "grant",
        json!({
            "ritual": "r-eff",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": "/work"},
            "hold": "never",
            "open_targets": true
        }),
    )
    .unwrap();

    let call_sec = |method: &str, params: Value| -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let req = seal_request(&sec_key, &h.core.key.public().id(), method, &params, now_ms(), &nonce);
        let reply = h.core.handle_signed(&req);
        open_reply(&reply, &h.core.key.public(), &nonce).expect("reply should verify")
    };

    // Operator re-grants with omitted hold & open_targets: handler defaults them
    // to the existing effective values (Never, true), so authorize(Act::Grant)
    // receives the effective atom (Never, true), NOT raw (Always, false).
    super::principal::reset_captured_grant_atoms();
    call_sec(
        "grant",
        json!({
            "ritual": "r-eff",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": "/work"}
        }),
    )
    .expect("re-grant with defaulted effective atom must be allowed");
    let captured = super::principal::captured_grant_atoms();
    assert_eq!(captured.len(), 1, "expected 1 Act::Grant call on grant RPC: {captured:?}");
    assert_eq!(captured[0].len(), 1);
    assert_eq!(captured[0][0].hold, crate::ritual::Floor::Never);
    assert!(captured[0][0].open_targets);

    // Same effective-atom check on the `authority.grant` petition permit path:
    let rev_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "rev", "template": "reviewer", "key": rev_key.public().text()}),
    )
    .unwrap();
    let r_hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-eff' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let auth_pid = {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        h.core
            .propose(
                "",
                "r-eff",
                "authority",
                "authority.grant",
                "grant",
                &json!({
                    "reagent": "file",
                    "action": "write_text",
                    "on": {"root": "/work"},
                    "into": {},
                    "ritual_hash": r_hash,
                }),
                None,
                &[],
                &json!({"reason": "re-grant"}),
                &[],
                None,
                false,
                None,
                None,
                &[],
            )
            .unwrap()
    };
    super::principal::reset_captured_grant_atoms();
    let nonce = new_nonce();
    let pet_req = seal_request(
        &rev_key,
        &h.core.key.public().id(),
        "petition_decide",
        &json!({"ids": [&auth_pid], "permit": true}),
        now_ms(),
        &nonce,
    );
    let pet_reply = h.core.handle_signed(&pet_req);
    let pet_dec = open_reply(&pet_reply, &h.core.key.public(), &nonce)
        .expect("reply should verify")
        .expect("reviewer permitting authority.grant on existing (Never, open) scope should succeed");
    assert_eq!(pet_dec["decided"][0]["status"], "applied", "{pet_dec}");
    let pet_captured = super::principal::captured_grant_atoms();
    assert_eq!(
        pet_captured.len(),
        2,
        "expected both petition pre-check and grant handler to call authorize(Act::Grant): {pet_captured:?}"
    );
    for (i, atoms) in pet_captured.iter().enumerate() {
        assert_eq!(atoms.len(), 1, "call {i}: expected 1 atom: {atoms:?}");
        assert_eq!(
            atoms[0].hold,
            crate::ritual::Floor::Never,
            "call {i} must receive effective hold=Never, not raw Always"
        );
        assert!(
            atoms[0].open_targets,
            "call {i} must receive effective open_targets=true, not raw false"
        );
    }

    // Operator granting a NEW write scope with omitted hold defaults to Floor::Always -> allowed.
    let granted = call_sec(
        "grant",
        json!({
            "ritual": "r-eff",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": "/work2"}
        }),
    )
    .unwrap();
    assert_eq!(granted["granted"][0]["hold"], "always");

    // Operator explicitly lowering floor on a new write scope (hold: never) -> refused by authorize.
    assert_eq!(
        call_sec(
            "grant",
            json!({
                "ritual": "r-eff",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": "/work3"},
                "hold": "never"
            }),
        )
        .unwrap_err()
        .exit,
        4
    );
}

#[test]
fn authorize_agent_op_delegates_to_shared_op_check() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let need = file_read_grant("/work");
    let pure_need = data_pure_grant();
    let grants = vec![need.clone()];
    let audit = super::principal::OpAuditCtx {
        summon: "s-agent",
        ritual: "r-ok",
        step: "s1",
        petition: None,
        emit_event: false,
    };

    super::principal::reset_authorize_calls();
    assert!(h
        .core
        .authorize(
            &PrincipalId::Agent,
            &Act::Op {
                ritual: "r-ok",
                need: &need,
                effect: "read",
            },
        )
        .is_ok());
    assert!(h
        .core
        .authorize(
            &PrincipalId::Agent,
            &Act::Op {
                ritual: "r-ok",
                need: &pure_need,
                effect: "pure",
            },
        )
        .is_ok());
    assert_eq!(super::principal::authorize_calls(), 2);

    let allowed = h
        .core
        .authorize_op_grants(
            &PrincipalId::Agent,
            None,
            "r-ok",
            "file.read_text",
            "file",
            "read_text",
            "read",
            &grants,
            &audit,
        )
        .expect("agent op should pass shared op check");
    assert_eq!(allowed.len(), 1);

    // Refusal cases: Agent still refuses privileged acts (Save, Grant, ReadPath, Pact).
    assert_eq!(
        h.core
            .authorize(&PrincipalId::Agent, &Act::Save { ritual: "r-ok" })
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(
        h.core
            .authorize(
                &PrincipalId::Agent,
                &Act::Grant {
                    ritual: "r-ok",
                    atoms: &grants,
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(
        h.core
            .authorize(
                &PrincipalId::Agent,
                &Act::ReadPath {
                    path: std::path::Path::new("/etc/hosts"),
                },
            )
            .unwrap_err()
            .exit,
        4
    );
    assert_eq!(
        h.core
            .authorize(&PrincipalId::Agent, &Act::Pact { name: "p-ok" })
            .unwrap_err()
            .exit,
        4
    );
}

#[test]
fn org_authority_grant_permit_requires_grant_rpc() {
    // Fix 1 I1: in Active org mode, permitting an `authority.grant` petition
    // requires OrgPerm::Rpc("grant") in addition to `petition_decide` and
    // covering grant patterns.
    let h = Home::new("");
    let root = crate::keys::generate();
    let admin_key = crate::keys::generate();
    let decider_key = crate::keys::generate();

    h.inscribe_def(
        json!({
            "ritual": "r-auth",
            "mana": {"requests": 0, "time": "1m"},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": "/allowed"}}],
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let r_hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM rituals WHERE name='r-auth' ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    h.call("org_init", json!({"root_key": root.public().text()}))
        .unwrap();
    let admin_c = make_charter(
        &root,
        &root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        crate::scope::template("admin").unwrap(),
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();
    // Charter has `petition_decide` and covering grant patterns, but NO `grant` rpc.
    let decider_c = make_charter(
        &root,
        &root,
        "no-grant-rpc",
        Kind::Summoner,
        &decider_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["r-auth".into()],
            grants: vec![GrantPattern {
                ritual: "r-auth".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: BTreeMap::from([("root".into(), "/allowed".into())]),
                into: BTreeMap::new(),
            }],
            rpc: vec!["petition_decide".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": decider_c})).unwrap();
    h.call("org_activate", json!({})).unwrap();

    let pid = {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        h.core
            .propose(
                "",
                "r-auth",
                "authority",
                "authority.grant",
                "grant",
                &json!({
                    "reagent": "file",
                    "action": "read_text",
                    "on": {"root": "/allowed"},
                    "into": {},
                    "ritual_hash": r_hash,
                }),
                None,
                &[],
                &json!({"reason": "missing authority"}),
                &[],
                None,
                false,
                None,
                None,
                &[],
            )
            .unwrap()
    };

    let nonce = new_nonce();
    let req = seal_request(
        &decider_key,
        &h.core.key.public().id(),
        "petition_decide",
        &json!({"ids": [&pid], "permit": true}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&req);
    let err = open_reply(&reply, &h.core.key.public(), &nonce)
        .expect("reply should verify")
        .expect_err("charter without rpc `grant` must be refused on authority.grant permit");
    assert_eq!(err.exit, 4, "{err:?}");
    let status: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT status FROM petitions WHERE id=?1",
            params![&pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "pending", "refused permit must leave petition pending");
}

#[test]
fn migration_16_adds_pinned_children_to_single_owner_familiars_and_refuses_new_missing_child() {
    // Fix 1 I4 (Settled #7 migration):
    // (a) Pre-16 DB with a familiar allowed only `root-a` (which pins `child-b` -> `grand-c`)
    //     gets the pinned children added during migration 16, logged, and keeps running.
    // (b) A familiar created after upgrade with only `root-a` is refused at run start
    //     naming the missing child.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "grand-c",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "child-b",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "call-c",
                "ritual": "grand-c",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "root-a",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "call-b",
                "ritual": "child-b",
                "arguments": {}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("familiar_new", json!({"name": "legacy-fam"})).unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "legacy-fam", "rituals": ["root-a"]}),
    )
    .unwrap();

    // Simulate a pre-16 DB (recreate legacy `familiars` row, drop v16/v17 schema,
    // and roll back user_version to 15), then restart Home to trigger migration 16 -> 17.
    {
        let db = h.core.db.lock().unwrap();
        let legacy_row = super::principal::principal_row_in(&db, "familiar:legacy-fam")
            .unwrap()
            .unwrap();
        db.execute_batch(
            "DROP TABLE IF EXISTS principals;
             CREATE TABLE familiars (
               name TEXT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL,
               key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL, revoked INTEGER,
               allowed TEXT NOT NULL DEFAULT '[]', expires_at INTEGER, owner TEXT
             );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO familiars (name, kind, key, key_id, created, allowed)
             VALUES ('legacy-fam', 'local', ?1, ?2, ?3, '[\"root-a\"]')",
            params![
                legacy_row.key.unwrap(),
                legacy_row.key_id.unwrap(),
                legacy_row.created
            ],
        )
        .unwrap();
        for (table, col) in [
            ("summons", "principal_id"),
            ("summons", "on_behalf"),
            ("petitions", "principal_id"),
            ("petitions", "on_behalf"),
            ("jobs", "creator"),
            ("rites", "starter"),
            ("pacts", "agreed_by"),
        ] {
            let has_col: bool = db
                .query_row(
                    &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name=?1"),
                    params![col],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
                > 0;
            if has_col {
                db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {col};"))
                    .unwrap();
            }
        }
        db.pragma_update(None, "user_version", 15i64).unwrap();
    }
    let h = h.restart();
    let core = &h.core;
    let log = super::last_migration_16_log().expect("migration 16 should log added child rituals");
    assert!(log.contains("legacy-fam"), "log should name familiar: {log}");
    assert!(log.contains("child-b"), "log should name child-b: {log}");
    assert!(log.contains("grand-c"), "log should name grand-c: {log}");

    // (a) Migrated familiar still resolves `root-a` after upgrade.
    let spec = Spec {
        target: "root-a".into(),
        caller: "familiar:legacy-fam".into(),
        ..Default::default()
    };
    {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("legacy-fam".into()));
        assert!(
            core.resolve(&spec).is_ok(),
            "migrated familiar should still resolve root-a"
        );
    }

    // (b) Familiar created after upgrade listing only `root-a` is refused, naming `child-b`.
    {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        core.dispatch("familiar_new", json!({"name": "new-fam"})).unwrap();
        core.dispatch(
            "familiar_allow",
            json!({"name": "new-fam", "rituals": ["root-a"]}),
        )
        .unwrap();
    }
    {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("new-fam".into()));
        let new_spec = Spec {
            target: "root-a".into(),
            caller: "familiar:new-fam".into(),
            ..Default::default()
        };
        let Err(err) = core.resolve(&new_spec) else {
            panic!("new familiar missing child-b must be refused at run start");
        };
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(
            err.message.contains("child-b"),
            "refusal must name missing child `child-b`: {err:?}"
        );
    }
}

#[test]
fn stored_grant_ops_do_not_apply_floor_lowering_to_inconsistent_legacy_holds() {
    // Fix 1 Minor 3 (promoted): revoke, ritual_remove, and grant_list must not
    // apply `atom_lowers_or_opens` to stored rows, even with inconsistent legacy
    // holds across hashes.
    let h = Home::new("");
    let sec_key = crate::keys::generate();
    let aud_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "sec", "template": "security_admin", "key": sec_key.public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "aud", "template": "auditor", "key": aud_key.public().text()}),
    )
    .unwrap();

    h.inscribe_def(
        json!({
            "ritual": "r-legacy",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s1",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"v": 1}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "r-legacy",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s2",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"v": 2}}
            }],
            "return": {"ok": true}
        }),
        true,
    );
    let (h1, h2): (String, String) = {
        let db = h.core.db.lock().unwrap();
        let h1 = db
            .query_row(
                "SELECT hash FROM rituals WHERE name='r-legacy' AND version=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let h2 = db
            .query_row(
                "SELECT hash FROM rituals WHERE name='r-legacy' AND version=2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (h1, h2)
    };

    // Insert inconsistent legacy holds for the same scope across v1 (Never) and v2 (Always).
    let g_never = Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: BTreeMap::from([("root".into(), "/work".into())]),
        into: BTreeMap::new(),
        hold: crate::ritual::Floor::Never,
        open_targets: false,
    };
    let g_always = Grant {
        hold: crate::ritual::Floor::Always,
        ..g_never.clone()
    };
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-legacy', ?1, 1, ?2)",
            params![serde_json::to_string(&g_never).unwrap(), h1],
        )
        .unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-legacy', ?1, 2, ?2)",
            params![serde_json::to_string(&g_always).unwrap(), h2],
        )
        .unwrap();
    }

    let signed = |key: &crate::keys::Keypair, method: &str, params: Value| -> Result<Value, RpcErr> {
        let nonce = new_nonce();
        let req = seal_request(key, &h.core.key.public().id(), method, &params, now_ms(), &nonce);
        let reply = h.core.handle_signed(&req);
        open_reply(&reply, &h.core.key.public(), &nonce).expect("reply should verify")
    };

    // 1. grant_list as auditor must NOT hide the Never row, and runs through Core::authorize.
    reset_authorize_calls();
    let listed = signed(&aud_key, "grant_list", json!({"ritual": "r-legacy"})).unwrap();
    assert_eq!(
        listed["grants"].as_array().unwrap().len(),
        2,
        "grant_list must not hide inconsistent legacy Never row: {listed}"
    );
    assert!(
        authorize_calls() >= 3,
        "grant_list must route Rpc + ritual + row checks through Core::authorize"
    );

    // 2. ritual_remove of v1 (removing the Never row, leaving v2's Always row)
    //    does not lower the floor and must NOT be refused for security_admin.
    reset_authorize_calls();
    signed(&sec_key, "ritual_remove", json!({"name": "r-legacy", "version": 1}))
        .expect("ritual_remove of legacy Never row must not be falsely blocked by atom_lowers_or_opens");
    assert_eq!(authorize_calls(), 2, "ritual_remove must call Core::authorize for Rpc + GrantStored");

    // 3. Re-insert v1's Never row on a fresh ritual and revoke both rows as security_admin.
    h.inscribe_def(
        json!({
            "ritual": "r-rev",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s1",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"v": 1}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-rev', ?1, 1, 'old-h')",
            params![serde_json::to_string(&g_never).unwrap()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash) VALUES ('r-rev', ?1, 2, 'cur-h')",
            params![serde_json::to_string(&g_always).unwrap()],
        )
        .unwrap();
    }
    signed(
        &sec_key,
        "revoke",
        json!({
            "ritual": "r-rev",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": "/work"}
        }),
    )
    .expect("revoke of inconsistent legacy rows must not be falsely blocked by atom_lowers_or_opens");
}

#[test]
fn call_tree_includes_missing_child_and_fails_closed() {
    // Fix 1 Minor 1: `call_tree` includes a child name even when loading it fails,
    // so run-start authorization fails closed on the missing child name.
    let h = Home::new("");
    let def: crate::ritual::Ritual = serde_json::from_value(json!({
        "language_version": 1,
        "ritual": "orphan-root",
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "call-missing",
            "ritual": "ghost-child",
            "arguments": {}
        }],
        "return": {"ok": true}
    }))
    .unwrap();
    let tree = h.core.call_tree(&def);
    assert!(
        tree.iter().any(|n| n == "ghost-child"),
        "call_tree must include unloaded child name: {tree:?}"
    );
}

#[test]
fn non_owner_principal_recorded_on_rite_stage_summon() {
    // Fix 1 Minor 6: restore coverage that a non-owner principal is recorded
    // on rite stage summons (via `rite_advance` after owner starts the rite).
    let h = Home::new("");
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "rite-adv", "template": "agent_runner", "key": op_key.public().text()}),
    )
    .unwrap();
    h.inscribe_def(
        json!({
            "ritual": "rite-step",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let rite_file = h.root.join("non-owner.rite.yaml");
    std::fs::write(
        &rite_file,
        "rite: non-owner-rite\nstages:\n  - id: s0\n    ritual: rite-step\n    gate:\n      type: owner\n  - id: s1\n    ritual: rite-step\n    after: [s0]\n",
    )
    .unwrap();
    let started = h
        .call("rite_start", json!({"file": rite_file.to_str().unwrap()}))
        .unwrap();
    let rite_id = started["id"].as_str().unwrap();
    let gate_pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    let gate_pid = gate_pets[0]["id"].as_str().unwrap();
    h.call("petition_decide", json!({"ids": [gate_pid], "permit": true}))
        .unwrap();

    let nonce = new_nonce();
    let req = seal_request(
        &op_key,
        &h.core.key.public().id(),
        "rite_advance",
        &json!({"rite": rite_id}),
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&req);
    let advanced = open_reply(&reply, &h.core.key.public(), &nonce)
        .expect("reply should verify")
        .expect("rite_advance by operator should succeed");
    let s1_summon = advanced["stages"][1]["summon"].as_str().unwrap();
    let (recorded, on_behalf): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![s1_summon],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(recorded.as_deref(), Some("operator:rite-adv"));
    assert_eq!(on_behalf.as_deref(), Some("owner"));
}

// ---------------------------------------------------------------------------
// Task 8: Continued work authorizes both principals; reads see only their rows
// ---------------------------------------------------------------------------

fn signed_op_call(
    h: &Home,
    key: &Keypair,
    method: &str,
    params: Value,
) -> Result<Value, crate::rpc::RpcErr> {
    let nonce = new_nonce();
    let req = seal_request(
        key,
        &h.core.key.public().id(),
        method,
        &params,
        now_ms(),
        &nonce,
    );
    let reply = h.core.handle_signed(&req);
    open_reply(&reply, &h.core.key.public(), &nonce).expect("reply should verify")
}

#[test]
fn revive_uses_reviver_and_original() {
    // N12: Operator B revives Operator A's run -> principal_id = B, on_behalf = A.
    // A step allowed for A (file.write_text) but not for B is refused when B revives.
    // Conversely, when A revives B's run, the step allowed for A but not for B is ALSO refused.
    let h = Home::new("");
    let work = h.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("in.txt"), "hello").unwrap();
    let root_s = work.to_str().unwrap().to_string();

    let org_root = crate::keys::generate();
    h.call("org_init", json!({"root_key": org_root.public().text()}))
        .unwrap();

    let admin_key = crate::keys::generate();
    let admin_c = make_charter(
        &org_root,
        &org_root,
        "admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();

    // Operator A (parent) can run `rev-r`, has both file.read_text and file.write_text,
    // and holds `audit_list` so child B can also hold `audit_list` (giving B visibility of A's run).
    let a_key = crate::keys::generate();
    let a_c = make_charter(
        &org_root,
        &org_root,
        "op-a",
        Kind::Summoner,
        &a_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["rev-r".into()],
            grants: vec![
                GrantPattern {
                    ritual: "rev-r".into(),
                    reagent: "file".into(),
                    action: "read_text".into(),
                    on: BTreeMap::from([("root".into(), root_s.clone())]),
                    into: BTreeMap::new(),
                },
                GrantPattern {
                    ritual: "rev-r".into(),
                    reagent: "file".into(),
                    action: "write_text".into(),
                    on: BTreeMap::from([("root".into(), root_s.clone())]),
                    into: BTreeMap::new(),
                },
            ],
            rpc: vec![
                "invoke".into(),
                "revive".into(),
                "recast".into(),
                "get".into(),
                "wait".into(),
                "audit_list".into(),
            ],
        },
        1,
    );
    let a_hash = a_c.hash();
    h.call("org_admit", json!({"charter": a_c})).unwrap();

    // Operator B (child of A) can run `rev-r`, has ONLY file.read_text (NO file.write_text),
    // and holds `audit_list` so B has visibility of A's run when reviving it.
    let b_key = crate::keys::generate();
    let b_c = make_charter(
        &org_root,
        &a_key,
        "op-b",
        Kind::Summoner,
        &b_key,
        Custody::Device,
        "op-a",
        Some(a_hash),
        Scope {
            rituals: vec!["rev-r".into()],
            grants: vec![GrantPattern {
                ritual: "rev-r".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: BTreeMap::from([("root".into(), root_s.clone())]),
                into: BTreeMap::new(),
            }],
            rpc: vec![
                "invoke".into(),
                "revive".into(),
                "recast".into(),
                "get".into(),
                "wait".into(),
                "audit_list".into(),
            ],
        },
        1,
    );
    h.call("org_admit", json!({"charter": b_c})).unwrap();

    h.inscribe_def(
        json!({
            "ritual": "rev-r",
            "mana": {"requests": 0, "time": "1m"},
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": root_s}},
                {"reagent": "file", "action": "write_text", "on": {"root": root_s}}
            ],
            "steps": [
                {
                    "id": "s_read",
                    "operation": "file.read_text",
                    "arguments": {"root": root_s, "path": "in.txt"}
                },
                {
                    "id": "s_write",
                    "operation": "file.write_text",
                    "arguments": {"root": root_s, "path": "out.txt", "text": "${steps.s_read.output.text}"}
                }
            ],
            "return": {"done": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "rev-r",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": root_s}
        }),
    )
    .unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "rev-r",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_s},
            "hold": "never"
        }),
    )
    .unwrap();
    h.call("org_activate", json!({})).unwrap();

    // Create an interrupted run owned by A (ready to be revived).
    let (ver, hash, _) = h.core.load_ritual("rev-r", None).unwrap().unwrap();
    let run_a = "s-revive-a-0000000000000000000001";
    let run_b = "s-revive-b-0000000000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        for (sid, pid) in [(run_a, "operator:op-a"), (run_b, "operator:op-b")] {
            db.execute(
                "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, principal_id)
                 VALUES (?1, 'rev-r', ?2, ?3, '{}', 'ended', 'interrupted', 1, 2, '{}', ?4)",
                params![sid, ver, hash, pid],
            )
            .unwrap();
        }
    }

    // 1. Operator B revives A's run: principal_id = op-b, on_behalf = op-a; write step refused because B lacks it.
    let rev_b = signed_op_call(&h, &b_key, "revive", json!({"summon": run_a})).unwrap();
    let rev_b_id = rev_b["summon"].as_str().unwrap().to_string();
    let fin_b = signed_op_call(&h, &b_key, "wait", json!({"summon": rev_b_id, "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(fin_b["outcome"], "failed", "B reviving A's run must fail on step B lacks: {fin_b}");
    assert!(!work.join("out.txt").exists(), "write must not have executed");
    let (p_id, ob): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![rev_b_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(p_id.as_deref(), Some("operator:op-b"));
    assert_eq!(ob.as_deref(), Some("operator:op-a"));

    // 2. Operator A revives B's run: principal_id = op-a, on_behalf = op-b; write step ALSO refused because B lacks it!
    let rev_a = signed_op_call(&h, &a_key, "revive", json!({"summon": run_b})).unwrap();
    let rev_a_id = rev_a["summon"].as_str().unwrap().to_string();
    let fin_a = signed_op_call(&h, &a_key, "wait", json!({"summon": rev_a_id, "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(fin_a["outcome"], "failed", "A reviving B's run must fail on step B lacks: {fin_a}");
    assert!(!work.join("out.txt").exists(), "write must not have executed");

    // 3. Same for recast: A recasting B's run from s_write must also fail because on_behalf = op-b.
    let rec_a = signed_op_call(
        &h,
        &a_key,
        "recast",
        json!({"summon": run_b, "from_step": "s_read"}),
    )
    .unwrap();
    let rec_a_id = rec_a["summon"].as_str().unwrap().to_string();
    let fin_rec = signed_op_call(&h, &a_key, "wait", json!({"summon": rec_a_id, "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(fin_rec["outcome"], "failed", "A recasting B's run must fail on step B lacks: {fin_rec}");
    assert!(!work.join("out.txt").exists());
}

#[test]
fn revive_refused_when_original_revoked() {
    // N11: Reviving or recasting a run whose original principal is now revoked
    // is refused AT the act of reviving/recasting (even by owner or another live operator).
    let h = Home::new("");
    let a_key = crate::keys::generate();
    let b_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({"name": "rev-orig", "template": "agent_runner", "key": a_key.public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "rev-next", "template": "agent_runner", "key": b_key.public().text()}),
    )
    .unwrap();
    h.inscribe_def(
        json!({
            "ritual": "rev-pure",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s1",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let (ver, hash, _) = h.core.load_ritual("rev-pure", None).unwrap().unwrap();
    let run_a = "s-revoked-orig-00000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, principal_id)
             VALUES (?1, 'rev-pure', ?2, ?3, '{}', 'ended', 'interrupted', 1, 2, '{}', 'operator:rev-orig')",
            params![run_a, ver, hash],
        )
        .unwrap();
    }

    // Revoke the original operator.
    h.call("operator_revoke", json!({"name": "rev-orig"}))
        .unwrap();

    // Operator B trying to revive A's run must be refused immediately.
    let err_b = signed_op_call(&h, &b_key, "revive", json!({"summon": run_a})).unwrap_err();
    assert_eq!(err_b.code, "not_authorized", "revive by B when original revoked: {err_b:?}");

    // Even Owner trying to revive A's run must be refused immediately.
    let err_owner = h.call("revive", json!({"summon": run_a})).unwrap_err();
    assert_eq!(err_owner.code, "not_authorized", "revive by Owner when original revoked: {err_owner:?}");

    // Same for recast.
    let err_recast = h
        .call("recast", json!({"summon": run_a, "from_step": "s1"}))
        .unwrap_err();
    assert_eq!(err_recast.code, "not_authorized", "recast when original revoked: {err_recast:?}");
}

#[test]
fn job_and_rite_stage_check_creator_and_starter() {
    // Work continued by someone else (job_work, rite_advance) records
    // principal_id = worker/advancer and on_behalf = jobs.creator / rites.starter,
    // and refuses acts the creator or starter cannot do (both at runtime and at start).
    let h = Home::new("");
    let work = h.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("a.txt"), "secret").unwrap();
    let root_s = work.to_str().unwrap().to_string();

    let org_root = crate::keys::generate();
    h.call("org_init", json!({"root_key": org_root.public().text()}))
        .unwrap();

    let admin_key = crate::keys::generate();
    let admin_c = make_charter(
        &org_root,
        &org_root,
        "admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": admin_c})).unwrap();

    // `creator` can run `cont-r` (has ritual) and call `job_create`, but has NO file.read_text grant.
    let creator_key = crate::keys::generate();
    let creator_c = make_charter(
        &org_root,
        &org_root,
        "creator",
        Kind::Summoner,
        &creator_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["cont-r".into()],
            grants: vec![],
            rpc: vec!["job_create".into(), "get".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": creator_c})).unwrap();

    // `worker` has full rights on `cont-r` (including file.read_text) + `job_work` + `rite_advance`.
    let worker_key = crate::keys::generate();
    let worker_c = make_charter(
        &org_root,
        &org_root,
        "worker",
        Kind::Summoner,
        &worker_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["cont-r".into()],
            grants: vec![GrantPattern {
                ritual: "cont-r".into(),
                reagent: "file".into(),
                action: "read_text".into(),
                on: BTreeMap::from([("root".into(), root_s.clone())]),
                into: BTreeMap::new(),
            }],
            rpc: vec![
                "job_work".into(),
                "rite_advance".into(),
                "audit_list".into(),
                "invoke".into(),
                "get".into(),
                "wait".into(),
            ],
        },
        1,
    );
    h.call("org_admit", json!({"charter": worker_c})).unwrap();

    h.inscribe_def(
        json!({
            "ritual": "cont-r",
            "mana": {"requests": 0, "time": "1m"},
            "reagents": {"file": {"select": ["read_text"]}},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": root_s}}],
            "steps": [{
                "id": "r1",
                "operation": "file.read_text",
                "arguments": {"root": root_s, "path": "a.txt"}
            }],
            "return": {"text": "${steps.r1.output.text}"}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "cont-r",
            "scopes": [{"reagent": "file", "select": ["read_text"]}],
            "on": {"root": root_s}
        }),
    )
    .unwrap();
    h.call("org_activate", json!({})).unwrap();

    // --- Part 1: job_work ---
    signed_op_call(
        &h,
        &creator_key,
        "job_create",
        json!({
            "job": "j-cont",
            "ritual": "cont-r",
            "items": [{"id": "i1", "version": "v1", "args": {}}]
        }),
    )
    .unwrap();

    let worked = signed_op_call(
        &h,
        &worker_key,
        "job_work",
        json!({"job": "j-cont", "count": 1, "lease_ms": 10000}),
    )
    .unwrap();
    let rec = &worked["items"][0]["record"];
    assert_eq!(
        rec["outcome"], "failed",
        "job_work by worker must fail on step creator lacks: {worked}"
    );
    let job_summon = rec["summon"].as_str().unwrap();
    let (jp, job_ob): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![job_summon],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(jp.as_deref(), Some("operator:worker"));
    assert_eq!(job_ob.as_deref(), Some("operator:creator"));

    // --- Part 2: rite stage ---
    let rite_file = h.root.join("cont.rite.yaml");
    std::fs::write(
        &rite_file,
        "rite: cont-rite\nstages:\n  - id: s0\n    ritual: cont-r\n    gate:\n      type: owner\n  - id: s1\n    ritual: cont-r\n    after: [s0]\n",
    )
    .unwrap();
    let started = h
        .call("rite_start", json!({"file": rite_file.to_str().unwrap()}))
        .unwrap();
    let rite_id = started["id"].as_str().unwrap().to_string();
    let gate_pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    let gate_pid = gate_pets[0]["id"].as_str().unwrap();
    h.call("petition_decide", json!({"ids": [gate_pid], "permit": true}))
        .unwrap();
    // Set rites.starter to operator:creator (who lacks file.read_text).
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE rites SET starter='operator:creator' WHERE id=?1",
            params![rite_id],
        )
        .unwrap();

    let adv = signed_op_call(&h, &worker_key, "rite_advance", json!({"rite": rite_id})).unwrap();
    assert_eq!(
        adv["stages"][1]["status"], "failed",
        "rite stage must fail on step starter lacks: {adv}"
    );
    let stage_summon = adv["stages"][1]["summon"].as_str().unwrap();
    let (rp, rite_ob): (Option<String>, Option<String>) = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id, on_behalf FROM summons WHERE id=?1",
            params![stage_summon],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(rp.as_deref(), Some("operator:worker"));
    assert_eq!(rite_ob.as_deref(), Some("operator:creator"));

    // Revoking `creator` also refuses new job_work and rite_advance at run start (Act::Run).
    signed_op_call(
        &h,
        &creator_key,
        "job_create",
        json!({
            "job": "j-revoked",
            "ritual": "cont-r",
            "items": [{"id": "i1", "version": "v1", "args": {}}]
        }),
    )
    .unwrap();
    h.call("operator_revoke", json!({"name": "creator"}))
        .unwrap();
    let worked_rev = signed_op_call(
        &h,
        &worker_key,
        "job_work",
        json!({"job": "j-revoked", "count": 1, "lease_ms": 10000}),
    )
    .unwrap();
    assert_eq!(worked_rev["items"][0]["record"]["code"], "not_authorized");
}

#[test]
fn operator_sees_only_own_and_subtree_runs() {
    // N5's leak: operator B does not see operator A's runs in get, wait, events,
    // list, petitions, fence_list, audit_export, or epitaph_*; an auditor sees all;
    // a reviewer sees petitions it may decide; a parent operator sees its subtree;
    // and a single-owner familiar sees only its own summons, petitions, and fences.

    // --- Part 1: Org-mode operators (A, B, Auditor, Reviewer) — fixes N5's cross-operator leak ---
    let h = Home::new("");
    let work = h.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let root_s = work.to_str().unwrap().to_string();

    let org_root_1 = crate::keys::generate();
    h.call("org_init", json!({"root_key": org_root_1.public().text()}))
        .unwrap();
    let adm1_key = crate::keys::generate();
    let adm1_c = make_charter(
        &org_root_1,
        &org_root_1,
        "adm1",
        Kind::Summoner,
        &adm1_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": adm1_c})).unwrap();

    let a_key = crate::keys::generate();
    let b_key = crate::keys::generate();
    let aud_key = crate::keys::generate();
    let rev_key = crate::keys::generate();
    let op_scope = Scope {
        rituals: vec!["vis-pure".into(), "vis-hold".into()],
        grants: vec![GrantPattern {
            ritual: "vis-hold".into(),
            reagent: "file".into(),
            action: "write_text".into(),
            on: BTreeMap::from([("root".into(), root_s.clone())]),
            into: BTreeMap::new(),
        }],
        rpc: vec![
            "invoke".into(),
            "get".into(),
            "wait".into(),
            "events".into(),
            "list".into(),
            "petitions".into(),
            "fence_list".into(),
            "epitaph_get".into(),
            "epitaph_prove".into(),
            "epitaph_export".into(),
        ],
    };
    for (name, key) in [("op-a", &a_key), ("op-b", &b_key)] {
        let c = make_charter(
            &org_root_1,
            &org_root_1,
            name,
            Kind::Summoner,
            key,
            Custody::Device,
            "root",
            None,
            op_scope.clone(),
            1,
        );
        h.call("org_admit", json!({"charter": c})).unwrap();
    }
    let aud_c = make_charter(
        &org_root_1,
        &org_root_1,
        "op-aud",
        Kind::Summoner,
        &aud_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec![],
            grants: vec![],
            rpc: vec![
                "get".into(),
                "events".into(),
                "list".into(),
                "petitions".into(),
                "fence_list".into(),
                "audit_export".into(),
                "audit_list".into(),
                "epitaph_get".into(),
                "epitaph_export".into(),
            ],
        },
        1,
    );
    h.call("org_admit", json!({"charter": aud_c})).unwrap();
    let rev_c = make_charter(
        &org_root_1,
        &org_root_1,
        "op-rev",
        Kind::Summoner,
        &rev_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec![],
            grants: vec![],
            rpc: vec![
                "get".into(),
                "list".into(),
                "petitions".into(),
                "petition_decide".into(),
            ],
        },
        1,
    );
    h.call("org_admit", json!({"charter": rev_c})).unwrap();

    h.inscribe_def(
        json!({
            "ritual": "vis-pure",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "vis-hold",
            "mana": {"requests": 0, "time": "1m"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root_s, "path": "a.txt", "text": "hi"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "vis-hold",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_s},
            "hold": "always"
        }),
    )
    .unwrap();
    h.call("org_activate", json!({})).unwrap();

    // Operator A runs `vis-pure` (ended + epitaph) and `vis-hold` (pending petition).
    let id_a = signed_op_call(&h, &a_key, "invoke", json!({"target": "vis-pure", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h, &a_key, "wait", json!({"summon": id_a, "timeout_ms": 5000})).unwrap();

    let id_a_hold = signed_op_call(&h, &a_key, "invoke", json!({"target": "vis-hold", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h, &a_key, "wait", json!({"summon": id_a_hold, "timeout_ms": 5000})).unwrap();

    // Operator B runs `vis-pure`.
    let id_b = signed_op_call(&h, &b_key, "invoke", json!({"target": "vis-pure", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h, &b_key, "wait", json!({"summon": id_b, "timeout_ms": 5000})).unwrap();

    // Operator B: `get` and `wait` on A's run must match missing summon (`not_found`).
    let missing_err = signed_op_call(&h, &b_key, "get", json!({"summon": "s-missing"})).unwrap_err();
    let get_a_err = signed_op_call(&h, &b_key, "get", json!({"summon": id_a})).unwrap_err();
    assert_eq!(get_a_err.code, "not_found", "B must not see A via get: {get_a_err:?}");
    assert_eq!(get_a_err.message, missing_err.message.replace("s-missing", &id_a));
    let wait_a_err = signed_op_call(&h, &b_key, "wait", json!({"summon": id_a, "timeout_ms": 100})).unwrap_err();
    assert_eq!(wait_a_err.code, "not_found");

    // Operator B: `events` on A's run returns empty (no events leaked).
    let ev_a = signed_op_call(&h, &b_key, "events", json!({"summon": id_a})).unwrap();
    assert_eq!(ev_a, json!([]), "B must not see A's events");

    // Operator B: `list` contains id_b, NOT id_a or id_a_hold.
    let list_b = signed_op_call(&h, &b_key, "list", json!({"scope": "ended"})).unwrap();
    let ids_b: Vec<&str> = list_b
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(ids_b.contains(&id_b.as_str()), "B must see own run: {ids_b:?}");
    assert!(!ids_b.contains(&id_a.as_str()), "B must not see A's run: {ids_b:?}");
    assert!(!ids_b.contains(&id_a_hold.as_str()), "B must not see A's held run: {ids_b:?}");

    // Operator B: `petitions` does NOT contain A's petition.
    let pets_b = signed_op_call(&h, &b_key, "petitions", json!({"status": "pending"})).unwrap();
    assert!(pets_b.as_array().unwrap().is_empty(), "B must not see A's petitions: {pets_b}");

    // Operator B: `audit_export` is refused (B has no audit_* RPC; never signs a partial bundle).
    let exp_b_err = signed_op_call(&h, &b_key, "audit_export", json!({"format": "json"})).unwrap_err();
    assert_eq!(exp_b_err.code, "not_authorized", "B must not export audit bundle: {exp_b_err:?}");

    // Operator B: `epitaph_get`, `epitaph_prove`, `epitaph_export` do NOT show A's run.
    let ep_missing = signed_op_call(&h, &b_key, "epitaph_get", json!({"run": "s-missing"})).unwrap_err();
    let ep_a_err = signed_op_call(&h, &b_key, "epitaph_get", json!({"run": id_a})).unwrap_err();
    assert_eq!(ep_a_err.code, "not_found");
    assert_eq!(ep_a_err.message, ep_missing.message.replace("s-missing", &id_a));
    let ep_prove_err = signed_op_call(&h, &b_key, "epitaph_prove", json!({"run": id_a})).unwrap_err();
    assert_eq!(ep_prove_err.code, "not_found");
    let ep_exp_b = signed_op_call(&h, &b_key, "epitaph_export", json!({"from": 1, "to": 100})).unwrap();
    let ep_exp_b_runs: Vec<&str> = ep_exp_b["epitaphs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["run"].as_str())
        .collect();
    assert!(!ep_exp_b_runs.contains(&id_a.as_str()));
    assert!(ep_exp_b_runs.contains(&id_b.as_str()));

    // Auditor sees ALL runs in get, events, list, petitions, audit_export, epitaph_get, epitaph_export.
    assert_eq!(
        signed_op_call(&h, &aud_key, "get", json!({"summon": id_a})).unwrap()["id"],
        id_a
    );
    assert!(!signed_op_call(&h, &aud_key, "events", json!({"summon": id_a}))
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    let list_aud = signed_op_call(&h, &aud_key, "list", json!({"scope": "ended"})).unwrap();
    let ids_aud: Vec<&str> = list_aud
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(ids_aud.contains(&id_a.as_str()));
    assert!(ids_aud.contains(&id_b.as_str()));
    let exp_aud = signed_op_call(&h, &aud_key, "audit_export", json!({"format": "json"})).unwrap();
    let exp_aud_runs: Vec<&str> = exp_aud["bundle"]["epitaphs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["run"].as_str())
        .collect();
    assert!(exp_aud_runs.contains(&id_a.as_str()));
    assert!(exp_aud_runs.contains(&id_b.as_str()));

    // Reviewer sees A's petition (has `petition_decide`), but does NOT see A's run in `get` or `list`.
    let pets_rev = signed_op_call(&h, &rev_key, "petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets_rev.as_array().unwrap().len(), 1, "reviewer must see petitions it may decide");
    assert_eq!(
        signed_op_call(&h, &rev_key, "get", json!({"summon": id_a}))
            .unwrap_err()
            .code,
        "not_found"
    );

    // --- Part 2: Org mode subtree visibility (parent sees child operator + child familiar, not sibling) ---
    let h_org = Home::new("");
    let org_root = crate::keys::generate();
    h_org
        .call("org_init", json!({"root_key": org_root.public().text()}))
        .unwrap();
    let admin_key = crate::keys::generate();
    let admin_c = make_charter(
        &org_root,
        &org_root,
        "org-admin",
        Kind::Summoner,
        &admin_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        },
        1,
    );
    h_org.call("org_admit", json!({"charter": admin_c})).unwrap();

    let alice_key = crate::keys::generate();
    let alice_scope = Scope {
        rituals: vec!["sub-r".into()],
        grants: vec![],
        rpc: vec![
            "invoke".into(),
            "get".into(),
            "wait".into(),
            "events".into(),
            "list".into(),
        ],
    };
    let alice_c = make_charter(
        &org_root,
        &org_root,
        "alice",
        Kind::Summoner,
        &alice_key,
        Custody::Device,
        "root",
        None,
        alice_scope.clone(),
        1,
    );
    let alice_hash = alice_c.hash();
    h_org.call("org_admit", json!({"charter": alice_c})).unwrap();

    let sub_key = crate::keys::generate();
    let sub_c = make_charter(
        &org_root,
        &alice_key,
        "alice-sub",
        Kind::Summoner,
        &sub_key,
        Custody::Device,
        "alice",
        Some(alice_hash.clone()),
        alice_scope.clone(),
        1,
    );
    h_org.call("org_admit", json!({"charter": sub_c})).unwrap();

    let fam_key = crate::keys::generate();
    let fam_c = make_charter(
        &org_root,
        &alice_key,
        "alice-fam",
        Kind::Familiar,
        &fam_key,
        Custody::Device,
        "alice",
        Some(alice_hash),
        Scope {
            rituals: vec!["sub-r".into()],
            grants: vec![],
            rpc: vec!["invoke".into(), "get".into(), "wait".into()],
        },
        1,
    );
    h_org.call("org_admit", json!({"charter": fam_c})).unwrap();

    let bob_key = crate::keys::generate();
    let bob_c = make_charter(
        &org_root,
        &org_root,
        "bob",
        Kind::Summoner,
        &bob_key,
        Custody::Device,
        "root",
        None,
        alice_scope,
        1,
    );
    h_org.call("org_admit", json!({"charter": bob_c})).unwrap();

    h_org.inscribe_def(
        json!({
            "ritual": "sub-r",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h_org.call("org_activate", json!({})).unwrap();

    let id_sub = signed_op_call(&h_org, &sub_key, "invoke", json!({"target": "sub-r", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h_org, &sub_key, "wait", json!({"summon": id_sub, "timeout_ms": 5000})).unwrap();

    let id_fam = signed_op_call(&h_org, &fam_key, "invoke", json!({"target": "sub-r", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h_org, &fam_key, "wait", json!({"summon": id_fam, "timeout_ms": 5000})).unwrap();

    let id_bob = signed_op_call(&h_org, &bob_key, "invoke", json!({"target": "sub-r", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h_org, &bob_key, "wait", json!({"summon": id_bob, "timeout_ms": 5000})).unwrap();

    // Alice sees her child operator's run and her child familiar's run, NOT bob's.
    assert_eq!(
        signed_op_call(&h_org, &alice_key, "get", json!({"summon": id_sub})).unwrap()["id"],
        id_sub
    );
    assert_eq!(
        signed_op_call(&h_org, &alice_key, "get", json!({"summon": id_fam})).unwrap()["id"],
        id_fam
    );
    assert_eq!(
        signed_op_call(&h_org, &alice_key, "get", json!({"summon": id_bob}))
            .unwrap_err()
            .code,
        "not_found"
    );
    // Bob sees only his own run, NOT alice-sub or alice-fam.
    assert_eq!(
        signed_op_call(&h_org, &bob_key, "get", json!({"summon": id_sub}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        signed_op_call(&h_org, &bob_key, "get", json!({"summon": id_fam}))
            .unwrap_err()
            .code,
        "not_found"
    );
    // Direct visible_to check:
    assert!(h_org.core.visible_to(
        &PrincipalId::Operator("alice".into()),
        &PrincipalId::Operator("alice-sub".into()),
    ));
    assert!(h_org.core.visible_to(
        &PrincipalId::Operator("alice".into()),
        &PrincipalId::Familiar("alice-fam".into()),
    ));
    assert!(!h_org.core.visible_to(
        &PrincipalId::Operator("alice".into()),
        &PrincipalId::Operator("bob".into()),
    ));
    assert!(h_org.core.visible_to(
        &PrincipalId::Owner,
        &PrincipalId::Operator("bob".into()),
    ));

    // --- Part 3: Single-owner familiar sees only its own summons, petitions, and fences ---
    let h_so = Home::new("");
    let work_so = h_so.root.join("work");
    std::fs::create_dir_all(&work_so).unwrap();
    let root_so = work_so.to_str().unwrap().to_string();
    h_so.inscribe_def(
        json!({
            "ritual": "vis-hold",
            "mana": {"requests": 0, "time": "1m"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_so}}],
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": root_so, "path": "a.txt", "text": "hi"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h_so.call(
        "grant",
        json!({
            "ritual": "vis-hold",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_so},
            "hold": "always"
        }),
    )
    .unwrap();
    // Verify non-org operator (agent_runner holds audit_* via is_read_only) still has SeeAll (I1).
    let non_org_op = crate::keys::generate();
    h_so.call(
        "operator_add",
        json!({"name": "so-op", "template": "agent_runner", "key": non_org_op.public().text()}),
    )
    .unwrap();
    assert!(h_so.core.visible_to(
        &PrincipalId::Operator("so-op".into()),
        &PrincipalId::Owner,
    ));

    let f1_key = crate::keys::generate();
    let f2_key = crate::keys::generate();
    for (name, key) in [("fam1", &f1_key), ("fam2", &f2_key)] {
        h_so.call(
            "familiar_add",
            json!({"name": name, "key": key.public().text()}),
        )
        .unwrap();
        h_so.call(
            "familiar_allow",
            json!({"name": name, "rituals": ["vis-hold"]}),
        )
        .unwrap();
    }
    let f1_run = signed_op_call(&h_so, &f1_key, "invoke", json!({"target": "vis-hold", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h_so, &f1_key, "wait", json!({"summon": f1_run, "timeout_ms": 5000})).unwrap();
    let f2_run = signed_op_call(&h_so, &f2_key, "invoke", json!({"target": "vis-hold", "args": {}}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    signed_op_call(&h_so, &f2_key, "wait", json!({"summon": f2_run, "timeout_ms": 5000})).unwrap();

    // Insert one fence for each familiar's run and verify fence_list scoping.
    {
        let db = h_so.core.db.lock().unwrap();
        for (fk, sid) in [("fk-f1", &f1_run), ("fk-f2", &f2_run)] {
            db.execute(
                "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated)
                 VALUES (?1, ?2, 'w', 'file.write_text', 'write', 'h', 'applied', 10)",
                params![fk, sid],
            )
            .unwrap();
        }
    }

    assert_eq!(
        signed_op_call(&h_so, &f1_key, "get", json!({"summon": f1_run})).unwrap()["id"],
        f1_run
    );
    assert_eq!(
        signed_op_call(&h_so, &f1_key, "get", json!({"summon": f2_run}))
            .unwrap_err()
            .code,
        "not_found"
    );
    let f1_pets = signed_op_call(&h_so, &f1_key, "petitions", json!({})).unwrap();
    assert_eq!(f1_pets.as_array().unwrap().len(), 1);
    assert_eq!(f1_pets[0]["summon"], f1_run);
    let f1_fences = signed_op_call(&h_so, &f1_key, "fence_list", json!({})).unwrap();
    assert_eq!(f1_fences.as_array().unwrap().len(), 1);
    assert_eq!(f1_fences[0]["fence_key"], "fk-f1");
    assert!(h_so.core.visible_to(
        &PrincipalId::Familiar("fam1".into()),
        &PrincipalId::Familiar("fam1".into()),
    ));
    assert!(!h_so.core.visible_to(
        &PrincipalId::Familiar("fam1".into()),
        &PrincipalId::Familiar("fam2".into()),
    ));
}

#[test]
fn familiar_sees_owner_revived_run_and_fence_list_newest_200() {
    // I2: Owner revives a familiar's summon -> familiar can still get/wait/events
    // the revived run (matching old owner_of semantics). Also fence_list without
    // a summon returns the familiar's own fences among the newest 200 overall.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "fam-rev",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let f_key = crate::keys::generate();
    h.call(
        "familiar_add",
        json!({"name": "pf", "key": f_key.public().text()}),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "pf", "rituals": ["fam-rev"]}),
    )
    .unwrap();
    let (ver, hash, _) = h.core.load_ritual("fam-rev", None).unwrap().unwrap();
    let old_id = "s-fam-interrupted-000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id)
             VALUES (?1, 'fam-rev', ?2, ?3, '{}', 'ended', 'interrupted', 1, 2, '{}', 'familiar:pf', 'familiar:pf')",
            params![old_id, ver, hash],
        )
        .unwrap();
    }

    // Owner revives the familiar's summon: principal_id = owner, on_behalf = familiar:pf, familiar = familiar:pf.
    let revived = h.call("revive", json!({"summon": old_id})).unwrap();
    let new_id = revived["summon"].as_str().unwrap().to_string();

    // Familiar `pf` can still wait, get, and events on the owner-revived run!
    let waited = signed_op_call(&h, &f_key, "wait", json!({"summon": new_id, "timeout_ms": 5000}))
        .expect("familiar must be able to wait on owner-revived run of its summon");
    assert_eq!(waited["id"], new_id);
    assert_eq!(waited["outcome"], "returned");
    let got = signed_op_call(&h, &f_key, "get", json!({"summon": new_id}))
        .expect("familiar must be able to get owner-revived run of its summon");
    assert_eq!(got["id"], new_id);
    let evs = signed_op_call(&h, &f_key, "events", json!({"summon": new_id}))
        .expect("familiar must be able to read events of owner-revived run");
    assert!(!evs.as_array().unwrap().is_empty());

    // fence_list without summon: 1 old fence for pf + 200 newer fences for owner ->
    // pf's old fence is outside the newest 200 overall, so fence_list returns [].
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, principal_id)
             VALUES ('s-owner-other', 'fam-rev', ?1, ?2, '{}', 'ended', 'returned', 1, 2, '{}', 'owner')",
            params![ver, hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated)
             VALUES ('pf-old', ?1, 's', 'file.write_text', 'write', 'h', 'applied', 1)",
            params![old_id],
        )
        .unwrap();
        for i in 2..=201 {
            db.execute(
                "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated)
                 VALUES (?1, 's-owner-other', 's', 'file.write_text', 'write', 'h', 'applied', ?2)",
                params![format!("owner-new-{i}"), i],
            )
            .unwrap();
        }
    }
    let fences = signed_op_call(&h, &f_key, "fence_list", json!({})).unwrap();
    assert_eq!(
        fences.as_array().unwrap().len(),
        0,
        "familiar fence_list must only inspect newest 200 fences overall: {fences}"
    );
}

#[test]
fn familiar_sees_gen2_owner_revived_child_petitions_and_fences() {
    // I2 (fix round 2): Owner revives an already owner-revived familiar run (gen-2),
    // producing a root with principal_id='owner', on_behalf='owner', familiar='familiar:pf'
    // and a child summon with principal_id='owner', on_behalf='owner', familiar=NULL.
    // Familiar `pf` must see the child in `get`, AND see the child's petitions and fences
    // in `petitions` and `fence_list` (matching `owner_of` exactly).
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "fam-gen2",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let f_key = crate::keys::generate();
    h.call(
        "familiar_add",
        json!({"name": "pf", "key": f_key.public().text()}),
    )
    .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "pf", "rituals": ["fam-gen2"]}),
    )
    .unwrap();
    let (ver, hash, _) = h.core.load_ritual("fam-gen2", None).unwrap().unwrap();

    // Gen-2 root (owner revived an owner-revived familiar run):
    // principal_id = 'owner', on_behalf = 'owner', familiar = 'familiar:pf'.
    // Child of gen-2 root: principal_id = 'owner', on_behalf = 'owner', familiar = NULL.
    let gen2_root = "s-gen2-root-000000000000000000001";
    let gen2_child = "s-gen2-child-00000000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id, on_behalf)
             VALUES (?1, NULL, 'fam-gen2', ?2, ?3, '{}', 'ended', 'returned', 1, 2, '{}', 'familiar:pf', 'owner', 'owner')",
            params![gen2_root, ver, hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id, on_behalf)
             VALUES (?1, ?2, 'fam-gen2', ?3, ?4, '{}', 'ended', 'returned', 1, 2, '{}', NULL, 'owner', 'owner')",
            params![gen2_child, gen2_root, ver, hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, principal_id, on_behalf)
             VALUES ('p-gen2-root', ?1, 'fam-gen2', 's', 'file.write_text', 'write', '{}', '[]', '{}', 'pending', 1, 'owner', 'owner')",
            params![gen2_root],
        )
        .unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, principal_id, on_behalf)
             VALUES ('p-gen2-child', ?1, 'fam-gen2', 's', 'file.write_text', 'write', '{}', '[]', '{}', 'pending', 2, 'owner', 'owner')",
            params![gen2_child],
        )
        .unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated)
             VALUES ('fk-gen2-child', ?1, 's', 'file.write_text', 'write', 'h', 'dispatched', 10)",
            params![gen2_child],
        )
        .unwrap();
    }

    // Sanity: `summon_visible_to` and `get` see the child.
    assert!(h.core.summon_visible_to(&PrincipalId::Familiar("pf".to_string()), gen2_child, false));
    assert_eq!(
        signed_op_call(&h, &f_key, "get", json!({"summon": gen2_child})).unwrap()["id"],
        gen2_child
    );

    // `petitions` must include BOTH the root petition and the child petition!
    let pets = signed_op_call(&h, &f_key, "petitions", json!({})).unwrap();
    let pet_ids: Vec<&str> = pets
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(
        pet_ids.contains(&"p-gen2-root") && pet_ids.contains(&"p-gen2-child"),
        "familiar petitions must include gen-2 child petition: {pet_ids:?}"
    );

    // `fence_list` (both unfiltered and pending) must include the child's fence!
    let fences = signed_op_call(&h, &f_key, "fence_list", json!({})).unwrap();
    let fk_ids: Vec<&str> = fences
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["fence_key"].as_str())
        .collect();
    assert!(
        fk_ids.contains(&"fk-gen2-child"),
        "familiar fence_list must include gen-2 child fence: {fk_ids:?}"
    );
    let pending_fences = signed_op_call(&h, &f_key, "fence_list", json!({"pending": true})).unwrap();
    let pfk_ids: Vec<&str> = pending_fences
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["fence_key"].as_str())
        .collect();
    assert!(
        pfk_ids.contains(&"fk-gen2-child"),
        "familiar pending fence_list must include gen-2 child fence: {pfk_ids:?}"
    );
}

#[test]
fn familiar_list_sql_visibility_sees_only_own_roots() {
    // Fix round 3: exercise the `list` SQL visibility filter directly at the
    // storage/filter level for a Familiar principal. The outer `summons.id`
    // must be qualified so the correlated root-walk CTE does not compare the
    // inner table's `id` with itself and match unrelated summons.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "fam-list-sql",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let f1_key = crate::keys::generate();
    let f2_key = crate::keys::generate();
    for (name, key) in [("pf", &f1_key), ("other", &f2_key)] {
        h.call(
            "familiar_add",
            json!({"name": name, "key": key.public().text()}),
        )
        .unwrap();
        h.call(
            "familiar_allow",
            json!({"name": name, "rituals": ["fam-list-sql"]}),
        )
        .unwrap();
    }
    let (ver, hash, _) = h.core.load_ritual("fam-list-sql", None).unwrap().unwrap();
    {
        let db = h.core.db.lock().unwrap();
        // Owner's run (must NOT be visible to `pf`).
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id)
             VALUES ('s-owner-root', NULL, 'fam-list-sql', ?1, ?2, '{}', 'ended', 'returned', 1, 10, '{}', NULL, 'owner')",
            params![ver, hash],
        )
        .unwrap();
        // Another familiar's run (must NOT be visible to `pf`).
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id)
             VALUES ('s-other-root', NULL, 'fam-list-sql', ?1, ?2, '{}', 'ended', 'returned', 1, 20, '{}', 'familiar:other', 'familiar:other')",
            params![ver, hash],
        )
        .unwrap();
        // `pf`'s gen-2 root + child (BOTH must be visible to `pf`).
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id, on_behalf)
             VALUES ('s-pf-gen2-root', NULL, 'fam-list-sql', ?1, ?2, '{}', 'ended', 'returned', 1, 30, '{}', 'familiar:pf', 'owner', 'owner')",
            params![ver, hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id, on_behalf)
             VALUES ('s-pf-gen2-child', 's-pf-gen2-root', 'fam-list-sql', ?1, ?2, '{}', 'ended', 'returned', 1, 31, '{}', NULL, 'owner', 'owner')",
            params![ver, hash],
        )
        .unwrap();
    }

    let pf = PrincipalId::Familiar("pf".into());
    let sql_vis = h.core.sql_visibility(&pf, false);

    // 1. `summons_visible` (ended root list, alias = "")
    let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 3);
    let ended = h
        .core
        .db
        .summons_visible(
            "status = 'ended' AND parent IS NULL AND ?1 = ''",
            &vis_clause,
            "ended DESC, id DESC",
            "",
            100,
            &vis_params,
        )
        .unwrap();
    let ended_ids: Vec<&str> = ended.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(
        ended_ids,
        vec!["s-pf-gen2-root"],
        "familiar list SQL filter must see only its own roots, got {ended_ids:?}"
    );

    // 2. `summons_visible` (children list, alias = "")
    let children = h
        .core
        .db
        .summons_visible(
            "parent = ?1",
            &vis_clause,
            "started",
            "s-pf-gen2-root",
            100,
            &vis_params,
        )
        .unwrap();
    let child_ids: Vec<&str> = children.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(
        child_ids,
        vec!["s-pf-gen2-child"],
        "familiar children list SQL filter must see its gen-2 child, got {child_ids:?}"
    );

    // 3. `summons_ended_before_visible` (cursor pagination, alias = "")
    let (before_clause, before_params) = sql_vis.summon_sql_clause("", 4);
    let before = h
        .core
        .db
        .summons_ended_before_visible(100, "s-zzz", 100, &before_clause, &before_params)
        .unwrap();
    let before_ids: Vec<&str> = before.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(
        before_ids,
        vec!["s-pf-gen2-root"],
        "familiar before-cursor SQL filter must see only its own roots, got {before_ids:?}"
    );
}

#[test]
fn hidden_run_returns_not_found_on_revive_recast_and_cancel() {
    // I3: An org-mode operator without visibility of another operator's run gets
    // the exact not_found code and message from revive, recast, and cancel.
    let h = Home::new("");
    let org_root = crate::keys::generate();
    h.call("org_init", json!({"root_key": org_root.public().text()}))
        .unwrap();
    let adm_key = crate::keys::generate();
    let adm_c = make_charter(
        &org_root,
        &org_root,
        "adm",
        Kind::Summoner,
        &adm_key,
        Custody::Device,
        "root",
        None,
        Scope {
            rituals: vec!["*".into()],
            grants: vec![GrantPattern {
                ritual: "*".into(),
                reagent: "*".into(),
                action: "*".into(),
                on: BTreeMap::new(),
                into: BTreeMap::new(),
            }],
            rpc: vec!["*".into()],
        },
        1,
    );
    h.call("org_admit", json!({"charter": adm_c})).unwrap();

    let a_key = crate::keys::generate();
    let b_key = crate::keys::generate();
    let scope = Scope {
        rituals: vec!["hid-r".into()],
        grants: vec![],
        rpc: vec![
            "invoke".into(),
            "revive".into(),
            "recast".into(),
            "cancel".into(),
            "get".into(),
        ],
    };
    for (name, key) in [("op-a", &a_key), ("op-b", &b_key)] {
        let c = make_charter(
            &org_root,
            &org_root,
            name,
            Kind::Summoner,
            key,
            Custody::Device,
            "root",
            None,
            scope.clone(),
            1,
        );
        h.call("org_admit", json!({"charter": c})).unwrap();
    }
    h.inscribe_def(
        json!({
            "ritual": "hid-r",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s1",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("org_activate", json!({})).unwrap();

    let (ver, hash, _) = h.core.load_ritual("hid-r", None).unwrap().unwrap();
    let run_a = "s-hidden-a-0000000000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, principal_id)
             VALUES (?1, 'hid-r', ?2, ?3, '{}', 'ended', 'interrupted', 1, 2, '{}', 'operator:op-a')",
            params![run_a, ver, hash],
        )
        .unwrap();
    }

    let missing_rev = signed_op_call(&h, &b_key, "revive", json!({"summon": "s-missing"})).unwrap_err();
    let hid_rev = signed_op_call(&h, &b_key, "revive", json!({"summon": run_a})).unwrap_err();
    assert_eq!(hid_rev.code, "not_found", "{hid_rev:?}");
    assert_eq!(hid_rev.message, missing_rev.message.replace("s-missing", run_a));

    let missing_rec = signed_op_call(&h, &b_key, "recast", json!({"summon": "s-missing", "from_step": "s1"})).unwrap_err();
    let hid_rec = signed_op_call(&h, &b_key, "recast", json!({"summon": run_a, "from_step": "s1"})).unwrap_err();
    assert_eq!(hid_rec.code, "not_found", "{hid_rec:?}");
    assert_eq!(hid_rec.message, missing_rec.message.replace("s-missing", run_a));

    let missing_can = signed_op_call(&h, &b_key, "cancel", json!({"summon": "s-missing"})).unwrap_err();
    let hid_can = signed_op_call(&h, &b_key, "cancel", json!({"summon": run_a})).unwrap_err();
    assert_eq!(hid_can.code, "not_found", "{hid_can:?}");
    assert_eq!(hid_can.message, missing_can.message.replace("s-missing", run_a));
}

#[test]
fn revive_refused_when_original_principal_and_familiar_null() {
    // I5: A summon row with both principal_id and familiar NULL must be refused
    // on revive and recast, never defaulted to Owner.
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "null-orig",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s1",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"ok": true}}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    let (ver, hash, _) = h.core.load_ritual("null-orig", None).unwrap().unwrap();
    let null_run = "s-null-orig-000000000000000000001";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, essence, familiar, principal_id)
             VALUES (?1, 'null-orig', ?2, ?3, '{}', 'ended', 'interrupted', 1, 2, '{}', NULL, NULL)",
            params![null_run, ver, hash],
        )
        .unwrap();
    }

    let rev_err = h.call("revive", json!({"summon": null_run})).unwrap_err();
    assert_eq!(rev_err.code, "not_authorized", "revive on NULL/NULL must be refused: {rev_err:?}");

    let rec_err = h
        .call("recast", json!({"summon": null_run, "from_step": "s1"}))
        .unwrap_err();
    assert_eq!(rec_err.code, "not_authorized", "recast on NULL/NULL must be refused: {rec_err:?}");
}
