//! Principal ids and request identity across unsigned, signed, agent.sock, and pact channels.
use super::agent_socket::ResolvedAgents;
use super::principal::{
    core_owner_uid, current_principal, last_dispatch_principal, last_entered_principal,
    peer_is_core_owner, reset_last_dispatch_principal, reset_last_entered_principal,
    PrincipalGuard, PrincipalId,
};
use super::test_home::{repo, Home};
use super::*;
use crate::envelope::{new_nonce, open_reply, seal_request};
use std::collections::HashMap;
use std::os::unix::net::UnixStream;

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
fn principal_guard_nests_and_restores() {
    assert_eq!(current_principal(), PrincipalId::Owner);
    {
        let _outer = PrincipalGuard::enter(PrincipalId::Familiar("f".into()));
        assert_eq!(current_principal(), PrincipalId::Familiar("f".into()));
        {
            let _inner = PrincipalGuard::enter(PrincipalId::Operator("op".into()));
            assert_eq!(current_principal(), PrincipalId::Operator("op".into()));
        }
        assert_eq!(current_principal(), PrincipalId::Familiar("f".into()));
    }
    assert_eq!(current_principal(), PrincipalId::Owner);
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
    let other_uid = core_owner_uid().wrapping_add(1);

    // `ping` is allowed from another uid.
    let ping = h
        .core
        .handle_unsigned_request_as_uid(Some(other_uid), &json!({"method": "ping", "params": {}}));
    assert!(ping.is_ok(), "ping should succeed: {ping:?}");

    // Any other method is refused with not_authorized (exit 4).
    for method in ["rituals", "identity", "list", "chain_verify", "audit_verify"] {
        let err = h
            .core
            .handle_unsigned_request_as_uid(
                Some(other_uid),
                &json!({"method": method, "params": {}}),
            )
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "method `{method}`: {err:?}");
        assert_eq!(err.exit, 4, "method `{method}`: {err:?}");
    }

    // Missing peer credentials (None) are also refused on non-ping methods.
    let err = h
        .core
        .handle_unsigned_request_as_uid(None, &json!({"method": "rituals", "params": {}}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4, "{err:?}");

    // Same uid as the core owner succeeds.
    let ok = h.core.handle_unsigned_request_as_uid(
        Some(core_owner_uid()),
        &json!({"method": "rituals", "params": {}}),
    );
    assert!(ok.is_ok(), "owner uid should succeed: {ok:?}");
}

#[test]
fn unsigned_owner_declaring_agent_is_agent() {
    let h = Home::new("");
    h.inscribe(&repo("tests/fixtures/rituals/total-receipt.yaml"), false);
    let owner_uid = core_owner_uid();

    reset_last_dispatch_principal();
    let res = h.core.handle_unsigned_request_as_uid(
        Some(owner_uid),
        &json!({
            "method": "rehearse",
            "params": {
                "target": "total-receipt",
                "args": {"text": "{\"amounts_minor\":[100,25]}"},
                "caller": "agent"
            }
        }),
    );
    assert!(res.is_ok(), "rehearse as agent should succeed: {res:?}");
    assert_eq!(last_dispatch_principal(), Some(PrincipalId::Agent));
    assert_eq!(current_principal(), PrincipalId::Owner);

    // Without caller: "agent", the unsigned owner socket runs as Owner.
    reset_last_dispatch_principal();
    let res = h.core.handle_unsigned_request_as_uid(
        Some(owner_uid),
        &json!({"method": "rituals", "params": {}}),
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(last_dispatch_principal(), Some(PrincipalId::Owner));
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
    reset_last_dispatch_principal();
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
    let signed_principal = last_dispatch_principal();
    assert_eq!(signed_principal, Some(PrincipalId::Familiar("f".into())));
    assert_eq!(current_principal(), PrincipalId::Owner);

    // 2. agent.sock request mapped to familiar `f`.
    let mut by_uid = HashMap::new();
    by_uid.insert(1001, ("summonr-agent".to_string(), "f".to_string()));
    let resolved = ResolvedAgents {
        gid: 999,
        group: "summonr-agents".to_string(),
        dir: h.root.join("agents"),
        by_uid,
    };
    reset_last_dispatch_principal();
    let res = h
        .core
        .handle_agent_request_as_uid(&resolved, 1001, &json!({"method": "rituals", "params": {}}));
    assert!(res.is_ok(), "agent.sock rituals should succeed: {res:?}");
    let socket_principal = last_dispatch_principal();
    assert_eq!(socket_principal, Some(PrincipalId::Familiar("f".into())));
    assert_eq!(signed_principal, socket_principal);
    assert_eq!(current_principal(), PrincipalId::Owner);
}

#[test]
fn signed_operator_sets_operator_principal() {
    let h = Home::new("");
    h.call("operator_new", json!({"name": "alice", "role": "auditor"}))
        .unwrap();
    let key_file = h.core.paths.config.join("operators/alice.key");
    let key = crate::keys::load(&key_file).unwrap();

    reset_last_dispatch_principal();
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
        last_dispatch_principal(),
        Some(PrincipalId::Operator("alice".into()))
    );
    assert_eq!(current_principal(), PrincipalId::Owner);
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
    assert_eq!(current_principal(), PrincipalId::Owner);
}
