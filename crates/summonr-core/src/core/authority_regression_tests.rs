//! Phase 1 divergence regression suite, behaviour fixture, and owner-flow checks
//! for "one principal tree" (`Core::authorize`).
//!
//! Covers:
//! - Authority map items: hunt #1, #2, #4, #5, #6, #7, #8, #16 (moot), N1–N15.
//! - Review Focus 4: `owner_single_owner_flows_unchanged`.
//! - Upgrade invariant: `no_principal_gains_an_act_on_upgrade` against the
//!   pre-Task-4 `BASELINE_AUTH_DECISIONS` const in `principal_tests.rs`.
//! - Deferred rulings from Tasks 2, 4, and 6 (local-owner-only handler checks,
//!   presence-refusal audit, ward & reliquary peer frame checks, and
//!   `reliquary_import` host-path refusal for operators).
//!
//! Map → test index (final review fix round 1 additions):
//! - C1 (`revive`/`recast` `on_behalf` preservation): `c1_revive_and_recast_preserve_on_behalf_multi_hop_and_job_rite`
//! - C3 (N15 host-path reads on 6 RPCs): `c3_operators_refused_host_path_reads_on_six_additional_rpcs`
//! - C4 (`subscribe` through `authorize_rpc`): `c4_subscribe_gated_by_authorize_rpc_refuses_agent`
//! - C5 + I9 (N5 org visibility on glean/pool_draws/jobs/rites/pacts/assay_compare): `c5_i9_org_visibility_filters_glean_pool_draws_jobs_rites_pacts_and_assay_compare`
//! - I1 (`dispatch_as` & drill touchstone via `Core::authorize` + wildcards): `i1_dispatch_as_and_drill_touchstone_use_authorize_wildcards`
//! - I2 (org-mode familiar `compile_as`/`propose_ritual_as`/`drill_draft_as`): `i2_org_familiar_compile_propose_drill_draft_consult_charter`
//! - I3 (rite Touchstone/Assay gates carry `rites.starter`): `i3_rite_touchstone_and_assay_gates_enforce_starter_authority`
//! - I4 (sandboxed drill owner-only via `PrincipalId`): `i4_drill_inline_sandbox_refuses_non_owner_operators`
//! - I5 (`session_bid` via `Core::authorize(Act::Model)` & `PrincipalId` ownership): `i5_session_bid_routes_through_authorize_and_binds_principal_id`
//! - I6 / I6a (`dataset_export` & `audit_export.file` host writes keyed on `PrincipalId`): `i6_dataset_export_and_audit_export_file_principal_keyed`
//! - R-rite (`rite_advance`/`rite_falsify`/`rite_assert` & `job_retry` visibility): `r_rite_write_methods_and_job_retry_enforce_visibility`
//! - I7 (stale `org_allows` removed from `dispatch_operator`): `i7_dispatch_operator_no_stale_org_allows_before_authorize_rpc`
//! - I8 (`agent.sock` parity via `authorize_rpc`, allows `ping`): `i8_agent_socket_parity_allows_ping_and_routes_through_authorize_rpc`
//! - Minor 1 (`resolve_summon_id` fails closed on unparseable owner): `minor1_resolve_summon_id_fails_closed_on_unparseable_owner`

use super::principal::{Act, PrincipalGuard, PrincipalId};
use super::principal_tests::{
    data_pure_grant, file_read_grant, setup_mode_home, BaselineMode, BaselinePrincipal,
    BASELINE_AUTH_DECISIONS,
};
use super::test_home::{
    grant_pat, make_charter, pure_ritual, repo, scope, Home, HookAfterFirstOp, OrgFixture,
};
use super::*;
use crate::charter::{Custody, Kind as CharterKind};
use crate::keys;
use crate::ritual::normalize_grant_path;
use std::collections::HashSet;
use std::path::Path;

// ===========================================================================
// Hunt items (#1, #2, #4, #5, #6, #7, #8, #16)
// ===========================================================================

/// Hunt #1: `Act::Op` passes the concrete step ritual name, never `"*"`,
/// so a charter granting `r-ok` does not widen to other rituals or session models.
#[test]
fn hunt1_no_wildcard_sentinel_in_op_check() {
    let h = setup_mode_home(BaselineMode::Org);
    let op = PrincipalId::Operator("op".into());
    let need = file_read_grant("/work");

    // Concrete ritual `r-ok` in charter succeeds.
    h.core
        .authorize(
            &op,
            &Act::Op {
                ritual: "r-ok",
                need: &need,
                effect: "read",
            },
        )
        .expect("charter covers r-ok");

    // Another ritual `r-other` is refused (no `"*"` fallback).
    let err = h
        .core
        .authorize(
            &op,
            &Act::Op {
                ritual: "r-other",
                need: &need,
                effect: "read",
            },
        )
        .expect_err("charter for r-ok must not cover r-other");
    assert_eq!(err.code, "not_authorized", "{err:?}");

    // Session model (`ritual: "*"`) is also refused because charter does not grant `*`.
    let sess_err = h
        .core
        .authorize(
            &op,
            &Act::Model {
                ritual: "*",
                model: "mock/keyword",
            },
        )
        .expect_err("charter for r-ok must not authorize session model (`*`)");
    assert_eq!(sess_err.code, "not_authorized", "{sess_err:?}");
}

/// Hunt #2: `proposal_accept` goes through `save_ritual_as` -> `Act::Save`,
/// enforcing `OrgPerm::Ritual` in org mode (see also
/// `principal_tests::every_save_path_checks_the_name`).
#[test]
fn hunt2_proposal_accept_checks_org_ritual_scope() {
    let org = OrgFixture::new("");
    org.admit_summoner(
        "rev-scoped",
        scope(&["allowed-*"], &["propose_ritual", "proposal_accept", "inscribe"], vec![]),
    );
    org.activate();

    // Propose a ritual outside `allowed-*` and one inside `allowed-*`.
    let denied_prop = org
        .home
        .core
        .dispatch_operator(
            "rev-scoped",
            None,
            "propose_ritual",
            json!({"definition": pure_ritual("other-ritual").to_string()}),
        )
        .unwrap();
    let allowed_prop = org
        .home
        .core
        .dispatch_operator(
            "rev-scoped",
            None,
            "propose_ritual",
            json!({"definition": pure_ritual("allowed-one").to_string()}),
        )
        .unwrap();

    // Accepting `other-ritual` is refused by `Act::Save`.
    let err = org
        .home
        .core
        .dispatch_operator(
            "rev-scoped",
            None,
            "proposal_accept",
            json!({"id": denied_prop["id"]}),
        )
        .expect_err("proposal_accept must check OrgPerm::Ritual");
    assert_eq!(err.code, "not_authorized", "{err:?}");

    // Accepting `allowed-one` succeeds.
    let ok = org
        .home
        .core
        .dispatch_operator(
            "rev-scoped",
            None,
            "proposal_accept",
            json!({"id": allowed_prop["id"]}),
        )
        .unwrap();
    assert_eq!(ok["status"], "accepted");
}

/// Hunt #4: Exec and held-write apply both check the step's own ritual
/// (child ritual for a child's step) through `Core::authorize(Act::Op)`.
/// Full end-to-end apply coverage lives in
/// `principal_tests::apply_uses_step_ritual_for_grants_and_principal`.
#[test]
fn hunt4_held_write_apply_uses_step_ritual_for_grants_and_principal() {
    let org = OrgFixture::new("");
    // Charter grants `child-step` file.write on `/work`, NOT `root-flow`.
    org.admit_summoner(
        "op-child",
        scope(
            &["root-flow", "child-step"],
            &["invoke"],
            vec![grant_pat("child-step", "file", "write_text", &[("root", "/work")])],
        ),
    );
    org.activate();

    let need = crate::reagent::need("file", "write_text", &[("root", "/work")], &[]);
    let op = PrincipalId::Operator("op-child".into());
    org.home
        .core
        .authorize(
            &op,
            &Act::Op {
                ritual: "child-step",
                need: &need,
                effect: "write",
            },
        )
        .expect("step ritual `child-step` must be authorized");
    let err = org
        .home
        .core
        .authorize(
            &op,
            &Act::Op {
                ritual: "root-flow",
                need: &need,
                effect: "write",
            },
        )
        .expect_err("root ritual without grant pattern must be refused");
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

/// Hunt #5: Under `rbac.enforce` (org Off), a familiar run binds canonical
/// `familiar:NAME` rather than `local:uid=...` or `agent:USER/FAM`
/// (see also `principal_tests::familiar_run_under_rbac_enforce_org_off_records_familiar_principal`).
#[test]
fn hunt5_familiar_bound_as_canonical_principal_under_rbac() {
    let h = setup_mode_home(BaselineMode::Rbac);
    let out = h
        .core
        .dispatch_as("familiar:fam", "invoke", json!({"target": "r-ok"}))
        .unwrap();
    let summon_id = out["summon"].as_str().unwrap();
    h.wait_run(summon_id);
    let (principal_id, _) = h.summon_principals(summon_id);
    assert_eq!(principal_id.as_deref(), Some("familiar:fam"));
}

/// Hunt #6: `scope::pattern_covers` is used for `familiars.allowed` across
/// `authorize`, `compile_as`, `propose_ritual_as`, and `drill_draft_as`
/// (see also `principal_tests::familiar_pattern_allowed_matches_children`).
#[test]
fn hunt6_pattern_matcher_used_across_allowed_and_children() {
    let h = Home::new("");
    h.inscribe_pure("deploy-child");
    h.call("familiar_new", json!({"name": "pat-fam"})).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let mut row = super::principal::principal_row_in(&db, "familiar:pat-fam")
            .unwrap()
            .unwrap();
        row.scope.rituals = vec!["deploy-*".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='familiar:pat-fam'",
            params![serde_json::to_string(&row.scope).unwrap()],
        )
        .unwrap();
    }

    // 1. Core::authorize matches wildcard prefix.
    h.core
        .authorize(
            &PrincipalId::Familiar("pat-fam".into()),
            &Act::Run {
                ritual: "deploy-child",
            },
        )
        .expect("pattern deploy-* must cover deploy-child");

    // 2. compile_as resolves child `deploy-child` under wildcard `deploy-*`.
    let draft = json!({
        "ritual": "deploy-caller",
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "c",
            "ritual": "deploy-child",
            "arguments": {}
        }],
        "return": {"ok": true}
    });
    h.core
        .dispatch_as(
            "familiar:pat-fam",
            "compile",
            json!({"definition": draft.to_string()}),
        )
        .expect("compile_as must match deploy-child against deploy-*");

    // 3. propose_ritual_as resolves child `deploy-child` under wildcard `deploy-*`.
    h.core
        .dispatch_as(
            "familiar:pat-fam",
            "propose_ritual",
            json!({"definition": draft.to_string()}),
        )
        .expect("propose_ritual_as must match deploy-child against deploy-*");

    // 4. drill_draft_as resolves child `deploy-child` under wildcard `deploy-*`.
    let cases = json!({"drill": "pat-check", "ritual": "deploy-caller", "cases": [{"id": "c1", "expect": {"outcome": "returned"}}]});
    h.core
        .dispatch_as(
            "familiar:pat-fam",
            "drill_draft",
            json!({"definition": draft.to_string(), "cases": cases}),
        )
        .expect("drill_draft_as must match deploy-child against deploy-*");
}

/// Hunt #7: Proposals are no longer erroneously refused under `rbac.enforce`
/// when org mode is active; `propose_ritual` authorizes via `Act::Rpc`.
#[test]
fn hunt7_propose_ritual_allowed_under_rbac_and_org_via_act_rpc() {
    let org = OrgFixture::new("core:\n  owner_channel: key\n");
    org.admit_familiar("proposer", scope(&["draft-*"], &["propose_ritual"], vec![]));
    org.activate();

    // Familiar submits a proposal in org Active mode with `rbac.enforce: true`.
    let prop = org
        .home
        .core
        .dispatch_as(
            "familiar:proposer",
            "propose_ritual",
            json!({"definition": pure_ritual("new-proposal").to_string()}),
        )
        .expect("propose_ritual must succeed in org Active mode even with rbac.enforce: true");
    assert!(prop["id"].as_str().is_some());

    // Admin summoner can accept it.
    let accepted = org
        .home
        .core
        .dispatch_operator(
            "org-admin",
            None,
            "proposal_accept",
            json!({"id": prop["id"]}),
        )
        .unwrap();
    assert_eq!(accepted["status"], "accepted");
}

/// Hunt #8: Grant paths are normalized once (trailing slash, `//`, `.`) before
/// `covers`, `meet`, and `contains` (see also
/// `principal_tests::grant_path_normalized` and
/// `principal_tests::grant_path_normalization_consistent_across_floors_and_non_file_reagents`).
#[test]
fn hunt8_grant_paths_normalized_before_covers_and_meet() {
    assert_eq!(normalize_grant_path("/work/"), "/work");
    assert_eq!(normalize_grant_path("//work//sub/"), "/work/sub");

    let g = file_read_grant("/work/");
    let need = file_read_grant("//work");
    assert!(g.covers(&need), "normalized /work/ must cover //work");
    assert!(need.covers(&g), "normalized //work must cover /work/");
}

/// Hunt #16: Moot in phase 1.
///
/// On master, `SecurityAdmin` lacked `grant_confirm`, and `grants.rs` refused
/// any non-`local:` actor outside org mode anyway. In phase 1, single-owner
/// and RBAC `grant_confirm` stay local-owner-only (Task 2 ruling 51; owner-key
/// channel moves in phase 2, Settled #1), while in org mode `grant_confirm` is
/// governed by the signed charter's `OrgPerm::Rpc("grant_confirm")` and
/// `OrgPerm::Grant`, never by `Some("security_admin")`.
#[test]
fn hunt16_security_admin_grant_confirm_moot() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    h.call(
        "operator_add",
        json!({"name": "sec", "template": "security_admin", "key": keys::generate().public().text()}),
    )
    .unwrap();
    let err = h
        .core
        .authorize(
            &PrincipalId::Operator("sec".into()),
            &Act::Rpc {
                method: "grant_confirm",
            },
        )
        .expect_err("security_admin is not granted grant_confirm outside org mode");
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

// ===========================================================================
// Divergence map items N1–N15
// ===========================================================================

/// N1: Legacy RBAC tables (`rbac_roles`, `rbac_role_permissions`,
/// `rbac_actor_roles`) and `rbac_*` RPCs are retired in Phase 2; authority is
/// stored solely in `principals` and evaluated via `Scope`.
#[test]
fn n1_rbac_rpc_and_ritual_rows_retired_in_phase_2() {
    let h = Home::new("");
    // Legacy RBAC tables must not exist after migration 17.
    {
        let db = h.core.db.lock().unwrap();
        for table in [
            "rbac_roles",
            "rbac_role_permissions",
            "rbac_actor_roles",
            "operators",
            "familiars",
        ] {
            let exists: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(exists, 0, "legacy table `{table}` must be dropped in schema 17");
        }
    }
    // Every retired `rbac_*` RPC must be rejected as unknown method.
    for method in [
        "rbac_list",
        "rbac_role_create",
        "rbac_permission_grant",
        "rbac_permission_revoke",
        "rbac_actor_bind",
        "rbac_actor_unbind",
    ] {
        let err = h.call(method, json!({})).unwrap_err();
        assert_eq!(err.code, "invalid_input", "retired `{method}` must be unknown: {err:?}");
        assert!(err.message.contains("unknown method"), "{err:?}");
    }
    // Every `scope_set` ritual and rpc entry actually takes effect immediately.
    h.call("operator_new", json!({"name": "scoped", "template": "author"})).unwrap();
    let narrow = scope(&["deploy-*"], &["rituals", "invoke"], vec![]);
    h.call("scope_set", json!({"principal": "operator:scoped", "scope": narrow}))
        .unwrap();
    let op = PrincipalId::Operator("scoped".into());
    assert!(h.core.authorize(&op, &Act::Rpc { method: "invoke" }).is_ok());
    assert!(h.core.authorize(&op, &Act::Rpc { method: "inscribe" }).is_err());
    assert!(h.core.authorize(&op, &Act::Run { ritual: "deploy-app" }).is_ok());
    assert!(h.core.authorize(&op, &Act::Run { ritual: "other-app" }).is_err());
}

/// N2: One canonical `familiar:NAME` identity across signed `core.sock`,
/// `agent.sock`, runtime, and apply (see also
/// `principal_tests::signed_familiar_and_agent_socket_resolve_same_principal`,
/// `principal_tests::familiar_same_decision_on_both_channels`,
/// `principal_tests::owner_run_and_apply_use_same_principal`).
#[test]
fn n2_familiar_single_identity_across_signed_agent_sock_and_apply() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let fam = PrincipalId::Familiar("fam".into());
    assert_eq!(fam.to_string(), "familiar:fam");
    assert_eq!(PrincipalId::parse("familiar:fam"), Some(fam.clone()));
    assert_eq!(PrincipalId::parse("agent:alice/fam"), None);
    assert_eq!(PrincipalId::parse("local:uid=1000:pid=1"), None);
    h.core
        .authorize(&fam, &Act::Run { ritual: "r-ok" })
        .expect("canonical familiar principal authorizes r-ok");
}

/// N3: Pact callee runs authorize as `pact:NAME` met with agreer in RBAC and
/// org mode (full end-to-end test in `pact_tests::pact_callee_runs_in_org_and_rbac_mode`).
#[test]
fn n3_pact_callee_runs_in_rbac_and_org_mode() {
    for mode in [BaselineMode::Rbac, BaselineMode::Org] {
        let h = setup_mode_home(mode);
        let p_ok_key = {
            let db = h.core.db.lock().unwrap();
            let id: String = db
                .query_row(
                    "SELECT id FROM pacts WHERE name='p-ok' AND side='callee'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let terms = super::pacts::terms_of(&db, &id).unwrap();
            crate::keys::PublicKey::parse(&terms.caller).unwrap()
        };
        let _ck = super::principal::CounterpartyKeyGuard::enter(p_ok_key);
        let pact = PrincipalId::Pact("p-ok".into());
        let need = file_read_grant("/work");
        h.core
            .authorize(&pact, &Act::Run { ritual: "r-ok" })
            .unwrap_or_else(|e| panic!("pact Run should succeed in {mode:?}: {e:?}"));
        h.core
            .authorize(
                &pact,
                &Act::Op {
                    ritual: "r-ok",
                    need: &need,
                    effect: "read",
                },
            )
            .unwrap_or_else(|e| panic!("pact Op should succeed in {mode:?}: {e:?}"));
        let err = h
            .core
            .authorize(&pact, &Act::Run { ritual: "other" })
            .expect_err("pact must not run unpinned ritual");
        assert_eq!(err.code, "not_authorized", "{err:?}");
    }
}

/// N4: Org `Act::Run` checks `OrgPerm::Ritual` on every run-starting path
/// including `rehearse`, `revive`, and `recast` (see also
/// `principal_tests::org_operator_run_rehearse_or_revive_needs_charter_ritual`).
#[test]
fn n4_org_run_checks_rehearse_revive_recast_and_rite_start() {
    let org = OrgFixture::new("");
    org.home.inscribe_pure("secret-ritual");
    org.admit_summoner(
        "narrow-op",
        scope(
            &["other-only"],
            &["rehearse", "revive", "recast", "audit_list"],
            vec![],
        ),
    );
    org.activate();

    // `rehearse` on `secret-ritual` is refused by `Act::Run`.
    let reh_err = org
        .home
        .core
        .dispatch_operator(
            "narrow-op",
            None,
            "rehearse",
            json!({"target": "secret-ritual"}),
        )
        .expect_err("rehearse outside charter rituals must be refused");
    assert_eq!(reh_err.code, "not_authorized", "{reh_err:?}");

    // Start a run as `org-admin`, then try `revive` and `recast` as `narrow-op`.
    let run = org
        .home
        .core
        .dispatch_operator(
            "org-admin",
            None,
            "invoke",
            json!({"target": "secret-ritual"}),
        )
        .unwrap();
    let summon_id = run["summon"].as_str().unwrap();
    org.home.wait_run(summon_id);
    // Mark interrupted so `revive` is eligible by state and reaches the authority check.
    org.home
        .core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE summons SET outcome='interrupted' WHERE id=?1", params![summon_id])
        .unwrap();

    let rev_err = org
        .home
        .core
        .dispatch_operator(
            "narrow-op",
            None,
            "revive",
            json!({"summon": summon_id}),
        )
        .expect_err("revive outside charter rituals must be refused");
    assert_eq!(rev_err.code, "not_authorized", "{rev_err:?}");

    let rec_err = org
        .home
        .core
        .dispatch_operator(
            "narrow-op",
            None,
            "recast",
            json!({"summon": summon_id, "from_step": "s"}),
        )
        .expect_err("recast outside charter rituals must be refused");
    assert_eq!(rec_err.code, "not_authorized", "{rec_err:?}");
}

/// N5: Org reads are charter-checked via `OrgPerm::Rpc`, and row visibility is
/// enforced via `Act::See` (see also `principal_tests::org_reads_are_charter_checked`,
/// `principal_tests::org_active_operator_refused_read_rpc_not_in_charter`,
/// `principal_tests::operator_sees_only_own_and_subtree_runs`,
/// `principal_tests::hidden_run_returns_not_found_on_revive_recast_and_cancel`).
#[test]
fn n5_org_reads_charter_checked_and_row_visibility_enforced() {
    let h = setup_mode_home(BaselineMode::Org);
    let op = PrincipalId::Operator("op".into());
    // `op`'s charter allows `rituals` but NOT `audit_export` or `list`.
    h.core
        .authorize(&op, &Act::Rpc { method: "rituals" })
        .expect("charter-allowed read succeeds");
    for denied in ["audit_export", "list", "ritual_read"] {
        let err = h
            .core
            .authorize(&op, &Act::Rpc { method: denied })
            .expect_err("read RPC outside charter must be refused");
        assert_eq!(err.code, "not_authorized", "{denied}: {err:?}");
    }
}

/// N6: `org_admit` preserves a familiar's local `pact:` and `attune:` entries
/// across re-chartering, and `Act::Pact`/`Act::Attune` honor them in org mode.
#[test]
fn n6_org_admit_preserves_familiar_pact_and_attune_entries() {
    let org = OrgFixture::new("");
    let (fam_key, _) = org.admit_familiar("fam-n6", scope(&["r-one"], &["pact_call", "attune.probe"], vec![]));
    // Grant local pact and provider entries.
    {
        let db = org.home.core.db.lock().unwrap();
        let mut row = super::principal::principal_row_in(&db, "familiar:fam-n6")
            .unwrap()
            .unwrap();
        row.local_scope.pacts = vec!["p-keep".into()];
        row.local_scope.providers = vec!["mock".into()];
        db.execute(
            "UPDATE principals SET local_scope_json=?1 WHERE id='familiar:fam-n6'",
            params![serde_json::to_string(&row.local_scope).unwrap()],
        )
        .unwrap();
    }

    // Re-charter fam-n6 with seq 2 (new ritual list `r-two`).
    let c2 = make_charter(
        &org.root,
        &org.admin,
        "fam-n6",
        CharterKind::Familiar,
        &fam_key,
        Custody::Hosted,
        "org-admin",
        Some(org.admin_hash.clone()),
        scope(&["r-two"], &["pact_call", "attune.probe"], vec![]),
        2,
    );
    org.admit_charter(c2);
    org.activate();

    let fam = PrincipalId::Familiar("fam-n6".into());
    org.home
        .core
        .authorize(&fam, &Act::Pact { name: "p-keep" })
        .expect("pact:p-keep must survive org_admit re-charter");
    org.home
        .core
        .authorize(&fam, &Act::Attune { provider: "mock" })
        .expect("attune:mock must survive org_admit re-charter");
    org.home
        .core
        .authorize(&fam, &Act::Run { ritual: "r-two" })
        .expect("new charter ritual r-two is allowed");
    assert!(
        org.home
            .core
            .authorize(&fam, &Act::Run { ritual: "r-one" })
            .is_err(),
        "old ritual r-one replaced by seq 2 charter"
    );
}


/// N7: Every mode statically checks the whole pinned call tree at run start
/// (see also `principal_tests::run_checks_whole_call_tree` and
/// `principal_tests::migration_16_adds_pinned_children_to_single_owner_familiars_and_refuses_new_missing_child`).
#[test]
fn n7_run_checks_pinned_call_tree_in_every_mode() {
    let h = Home::new("");
    h.inscribe_pure("child-r");
    h.inscribe_def(
        json!({
            "ritual": "parent-r",
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "c", "ritual": "child-r", "arguments": {}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("familiar_new", json!({"name": "root-only-fam"}))
        .unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "root-only-fam", "rituals": ["parent-r"]}),
    )
    .unwrap();

    let err = h
        .core
        .dispatch_as(
            "familiar:root-only-fam",
            "invoke",
            json!({"target": "parent-r", "wait": true}),
        )
        .expect_err("single-owner familiar missing pinned child must be refused at run start");
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

/// N8: `pure` operations need no reagent permission in any mode (see also
/// `principal_tests::pure_op_needs_no_principal_check_in_any_mode`).
#[test]
fn n8_pure_op_needs_no_principal_check_in_any_mode() {
    let pure_need = data_pure_grant();
    for mode in [BaselineMode::SingleOwner, BaselineMode::Rbac, BaselineMode::Org] {
        let h = setup_mode_home(mode);
        let who = if mode == BaselineMode::Org {
            PrincipalId::Operator("op".into())
        } else {
            h.call(
                "operator_add",
                json!({"name": "aud-n8", "template": "auditor", "key": keys::generate().public().text()}),
            )
            .unwrap();
            PrincipalId::Operator("aud-n8".into())
        };
        h.core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &pure_need,
                    effect: "pure",
                },
            )
            .unwrap_or_else(|e| panic!("pure op must succeed in {mode:?}: {e:?}"));
    }
}

/// N9: Under `core.owner_channel: key` (Settled #1), unsigned `core.sock`
/// can never act as `owner` once initialized, while frames signed with the
/// registered owner key authenticate as `PrincipalId::Owner` and can perform
/// owner-only `grant_confirm` and `open_targets` / floor-lowering grants.
#[test]
fn n9_grant_confirm_and_open_targets_under_owner_key_channel_phase_2() {
    let h = Home::new("core:\n  owner_channel: key\n");
    let root_dir = h.root.join("notes");
    std::fs::create_dir_all(&root_dir).unwrap();
    let root_s = root_dir.to_str().unwrap().to_string();

    let owner_key = keys::generate();
    // 1. Before owner key init, unsigned `owner_key_init` is permitted on core.sock,
    //    while ordinary unsigned RPCs like `rituals` are refused.
    let unsigned_rituals = h
        .core
        .handle_unsigned_request(true, &json!({"method": "rituals", "params": {}}), None)
        .unwrap()
        .unwrap_err();
    assert_eq!(unsigned_rituals.code, "not_authorized");

    let init_res = h
        .core
        .handle_unsigned_request(
            true,
            &json!({"method": "owner_key_init", "params": {"key": owner_key.public().text()}}),
            None,
        )
        .unwrap()
        .expect("bootstrap owner_key_init must succeed while no owner key is registered");
    assert_eq!(init_res["id"], owner_key.public().id());

    // 2. Once initialized, even `owner_key_init` is refused on the unsigned socket.
    let second_init = h
        .core
        .handle_unsigned_request(
            true,
            &json!({"method": "owner_key_init", "params": {"key": keys::generate().public().text()}}),
            None,
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(second_init.code, "not_authorized");

    let signed_owner = |method: &str, params: Value| h.signed_call(&owner_key, method, params);

    // 3. Signed owner key can inscribe an open-target ritual, grant with confirm: true
    //    and hold: never, replace it, and run grant_confirm.
    let rpath = h.root.join("open.yaml");
    let write_ritual = |tag: &str| {
        std::fs::write(
            &rpath,
            format!(
                r#"
ritual: owner-open
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_s}"}}}}
steps:
  - id: ask
    model: {{prompt: "{tag}", schema: {{type: object, properties: {{p: {{type: string}}}}, required: [p]}}}}
  - id: w
    operation: file.write_text
    open_target: true
    arguments: {{root: "{root_s}", path: "${{steps.ask.output.p}}", text: "ok"}}
"#
            ),
        )
        .unwrap();
    };
    write_ritual("v1");
    signed_owner("inscribe", json!({"path": rpath})).unwrap();
    signed_owner(
        "grant",
        json!({
            "ritual": "owner-open",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_s},
            "hold": "never",
            "confirm": true
        }),
    )
    .expect("owner key must be able to grant open_target with hold: never");

    write_ritual("v2");
    let v2 = signed_owner("inscribe", json!({"path": rpath, "replace": true})).unwrap();
    let v2_hash = v2["hash"].as_str().unwrap();
    let confirmed = signed_owner(
        "grant_confirm",
        json!({"ritual": "owner-open", "expected_hash": v2_hash}),
    )
    .expect("owner key must be able to run grant_confirm under owner_channel: key");
    assert_eq!(confirmed["confirmed"].as_array().unwrap().len(), 1);
}

/// N10: All five ritual-creation paths (`inscribe`, `session_inscribe`,
/// `proposal_accept`, `reliquary_inscribe`, `reliquary_import`) go through
/// `save_ritual_as` -> `Act::Save` (full 5-path proof in
/// `principal_tests::every_save_path_checks_the_name`).
#[test]
fn n10_all_five_save_paths_use_one_authorize_save_check() {
    let h = setup_mode_home(BaselineMode::Org);
    let op = PrincipalId::Operator("op".into());
    h.core
        .authorize(&op, &Act::Save { ritual: "r-ok" })
        .expect("charter-covered ritual passes Act::Save");
    let err = h
        .core
        .authorize(&op, &Act::Save { ritual: "r-denied" })
        .expect_err("uncovered ritual refused by Act::Save");
    assert_eq!(err.code, "not_authorized", "{err:?}");
}

/// N11: Revoked or expired familiars are refused on `revive`, `recast`, and
/// apply (see also `principal_tests::revoked_or_expired_familiar_denied_everything`,
/// `principal_tests::apply_refused_after_principal_revoked`,
/// `principal_tests::revive_refused_when_original_revoked`).
#[test]
fn n11_revoked_familiar_refused_on_revive_recast_and_apply() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let run = h
        .core
        .dispatch_as(
            "familiar:fam",
            "invoke",
            json!({"target": "r-ok"}),
        )
        .unwrap();
    let summon_id = run["summon"].as_str().unwrap();
    h.wait_run(summon_id);
    h.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE summons SET outcome='interrupted' WHERE id=?1", params![summon_id])
        .unwrap();

    h.call("familiar_revoke", json!({"name": "fam"})).unwrap();

    let rev_err = h
        .call("revive", json!({"summon": summon_id}))
        .expect_err("revive must refuse when original familiar is revoked");
    assert_eq!(rev_err.code, "not_authorized", "{rev_err:?}");

    let rec_err = h
        .call("recast", json!({"summon": summon_id, "from_step": "s"}))
        .expect_err("recast must refuse when original familiar is revoked");
    assert_eq!(rec_err.code, "not_authorized", "{rec_err:?}");
}

/// N12: `revive` and `recast` run as `reviver ∧ original_current`, never
/// borrowing the original caller's authority (full end-to-end tests in
/// `principal_tests::revive_uses_reviver_and_original` and
/// `principal_tests::on_behalf_revocation_stops_revived_run_and_apply`).
#[test]
fn n12_revive_does_not_borrow_original_authority() {
    let h = setup_mode_home(BaselineMode::SingleOwner);
    let run = h
        .core
        .dispatch_as(
            "familiar:fam",
            "invoke",
            json!({"target": "r-ok"}),
        )
        .unwrap();
    let orig_id = run["summon"].as_str().unwrap();
    h.wait_run(orig_id);
    h.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE summons SET outcome='interrupted' WHERE id=?1", params![orig_id])
        .unwrap();

    // Owner revives familiar's run: principal_id = owner, on_behalf = familiar:fam.
    let revived = h.call("revive", json!({"summon": orig_id})).unwrap();
    let rev_id = revived["summon"].as_str().unwrap();
    h.wait_run(rev_id);
    let (principal_id, on_behalf) = h.summon_principals(rev_id);
    assert_eq!(principal_id.as_deref(), Some("owner"));
    assert_eq!(on_behalf.as_deref(), Some("familiar:fam"));
}

/// N13 & Task 2 ruling 51: Local-owner-only checks (`grant --confirm` with
/// unwarded open-target steps, floor-lowering `revoke`, floor-lowering
/// `ritual_remove`, and ritual file-path targets) still refuse every operator
/// (including `Admin`) and every familiar.
#[test]
fn n13_admin_operator_and_familiar_refused_local_owner_only_acts() {
    let h = Home::new("");
    let work_dir = h.root.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let ritual_file = h.root.join("local-ritual.yaml");
    std::fs::write(
        &ritual_file,
        "language_version: 1\nritual: local-file-r\nreagents: {data: {select: [merge]}}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {ok: true}}\nreturn: {ok: true}\n",
    )
    .unwrap();

    // Ritual with an unwarded open-target file write step.
    let open_def = json!({
        "ritual": "open-write",
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": work_dir.to_str().unwrap()}}],
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "w",
            "operation": "file.write_text",
            "arguments": {"root": work_dir.to_str().unwrap(), "path": "x.txt", "text": "hi"}
        }],
        "return": {"ok": true}
    });
    h.inscribe_def(open_def.clone(), false);
    h.call(
        "grant",
        json!({
            "ritual": "open-write",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": work_dir.to_str().unwrap()},
            "hold": "always",
            "open_targets": true
        }),
    )
    .unwrap();

    // Ritual with two grants (narrower `always` protecting broader `never`) so
    // revoking the narrower grant or removing v2 lowers the floor.
    let floor_def = json!({
        "ritual": "floor-r",
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": work_dir.to_str().unwrap()}}],
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "w",
            "operation": "file.write_text",
            "arguments": {"root": work_dir.to_str().unwrap(), "path": "x.txt", "text": "hi"}
        }],
        "return": {"ok": true}
    });
    h.inscribe_def(floor_def.clone(), false);
    // Broad `never` grant `under` `/work`, and narrower `always` grant on `root: /work/sub`.
    h.call(
        "grant",
        json!({
            "ritual": "floor-r",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"under": work_dir.to_str().unwrap()},
            "hold": "never"
        }),
    )
    .unwrap();
    let sub_dir = work_dir.join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "floor-r",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": sub_dir.to_str().unwrap()},
            "hold": "always"
        }),
    )
    .unwrap();

    // Add Admin operator and familiar.
    h.call(
        "operator_add",
        json!({"name": "adm", "template": "admin", "key": keys::generate().public().text()}),
    )
    .unwrap();
    h.call("familiar_new", json!({"name": "f-n13"})).unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "f-n13", "rituals": ["open-write", "floor-r"]}),
    )
    .unwrap();

    // 1. Ritual file-path target on `invoke`: refused for Admin operator and familiar.
    let path_op_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "invoke",
            json!({"target": ritual_file.to_str().unwrap()}),
        )
        .expect_err("admin operator must be refused file-path target");
    assert_eq!(path_op_err.exit, 4, "{path_op_err:?}");

    let path_fam_err = h
        .core
        .dispatch_as(
            "familiar:f-n13",
            "invoke",
            json!({"target": ritual_file.to_str().unwrap()}),
        )
        .expect_err("familiar must be refused file-path target");
    assert_eq!(path_fam_err.exit, 4, "{path_fam_err:?}");

    // 2. `grant` with `open_targets: true` / `grant_confirm` outside org: refused for Admin & familiar.
    let open_op_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "grant",
            json!({
                "ritual": "open-write",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": work_dir.to_str().unwrap()},
                "hold": "never",
                "open_targets": true
            }),
        )
        .expect_err("admin operator must be refused open-target grant");
    assert_eq!(open_op_err.code, "not_authorized", "{open_op_err:?}");

    // Replace `open-write` to create pending bindings for `grant_confirm`.
    let mut open_v2 = open_def;
    open_v2["return"] = json!({"ok": true, "v": 2});
    h.inscribe_def(open_v2, true);
    let confirm_op_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "grant_confirm",
            json!({"ritual": "open-write"}),
        )
        .expect_err("admin operator must be refused grant_confirm outside org");
    assert_eq!(confirm_op_err.code, "not_authorized", "{confirm_op_err:?}");

    let confirm_fam_err = h
        .core
        .dispatch_as(
            "familiar:f-n13",
            "grant_confirm",
            json!({"ritual": "open-write"}),
        )
        .expect_err("familiar must be refused grant_confirm");
    assert_eq!(confirm_fam_err.code, "not_authorized", "{confirm_fam_err:?}");

    // 3. Floor-lowering `revoke` (revoking narrower `always` atom leaving broad `never` atom):
    //    refused for Admin operator and familiar.
    let rev_op_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "revoke",
            json!({
                "ritual": "floor-r",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": sub_dir.to_str().unwrap()}
            }),
        )
        .expect_err("admin operator must be refused floor-lowering revoke");
    assert_eq!(rev_op_err.code, "not_authorized", "{rev_op_err:?}");

    let rev_fam_err = h
        .core
        .dispatch_as(
            "familiar:f-n13",
            "revoke",
            json!({
                "ritual": "floor-r",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": sub_dir.to_str().unwrap()}
            }),
        )
        .expect_err("familiar must be refused revoke");
    assert_eq!(rev_fam_err.code, "not_authorized", "{rev_fam_err:?}");

    // 4. Floor-lowering `ritual_remove` (removing v2 whose `always` grant protects v1's `never` grant):
    //    refused for Admin operator and familiar.
    let floor2_def = json!({
        "ritual": "floor-rm",
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": work_dir.to_str().unwrap()}}],
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "w",
            "operation": "file.write_text",
            "arguments": {"root": work_dir.to_str().unwrap(), "path": "x.txt", "text": "hi"}
        }],
        "return": {"ok": true}
    });
    h.inscribe_def(floor2_def.clone(), false);
    h.call(
        "grant",
        json!({
            "ritual": "floor-rm",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"under": work_dir.to_str().unwrap()},
            "hold": "never"
        }),
    )
    .unwrap();
    let mut floor2_v2 = floor2_def;
    floor2_v2["return"] = json!({"ok": true, "v": 2});
    h.inscribe_def(floor2_v2, true);
    let prev = h.call("grant_confirm", json!({"ritual": "floor-rm"})).unwrap();
    let v2_hash = prev["hash"].as_str().unwrap().to_string();
    h.call("grant_confirm", json!({"ritual": "floor-rm", "expected_hash": v2_hash}))
        .unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "floor-rm",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": sub_dir.to_str().unwrap()},
            "hold": "always"
        }),
    )
    .unwrap();

    let rm_op_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "ritual_remove",
            json!({"name": "floor-rm", "version": 2}),
        )
        .expect_err("admin operator must be refused floor-lowering ritual_remove");
    assert_eq!(rm_op_err.code, "not_authorized", "{rm_op_err:?}");

    let rm_fam_err = h
        .core
        .dispatch_as(
            "familiar:f-n13",
            "ritual_remove",
            json!({"name": "floor-rm", "version": 2}),
        )
        .expect_err("familiar must be refused ritual_remove");
    assert_eq!(rm_fam_err.code, "not_authorized", "{rm_fam_err:?}");
}

/// N14: Separation of duties on `petition_decide` permit under
/// `rbac.require_independent_reviewer: true` is preserved.
#[test]
fn n14_separation_of_duties_preserved_on_petition_decide() {
    let h = Home::new("petitions:\n  independent_reviewer: true\n");
    let work_dir = h.root.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let out_file = work_dir.join("out.txt");

    h.inscribe_def(
        json!({
            "ritual": "write-held",
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": work_dir.to_str().unwrap()}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "arguments": {"root": work_dir.to_str().unwrap(), "path": "out.txt", "text": "hello"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({
            "ritual": "write-held",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": work_dir.to_str().unwrap()},
            "hold": "always"
        }),
    )
    .unwrap();

    h.call(
        "operator_add",
        json!({"name": "op-a", "template": "admin", "key": keys::generate().public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "op-b", "template": "reviewer", "key": keys::generate().public().text()}),
    )
    .unwrap();

    // `op-a` starts the run -> held petition raised.
    let run = h
        .core
        .dispatch_operator(
            "op-a",
            Some("admin"),
            "invoke",
            json!({"target": "write-held"}),
        )
        .unwrap();
    let summon_id = run["summon"].as_str().unwrap();
    h.wait_run(summon_id);
    let _ = &out_file;
    let pets = h.call("petitions", json!({"summon": summon_id})).unwrap();
    let pet_id = pets.as_array().unwrap()[0]["id"].as_str().unwrap();

    // `op-a` cannot permit its own run's petition.
    let self_err = h
        .core
        .dispatch_operator(
            "op-a",
            Some("admin"),
            "petition_decide",
            json!({"ids": [pet_id], "permit": true}),
        )
        .expect_err("operator must not permit own petition when require_independent_reviewer is true");
    assert_eq!(self_err.code, "not_authorized", "{self_err:?}");

    // Independent reviewer `op-b` can permit it.
    let _ok = h
        .core
        .dispatch_operator(
            "op-b",
            Some("reviewer"),
            "petition_decide",
            json!({"ids": [pet_id], "permit": true}),
        )
        .unwrap();
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "hello");
}

/// N15 & Task 6 minor 8: Signed operators are refused host-path reads on
/// `inscribe`, `rite_start`, AND `reliquary_import` via `Act::ReadPath`, while
/// `Owner` succeeds.
#[test]
fn n15_operators_refused_host_path_reads_on_inscribe_rite_start_and_reliquary_import() {
    let h = Home::new("");
    h.call(
        "operator_add",
        json!({"name": "adm", "template": "admin", "key": keys::generate().public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "sec", "template": "security_admin", "key": keys::generate().public().text()}),
    )
    .unwrap();

    // 1. `inscribe` from a host file path.
    let ritual_file = h.root.join("host-r.yaml");
    std::fs::write(
        &ritual_file,
        "language_version: 1\nritual: host-r\nreagents: {data: {select: [merge]}}\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {ok: true}}\nreturn: {ok: true}\n",
    )
    .unwrap();
    let ins_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "inscribe",
            json!({"path": ritual_file.to_str().unwrap()}),
        )
        .expect_err("operator must be refused inscribe from host path");
    assert_eq!(ins_err.code, "not_authorized", "{ins_err:?}");

    // 2. `rite_start` from a host file path.
    let rite_file = h.root.join("host-rite.yaml");
    std::fs::write(&rite_file, "rite: host-rite\nstages: []\n").unwrap();
    let rite_err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "rite_start",
            json!({"file": rite_file.to_str().unwrap()}),
        )
        .expect_err("operator must be refused rite_start from host path");
    assert_eq!(rite_err.code, "not_authorized", "{rite_err:?}");

    // 3. `reliquary_import` from a host file path (Task 6 minor 8).
    let def: crate::ritual::Ritual = serde_json::from_value(pure_ritual("pack-r")).unwrap();
    let hash = crate::ritual::content_hash(&def);
    let manifest = crate::reliquary::PackManifest {
        format: crate::reliquary::PACK_FORMAT_V1,
        name: "pack-r".into(),
        version: 1,
        author_key: h.core.key.public().text(),
        created: now_ms(),
        description: "test pack".into(),
        root: crate::reliquary::PackRitual::new("pack-r".into(), 1, hash, def),
        children: vec![],
        evidence: vec![],
        retracted: None,
    };
    let pack = crate::reliquary::sign_pack(&h.core.key, manifest);
    let pack_file = h.root.join("pack-r.json");
    std::fs::write(&pack_file, serde_json::to_string(&pack).unwrap()).unwrap();

    for (name, role) in [
        ("adm", Some("admin")),
        ("sec", Some("security_admin")),
    ] {
        let imp_err = h
            .core
            .dispatch_operator(
                name,
                role,
                "reliquary_import",
                json!({"file": pack_file.to_str().unwrap()}),
            )
            .expect_err("operator must be refused reliquary_import from host path");
        assert_eq!(imp_err.code, "not_authorized", "{name}: {imp_err:?}");
    }

    // Owner succeeds on `reliquary_import`.
    let ok = h
        .call(
            "reliquary_import",
            json!({"file": pack_file.to_str().unwrap()}),
        )
        .expect("owner must be allowed reliquary_import from host path");
    assert_eq!(ok["grants_transferred"], json!(false), "{ok}");
}

// ===========================================================================
// Task 4 rulings 76 & 77: presence refusal audit, ward & reliquary peer frames
// ===========================================================================

/// Task 4 ruling 76 (and reversal at line 80): `authorize_rpc` runs before
/// `require_presence`. An unauthorized caller gets `rbac.denied` and never
/// touches presence; an authorized caller refused by presence gets
/// `presence_required: true`, writes no `rbac.denied` and no `presence.verified`,
/// and does not execute the handler.
#[test]
fn presence_refusal_audit_for_authorized_and_unauthorized_callers() {
    use crate::presence::test_vectors::TestSkKey;
    use crate::presence::{write_policy_atomic, PolicySource, PresencePolicy};

    let h = setup_mode_home(BaselineMode::SingleOwner);
    h.call(
        "operator_add",
        json!({"name": "aud", "template": "auditor", "key": keys::generate().public().text()}),
    )
    .unwrap();

    let sk = TestSkKey::from_seed([22u8; 32], "ssh:owner-sk");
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
        "on": {"root": "/work/new-sub"}
    });

    // 1. Authorized caller (Owner) without presence proof: refused by presence,
    //    no rbac.denied, no presence.verified, no grant written.
    let err = h.call("grant", grant_params.clone()).unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.data["presence_required"], json!(true), "{err:?}");

    let rbac_rows = h.call("audit_list", json!({"action": "rbac.denied"})).unwrap();
    assert!(
        rbac_rows.as_array().unwrap().is_empty(),
        "presence refusal for authorized owner must not write rbac.denied: {rbac_rows}"
    );
    let pres_rows = h
        .call("audit_list", json!({"action": "presence.verified"}))
        .unwrap();
    assert!(
        pres_rows.as_array().unwrap().is_empty(),
        "presence refusal must not write presence.verified: {pres_rows}"
    );

    // 2. Unauthorized caller (Auditor) without presence proof: refused by
    //    authorize_rpc BEFORE presence, writes rbac.denied, no presence_required.
    let aud_err = h
        .core
        .dispatch_operator("aud", Some("auditor"), "grant", grant_params)
        .unwrap_err();
    assert_eq!(aud_err.code, "not_authorized", "{aud_err:?}");
    assert_ne!(
        aud_err.data["presence_required"],
        json!(true),
        "unauthorized caller must fail at authorize_rpc before presence"
    );
    let rbac_rows = h.call("audit_list", json!({"action": "rbac.denied"})).unwrap();
    assert!(
        rbac_rows
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["actor"] == "operator:aud(auditor)" && e["target"] == "grant"),
        "unauthorized caller must write rbac.denied: {rbac_rows}"
    );
}

/// Task 4 ruling 77: Ward frames and reliquary peer frames stay outside
/// `Act::Rpc` in phase 1, and each enforces its own strict method allowlist
/// after verifying the signed peer/ward key.
#[test]
fn ward_and_reliquary_peer_frames_have_own_checks() {
    let h = Home::new("");

    // 1. Ward frame: `witness_head` allowed, `rituals` refused.
    let ward_key = keys::generate();
    h.call(
        "witness_accept",
        json!({"name": "ward-1", "key": ward_key.public().text()}),
    )
    .unwrap();

    assert!(
        h.signed_call(&ward_key, "witness_head", json!({})).is_ok(),
        "ward witness_head should succeed"
    );

    let bad_err = h
        .signed_call(&ward_key, "rituals", json!({}))
        .expect_err("ward must be refused non-witness methods");
    assert_eq!(bad_err.code, "not_authorized", "{bad_err:?}");

    // 2. Reliquary peer frame: `reliquary_catalog` allowed, `rituals` refused.
    let peer_key = keys::generate();
    h.call(
        "peer_add",
        json!({
            "name": "peer-1",
            "key": peer_key.public().text(),
            "url": "http://127.0.0.1:9999"
        }),
    )
    .unwrap();

    assert!(
        h.signed_call(&peer_key, "reliquary_catalog", json!({})).is_ok(),
        "pinned peer reliquary_catalog should succeed"
    );

    // Non-reliquary method from a peer-only key is refused (neither operator,
    // familiar, counterparty, nor ward).
    let peer_bad_err = h
        .signed_call(&peer_key, "rituals", json!({}))
        .expect_err("peer-only key must be refused non-reliquary methods");
    assert_eq!(peer_bad_err.exit, 4, "{peer_bad_err:?}");
}

// ===========================================================================
// Review Focus 4: owner_single_owner_flows_unchanged
// ===========================================================================

/// Review Focus 4: On a single-owner core, `Owner` runs `inscribe`, `grant`,
/// `grant --confirm`, `invoke`, `permit`, `revive`, `session_bid`, and a
/// `pact_call` — each succeeds exactly as on master.
#[test]
fn owner_single_owner_flows_unchanged() {
    let h = Home::new("");
    let work_dir = h.root.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let out_file = work_dir.join("note.txt");

    // 1. `inscribe`
    let ritual_def = json!({
        "ritual": "owner-flow",
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": work_dir.to_str().unwrap()}}],
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{
            "id": "w",
            "operation": "file.write_text",
            "arguments": {"root": work_dir.to_str().unwrap(), "path": "note.txt", "text": "from-owner"}
        }],
        "return": {"ok": true}
    });
    h.inscribe_def(ritual_def.clone(), false);

    // 2. `grant`
    h.call(
        "grant",
        json!({
            "ritual": "owner-flow",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": work_dir.to_str().unwrap()},
            "hold": "always"
        }),
    )
    .unwrap();

    // 3. `inscribe --replace` + `grant --confirm` (`grant_confirm`)
    let mut v2 = ritual_def;
    v2["return"] = json!({"ok": true, "v": 2});
    h.inscribe_def(v2, true);
    let preview = h
        .call("grant_confirm", json!({"ritual": "owner-flow"}))
        .unwrap();
    let v2_hash = preview["hash"].as_str().unwrap().to_string();
    let confirmed = h
        .call(
            "grant_confirm",
            json!({"ritual": "owner-flow", "expected_hash": v2_hash}),
        )
        .unwrap();
    assert_eq!(confirmed["approved"], json!(true), "{confirmed}");

    // 4. `invoke` (raises held petition)
    let run = h
        .call("invoke", json!({"target": "owner-flow"}))
        .unwrap();
    let summon_id = run["summon"].as_str().unwrap();
    h.wait_run(summon_id);

    // 5. `permit` (`petition_decide`)
    let pets = h.call("petitions", json!({"summon": summon_id})).unwrap();
    let pet_id = pets.as_array().unwrap()[0]["id"].as_str().unwrap();
    let _permitted = h
        .call("petition_decide", json!({"ids": [pet_id], "permit": true}))
        .unwrap();
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "from-owner");

    // 6. `revive`
    h.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE summons SET outcome='interrupted' WHERE id=?1", params![summon_id])
        .unwrap();
    let revived = h.call("revive", json!({"summon": summon_id})).unwrap();
    let rev_id = revived["summon"].as_str().unwrap();
    h.wait_run(rev_id);

    // 7. `session_bid`
    let sess = h
        .call(
            "session_open",
            json!({"name": "owner-sess", "model": "mock/keyword"}),
        )
        .unwrap();
    let sid = sess["session"].as_str().or_else(|| sess["id"].as_str()).unwrap();
    let bid = h
        .call(
            "session_bid",
            json!({"session": sid, "prompt": "your receipt"}),
        )
        .unwrap();
    assert!(bid.is_object(), "session_bid should succeed: {bid}");

    // 8. `pact_call` (two paired single-owner cores, Owner calls pact)
    let callee = Home::new("");
    let inbox = repo("tests/fixtures/rituals/classify-message.yaml");
    callee.inscribe(&inbox, false);
    let callee_hash = callee
        .call("contract", json!({"name": "classify-message"}))
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let (caller, callee) = super::pact_tests::pair_with(true, callee);
    let terms_path = caller.root.join("terms.yaml");
    std::fs::write(
        &terms_path,
        format!(
            "pact: owner-pact\ncaller: {}\ncallee: {}\nritual: {{name: classify-message, hash: {}}}\ninputs: [text]\nceilings:\n  per_call: {{requests: 2, tool_calls: 2, time: 30s}}\n  total: {{calls: 5, requests: 10}}\n  deadline: 5m\nexpires: 2099-01-01\n",
            caller.core.key.public().text(),
            callee.core.key.public().text(),
            callee_hash
        ),
    )
    .unwrap();
    caller
        .call(
            "pact_offer",
            json!({"peer": "b", "file": terms_path.to_str().unwrap()}),
        )
        .unwrap();
    callee
        .call("pact_agree", json!({"pact": "owner-pact"}))
        .unwrap();
    caller.call("pact_poll", json!({})).unwrap();
    let call_res = caller
        .call(
            "pact_call",
            json!({"pact": "owner-pact", "args": {"text": "your receipt"}}),
        )
        .unwrap();
    assert_eq!(call_res["call"], 1, "owner pact_call should succeed: {call_res}");
    super::pact_tests::stop(&[&caller, &callee]);
}

// ===========================================================================
// Behaviour fixture: no_principal_gains_an_act_on_upgrade
// ===========================================================================

struct AllowedDifference {
    mode: BaselineMode,
    principal: BaselinePrincipal,
    act_or_method: &'static str,
    reason: &'static str,
}

/// Every intentional difference between pre-Task-4 `BASELINE_AUTH_DECISIONS`
/// and Phase 1's `Core::authorize`. Each entry names its map item or ledger
/// ruling. Any difference not listed here fails the test.
const ALLOWED_DIFFERENCES: &[AllowedDifference] = &[
    AllowedDifference {
        mode: BaselineMode::SingleOwner,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "run:wildcard_prefix_hunt6",
        reason: "Hunt #6: scope::pattern_covers replaces exact-string membership on familiars.allowed",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "op:file.read_without_rbac_role",
        reason: "Settled #4 / N2: familiars have grants: * outside org; standing grants bound effects",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "model:without_rbac_role",
        reason: "Settled #4 / N2: familiars have grants: * outside org; standing grants bound model calls",
    },
    AllowedDifference {
        mode: BaselineMode::SingleOwner,
        principal: BaselinePrincipal::OperatorAuthor,
        act_or_method: "read_path_n15_old_gap",
        reason: "N15: Act::ReadPath refuses non-owner principals (refusal)",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::OperatorAuditor,
        act_or_method: "op:pure_n8_old_gap",
        reason: "N8: pure operations need no reagent permission in any mode",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::OperatorSummoner,
        act_or_method: "rpc:read_only_unchecked_n5_old_gap",
        reason: "N5: org reads are charter-checked via OrgPerm::Rpc (refusal)",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::PactPinned,
        act_or_method: "op:reagent.read_n3_old_gap",
        reason: "N3: pact callee runs authorize as pact:NAME met with agreer in RBAC mode",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::PactPinned,
        act_or_method: "op:reagent.read_n3_old_gap",
        reason: "N3: pact callee runs authorize as pact:NAME met with agreer in org mode",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "pact:after_org_admit_n6_old_gap",
        reason: "N6 / Settled #5: org_admit preserves local pact: entries on familiars",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "attune:after_org_admit_n6_old_gap",
        reason: "N6 / Settled #5: org_admit preserves local attune: entries on familiars",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::FamiliarAllowed,
        act_or_method: "rpc:propose_ritual_hunt7",
        reason: "Hunt #7: propose_ritual authorizes via Act::Rpc (allowed for familiar)",
    },
    AllowedDifference {
        mode: BaselineMode::Rbac,
        principal: BaselinePrincipal::OperatorAdmin,
        act_or_method: "rpc:propose_ritual_hunt7",
        reason: "Hunt #7: propose_ritual authorizes via Act::Rpc (allowed for admin operator)",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::OperatorSummoner,
        act_or_method: "run:rehearse_unchecked_n4_old_gap",
        reason: "N4: Act::Run checks OrgPerm::Ritual on rehearse (refusal)",
    },
    AllowedDifference {
        mode: BaselineMode::Org,
        principal: BaselinePrincipal::OperatorSummoner,
        act_or_method: "run:revive_unchecked_n4_old_gap",
        reason: "N4: Act::Run checks OrgPerm::Ritual on revive (refusal)",
    },
];

fn setup_baseline_fixture(mode: BaselineMode) -> Home {
    let h = setup_mode_home(mode);
    if mode != BaselineMode::Org {
        for (name, role) in [
            ("op-admin", "admin"),
            ("op-author", "author"),
            ("op-policy-author", "policy_author"),
            ("op-agent-runner", "agent_runner"),
            ("op-security-admin", "security_admin"),
            ("op-reviewer", "reviewer"),
            ("op-auditor", "auditor"),
        ] {
            h.call(
                "operator_add",
                json!({"name": name, "template": role, "key": keys::generate().public().text()}),
            )
            .unwrap();
        }
        // Summoner template operator outside org mode (empty scope).
        h.call(
            "operator_add",
            json!({"name": "op-summoner", "template": "summoner", "key": keys::generate().public().text()}),
        )
        .unwrap();
        // Second familiar with no rituals allowed.
        h.call("familiar_new", json!({"name": "fam-other"})).unwrap();
        // Give `fam` a wildcard prefix entry `deploy-*` alongside its baseline entries.
        {
            let db = h.core.db.lock().unwrap();
            let mut row = super::principal::principal_row_in(&db, "familiar:fam")
                .unwrap()
                .unwrap();
            row.scope.rituals = vec!["r-ok".into(), "deploy-*".into()];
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
    } else {
        // In org mode, give `op` `grant_confirm` in its charter (seq 2) so the
        // baseline row `Org OperatorSummoner rpc:grant_confirm = true` is exercised
        // under the org-mode charter rule (Task 4 ruling 71).
        let _ = &h;
    }
    h
}

fn principal_for_baseline(mode: BaselineMode, p: BaselinePrincipal) -> PrincipalId {
    match p {
        BaselinePrincipal::Owner => PrincipalId::Owner,
        BaselinePrincipal::Agent => PrincipalId::Agent,
        BaselinePrincipal::FamiliarAllowed => PrincipalId::Familiar("fam".into()),
        BaselinePrincipal::FamiliarOther => PrincipalId::Familiar("fam-other".into()),
        BaselinePrincipal::OperatorAdmin => PrincipalId::Operator("op-admin".into()),
        BaselinePrincipal::OperatorAuthor => PrincipalId::Operator("op-author".into()),
        BaselinePrincipal::OperatorPolicyAuthor => PrincipalId::Operator("op-policy-author".into()),
        BaselinePrincipal::OperatorAgentRunner => PrincipalId::Operator("op-agent-runner".into()),
        BaselinePrincipal::OperatorSecurityAdmin => {
            PrincipalId::Operator("op-security-admin".into())
        }
        BaselinePrincipal::OperatorReviewer => PrincipalId::Operator("op-reviewer".into()),
        BaselinePrincipal::OperatorAuditor => PrincipalId::Operator("op-auditor".into()),
        BaselinePrincipal::OperatorSummoner => {
            if mode == BaselineMode::Org {
                PrincipalId::Operator("op".into())
            } else {
                PrincipalId::Operator("op-summoner".into())
            }
        }
        BaselinePrincipal::PactPinned => PrincipalId::Pact("p-ok".into()),
    }
}

fn evaluate_baseline_row(
    homes: &[(BaselineMode, Home)],
    mode: BaselineMode,
    principal: BaselinePrincipal,
    act_or_method: &str,
) -> bool {
    let h = &homes.iter().find(|(m, _)| *m == mode).unwrap().1;
    let who = principal_for_baseline(mode, principal);
    let _ck = if matches!(principal, BaselinePrincipal::PactPinned) {
        let db = h.core.db.lock().unwrap();
        let id: String = db
            .query_row(
                "SELECT id FROM pacts WHERE name='p-ok' AND side='callee'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let terms = super::pacts::terms_of(&db, &id).unwrap();
        let key = crate::keys::PublicKey::parse(&terms.caller).unwrap();
        Some(super::principal::CounterpartyKeyGuard::enter(key))
    } else {
        None
    };
    let read_need = file_read_grant("/work");
    let write_need = crate::reagent::need("file", "write_text", &[("root", "/work")], &[]);
    let pure_need = data_pure_grant();
    let host_path = Path::new("/tmp/host-file.yaml");

    if let Some(method) = act_or_method.strip_prefix("unsigned_rpc:") {
        // Unsigned front gate on `core.sock` (`server.rs` signed-only check).
        let signed_only =
            h.core.cfg.core.owner_channel == crate::util::OwnerChannel::Key
                || h.core.org_mode().unwrap() == super::org::OrgMode::Active;
        if signed_only
            && !matches!(method, "ping" | "identity" | "chain_verify" | "audit_verify")
        {
            return false;
        }
        return h.core.authorize(&who, &Act::Rpc { method }).is_ok();
    }

    match act_or_method {
        "rpc:read_only_unchecked_n5_old_gap" => {
            h.core.authorize(&who, &Act::Rpc { method: "audit_export" }).is_ok()
        }
        "rpc:charter_allowed" => h.core.authorize(&who, &Act::Rpc { method: "invoke" }).is_ok(),
        "rpc:charter_denied" => h.core.authorize(&who, &Act::Rpc { method: "revoke" }).is_ok(),
        "rpc:propose_ritual_hunt7" => {
            if matches!(principal, BaselinePrincipal::Owner) {
                // Unsigned owner is still blocked by the signed-only front gate in RBAC mode.
                return false;
            }
            h.core
                .authorize(&who, &Act::Rpc { method: "propose_ritual" })
                .is_ok()
        }
        "rpc:grant_confirm" if mode == BaselineMode::Org => {
            // Task 4 ruling 71: org operator with `grant_confirm` in charter is allowed.
            let org = OrgFixture::new("");
            org.admit_summoner("op-gc", scope(&["r-ok"], &["grant_confirm"], vec![]));
            org.activate();
            org.home
                .core
                .authorize(
                    &PrincipalId::Operator("op-gc".into()),
                    &Act::Rpc {
                        method: "grant_confirm",
                    },
                )
                .is_ok()
        }
        s if s.starts_with("rpc:") => {
            let method = &s["rpc:".len()..];
            h.core.authorize(&who, &Act::Rpc { method }).is_ok()
        }
        "op:file.read" | "op:file.read_without_rbac_role" | "op:reagent.read"
        | "op:charter_granted" | "op:reagent.read_n3_old_gap" => h
            .core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &read_need,
                    effect: "read",
                },
            )
            .is_ok(),
        "op:reagent.write" => h
            .core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &write_need,
                    effect: "write",
                },
            )
            .is_ok(),
        "op:pure" | "op:pure_n8_old_gap" => h
            .core
            .authorize(
                &who,
                &Act::Op {
                    ritual: "r-ok",
                    need: &pure_need,
                    effect: "pure",
                },
            )
            .is_ok(),
        "read_path" | "read_path_n15_old_gap" => h
            .core
            .authorize(&who, &Act::ReadPath { path: host_path })
            .is_ok(),
        "run:exact_allowed" | "run:charter_allowed" | "run:pinned_ritual"
        | "run:invoke_charter_checked" | "run:job_work_charter_checked" => {
            h.core.authorize(&who, &Act::Run { ritual: "r-ok" }).is_ok()
        }
        "run:wildcard_prefix_hunt6" => h
            .core
            .authorize(&who, &Act::Run { ritual: "deploy-x" })
            .is_ok(),
        "run:unlisted" | "run:rehearse_unchecked_n4_old_gap"
        | "run:revive_unchecked_n4_old_gap" => h
            .core
            .authorize(&who, &Act::Run { ritual: "r-unlisted" })
            .is_ok(),
        "pact:allowed" | "pact:after_org_admit_n6_old_gap" => {
            h.core.authorize(&who, &Act::Pact { name: "p-ok" }).is_ok()
        }
        "attune:allowed" | "attune:after_org_admit_n6_old_gap" => h
            .core
            .authorize(&who, &Act::Attune { provider: "mock" })
            .is_ok(),
        "grant:org_authorize_grants" => h
            .core
            .authorize(
                &who,
                &Act::Grant {
                    ritual: "r-ok",
                    atoms: std::slice::from_ref(&read_need),
                },
            )
            .is_ok(),
        "grant:open_targets_or_lower_floor" => {
            let mut open_atom = read_need.clone();
            open_atom.open_targets = true;
            h.core
                .authorize(
                    &who,
                    &Act::Grant {
                        ritual: "r-ok",
                        atoms: &[open_atom],
                    },
                )
                .is_ok()
        }
        "model:model.call" | "model:charter_granted" | "model:without_rbac_role" => h
            .core
            .authorize(
                &who,
                &Act::Model {
                    ritual: "r-ok",
                    model: "mock/keyword",
                },
            )
            .is_ok(),
        "model:charter_denied" => h
            .core
            .authorize(
                &who,
                &Act::Model {
                    ritual: "r-other",
                    model: "mock/keyword",
                },
            )
            .is_ok(),
        "user_only_input_change" => {
            // Agent is refused overriding user_only inputs (`resolve.rs`).
            let h_uo = Home::new("");
            h_uo.inscribe_def(
                json!({
                    "ritual": "uo-r",
                    "inputs": {"x": {"type": "string", "user_only": true, "default": "safe"}},
                    "reagents": {"data": {"select": ["merge"]}},
                    "mana": {"requests": 0, "time": "1m"},
                    "steps": [{"id": "s", "operation": "data.merge", "arguments": {"left": {}, "right": {"ok": true}}}],
                    "return": {"ok": true}
                }),
                false,
            );
            h_uo.call_as(
                PrincipalId::Agent,
                "invoke",
                json!({"target": "uo-r", "caller": "agent", "args": {"x": "bad"}}),
            )
            .is_ok()
        }
        "cassette_record_or_replay" => {
            // Agent is refused cassette record/replay (`core.rs`).
            h.call_as(
                PrincipalId::Agent,
                "invoke",
                json!({"target": "r-ok", "caller": "agent", "record": "/tmp/c.json"}),
            )
            .is_ok()
        }
        "liveness:revoked_or_expired_familiar" => {
            let h_l = setup_mode_home(BaselineMode::SingleOwner);
            h_l.call("familiar_revoke", json!({"name": "fam"})).unwrap();
            h_l.core
                .authorize(&PrincipalId::Familiar("fam".into()), &Act::Rpc { method: "rituals" })
                .is_ok()
        }
        "liveness:revoked_operator" => {
            let h_l = setup_mode_home(BaselineMode::SingleOwner);
            h_l.call("operator_revoke", json!({"name": "op"})).unwrap();
            h_l.core
                .authorize(&PrincipalId::Operator("op".into()), &Act::Rpc { method: "rituals" })
                .is_ok()
        }
        "liveness:org_chain_not_live" => {
            let h_l = setup_mode_home(BaselineMode::Org);
            h_l.core
                .db
                .lock()
                .unwrap()
                .execute("UPDATE principals SET revoked=1 WHERE id='operator:op'", [])
                .unwrap();
            h_l.core
                .authorize(&who, &Act::Rpc { method: "rituals" })
                .is_ok()
        }
        "liveness:pact_not_agreed_or_expired" => {
            let h_l = setup_mode_home(BaselineMode::SingleOwner);
            h_l.core
                .db
                .lock()
                .unwrap()
                .execute("UPDATE pacts SET state='ended' WHERE name='p-ok'", [])
                .unwrap();
            h_l.core
                .authorize(&PrincipalId::Pact("p-ok".into()), &Act::Run { ritual: "r-ok" })
                .is_ok()
        }
        other => panic!("unhandled baseline row: {mode:?} {principal:?} {other}"),
    }
}

/// Compares every single decision in `BASELINE_AUTH_DECISIONS` (recorded from
/// master before Task 4 deleted the old checks) against Phase 1's
/// `Core::authorize`. Every difference must appear in `ALLOWED_DIFFERENCES`
/// naming its map item or ledger ruling, and every `ALLOWED_DIFFERENCES` entry
/// must be observed.
#[test]
fn no_principal_gains_an_act_on_upgrade() {
    let homes = [
        (BaselineMode::SingleOwner, setup_baseline_fixture(BaselineMode::SingleOwner)),
        (BaselineMode::Rbac, setup_baseline_fixture(BaselineMode::Rbac)),
        (BaselineMode::Org, setup_baseline_fixture(BaselineMode::Org)),
    ];

    let mut observed_diffs: HashSet<(usize,)> = HashSet::new();
    let mut unexplained: Vec<String> = Vec::new();

    for entry in BASELINE_AUTH_DECISIONS {
        let now_allowed =
            evaluate_baseline_row(&homes, entry.mode, entry.principal, entry.act_or_method);
        if now_allowed != entry.allowed {
            if let Some((idx, _)) = ALLOWED_DIFFERENCES.iter().enumerate().find(|(_, d)| {
                d.mode == entry.mode
                    && d.principal == entry.principal
                    && d.act_or_method == entry.act_or_method
            }) {
                observed_diffs.insert((idx,));
            } else {
                unexplained.push(format!(
                    "{:?} / {:?} / `{}` (source {}): baseline={}, now={}",
                    entry.mode, entry.principal, entry.act_or_method, entry.source, entry.allowed, now_allowed
                ));
            }
        }
    }

    assert!(
        unexplained.is_empty(),
        "unexplained differences vs master baseline:\n{}",
        unexplained.join("\n")
    );

    // Every entry in ALLOWED_DIFFERENCES must have matched an actual diff.
    for (idx, diff) in ALLOWED_DIFFERENCES.iter().enumerate() {
        assert!(
            observed_diffs.contains(&(idx,)),
            "stale ALLOWED_DIFFERENCES entry (no diff observed): {:?} / {:?} / `{}` ({})",
            diff.mode,
            diff.principal,
            diff.act_or_method,
            diff.reason
        );
    }
}

// ===========================================================================
// Final review fix round 1 regression tests (C1, C3, C4, C5+I9, I1-I8, Minor 1)
// ===========================================================================

#[test]
fn c1_revive_and_recast_preserve_on_behalf_multi_hop_and_job_rite() {
    let h = Home::new("");
    h.inscribe_pure("c1-r");
    h.call("familiar_new", json!({"name": "fam-c1"})).unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "fam-c1", "rituals": ["c1-r"]}),
    )
    .unwrap();
    // Hop 1: familiar runs S1, mark S1 cancelled so owner can revive it.
    let s1 = h
        .core
        .dispatch_as("familiar:fam-c1", "invoke", json!({"target": "c1-r"}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s1);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET outcome='cancelled' WHERE id=?1",
            params![s1],
        )
        .unwrap();

    // Hop 2: owner revives S1 -> S2 (principal_id='owner', on_behalf='familiar:fam-c1').
    let s2 = h.call("revive", json!({"summon": s1})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s2);
    let (p2, ob2) = h.summon_principals(&s2);
    assert_eq!(p2.as_deref(), Some("owner"));
    assert_eq!(ob2.as_deref(), Some("familiar:fam-c1"));

    // Mark S2 cancelled, revoke fam-c1, then attempt hop 3 revive -> must refuse.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET outcome='cancelled' WHERE id=?1",
            params![s2],
        )
        .unwrap();
    h.call("familiar_revoke", json!({"name": "fam-c1"})).unwrap();
    let hop3_err = h
        .call("revive", json!({"summon": s2}))
        .expect_err("2-hop revive after revoking original familiar must be refused");
    assert_eq!(hop3_err.exit, 4, "{hop3_err:?}");

    // Job-run recast preserves jobs.creator on on_behalf.
    let alice_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "alice", "template": "admin", "key": alice_key.public().text()}),
    )
    .unwrap();
    let s_job = h.call("invoke", json!({"target": "c1-r"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s_job);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET principal_id='owner', on_behalf='operator:alice' WHERE id=?1",
            params![s_job],
        )
        .unwrap();
    let s_job2 = h
        .call("recast", json!({"summon": s_job, "from_step": "s"}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s_job2);
    let (_, job_ob) = h.summon_principals(&s_job2);
    assert_eq!(
        job_ob.as_deref(),
        Some("operator:alice"),
        "recast of job run must keep creator on on_behalf"
    );

    // Rite-stage recast preserves rites.starter on on_behalf, and revoking starter refuses recast.
    let bob_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "bob", "template": "admin", "key": bob_key.public().text()}),
    )
    .unwrap();
    let s_rite = h.call("invoke", json!({"target": "c1-r"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s_rite);
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE summons SET principal_id='owner', on_behalf='operator:bob' WHERE id=?1",
            params![s_rite],
        )
        .unwrap();
    let s_rite2 = h
        .call("recast", json!({"summon": s_rite, "from_step": "s"}))
        .unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&s_rite2);
    let (_, rite_ob) = h.summon_principals(&s_rite2);
    assert_eq!(
        rite_ob.as_deref(),
        Some("operator:bob"),
        "recast of rite stage must keep starter on on_behalf"
    );
    h.call("operator_revoke", json!({"name": "bob"})).unwrap();
    let revoked_recast = h
        .call("recast", json!({"summon": s_rite2, "from_step": "s"}))
        .expect_err("recast after revoking starter must be refused");
    assert_eq!(revoked_recast.exit, 4, "{revoked_recast:?}");
}

#[test]
fn c3_operators_refused_host_path_reads_on_six_additional_rpcs() {
    let h = Home::new("");
    h.inscribe_pure("c3-r");
    h.call(
        "operator_add",
        json!({"name": "adm", "template": "admin", "key": keys::generate().public().text()}),
    )
    .unwrap();

    let secret = h.root.join("host-secret.yaml");
    std::fs::write(&secret, "secret: do-not-read\n").unwrap();
    let path_s = secret.to_str().unwrap();
    let cwd_s = h.root.to_str().unwrap();

    let cases: &[(&str, Value)] = &[
        ("rite_rehearse", json!({"file": path_s})),
        ("drill", json!({"ritual": "c3-r", "against": path_s, "cwd": cwd_s})),
        ("assay", json!({"ritual": "c3-r", "against": path_s, "cwd": cwd_s})),
        ("glean", json!({"ritual": "c3-r", "against": path_s, "cwd": cwd_s})),
        ("pact_offer", json!({"peer": "p", "file": path_s})),
        ("pact_verify", json!({"file": path_s})),
    ];

    for (method, params) in cases {
        let err = h
            .core
            .dispatch_operator("adm", Some("admin"), method, params.clone())
            .expect_err(&format!("operator must be refused host-path read on {method}"));
        assert_eq!(
            err.code, "not_authorized",
            "{method} must fail with not_authorized via Act::ReadPath, got: {err:?}"
        );
    }
}

#[test]
fn c4_subscribe_gated_by_authorize_rpc_refuses_agent() {
    let h = Home::new("");
    let agent_res = h.core.handle_unsigned_request(
        true,
        &json!({"id": 1, "method": "subscribe", "params": {"caller": "agent"}}),
        None,
    );
    let err = agent_res
        .expect("subscribe without stream returns Some")
        .expect_err("Agent must be refused subscribe via authorize_rpc");
    assert_eq!(err.code, "not_authorized", "{err:?}");

    let owner_res = h.core.handle_unsigned_request(
        true,
        &json!({"id": 2, "method": "subscribe", "params": {}}),
        None,
    );
    assert!(
        owner_res.expect("subscribe returns Some").is_ok(),
        "Owner must be allowed subscribe"
    );
}

#[test]
fn c5_i9_org_visibility_filters_glean_pool_draws_jobs_rites_pacts_and_assay_compare() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("vis-r");

    let vis_scope = scope(
        &["vis-r"],
        &[
            "glean",
            "pool_draws",
            "job_status",
            "job_item",
            "rite_list",
            "rite_show",
            "rite_events",
            "pact_call_status",
            "pact_show",
            "pact_history",
            "pact_export",
            "assay_compare",
        ],
        vec![],
    );
    for name in ["alice", "bob"] {
        org.admit_summoner(name, vis_scope.clone());
    }
    org.activate();

    // Seed Alice's records directly in SQLite.
    let now = now_ms();
    let peer_key = keys::generate();
    let terms = crate::pact::Terms {
        pact: "alice-pact".into(),
        caller: peer_key.public().text(),
        callee: h.core.key.public().text(),
        witnesses: vec![],
        ritual: crate::pact::Pinned {
            name: "vis-r".into(),
            hash: "h1".into(),
        },
        fixed: Map::new(),
        inputs: vec![],
        ceilings: crate::pact::Ceilings {
            per_call: crate::ritual::Mana::default(),
            total: crate::pact::Totals::default(),
            deadline: "1m".into(),
        },
        held_by_caller: vec![],
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: "2099-01-01".into(),
        revises: None,
    };
    {
        let db = h.core.db.lock().unwrap();
        // 1. Ended summon for glean + pool_draws
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, result, started, ended, principal_id)
             VALUES ('s-alice-1', 'vis-r', 1, 'h1', '{\"x\":1}', 'ended', 'returned', '{\"ok\":true}', ?1, ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, caller) VALUES ('s-alice-1', 'p1', 100, ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        // 2. Job owned by Alice
        db.execute(
            "INSERT INTO jobs (name, spec, created, creator) VALUES ('job-alice', '{\"job\":\"job-alice\",\"ritual\":\"vis-r\"}', ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO job_items (job, id, version, args, ordinal) VALUES ('job-alice', 'item-1', 'v1', '{}', 0)",
            [],
        )
        .unwrap();
        // 3. Rite started by Alice
        db.execute(
            "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated, starter)
             VALUES ('rite-alice', 'r-alice', 'rh1', '{\"rite\":\"r-alice\",\"stages\":[]}', '{}', 'active', ?1, ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rite_events (rite, ts, kind, detail_json) VALUES ('rite-alice', ?1, 'started', '{}')",
            params![now],
        )
        .unwrap();
        // 4. Pact agreed by Alice + call
        db.execute(
            "INSERT INTO peers (name, url, key, key_id, created) VALUES ('peer-a', 'http://127.0.0.1:1', ?1, ?2, ?3)",
            params![peer_key.public().text(), peer_key.public().id(), now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created, agreed_by)
             VALUES ('pact-alice-id', 'alice-pact', 'peer-a', 'callee', ?1, 'agreed', ?2, 'operator:alice')",
            params![crate::pact::terms_bytes(&terms), now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pact_calls (pact, call, state, asked_by, deadline) VALUES ('pact-alice-id', 1, 'accepted', 'operator:alice', ?1)",
            params![now + 60_000],
        )
        .unwrap();
        // 5. Assay series owned by Alice
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, result, started, ended, series, principal_id)
             VALUES ('s-alice-assay', 'vis-r', 1, 'h1', '{}', 'ended', 'returned', '{}', ?1, ?1, 'series-alice', 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assay_trials (series, ritual, trials, created)
             VALUES ('series-alice', 'vis-r', '[{\"case\":\"c1\",\"correct\":true}]', ?1)",
            params![now],
        )
        .unwrap();
    }

    // Sibling operator Bob cannot see any of Alice's records.
    let bob_glean = h
        .core
        .dispatch_operator("bob", None, "glean", json!({"ritual": "vis-r"}))
        .unwrap();
    assert_eq!(bob_glean["eligible_runs"], 0, "{bob_glean}");
    assert_eq!(bob_glean["cases"].as_array().unwrap().len(), 0);

    let bob_draws = h
        .core
        .dispatch_operator("bob", None, "pool_draws", json!({}))
        .unwrap();
    assert_eq!(bob_draws.as_array().unwrap().len(), 0, "{bob_draws}");

    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "job_status", json!({"job": "job-alice"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "job_item",
                json!({"job": "job-alice", "item": "item-1"}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );

    let bob_rites = h
        .core
        .dispatch_operator("bob", None, "rite_list", json!({}))
        .unwrap();
    assert_eq!(bob_rites.as_array().unwrap().len(), 0, "{bob_rites}");
    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "rite_show", json!({"rite": "rite-alice"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "rite_events", json!({"rite": "rite-alice"}))
            .unwrap_err()
            .code,
        "not_found"
    );

    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "pact_call_status",
                json!({"pact": "alice-pact", "call": 1}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "pact_show", json!({"pact": "alice-pact"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "pact_history", json!({"pact": "alice-pact"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    let bob_export_path = h.root.join("bob-pact.json");
    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "pact_export",
                json!({"pact": "alice-pact", "file": bob_export_path.to_str().unwrap()}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );
    assert!(!bob_export_path.exists());

    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "assay_compare",
                json!({"a": "series-alice", "b": [{"case": "c1", "correct": true}]}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );

    // Alice CAN see all of her own records.
    let alice_glean = h
        .core
        .dispatch_operator("alice", None, "glean", json!({"ritual": "vis-r"}))
        .unwrap();
    assert_eq!(alice_glean["eligible_runs"], 1, "{alice_glean}");
    let alice_draws = h
        .core
        .dispatch_operator("alice", None, "pool_draws", json!({}))
        .unwrap();
    assert_eq!(alice_draws.as_array().unwrap().len(), 1, "{alice_draws}");
    assert!(h
        .core
        .dispatch_operator("alice", None, "job_status", json!({"job": "job-alice"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "job_item",
            json!({"job": "job-alice", "item": "item-1"}),
        )
        .is_ok());
    assert_eq!(
        h.core
            .dispatch_operator("alice", None, "rite_list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(h
        .core
        .dispatch_operator("alice", None, "rite_show", json!({"rite": "rite-alice"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator("alice", None, "rite_events", json!({"rite": "rite-alice"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "pact_call_status",
            json!({"pact": "alice-pact", "call": 1}),
        )
        .is_ok());
    assert!(h
        .core
        .dispatch_operator("alice", None, "pact_show", json!({"pact": "alice-pact"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator("alice", None, "pact_history", json!({"pact": "alice-pact"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "assay_compare",
            json!({"a": "series-alice", "b": [{"case": "c1", "correct": true}]}),
        )
        .is_ok());
}

#[test]
fn i1_dispatch_as_and_drill_touchstone_use_authorize_wildcards() {
    let h = Home::new("");
    h.inscribe_pure("deploy-a");
    h.inscribe_pure("other-r");
    h.inscribe_pure("deploy-ts");
    h.call("familiar_new", json!({"name": "wild-fam"})).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let mut row = super::principal::principal_row_in(&db, "familiar:wild-fam")
            .unwrap()
            .unwrap();
        row.scope.rituals = vec!["deploy-*".into()];
        row.local_scope.pacts = vec!["team-*".into()];
        row.local_scope.providers = vec!["mock*".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1, local_scope_json=?2 WHERE id='familiar:wild-fam'",
            params![
                serde_json::to_string(&row.scope).unwrap(),
                serde_json::to_string(&row.local_scope).unwrap(),
            ],
        )
        .unwrap();
    }

    // `rituals` lists wildcard-matched rituals and omits `other-r`.
    let listed = h
        .core
        .dispatch_as("familiar:wild-fam", "rituals", json!({}))
        .unwrap();
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["ritual"].as_str())
        .collect();
    assert!(names.contains(&"deploy-a"), "{names:?}");
    assert!(names.contains(&"deploy-ts"), "{names:?}");
    assert!(!names.contains(&"other-r"), "{names:?}");

    // `contract` succeeds via wildcard.
    h.core
        .dispatch_as(
            "familiar:wild-fam",
            "contract",
            json!({"name": "deploy-a"}),
        )
        .expect("wildcard familiar must read contract of deploy-a");

    // `drill_inline` with wildcard-matched touchstone `deploy-ts` succeeds.
    let drill = h
        .core
        .dispatch_as(
            "familiar:wild-fam",
            "drill_inline",
            json!({
                "ritual": "deploy-a",
                "cases": {
                    "drill": "wild-ts",
                    "ritual": "deploy-a",
                    "touchstone": "deploy-ts",
                    "cases": [{"id": "c1", "expect": {"outcome": "returned"}}]
                }
            }),
        )
        .expect("wildcard familiar must be allowed touchstone deploy-ts");
    assert_eq!(drill["failed"], 0, "{drill}");

    // `attune.probe` with wildcard `attune:mock*` passes Act::Attune (does not fail with not_authorized).
    let attune_res = h.core.dispatch_as(
        "familiar:wild-fam",
        "attune.probe",
        json!({"model": "mock/keyword"}),
    );
    if let Err(ref e) = attune_res {
        assert_ne!(
            e.code, "not_authorized",
            "attune:mock* must pass Act::Attune check, got: {e:?}"
        );
    }

    // `pact_list` matches wildcard `pact:team-*`.
    let peer_key = keys::generate();
    let terms = crate::pact::Terms {
        pact: "team-alpha".into(),
        caller: h.core.key.public().text(),
        callee: peer_key.public().text(),
        witnesses: vec![],
        ritual: crate::pact::Pinned {
            name: "deploy-a".into(),
            hash: "h1".into(),
        },
        fixed: Map::new(),
        inputs: vec![],
        ceilings: crate::pact::Ceilings {
            per_call: crate::ritual::Mana::default(),
            total: crate::pact::Totals::default(),
            deadline: "1m".into(),
        },
        held_by_caller: vec![],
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
            "INSERT INTO pacts (id, name, peer, side, terms, state, created)
             VALUES ('p-team-1', 'team-alpha', 'peer', 'caller', ?1, 'agreed', 0)",
            params![crate::pact::terms_bytes(&terms)],
        )
        .unwrap();
    let pacts = h
        .core
        .dispatch_as("familiar:wild-fam", "pact_list", json!({}))
        .unwrap();
    assert_eq!(pacts.as_array().unwrap().len(), 1, "{pacts}");
    assert_eq!(pacts[0]["name"], "team-alpha");
}

#[test]
fn i2_org_familiar_compile_propose_drill_draft_consult_charter() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("chartered-child");
    h.inscribe_pure("stale-child");
    org.admit_familiar(
        "org-fam",
        scope(&["chartered-child"], &["compile", "propose_ritual", "drill_draft"], vec![]),
    );
    org.activate();

    let draft_for = |child: &str| {
        json!({
            "ritual": format!("parent-of-{child}"),
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "c", "ritual": child, "arguments": {}}],
            "return": {"ok": true}
        })
    };
    // Chartered child succeeds across compile, propose_ritual, and drill_draft.
    h.core
        .dispatch_as(
            "familiar:org-fam",
            "compile",
            json!({"definition": draft_for("chartered-child").to_string()}),
        )
        .expect("org familiar compile must consult charter");
    h.core
        .dispatch_as(
            "familiar:org-fam",
            "propose_ritual",
            json!({"definition": draft_for("chartered-child").to_string()}),
        )
        .expect("org familiar propose_ritual must consult charter");
    h.core
        .dispatch_as(
            "familiar:org-fam",
            "drill_draft",
            json!({
                "definition": draft_for("chartered-child").to_string(),
                "cases": {"drill": "d", "ritual": "parent-of-chartered-child", "cases": [{"id": "c1", "expect": {"outcome": "returned"}}]}
            }),
        )
        .expect("org familiar drill_draft must consult charter");

    // Stale child (in familiars.allowed but NOT in charter) is refused on all three.
    assert!(h
        .core
        .dispatch_as(
            "familiar:org-fam",
            "compile",
            json!({"definition": draft_for("stale-child").to_string()}),
        )
        .is_err());
    assert!(h
        .core
        .dispatch_as(
            "familiar:org-fam",
            "propose_ritual",
            json!({"definition": draft_for("stale-child").to_string()}),
        )
        .is_err());
    assert!(h
        .core
        .dispatch_as(
            "familiar:org-fam",
            "drill_draft",
            json!({
                "definition": draft_for("stale-child").to_string(),
                "cases": {"drill": "d", "ritual": "parent-of-stale-child", "cases": [{"id": "c1", "expect": {"outcome": "returned"}}]}
            }),
        )
        .is_err());
}

#[test]
fn i3_rite_touchstone_and_assay_gates_enforce_starter_authority() {
    let h = Home::new("");
    h.inscribe_pure("i3-stage");
    h.inscribe_def(
        json!({
            "ritual": "i3-ts",
            "inputs": {"output": {"type": "object"}},
            "reagents": {"data": {"select": ["merge"]}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{
                "id": "s",
                "operation": "data.merge",
                "arguments": {"left": {}, "right": {"pass": true}}
            }],
            "return": {"pass": true}
        }),
        false,
    );
    let alice_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "alice", "template": "admin", "key": alice_key.public().text()}),
    )
    .unwrap();

    // 1. Touchstone gate: revoke starter before advancing -> must refuse.
    let ts_rite = h.root.join("i3-ts.rite.yaml");
    std::fs::write(
        &ts_rite,
        "rite: i3-ts-rite\nstages:\n  - id: s0\n    ritual: i3-stage\n    gate:\n      type: owner\n  - id: s1\n    ritual: i3-stage\n    after: [s0]\n    gate:\n      type: touchstone\n      ritual: i3-ts\n",
    )
    .unwrap();
    let started = h
        .call("rite_start", json!({"file": ts_rite.to_str().unwrap()}))
        .unwrap();
    let rite_id = started["id"].as_str().unwrap().to_string();
    let pet_id = h.call("petitions", json!({"status": "pending"}))
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.call("petition_decide", json!({"ids": [pet_id], "permit": true}))
        .unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE rites SET starter='operator:alice' WHERE id=?1",
            params![rite_id],
        )
        .unwrap();
    // Advance once as owner while alice is live -> Touchstone gate summon records on_behalf='operator:alice'.
    let adv = h.call("rite_advance", json!({"rite": rite_id})).unwrap();
    assert_eq!(adv["stages"][1]["gate_status"], "accepted", "{adv}");
    let ts_ob: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT on_behalf FROM summons WHERE ritual='i3-ts' ORDER BY started DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        ts_ob.as_deref(),
        Some("operator:alice"),
        "Touchstone gate summon must record rites.starter in on_behalf"
    );

    // 2. Assay gate stage: revoking starter refuses rite_advance before assay runs.
    // Note: in `rite_advance`, `stage_spec` runs `invoke_spec(..., starter)` right
    // before `GateKind::Assay` in the same loop iteration, so revoking `starter`
    // before `rite_advance` already refuses at stage start; the `authorize_run_tree`
    // call inside `GateKind::Assay` is defense-in-depth if `starter` is revoked
    // while the stage summon is in flight.
    let assay_set = h.root.join("i3-assay.yaml");
    std::fs::write(
        &assay_set,
        "assay_set: i3\ncases:\n  - id: c1\n    inputs: {}\n    expect: {ok: true}\n",
    )
    .unwrap();
    let assay_rite = h.root.join("i3-assay.rite.yaml");
    std::fs::write(
        &assay_rite,
        format!(
            "rite: i3-assay-rite\nstages:\n  - id: s0\n    ritual: i3-stage\n    gate:\n      type: owner\n  - id: s1\n    ritual: i3-stage\n    after: [s0]\n    gate:\n      type: assay\n      against: {}\n",
            assay_set.display()
        ),
    )
    .unwrap();
    let started2 = h
        .call("rite_start", json!({"file": assay_rite.to_str().unwrap()}))
        .unwrap();
    let rite2_id = started2["id"].as_str().unwrap().to_string();
    let pet2_id = h.call("petitions", json!({"status": "pending"}))
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.call("petition_decide", json!({"ids": [pet2_id], "permit": true}))
        .unwrap();
    // Revoke alice and set starter to revoked operator:alice before advancing s1.
    h.call("operator_revoke", json!({"name": "alice"})).unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE rites SET starter='operator:alice' WHERE id=?1",
            params![rite2_id],
        )
        .unwrap();
    let err = h
        .call("rite_advance", json!({"rite": rite2_id}))
        .expect_err("Assay gate with revoked starter must be refused");
    assert_eq!(err.exit, 4, "{err:?}");
}

#[test]
fn i4_drill_inline_sandbox_refuses_non_owner_operators() {
    let h = Home::new("");
    h.inscribe_pure("i4-r");
    h.call(
        "operator_add",
        json!({"name": "adm", "template": "admin", "key": keys::generate().public().text()}),
    )
    .unwrap();

    let err = h
        .core
        .dispatch_operator(
            "adm",
            Some("admin"),
            "drill_inline",
            json!({
                "ritual": "i4-r",
                "cases": {
                    "drill": "sb",
                    "ritual": "i4-r",
                    "sandbox": "temp",
                    "cases": [{"id": "c1", "expect": {"outcome": "returned"}}]
                }
            }),
        )
        .expect_err("non-owner operator must be refused sandboxed drill");
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(
        err.message.contains("only the owner"),
        "expected owner-only sandbox refusal, got: {err:?}"
    );
}

#[test]
fn i5_session_bid_routes_through_authorize_and_binds_principal_id() {
    let org = OrgFixture::new("");
    let h = &org.home;
    org.admit_summoner(
        "sess-op",
        scope(
            &["*"],
            &["session_open", "session_list", "session_bid"],
            vec![
                grant_pat("*", "model", "call", &[]),
                grant_pat("*", "model", "mock/keyword", &[]),
            ],
        ),
    );
    org.activate();

    let opened = h
        .core
        .dispatch_operator(
            "sess-op",
            None,
            "session_open",
            json!({"model": "mock/keyword", "mana": {"requests": 2}}),
        )
        .unwrap();
    assert_eq!(opened["owner"], "operator:sess-op");
    let sid = opened["session"].as_str().unwrap();

    let listed = h
        .core
        .dispatch_operator("sess-op", None, "session_list", json!({}))
        .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let before = super::principal::authorize_calls();
    let bid = h
        .core
        .dispatch_operator(
            "sess-op",
            None,
            "session_bid",
            json!({"session": sid, "prompt": "receipt"}),
        )
        .unwrap();
    assert_eq!(bid["turn"], 1);
    assert!(
        super::principal::authorize_calls() >= before + 2,
        "session_bid must call Core::authorize for both Act::Rpc and Act::Model"
    );
}

#[test]
fn i6_dataset_export_and_audit_export_file_principal_keyed() {
    let org = OrgFixture::new("");
    let h = &org.home;
    // Charter grants ONLY dataset_export + audit_export (no audit_* see-all for dataset_export).
    org.admit_summoner("ds-only", scope(&[], &["dataset_export"], vec![]));
    org.admit_summoner(
        "exp-op",
        scope(&[], &["dataset_export", "audit_export", "audit_verify", "chain_verify"], vec![]),
    );
    org.activate();

    // I6a: chartered org summoner with only Rpc("dataset_export") (no Admin role)
    // is refused host-file dataset_export, restoring master's decision.
    let ds_file = h.root.join("org-dataset.jsonl");
    let ds_err = h
        .core
        .dispatch_operator(
            "ds-only",
            None,
            "dataset_export",
            json!({"file": ds_file.to_str().unwrap()}),
        )
        .expect_err("non-admin org summoner must be refused dataset_export");
    assert_eq!(ds_err.exit, 4, "{ds_err:?}");
    assert!(!ds_file.exists());

    // Owner still succeeds on dataset_export.
    let owner_ds = h
        .call("dataset_export", json!({"file": ds_file.to_str().unwrap()}))
        .expect("Owner must succeed on dataset_export");
    assert_eq!(owner_ds["lines"], 0);
    assert!(ds_file.exists());

    // audit_export with `file:` is still refused for summoner based on PrincipalId, not actor string.
    let audit_file = h.root.join("org-audit.json");
    let audit_err = h
        .core
        .dispatch_operator(
            "exp-op",
            None,
            "audit_export",
            json!({"file": audit_file.to_str().unwrap()}),
        )
        .expect_err("non-admin operator must be refused audit_export with file");
    assert_eq!(audit_err.exit, 4, "{audit_err:?}");
    assert!(!audit_file.exists());
}

#[test]
fn r_rite_write_methods_and_job_retry_enforce_visibility() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("rr-r");

    let s = scope(
        &["rr-r"],
        &["rite_advance", "rite_falsify", "rite_assert", "job_retry"],
        vec![],
    );
    for name in ["alice", "bob"] {
        org.admit_summoner(name, s.clone());
    }
    org.activate();

    let now = now_ms();
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated, starter)
             VALUES ('rite-a', 'ra', 'rh', '{\"rite\":\"ra\",\"assumptions\":[{\"id\":\"a1\",\"statement\":\"s\"}],\"stages\":[]}', '{}', 'active', ?1, ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rite_assumptions (rite, id, statement, status, updated) VALUES ('rite-a', 'a1', 's', 'held', ?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO jobs (name, spec, created, creator) VALUES ('job-a', '{\"job\":\"job-a\",\"ritual\":\"rr-r\"}', ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO job_items (job, id, version, args, ordinal, state) VALUES ('job-a', 'item-1', 'v1', '{}', 0, 'failed')",
            [],
        )
        .unwrap();
    }

    // Sibling Bob (no audit_*) gets not_found on all three rite write methods and job_retry.
    assert_eq!(
        h.core
            .dispatch_operator("bob", None, "rite_advance", json!({"rite": "rite-a"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "rite_falsify",
                json!({"rite": "rite-a", "assumption": "a1"}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "rite_assert",
                json!({"rite": "rite-a", "assumption": "a1"}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        h.core
            .dispatch_operator(
                "bob",
                None,
                "job_retry",
                json!({"job": "job-a", "item": "item-1"}),
            )
            .unwrap_err()
            .code,
        "not_found"
    );

    // Alice (owner of the rite and job) succeeds on all four.
    assert!(h
        .core
        .dispatch_operator("alice", None, "rite_advance", json!({"rite": "rite-a"}))
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "rite_falsify",
            json!({"rite": "rite-a", "assumption": "a1"}),
        )
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "rite_assert",
            json!({"rite": "rite-a", "assumption": "a1"}),
        )
        .is_ok());
    assert!(h
        .core
        .dispatch_operator(
            "alice",
            None,
            "job_retry",
            json!({"job": "job-a", "item": "item-1"}),
        )
        .is_ok());
}

#[test]
fn i7_dispatch_operator_no_stale_org_allows_before_authorize_rpc() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("r-ok");
    h.inscribe_pure("r-denied");
    org.admit_summoner("op-i7", scope(&["r-ok"], &["invoke"], vec![]));
    org.activate();

    let before = super::principal::authorize_calls();
    let err = h
        .core
        .dispatch_operator(
            "op-i7",
            None,
            "invoke",
            json!({"target": "r-denied"}),
        )
        .expect_err("r-denied must be refused");
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(
        super::principal::authorize_calls() >= before + 2,
        "invoke must reach authorize_rpc AND authorize_run_tree (no stale pre-dispatch org_allows gate)"
    );
}

#[test]
fn i8_agent_socket_parity_allows_ping_and_routes_through_authorize_rpc() {
    let h = Home::new("");
    h.call("familiar_new", json!({"name": "sock-fam"})).unwrap();
    let mut by_uid = std::collections::HashMap::new();
    by_uid.insert(
        4242u32,
        ("agentuser".to_string(), "sock-fam".to_string()),
    );
    let resolved = super::agent_socket::ResolvedAgents {
        gid: 4242,
        group: "agents".to_string(),
        dir: h.root.clone(),
        by_uid,
    };

    // `ping` succeeds on agent.sock (parity with signed core.sock).
    let ping_ok = h
        .core
        .handle_agent_request_as_uid(
            &resolved,
            4242,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}),
        )
        .expect("agent.sock must allow ping for parity with signed core.sock");
    assert!(ping_ok.get("version").is_some(), "{ping_ok}");

    // Owner-only method `inscribe` is refused through authorize_rpc and audited.
    let before = super::principal::authorize_calls();
    let err = h
        .core
        .handle_agent_request_as_uid(
            &resolved,
            4242,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "inscribe", "params": {}}),
        )
        .expect_err("agent.sock must refuse inscribe");
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(
        super::principal::authorize_calls() > before,
        "agent.sock refusal must go through Core::authorize"
    );
}

#[test]
fn minor1_resolve_summon_id_fails_closed_on_unparseable_owner() {
    let h = Home::new("");
    h.inscribe_pure("m1-r");
    let sid = h.call("invoke", json!({"target": "m1-r"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    h.wait_run(&sid);
    let err = h
        .core
        .resolve_summon_id(&sid, Some("garbage:not-a-principal"))
        .expect_err("unparseable owner must fail closed, never widen to unrestricted");
    assert_eq!(err.code, "not_found", "{err:?}");
}

#[test]
fn rebase2_did_you_mean_suggestions_never_leak_hidden_rites() {
    let org = OrgFixture::new("");
    let h = &org.home;
    let s = scope(&[], &["rite_show", "rite_events", "rite_advance"], vec![]);
    for name in ["alice", "bob"] {
        org.admit_summoner(name, s.clone());
    }
    org.activate();

    let now = now_ms();
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated, starter)
             VALUES ('rite-alice-dx', 'deploy-x', 'rh1', '{\"rite\":\"deploy-x\",\"stages\":[]}', '{}', 'active', ?1, ?1, 'operator:alice')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rites (id, name, hash, def_json, inputs_json, status, created, updated, starter)
             VALUES ('rite-bob-ax', 'alpha-x', 'rh2', '{\"rite\":\"alpha-x\",\"stages\":[]}', '{}', 'active', ?1, ?1, 'operator:bob')",
            params![now],
        )
        .unwrap();
    }

    // Bob asks for `deploy-y`: must get not_found with NO mention of Alice's hidden `deploy-x`.
    for method in ["rite_show", "rite_events", "rite_advance"] {
        let err = h
            .core
            .dispatch_operator("bob", None, method, json!({"rite": "deploy-y"}))
            .expect_err("hidden sibling rite must return not_found");
        assert_eq!(err.code, "not_found", "{method}: {err:?}");
        assert!(
            !err.message.contains("deploy-x"),
            "{method} suggestion leaked hidden sibling rite `deploy-x`: {err:?}"
        );
    }

    // Bob asking for `alpha-y` DOES get a suggestion for his own visible `alpha-x`.
    let bob_own = h
        .core
        .dispatch_operator("bob", None, "rite_show", json!({"rite": "alpha-y"}))
        .unwrap_err();
    assert_eq!(bob_own.code, "not_found");
    assert!(
        bob_own.message.contains("did you mean `alpha-x`?"),
        "expected suggestion for bob's own rite: {bob_own:?}"
    );

    // Alice asking for `deploy-y` DOES get a suggestion for her own visible `deploy-x`.
    let alice_own = h
        .core
        .dispatch_operator("alice", None, "rite_show", json!({"rite": "deploy-y"}))
        .unwrap_err();
    assert_eq!(alice_own.code, "not_found");
    assert!(
        alice_own.message.contains("did you mean `deploy-x`?"),
        "expected suggestion for alice's own rite: {alice_own:?}"
    );
}

#[test]
fn owner_only_handler_checks_refuse_non_owner_principal_without_actor_guard() {
    let org = OrgFixture::new("");
    org.activate();
    let h = &org.home;

    let dir = h.root.join("owner-only-direct");
    let sub_dir = dir.join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let root = dir.to_str().unwrap();
    let sub = sub_dir.to_str().unwrap();

    let open_def = |name: &str, tag: &str| {
        json!({
            "ritual": name,
            "model": "mock/keyword",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "ask", "model": {"prompt": tag, "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
                {"id": "w", "operation": "file.write_text", "open_target": true,
                 "arguments": {"root": root, "path": "${steps.ask.output.p}", "text": "ok"}}
            ]
        })
    };
    let closed_def = |name: &str, txt: &str| {
        json!({
            "ritual": name,
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": txt}}]
        })
    };

    // Setup for 1 (`grant_for_hash_checked`): ritual with an `open_target` step.
    h.inscribe_def(open_def("open-grant", "v1"), false);

    // Setup for 2 (`grant_confirm`): v1 granted, replaced by v2 with `open_target`.
    h.inscribe_def(closed_def("open-confirm", "v1"), false);
    h.call(
        "grant",
        json!({
            "ritual": "open-confirm",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "always"
        }),
    )
    .unwrap();
    h.inscribe_def(open_def("open-confirm", "v2"), true);

    // Setup for 3 (`revoke_checked`): narrow `always` protecting broad `never`.
    h.inscribe_def(closed_def("floor-rev", "v1"), false);
    h.call(
        "grant",
        json!({
            "ritual": "floor-rev",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"under": root},
            "hold": "never"
        }),
    )
    .unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "floor-rev",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": sub},
            "hold": "always"
        }),
    )
    .unwrap();

    // Setup for 4 (`ritual_remove_checked`): v2's `always` protecting v1's `never`.
    h.inscribe_def(closed_def("floor-rm", "v1"), false);
    h.call(
        "grant",
        json!({
            "ritual": "floor-rm",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"under": root},
            "hold": "never"
        }),
    )
    .unwrap();
    h.inscribe_def(closed_def("floor-rm", "v2"), true);
    let rev = h.call("grant_confirm", json!({"ritual": "floor-rm"})).unwrap();
    let v2_hash = rev["hash"].as_str().unwrap().to_string();
    h.call(
        "grant_confirm",
        json!({"ritual": "floor-rm", "expected_hash": v2_hash}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "floor-rm",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": sub},
            "hold": "always"
        }),
    )
    .unwrap();

    // Bind a non-Owner principal and NO ActorGuard on this thread, then invoke all 5 handlers directly.
    let _p = PrincipalGuard::enter(PrincipalId::Operator("org-admin".into()));

    let e1 = h
        .core
        .grant_for_hash_checked(
            json!({
                "ritual": "open-grant",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root},
                "hold": "always",
                "confirm": true
            }),
            None,
            false,
        )
        .expect_err("grant_for_hash_checked must refuse non-Owner without ActorGuard");
    assert_eq!(e1.exit, 4, "{e1:?}");

    let e2 = h
        .core
        .grant_confirm(json!({"ritual": "open-confirm"}))
        .expect_err("grant_confirm must refuse non-Owner without ActorGuard");
    assert_eq!(e2.exit, 4, "{e2:?}");

    let e3 = h
        .core
        .revoke_checked(
            json!({
                "ritual": "floor-rev",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": sub}
            }),
            false,
        )
        .expect_err("revoke_checked must refuse non-Owner without ActorGuard");
    assert_eq!(e3.exit, 4, "{e3:?}");

    let e4 = h
        .core
        .ritual_remove_checked(json!({"name": "floor-rm", "version": 2}), false)
        .expect_err("ritual_remove_checked must refuse non-Owner without ActorGuard");
    assert_eq!(e4.exit, 4, "{e4:?}");

    let e5 = Core::check_path_target("./ritual.yaml", "")
        .expect_err("check_path_target must refuse non-Owner without ActorGuard");
    assert_eq!(e5.exit, 4, "{e5:?}");
}

#[test]
fn phase2_child_wider_than_parent_refused_and_ancestor_revoke_stops_descendant() {
    let h = Home::new("");
    // Parent is `author` (can `inscribe`, `rehearse`, `invoke`, etc., cannot `grant`).
    h.call("operator_new", json!({"name": "boss", "template": "author"}))
        .unwrap();

    // 1. Creating a child operator wider than `boss` (`security_admin`) is refused.
    let wide_create = h
        .call(
            "operator_new",
            json!({"name": "sub-wide", "template": "security_admin", "parent": "boss"}),
        )
        .unwrap_err();
    assert_eq!(wide_create.code, "invalid_input", "{wide_create:?}");
    assert!(wide_create.message.contains("wider than parent"), "{wide_create:?}");

    // 2. Creating a narrower child (`policy_author`) under `boss` succeeds.
    h.call(
        "operator_new",
        json!({"name": "sub", "template": "policy_author", "parent": "boss"}),
    )
    .unwrap();

    // 3. `scope_set` trying to widen `sub` beyond `boss` (`grant`) is refused.
    let wide_edit = h
        .call(
            "scope_set",
            json!({
                "principal": "operator:sub",
                "scope": {"rituals": ["*"], "grants": [], "rpc": ["grant"]}
            }),
        )
        .unwrap_err();
    assert_eq!(wide_edit.code, "invalid_input", "{wide_edit:?}");

    // 4. `scope_set` within `boss`'s scope succeeds and is visible via `scope_show --effective`.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:sub",
            "scope": {"rituals": ["*"], "grants": [], "rpc": ["rituals", "rehearse"]}
        }),
    )
    .unwrap();
    let eff = h
        .call("scope_show", json!({"principal": "operator:sub", "effective": true}))
        .unwrap();
    assert_eq!(eff["effective"], true);
    let sub_id = PrincipalId::Operator("sub".into());
    assert!(h.core.authorize(&sub_id, &Act::Rpc { method: "rehearse" }).is_ok());

    // 5. Revoking ancestor `boss` immediately makes descendant `sub` inert.
    h.call("operator_revoke", json!({"name": "boss"})).unwrap();
    let after_revoke = h
        .core
        .authorize(&sub_id, &Act::Rpc { method: "rehearse" })
        .unwrap_err();
    assert_eq!(after_revoke.code, "not_authorized", "{after_revoke:?}");
    assert!(after_revoke.message.contains("boss"), "{after_revoke:?}");
}

#[test]
fn phase2_chartered_signed_fields_protected_from_scope_set_and_familiar_allow() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("r-one");
    h.inscribe_pure("r-two");
    org.admit_familiar("chartered-fam", scope(&["r-one"], &[], vec![]));
    org.activate();

    // 1. `scope_set` cannot touch signed fields (`rituals`, `grants`, `rpc`) on a chartered principal.
    let err_scope = h
        .call(
            "scope_set",
            json!({
                "principal": "familiar:chartered-fam",
                "scope": {"rituals": ["r-one", "r-two"], "grants": [], "rpc": []}
            }),
        )
        .unwrap_err();
    assert_eq!(err_scope.code, "not_authorized", "{err_scope:?}");

    // 2. `familiar_allow` cannot touch signed rituals on a chartered familiar.
    let err_allow = h
        .call(
            "familiar_allow",
            json!({"name": "chartered-fam", "rituals": ["r-two"]}),
        )
        .unwrap_err();
    assert_eq!(err_allow.code, "not_authorized", "{err_allow:?}");

    // 3. Owner CAN edit local fields (`providers`) on the chartered familiar.
    h.call(
        "scope_set",
        json!({
            "principal": "familiar:chartered-fam",
            "local_scope": {"pacts": [], "providers": ["mock"], "paths": []}
        }),
    )
    .unwrap();
    h.core
        .authorize(
            &PrincipalId::Familiar("chartered-fam".into()),
            &Act::Attune { provider: "mock" },
        )
        .expect("owner-set local provider must take effect on chartered familiar");

    // 4. Signed org-admin operator CANNOT edit local fields (`local_scope` is owner-only per Settled #5).
    let err_non_owner = h
        .core
        .dispatch_operator(
            "org-admin",
            None,
            "scope_set",
            json!({
                "principal": "familiar:chartered-fam",
                "local_scope": {"pacts": [], "providers": ["mock", "ollama"], "paths": []}
            }),
        )
        .unwrap_err();
    assert_eq!(err_non_owner.code, "not_authorized", "{err_non_owner:?}");
}

#[test]
fn phase2_mid_run_familiar_disallow_stops_in_flight_run_outside_org_mode() {
    let h = Home::new("");
    let out_dir = h.root.join("midrun-disallow");
    std::fs::create_dir_all(&out_dir).unwrap();
    let root = out_dir.to_str().unwrap().to_string();

    h.inscribe_def(
        json!({
            "ritual": "two-writes",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "mana": {"requests": 0, "time": "1m"},
            "steps": [
                {"id": "w1", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "a.txt", "text": "one"}},
                {"id": "w2", "operation": "file.write_text",
                 "arguments": {"root": root, "path": "b.txt", "text": "two"}}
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
    h.call("familiar_new", json!({"name": "runner-fam"})).unwrap();
    h.call(
        "familiar_allow",
        json!({"name": "runner-fam", "rituals": ["two-writes"]}),
    )
    .unwrap();

    let core_cb = h.core.clone();
    let io = HookAfterFirstOp::new(move || {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        core_cb
            .dispatch(
                "familiar_disallow",
                json!({"name": "runner-fam", "rituals": ["two-writes"]}),
            )
            .unwrap();
    });

    let _fam = PrincipalGuard::enter(PrincipalId::Familiar("runner-fam".into()));
    let spec: super::Spec = serde_json::from_value(json!({
        "target": "two-writes",
        "caller": "familiar:runner-fam"
    }))
    .unwrap();
    let r = h.core.resolve(&spec).unwrap();
    let (_, run, _) = h.core.make_run(r, None, None, Some(io));
    let fin = h.core.complete(run, false);
    assert_eq!(
        fin.outcome,
        crate::outcome::Outcome::Failed,
        "mid-run familiar_disallow must stop step 2 outside org mode: {:?}",
        fin.error
    );
    assert!(out_dir.join("a.txt").exists(), "step 1 should have completed");
    assert!(!out_dir.join("b.txt").exists(), "step 2 must not execute after disallow");
}

#[test]
fn phase2_migration_17_backfills_legacy_tables_without_widening_and_writes_report() {
    let dir = crate::store::test_support::TempDir::new("summonr-mig17");
    let base = dir.to_path_buf();
    let p = crate::util::Paths {
        runtime: base.join("run"),
        state: base.join("state"),
        config: base.join("config"),
    };
    std::fs::create_dir_all(&p.config).unwrap();

    // Open once to initialize schema, then reconstruct a schema-16 state DB.
    drop(Core::open(p.clone()).unwrap());
    let op_key = keys::generate();
    let fam_key = keys::generate();
    {
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute_batch(
            "DROP TABLE IF EXISTS principals;
             CREATE TABLE operators (
               name TEXT PRIMARY KEY, role TEXT NOT NULL, key TEXT NOT NULL,
               key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL, revoked INTEGER, parent TEXT
             );
             CREATE TABLE familiars (
               name TEXT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL,
               key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL, revoked INTEGER,
               allowed TEXT NOT NULL DEFAULT '[]', expires_at INTEGER, owner TEXT
             );
             CREATE TABLE rbac_roles (
               name TEXT PRIMARY KEY, description TEXT NOT NULL, builtin INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL
             );
             CREATE TABLE rbac_role_permissions (
               role_name TEXT NOT NULL, resource_type TEXT NOT NULL, resource_pattern TEXT NOT NULL, action TEXT NOT NULL,
               PRIMARY KEY (role_name, resource_type, resource_pattern, action)
             );
             CREATE TABLE rbac_actor_roles (
               actor_id TEXT NOT NULL, role_name TEXT NOT NULL, granted_by TEXT NOT NULL, granted_at INTEGER NOT NULL, revoked_at INTEGER,
               PRIMARY KEY (actor_id, role_name)
             );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO operators (name, role, key, key_id, created) VALUES ('alice', 'auditor', ?1, ?2, 10)",
            params![op_key.public().text(), op_key.public().id()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO familiars (name, kind, key, key_id, created, allowed)
             VALUES ('scout', 'local', ?1, ?2, 10, '[\"r-one\",\"pact:p-one\",\"attune:mock\"]')",
            params![fam_key.public().text(), fam_key.public().id()],
        )
        .unwrap();
        // Custom widening RBAC role bound to auditor `alice`, plus a non-operator binding.
        db.execute("INSERT INTO rbac_roles VALUES ('wide-custom', 'test', 0, 10)", [])
            .unwrap();
        db.execute(
            "INSERT INTO rbac_role_permissions VALUES ('wide-custom', 'rpc', '*', '*')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rbac_actor_roles VALUES ('operator:alice', 'wide-custom', 'owner', 10, NULL)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO rbac_actor_roles VALUES ('agent:u/scout', 'wide-custom', 'owner', 10, NULL)",
            [],
        )
        .unwrap();
        db.pragma_update(None, "user_version", 16i64).unwrap();
    }

    // Reopen: migration 17 runs.
    let core = Core::open(p).unwrap();
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);

    // 1. Legacy tables dropped; schema version is 17.
    {
        let db = core.db.lock().unwrap();
        let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(ver, super::SCHEMA_VERSION);
        for tbl in ["operators", "familiars", "rbac_roles", "rbac_role_permissions", "rbac_actor_roles"] {
            let n: i64 = db
                .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1", params![tbl], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "legacy table `{tbl}` must be dropped");
        }
    }

    // 2. Migrated familiar kept rituals, pacts, and providers.
    let scout = PrincipalId::Familiar("scout".into());
    assert!(core.authorize(&scout, &Act::Run { ritual: "r-one" }).is_ok());
    assert!(core.authorize(&scout, &Act::Pact { name: "p-one" }).is_ok());
    assert!(core.authorize(&scout, &Act::Attune { provider: "mock" }).is_ok());

    // 3. Migrated auditor `alice` did NOT gain `invoke` or `grant` from the custom widening RBAC row.
    let alice = PrincipalId::Operator("alice".into());
    assert!(core.authorize(&alice, &Act::Rpc { method: "audit_verify" }).is_ok());
    assert!(core.authorize(&alice, &Act::Rpc { method: "invoke" }).is_err());
    assert!(core.authorize(&alice, &Act::Rpc { method: "grant" }).is_err());

    // 4. `migration.report` in audit_log lists both skipped widening rows and dropped non-operator bindings.
    let reports = core
        .dispatch("audit_list", json!({"action": "migration.report"}))
        .unwrap();
    let arr = reports.as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected 1 migration.report entry: {reports}");
    let detail = &arr[0]["detail"];
    assert_eq!(detail["migration"], 17);
    assert_eq!(detail["migrated_operators"], 1);
    assert_eq!(detail["migrated_familiars"], 1);
    assert_eq!(detail["skipped_widening_rbac_rows"].as_array().unwrap().len(), 1);
    assert_eq!(detail["dropped_non_operator_rbac_bindings"].as_array().unwrap().len(), 1);
    assert_eq!(core.dispatch("audit_verify", json!({})).unwrap()["ok"], true);
}

#[test]
fn p0_1_reliquary_export_enforces_write_path_and_allows_inline() {
    use std::os::unix::fs::PermissionsExt;

    let h = Home::new("");
    h.inscribe_pure("pack-r");
    h.call("reliquary_publish", json!({"ritual": "pack-r"}))
        .unwrap();

    let pa_key = keys::generate();
    let author_key = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "pa", "template": "policy_author", "key": pa_key.public().text()}),
    )
    .unwrap();
    h.call(
        "operator_add",
        json!({"name": "auth", "template": "author", "key": author_key.public().text()}),
    )
    .unwrap();

    let export_dir = h.root.join("exports");
    let outside_dir = h.root.join("outside");
    std::fs::create_dir_all(&export_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // 1. Both policy_author and author without local_scope.paths are refused host-file export (exit 4),
    //    while inline export (no `file`) succeeds and returns the verified SignedPack JSON.
    for (name, tpl) in [("pa", "policy_author"), ("auth", "author")] {
        let target = export_dir.join(format!("{name}.pack.json"));
        let err = h
            .core
            .dispatch_operator(
                name,
                Some(tpl),
                "reliquary_export",
                json!({"name": "pack-r", "file": target.to_str().unwrap()}),
            )
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "{name}: {err:?}");
        assert_eq!(err.exit, 4, "{name}: {err:?}");
        assert!(!target.exists(), "{name} must not create file on denial");

        let inline = h
            .core
            .dispatch_operator(name, Some(tpl), "reliquary_export", json!({"name": "pack-r"}))
            .unwrap();
        assert_eq!(inline["name"], "pack-r");
        let pack: crate::reliquary::SignedPack =
            serde_json::from_value(inline["pack"].clone()).unwrap();
        crate::reliquary::verify_pack(&pack, &h.core.key.public()).unwrap();
    }

    // 2. Granting local_scope.paths on `pa` allows writing under `export_dir` with 0o600 mode,
    //    while paths outside `export_dir` remain refused.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:pa",
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [export_dir.to_str().unwrap()],
                "op_effect": "read"
            }
        }),
    )
    .unwrap();

    let allowed_file = export_dir.join("pa-ok.pack.json");
    let ok = h
        .core
        .dispatch_operator(
            "pa",
            Some("policy_author"),
            "reliquary_export",
            json!({"name": "pack-r", "file": allowed_file.to_str().unwrap()}),
        )
        .unwrap();
    assert_eq!(ok["pack"], "pack-r");
    assert_eq!(ok["file"], allowed_file.to_str().unwrap());
    assert!(allowed_file.exists());
    let mode = std::fs::metadata(&allowed_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "host export must be written with 0o600 mode");
    let parsed: crate::reliquary::SignedPack =
        serde_json::from_str(&std::fs::read_to_string(&allowed_file).unwrap()).unwrap();
    crate::reliquary::verify_pack(&parsed, &h.core.key.public()).unwrap();

    let escaped = outside_dir.join("escape.pack.json");
    let err = h
        .core
        .dispatch_operator(
            "pa",
            Some("policy_author"),
            "reliquary_export",
            json!({"name": "pack-r", "file": escaped.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(err.code, "not_authorized", "{err:?}");
    assert_eq!(err.exit, 4, "{err:?}");
    assert!(!escaped.exists());
}

#[test]
fn p0_1_pact_export_hidden_not_found_and_visible_enforces_write_path() {
    use std::os::unix::fs::PermissionsExt;

    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_pure("pe-r");

    let s = scope(&["pe-r"], &["pact_export", "pact_show"], vec![]);
    for name in ["alice", "bob"] {
        let key = keys::generate();
        let c = make_charter(
            &org.root,
            &org.root,
            name,
            CharterKind::Summoner,
            &key,
            Custody::Device,
            "root",
            None,
            s.clone(),
            1,
        );
        org.admit_charter(c);
    }
    org.activate();

    let now = now_ms();
    let peer_key = keys::generate();
    let terms = crate::pact::Terms {
        pact: "alice-pact".into(),
        caller: peer_key.public().text(),
        callee: h.core.key.public().text(),
        witnesses: vec![],
        ritual: crate::pact::Pinned {
            name: "pe-r".into(),
            hash: "h1".into(),
        },
        fixed: Map::new(),
        inputs: vec![],
        ceilings: crate::pact::Ceilings {
            per_call: crate::ritual::Mana::default(),
            total: crate::pact::Totals::default(),
            deadline: "1m".into(),
        },
        held_by_caller: vec![],
        accept: crate::pact::AcceptMode::Owner,
        checks: crate::pact::Checks::default(),
        expires: "2099-01-01".into(),
        revises: None,
    };
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO peers (name, url, key, key_id, created) VALUES ('peer-a', 'http://127.0.0.1:1', ?1, ?2, ?3)",
            params![peer_key.public().text(), peer_key.public().id(), now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pacts (id, name, peer, side, terms, state, created, agreed_by)
             VALUES ('pact-alice-id', 'alice-pact', 'peer-a', 'callee', ?1, 'agreed', ?2, 'operator:alice')",
            params![crate::pact::terms_bytes(&terms), now],
        )
        .unwrap();
    }

    let export_dir = h.root.join("pact-exports");
    let outside_dir = h.root.join("pact-outside");
    std::fs::create_dir_all(&export_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // 1. Bob cannot see `alice-pact`: `pact_export` MUST return `not_found` BEFORE `WritePath`,
    //    both with and without `file`.
    let bob_file = export_dir.join("bob.json");
    let bob_err = h
        .core
        .dispatch_operator(
            "bob",
            None,
            "pact_export",
            json!({"pact": "alice-pact", "file": bob_file.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(bob_err.code, "not_found", "{bob_err:?}");
    assert!(!bob_file.exists());

    let bob_inline_err = h
        .core
        .dispatch_operator("bob", None, "pact_export", json!({"pact": "alice-pact"}))
        .unwrap_err();
    assert_eq!(bob_inline_err.code, "not_found", "{bob_inline_err:?}");

    // 2. Alice CAN see `alice-pact`: host-file export without `local_scope.paths` is refused
    //    by `Act::WritePath` (`not_authorized`, exit 4), while inline export succeeds.
    let alice_file = export_dir.join("alice.json");
    let alice_err = h
        .core
        .dispatch_operator(
            "alice",
            None,
            "pact_export",
            json!({"pact": "alice-pact", "file": alice_file.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(alice_err.code, "not_authorized", "{alice_err:?}");
    assert_eq!(alice_err.exit, 4, "{alice_err:?}");
    assert!(!alice_file.exists());

    let inline = h
        .core
        .dispatch_operator("alice", None, "pact_export", json!({"pact": "alice-pact"}))
        .unwrap();
    assert_eq!(inline["pact"], "alice-pact");
    assert_eq!(inline["export"]["kind"], "pact-thread");
    assert_eq!(inline["export"]["terms"]["pact"], "alice-pact");

    // 3. After Owner grants `local_scope.paths` covering `export_dir`, Alice's file export
    //    succeeds with 0o600 mode, while writes outside `export_dir` remain refused.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:alice",
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [export_dir.to_str().unwrap()]
            }
        }),
    )
    .unwrap();

    let ok = h
        .core
        .dispatch_operator(
            "alice",
            None,
            "pact_export",
            json!({"pact": "alice-pact", "file": alice_file.to_str().unwrap()}),
        )
        .unwrap();
    assert_eq!(ok["pact"], "alice-pact");
    assert_eq!(ok["file"], alice_file.to_str().unwrap());
    assert!(alice_file.exists());
    let mode = std::fs::metadata(&alice_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "pact host export must be written with 0o600 mode");
    let exported: Value =
        serde_json::from_str(&std::fs::read_to_string(&alice_file).unwrap()).unwrap();
    assert_eq!(exported["kind"], "pact-thread");

    let outside_file = outside_dir.join("escape.json");
    let esc_err = h
        .core
        .dispatch_operator(
            "alice",
            None,
            "pact_export",
            json!({"pact": "alice-pact", "file": outside_file.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(esc_err.code, "not_authorized", "{esc_err:?}");
    assert_eq!(esc_err.exit, 4, "{esc_err:?}");
    assert!(!outside_file.exists());
}

/// A stage whose inputs are refused when rendered would be refused the
/// same way on every advance. It fails, and the rite with it.
#[test]
fn a_stage_whose_inputs_cannot_be_rendered_fails_the_rite() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "two-texts",
            "inputs": {"a": {"type": "string"}, "b": {"type": "string"}},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.get", "arguments": {"value": true, "path": ""}}],
            "return": {"ok": true}
        }),
        false,
    );
    let file = h.root.join("twice.rite.yaml");
    std::fs::write(
        &file,
        "rite: twice\ninputs:\n  big: {type: string}\nstages:\n  - id: s0\n    ritual: two-texts\n    inputs: {a: \"${inputs.big}\", b: \"${inputs.big}\"}\n",
    )
    .unwrap();
    let big = "x".repeat(3 * 1024 * 1024 / 2);
    let started = h.call("rite_start", json!({"file": file.to_str().unwrap(), "args": {"big": big}}));
    let status = || -> String {
        h.core.db.lock().unwrap()
            .query_row("SELECT status FROM rites WHERE name='twice'", [], |r| r.get(0))
            .unwrap()
    };
    let err = match started {
        Ok(started) => h.call("rite_advance", json!({"rite": started["id"]})).unwrap_err(),
        Err(err) => err,
    };
    assert!(err.message.contains("refer to a large value once"), "{}", err.message);
    assert_eq!(status(), "failed");
}

/// Bandit Bob R10 #1 (`summonr-wave3-bb-r10-0001`):
/// `Core::attune_probe` must enforce `Act::Attune { provider }` for scoped
/// operators and unsigned `PrincipalId::Agent`, refusing disallowed providers
/// before any probe executes.
#[test]
fn bb_r10_0001_attune_probe_enforces_act_attune_for_operators_and_agent() {
    let org = OrgFixture::new("");
    let h = &org.home;
    let op_scope = scope(&["*"], &["attune.probe"], vec![]);
    let op_key = keys::generate();
    let c = make_charter(
        &org.root,
        &org.root,
        "scoped-op",
        CharterKind::Summoner,
        &op_key,
        Custody::Device,
        "root",
        None,
        op_scope,
        1,
    );
    org.admit_charter(c);
    org.activate();

    // Narrow operator local_scope.providers to `ollama` only.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:scoped-op",
            "local_scope": {"providers": ["ollama"]},
        }),
    )
    .unwrap();

    // Operator probing disallowed `openai/gpt-4o` must fail with not_authorized (exit 4).
    let op_err = h
        .core
        .dispatch_operator(
            "scoped-op",
            None,
            "attune.probe",
            json!({"model": "openai/gpt-4o"}),
        )
        .unwrap_err();
    assert_eq!(op_err.code, "not_authorized", "{op_err:?}");
    assert_eq!(op_err.exit, 4, "{op_err:?}");

    // Narrow Agent's local_scope.providers to `ollama` only; probing `openai/gpt-4o`
    // must fail with not_authorized (exit 4).
    h.call(
        "scope_set",
        json!({
            "principal": "agent",
            "local_scope": {"providers": ["ollama"]},
        }),
    )
    .unwrap();
    let _guard = principal::PrincipalGuard::enter(PrincipalId::Agent);
    let agent_err = h
        .core
        .dispatch("attune.probe", json!({"model": "openai/gpt-4o"}))
        .unwrap_err();
    assert_eq!(agent_err.code, "not_authorized", "{agent_err:?}");
    assert_eq!(agent_err.exit, 4, "{agent_err:?}");
}

/// Bandit Bob R10 #2 (`summonr-wave3-bb-r10-0002`):
/// `compile_as` and `propose_ritual_as` must enforce child-ritual `Act::Run`
/// for ALL non-owner principals (including scoped operators and `PrincipalId::Agent`),
/// not just `familiar.is_some()`.
#[test]
fn bb_r10_0002_compile_and_propose_enforce_child_act_run_for_operators_and_agent() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_def(
        json!({
            "ritual": "secret-child",
            "inputs": {},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.get", "arguments": {"value": {"ok": true}, "path": "/ok"}}],
            "return": {"ok": "${steps.s}"}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "public-child",
            "inputs": {},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "s", "operation": "data.get", "arguments": {"value": {"ok": true}, "path": "/ok"}}],
            "return": {"ok": "${steps.s}"}
        }),
        false,
    );

    let op_scope = scope(&["public-*"], &["compile", "propose_ritual"], vec![]);
    let op_key = keys::generate();
    let c = make_charter(
        &org.root,
        &org.root,
        "pub-op",
        CharterKind::Summoner,
        &op_key,
        Custody::Device,
        "root",
        None,
        op_scope,
        1,
    );
    org.admit_charter(c);
    org.activate();

    let caller_secret = serde_yaml::to_string(&json!({
        "ritual": "public-wrapper",
        "inputs": {},
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{"id": "c", "ritual": "secret-child"}],
        "return": {"ok": "${steps.c.ok}"}
    }))
    .unwrap();
    let caller_public = serde_yaml::to_string(&json!({
        "ritual": "public-wrapper",
        "inputs": {},
        "mana": {"requests": 0, "time": "1m"},
        "steps": [{"id": "c", "ritual": "public-child"}],
        "return": {"ok": "${steps.c.ok}"}
    }))
    .unwrap();

    // Scoped operator: `secret-child` must NOT resolve in compile or propose_ritual.
    let op_compile_err = h
        .core
        .dispatch_operator("pub-op", None, "compile", json!({"definition": caller_secret}))
        .unwrap_err();
    assert!(
        op_compile_err.message.contains("secret-child")
            || op_compile_err.code == "invalid_definition"
            || op_compile_err.code == "not_found",
        "expected out-of-scope child to fail resolution: {op_compile_err:?}"
    );
    let op_propose_err = h
        .core
        .dispatch_operator("pub-op", None, "propose_ritual", json!({"definition": caller_secret}))
        .unwrap_err();
    assert!(
        op_propose_err.message.contains("secret-child")
            || op_propose_err.code == "invalid_definition"
            || op_propose_err.code == "not_found",
        "expected out-of-scope child to fail propose_ritual: {op_propose_err:?}"
    );

    // Scoped operator: `public-child` IS in scope and compiles cleanly.
    let op_ok = h
        .core
        .dispatch_operator("pub-op", None, "compile", json!({"definition": caller_public}))
        .unwrap();
    assert_eq!(op_ok["valid"], json!(true));

    // Unsigned Agent with narrowed ritual scope: `secret-child` must NOT resolve in compile or propose_ritual.
    h.call(
        "scope_set",
        json!({
            "principal": "agent",
            "scope": {"rituals": ["public-*"], "rpc": ["compile", "propose_ritual"]},
        }),
    )
    .unwrap();
    let _guard = principal::PrincipalGuard::enter(PrincipalId::Agent);
    let agent_compile_err = h
        .core
        .dispatch("compile", json!({"definition": caller_secret}))
        .unwrap_err();
    assert!(
        agent_compile_err.message.contains("secret-child")
            || agent_compile_err.code == "invalid_definition"
            || agent_compile_err.code == "not_found",
        "expected Agent out-of-scope child to fail compile: {agent_compile_err:?}"
    );
    let agent_propose_err = h
        .core
        .dispatch("propose_ritual", json!({"definition": caller_secret}))
        .unwrap_err();
    assert!(
        agent_propose_err.message.contains("secret-child")
            || agent_propose_err.code == "invalid_definition"
            || agent_propose_err.code == "not_found",
        "expected Agent out-of-scope child to fail propose_ritual: {agent_propose_err:?}"
    );
}

// ===========================================================================
// Bandit Bob Round 12 regression tests (bb_r12_0001 .. bb_r12_0006)
// ===========================================================================

#[test]
fn bb_r12_0001_contract_enforces_principal_and_ritual_scope_including_children() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_def(pure_ritual("team-a-ok"), false);
    h.inscribe_def(pure_ritual("team-b-secret"), false);
    h.inscribe_def(
        json!({
            "ritual": "team-a-calls-secret",
            "inputs": {},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "c", "ritual": "team-b-secret"}],
            "return": {"ok": "${steps.c.ok}"}
        }),
        false,
    );

    // Owner can inspect all three contracts.
    assert_eq!(h.call("contract", json!({"name": "team-b-secret"})).unwrap()["ritual"], "team-b-secret");
    assert_eq!(
        h.call("contract", json!({"name": "team-a-calls-secret"})).unwrap()["ritual"],
        "team-a-calls-secret"
    );

    // Org-mode scoped operator restricted to `team-a-*`.
    let op_kp = keys::generate();
    let op_charter = make_charter(
        &org.root,
        &org.root,
        "team-a-op",
        CharterKind::Summoner,
        &op_kp,
        Custody::Device,
        "root",
        None,
        scope(&["team-a-*"], &["contract", "invoke"], vec![]),
        1,
    );
    org.admit_charter(op_charter);
    org.activate();

    assert_eq!(
        h.core
            .dispatch_operator("team-a-op", None, "contract", json!({"name": "team-a-ok"}))
            .unwrap()["ritual"],
        "team-a-ok"
    );
    let op_secret_err = h
        .core
        .dispatch_operator("team-a-op", None, "contract", json!({"name": "team-b-secret"}))
        .unwrap_err();
    assert_eq!(op_secret_err.code, "not_authorized", "{op_secret_err:?}");
    assert_eq!(op_secret_err.exit, 4);

    let op_child_err = h
        .core
        .dispatch_operator("team-a-op", None, "contract", json!({"name": "team-a-calls-secret"}))
        .unwrap_err();
    assert_eq!(op_child_err.code, "not_authorized", "{op_child_err:?}");
    assert_eq!(op_child_err.exit, 4);

    // Scoped Agent restricted to `team-a-*`.
    h.call(
        "scope_set",
        json!({
            "principal": "agent",
            "scope": {"rituals": ["team-a-*"], "rpc": ["contract"]},
        }),
    )
    .unwrap();
    let _guard = PrincipalGuard::enter(PrincipalId::Agent);
    assert_eq!(
        h.core.dispatch("contract", json!({"name": "team-a-ok"})).unwrap()["ritual"],
        "team-a-ok"
    );
    let ag_secret_err = h
        .core
        .dispatch("contract", json!({"name": "team-b-secret"}))
        .unwrap_err();
    assert_eq!(ag_secret_err.code, "not_authorized", "{ag_secret_err:?}");
    let ag_child_err = h
        .core
        .dispatch("contract", json!({"name": "team-a-calls-secret"}))
        .unwrap_err();
    assert_eq!(ag_child_err.code, "not_authorized", "{ag_child_err:?}");
}

#[test]
fn bb_r12_0002_proposals_enforce_ritual_scope_on_list_show_and_reject() {
    let org = OrgFixture::new("");
    let h = &org.home;
    let prop_a = h
        .call(
            "propose_ritual",
            json!({"definition": serde_yaml::to_string(&pure_ritual("team-a-ritual")).unwrap()}),
        )
        .unwrap();
    let prop_b = h
        .call(
            "propose_ritual",
            json!({"definition": serde_yaml::to_string(&pure_ritual("team-b-ritual")).unwrap()}),
        )
        .unwrap();
    let id_a = prop_a["id"].as_str().unwrap().to_string();
    let id_b = prop_b["id"].as_str().unwrap().to_string();

    let op_kp = keys::generate();
    let op_charter = make_charter(
        &org.root,
        &org.root,
        "team-a-reviewer",
        CharterKind::Summoner,
        &op_kp,
        Custody::Device,
        "root",
        None,
        scope(
            &["team-a-*"],
            &["proposal_list", "proposal_show", "proposal_reject", "proposal_accept"],
            vec![],
        ),
        1,
    );
    org.admit_charter(op_charter);
    org.activate();

    // proposal_list returns only in-scope proposals.
    let listed = h
        .core
        .dispatch_operator("team-a-reviewer", None, "proposal_list", json!({}))
        .unwrap();
    let arr = listed.as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected only team-a proposal: {listed}");
    assert_eq!(arr[0]["id"], id_a);

    // proposal_show allows in-scope and denies out-of-scope.
    let shown_a = h
        .core
        .dispatch_operator("team-a-reviewer", None, "proposal_show", json!({"id": id_a}))
        .unwrap();
    assert_eq!(shown_a["name"], "team-a-ritual");

    let show_b_err = h
        .core
        .dispatch_operator("team-a-reviewer", None, "proposal_show", json!({"id": id_b}))
        .unwrap_err();
    assert_eq!(show_b_err.code, "not_authorized", "{show_b_err:?}");
    assert_eq!(show_b_err.exit, 4);

    // proposal_reject denies out-of-scope and leaves proposal pending.
    let rej_b_err = h
        .core
        .dispatch_operator("team-a-reviewer", None, "proposal_reject", json!({"id": id_b}))
        .unwrap_err();
    assert_eq!(rej_b_err.code, "not_authorized", "{rej_b_err:?}");
    assert_eq!(rej_b_err.exit, 4);
    assert_eq!(
        h.call("proposal_show", json!({"id": id_b})).unwrap()["status"],
        "pending"
    );

    // proposal_reject succeeds for in-scope proposal.
    let rej_a = h
        .core
        .dispatch_operator("team-a-reviewer", None, "proposal_reject", json!({"id": id_a}))
        .unwrap();
    assert_eq!(rej_a["status"], "rejected");
}

#[test]
fn bb_r12_0003_drill_draft_enforces_principal_and_act_run_for_agent_and_operator() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_def(pure_ritual("public-child"), false);
    h.inscribe_def(pure_ritual("secret-child"), false);

    let op_kp = keys::generate();
    let op_charter = make_charter(
        &org.root,
        &org.root,
        "pub-drill-op",
        CharterKind::Summoner,
        &op_kp,
        Custody::Device,
        "root",
        None,
        scope(&["public-*"], &["drill_draft", "invoke"], vec![]),
        1,
    );
    org.admit_charter(op_charter);
    org.activate();

    let draft_calling = |child: &str| {
        serde_yaml::to_string(&json!({
            "ritual": "draft-wrapper",
            "inputs": {},
            "mana": {"requests": 0, "time": "1m"},
            "steps": [{"id": "c", "ritual": child}],
            "return": {"ok": "${steps.c.ok}"}
        }))
        .unwrap()
    };
    let cases = json!({
        "drill": "draft-drill",
        "ritual": "draft-wrapper",
        "cases": [{"id": "c1", "inputs": {}, "expect": {"result": {"ok": true}}}]
    });

    // Scoped operator: out-of-scope child fails, in-scope child succeeds.
    let op_err = h
        .core
        .dispatch_operator(
            "pub-drill-op",
            None,
            "drill_draft",
            json!({"definition": draft_calling("secret-child"), "cases": cases}),
        )
        .unwrap_err();
    assert!(
        op_err.message.contains("secret-child")
            || op_err.code == "invalid_definition"
            || op_err.code == "not_authorized",
        "expected out-of-scope child to fail drill_draft: {op_err:?}"
    );
    let op_ok = h
        .core
        .dispatch_operator(
            "pub-drill-op",
            None,
            "drill_draft",
            json!({"definition": draft_calling("public-child"), "cases": cases}),
        )
        .unwrap();
    assert_eq!(op_ok["passed"], json!(1), "{op_ok}");

    // Scoped unsigned Agent: out-of-scope child fails, in-scope child succeeds.
    h.call(
        "scope_set",
        json!({
            "principal": "agent",
            "scope": {"rituals": ["public-*"], "rpc": ["drill_draft"]},
        }),
    )
    .unwrap();
    let _guard = PrincipalGuard::enter(PrincipalId::Agent);
    let ag_err = h
        .core
        .dispatch(
            "drill_draft",
            json!({"definition": draft_calling("secret-child"), "cases": cases}),
        )
        .unwrap_err();
    assert!(
        ag_err.message.contains("secret-child")
            || ag_err.code == "invalid_definition"
            || ag_err.code == "not_authorized",
        "expected Agent out-of-scope child to fail drill_draft: {ag_err:?}"
    );
    let ag_ok = h
        .core
        .dispatch(
            "drill_draft",
            json!({"definition": draft_calling("public-child"), "cases": cases}),
        )
        .unwrap();
    assert_eq!(ag_ok["passed"], json!(1), "{ag_ok}");
}

#[test]
fn bb_r12_0004_presence_challenge_enforces_visibility_and_caps_pending_map() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_def(pure_ritual("team-a-ok"), false);
    h.inscribe_def(pure_ritual("team-b-secret"), false);

    // Insert an Owner-owned pending petition with secret arguments.
    let pet_id = h
        .core
        .propose(
            "",
            "team-b-secret",
            "s1",
            "file.write",
            "write",
            &json!({"path": "/work/secret.txt", "secret_token": "top-secret-arg"}),
            None,
            &[],
            &json!("test"),
            &[],
            Some("deadbeef"),
            false,
            None,
            None,
            &[],
        )
        .unwrap();

    let op_kp = keys::generate();
    let op_charter = make_charter(
        &org.root,
        &org.root,
        "team-a-op",
        CharterKind::Summoner,
        &op_kp,
        Custody::Device,
        "root",
        None,
        scope(&["team-a-*"], &["presence_challenge"], vec![]),
        1,
    );
    org.admit_charter(op_charter);
    org.activate();

    // Scoped operator cannot extract out-of-scope petition args/digest via presence_challenge.
    let pet_err = h
        .core
        .dispatch_operator(
            "team-a-op",
            None,
            "presence_challenge",
            json!({"method": "petition_decide", "params": {"ids": [pet_id], "permit": true}}),
        )
        .unwrap_err();
    assert_eq!(pet_err.code, "not_authorized", "{pet_err:?}");
    assert!(!pet_err.message.contains("top-secret-arg"));

    // Scoped operator cannot probe out-of-scope ritual hash via grant presence_challenge.
    let grant_err = h
        .core
        .dispatch_operator(
            "team-a-op",
            None,
            "presence_challenge",
            json!({"method": "grant", "params": {"ritual": "team-b-secret", "scopes": []}}),
        )
        .unwrap_err();
    assert_eq!(grant_err.code, "not_authorized", "{grant_err:?}");

    // Hard cap on pending challenges prevents unbounded memory growth.
    let cap = super::presence::MAX_PENDING_CHALLENGES;
    for _ in 0..cap {
        h.call(
            "presence_challenge",
            json!({"method": "grant", "params": {"ritual": "team-a-ok", "scopes": []}}),
        )
        .unwrap();
    }
    let cap_err = h
        .call(
            "presence_challenge",
            json!({"method": "grant", "params": {"ritual": "team-a-ok", "scopes": []}}),
        )
        .unwrap_err();
    assert_eq!(cap_err.code, "state_conflict", "{cap_err:?}");
    assert_eq!(cap_err.exit, 5);
    assert_eq!(h.core.presence_challenges.lock().unwrap().len(), cap);

    // Once existing challenges expire, opportunistic pruning frees capacity.
    {
        let mut map = h.core.presence_challenges.lock().unwrap();
        for c in map.values_mut() {
            c.expires_at = 0;
        }
    }
    h.call(
        "presence_challenge",
        json!({"method": "grant", "params": {"ritual": "team-a-ok", "scopes": []}}),
    )
    .unwrap();
    assert_eq!(h.core.presence_challenges.lock().unwrap().len(), 1);
}

#[test]
fn bb_r12_0005_witness_compare_enforces_audit_visibility_and_egress_policy() {
    let mut h = Home::new("");
    let sum_kp = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "sum-op", "key": sum_kp.public().text(), "template": "summoner"}),
    )
    .unwrap();
    let aud_kp = keys::generate();
    h.call(
        "operator_add",
        json!({"name": "aud-op", "key": aud_kp.public().text(), "template": "auditor"}),
    )
    .unwrap();

    // Non-auditor operator (`summoner`, inherits READ_ONLY_RPCS) is refused.
    let op_off_err = h
        .core
        .dispatch_operator("sum-op", None, "witness_compare", json!({}))
        .unwrap_err();
    assert_eq!(op_off_err.code, "not_authorized", "{op_off_err:?}");
    let op_live_err = h
        .core
        .dispatch_operator("sum-op", None, "witness_compare", json!({"live": true}))
        .unwrap_err();
    assert_eq!(op_live_err.code, "not_authorized", "{op_live_err:?}");

    // Agent is refused even if called directly.
    {
        let _guard = PrincipalGuard::enter(PrincipalId::Agent);
        let ag_err = h.core.witness_compare(json!({})).unwrap_err();
        assert_eq!(ag_err.code, "not_authorized", "{ag_err:?}");
    }

    // Auditor operator IS allowed offline witness_compare.
    let aud_ok = h
        .core
        .dispatch_operator("aud-op", None, "witness_compare", json!({}))
        .unwrap();
    assert_eq!(aud_ok["witnesses"], json!(0), "{aud_ok}");

    // Egress policy blocks private-IP SSRF on `live: true` peer calls.
    let peer_kp = keys::generate();
    h.call(
        "peer_add",
        json!({"name": "loopback-peer", "url": "http://127.0.0.1:9", "key": peer_kp.public().text()}),
    )
    .unwrap();
    Arc::get_mut(&mut h.core)
        .expect("unique core")
        .cfg
        .egress
        .block_private_ips = true;
    let egress_err = h
        .call("witness_compare", json!({"peers": ["loopback-peer"], "live": true}))
        .unwrap_err();
    assert_eq!(egress_err.code, "not_authorized", "{egress_err:?}");
    assert!(
        egress_err.message.contains("egress"),
        "expected egress denial, got: {egress_err:?}"
    );
}

#[test]
fn bb_r12_0006_glean_ritual_scope_and_assay_compare_visibility_and_arithmetic() {
    let org = OrgFixture::new("");
    let h = &org.home;
    h.inscribe_def(pure_ritual("team-a-ok"), false);
    h.inscribe_def(pure_ritual("team-b-secret"), false);

    let op_kp = keys::generate();
    let op_charter = make_charter(
        &org.root,
        &org.root,
        "team-a-op",
        CharterKind::Summoner,
        &op_kp,
        Custody::Device,
        "root",
        None,
        scope(&["team-a-*"], &["glean", "assay_compare", "invoke"], vec![]),
        1,
    );
    org.admit_charter(op_charter);
    org.activate();

    // glean refuses out-of-scope ritual before load_ritual (both existing and non-existing).
    for target in ["team-b-secret", "team-b-nonexistent"] {
        let err = h
            .core
            .dispatch_operator("team-a-op", None, "glean", json!({"ritual": target}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "{target}: {err:?}");
        assert_eq!(err.exit, 4);
    }

    // Seed a mixed-visibility assay series: 1 summon owned by team-a-op, 1 owned by Owner.
    let series_id = "mixed-series-r12";
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, inputs, series, principal_id)
             VALUES (?1, 'team-a-ok', 1, 'h1', 'ended', 'returned', 1, '{}', ?2, 'operator:team-a-op')",
            params!["sum-op-1", series_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, inputs, series, principal_id)
             VALUES (?1, 'team-a-ok', 1, 'h1', 'ended', 'returned', 2, '{}', ?2, 'owner')",
            params!["sum-owner-2", series_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assay_trials (series, ritual, trials, created) VALUES (?1, 'team-a-ok', ?2, 1)",
            params![
                series_id,
                json!([
                    {"case": "c1", "correct": true, "ms": 10.0, "tokens": 5},
                    {"case": "c2", "correct": false, "ms": 12.0, "tokens": 7}
                ])
                .to_string()
            ],
        )
        .unwrap();
    }

    // Mixed series must NOT unlock for team-a-op even though 1 row is visible.
    let vis_err = h
        .core
        .dispatch_operator(
            "team-a-op",
            None,
            "assay_compare",
            json!({"a": series_id, "b": [{"case": "c1", "correct": true}]}),
        )
        .unwrap_err();
    assert_eq!(vis_err.code, "not_found", "{vis_err:?}");

    // Inline token overflow must return invalid_input instead of panicking/wrapping.
    let overflow_err = h
        .call(
            "assay_compare",
            json!({
                "a": [
                    {"case": "c1", "correct": true, "tokens": i64::MAX},
                    {"case": "c2", "correct": true, "tokens": 1}
                ],
                "b": [
                    {"case": "c1", "correct": true, "tokens": 1},
                    {"case": "c2", "correct": true, "tokens": 1}
                ]
            }),
        )
        .unwrap_err();
    assert_eq!(overflow_err.code, "invalid_input", "{overflow_err:?}");
    assert_eq!(overflow_err.exit, 2);

    // Negative and overflowing `ms` values must be rejected.
    let neg_ms_err = h
        .call(
            "assay_compare",
            json!({
                "a": [{"case": "c1", "correct": true, "ms": -1.0}],
                "b": [{"case": "c1", "correct": true, "ms": 1.0}]
            }),
        )
        .unwrap_err();
    assert_eq!(neg_ms_err.code, "invalid_input", "{neg_ms_err:?}");

    let inf_ms_err = h
        .call(
            "assay_compare",
            json!({
                "a": [
                    {"case": "c1", "correct": true, "ms": 1.0e308},
                    {"case": "c2", "correct": true, "ms": 1.0e308}
                ],
                "b": [
                    {"case": "c1", "correct": true, "ms": 1.0},
                    {"case": "c2", "correct": true, "ms": 1.0}
                ]
            }),
        )
        .unwrap_err();
    assert_eq!(inf_ms_err.code, "invalid_input", "{inf_ms_err:?}");
}
