//! Principal ids and request identity across unsigned, signed, agent.sock, and pact channels.
use super::agent_socket::ResolvedAgents;
use super::principal::{
    current_principal, last_entered_principal, peer_is_core_owner, reset_last_entered_principal,
    PrincipalGuard, PrincipalId,
};
use super::test_home::{repo, Home};
use super::*;
use crate::envelope::{new_nonce, open_reply, seal_request};
use std::collections::HashMap;
use std::os::unix::net::UnixStream;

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
