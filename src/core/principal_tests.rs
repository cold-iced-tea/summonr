//! Principal ids and request identity across unsigned, signed, agent.sock, and pact channels.
use super::agent_socket::ResolvedAgents;
use super::principal::{
    current_principal, last_entered_principal, peer_is_core_owner, reset_last_entered_principal,
    Act, PrincipalGuard, PrincipalId,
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
    h.call("operator_new", json!({"name": "alice", "role": "auditor"}))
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

fn file_read_grant(root: &str) -> Grant {
    Grant {
        reagent: "file".into(),
        action: "read_text".into(),
        on: BTreeMap::from([("root".into(), root.into())]),
        into: BTreeMap::new(),
        ..Default::default()
    }
}

fn data_pure_grant() -> Grant {
    Grant {
        reagent: "data".into(),
        action: "merge".into(),
        on: BTreeMap::new(),
        into: BTreeMap::new(),
        ..Default::default()
    }
}

/// Insert a live agreed callee pact pinning `ritual_name` (latest saved version)
/// directly into `pacts` so `authorize(Pact(name), ..)` can be tested across
/// all modes without spinning up a peer HTTP core.
fn insert_agreed_pact(h: &Home, pact_name: &str, ritual_name: &str, expires: &str, ceilings: Ceilings) {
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
            "INSERT INTO pacts (id, name, peer, side, state, terms, created) VALUES (?1, ?2, 'peer-a', 'callee', 'agreed', ?3, ?4)",
            params![id, pact_name, terms_json, now_ms()],
        )
        .unwrap();
}

/// Build a test Home in the requested mode with:
/// - inscribed ritual `r-ok` with a standing `file.read` grant on `/work`
/// - familiar `fam` allowed `r-ok`, `pact:p-ok`, `attune:mock`
/// - operator `op` (author in single-owner/rbac; chartered summoner in org with
///   `rituals: ["r-ok"]`, `rpc: ["rituals", "invoke", "inscribe", "grant", "pact_call", "attune.probe"]`,
///   `grants: [r-ok file.read on /work, r-ok model.*]`)
/// - agreed callee pact `p-ok` pinning `r-ok` with standing `file.read` grant on `/work`
fn setup_mode_home(mode: BaselineMode) -> Home {
    let cfg = match mode {
        BaselineMode::Rbac => "rbac:\n  enforce: true\n",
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
        // Keep pact: and attune: entries on the familiar row (N6).
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE familiars SET allowed=?2 WHERE name='fam'",
                params!["fam", r#"["r-ok","pact:p-ok","attune:mock"]"#],
            )
            .unwrap();
        h.call("org_activate", json!({})).unwrap();
    } else {
        h.call("familiar_new", json!({"name": "fam"})).unwrap();
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE familiars SET allowed=?1 WHERE name='fam'",
                params![r#"["r-ok","pact:p-ok","attune:mock"]"#],
            )
            .unwrap();
        h.call("operator_new", json!({"name": "op", "role": "author"}))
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
    // Each cell encodes the Task 2 brief rules verbatim.
    let expected = |mode: BaselineMode, p: MatrixPrincipal, a: MatrixAct| -> bool {
        #[allow(clippy::match_same_arms)]
        match (p, a) {
            // Owner: allows every act in every mode.
            (MatrixPrincipal::Owner, _) => true,

            // Agent: Rpc allowed for agent methods ("rituals"), ReadPath refused,
            // everything else as Owner.
            (MatrixPrincipal::Agent, MatrixAct::ReadPath) => false,
            (MatrixPrincipal::Agent, _) => true,

            // Familiar: Rpc in SIGNED_METHODS, Run/Save via allowed or charter,
            // Pact/Attune via allowed in every mode, Op/Model allowed (charter in org),
            // Grant and ReadPath refused.
            (MatrixPrincipal::Familiar, MatrixAct::Grant | MatrixAct::ReadPath) => false,
            (MatrixPrincipal::Familiar, _) => true,

            // Operator:
            // - ReadPath always refused (N15).
            // - Outside org mode: `op` has role `author`, which allows Rpc("rituals"),
            //   Run, Save, Op(file.read), Model, and refuses Grant, Pact, Attune.
            // - In org mode: `op` has charter covering r-ok, file.read on /work, model.*,
            //   and rpc including rituals/invoke/inscribe/grant/pact_call/attune.probe.
            (MatrixPrincipal::Operator, MatrixAct::ReadPath) => false,
            (
                MatrixPrincipal::Operator,
                MatrixAct::Grant | MatrixAct::Pact | MatrixAct::Attune,
            ) => mode == BaselineMode::Org,
            (MatrixPrincipal::Operator, _) => true,

            // Pact: Run (pinned ritual), Op (within standing grants & limits), Model;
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
        h.call("operator_new", json!({"name": "aud", "role": "auditor"}))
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
            h.call("operator_new", json!({"name": "adm", "role": "admin"}))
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
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE familiars SET allowed=?1 WHERE name='deployer'",
            params![r#"["deploy*"]"#],
        )
        .unwrap();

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
        .execute("UPDATE familiars SET expires_at=1 WHERE name='fam'", [])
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
