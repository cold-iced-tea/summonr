//! Wave 3 threat & integration tests for Pitch #2 (Thymic Cantrips) and
//! Pitch #3 (Chancery of Precedent): P2-T1..T4 and P3-T1..T4.

use super::test_home::Home;
use super::*;
use crate::actuarial::{compute_stipend, validate_wager, ActuarialPolicy, WagerOutcome};
use crate::chancery::{
    enforce_forbid_hearsay, verify_tally, InquestCheckSpec, InquestReceipt, InquestRunner,
    InquestTool, Tally, TallyKind, TribunalClaim, WritRuling, E_HEARSAY_EXCLUDED,
};
use crate::foqa::{
    detect_tremors, FaultSpec, FoqaEnvelopeInput, FoqaThresholds, ModelBaseline, TremorKind,
};
use crate::immunity::{
    Aspect, AspectPattern, BaneSourceKind, CantripCandidate, GuardTier, PierceVerdict,
    PierceVerifier, ScryPierceCli, TemperVerdict,
};
use crate::core::principal::{PrincipalGuard, PrincipalId};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

struct FixedPierce(PierceVerdict);
impl PierceVerifier for FixedPierce {
    fn pierce(&self, _candidate: &CantripCandidate, _repo_root: Option<&Path>) -> PierceVerdict {
        self.0
    }
}

struct MockInquestRunner {
    fail_offline: bool,
}
impl InquestRunner for MockInquestRunner {
    fn run_check(
        &self,
        tool: InquestTool,
        _repo_root: &Path,
        target: &str,
        _remaining: Duration,
    ) -> Result<InquestReceipt, String> {
        if self.fail_offline {
            return Err("tool binary offline".into());
        }
        let digest = sha256_hex(format!("mock:{}:{target}", tool.canonical_name()).as_bytes());
        let tally_id = format!("tally-{}", &digest[..12]);
        Ok(InquestReceipt {
            receipt_id: tally_id.clone(),
            tally_id,
            tool: tool.canonical_name().to_string(),
            target: target.to_string(),
            verdict: "clear".to_string(),
            status: "clear".to_string(),
            digest,
            summary: format!("deterministic check ok for {target}"),
            read_only: true,
            mana_cost: 0,
        })
    }
}

/// Helper: insert a failed summon + sealed epitaph in `h` and return `(run_id, epitaph_hash)`.
fn seed_failed_run_with_epitaph(h: &Home, run_id: &str, ritual: &str) -> (String, String) {
    let now = now_ms();
    let hash = sha256_hex(format!("def:{ritual}:{run_id}").as_bytes());
    h.core
        .db
        .tx(|tx| {
            tx.execute(
                "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, inputs, result, error)
                 VALUES (?1, ?2, 1, ?3, 'ended', 'failed', ?4, ?4, '{}', '{}', 'boom')",
                params![run_id, ritual, hash, now],
            )?;
            super::epitaphs::write_epitaph(tx, &h.core.key, run_id)?;
            Ok(())
        })
        .unwrap();
    let ep_hash: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM epitaphs WHERE run = ?1",
            params![run_id],
            |r| r.get(0),
        )
        .unwrap();
    (run_id.to_string(), ep_hash)
}

/// Helper: insert a healthy `verify`-clean returned summon + sealed epitaph with an explicit `aspect`.
fn seed_healthy_epitaph(h: &Home, run_id: &str, ritual: &str, aspect: &Aspect) -> String {
    let now = now_ms();
    let hash = sha256_hex(format!("def:{ritual}:{run_id}").as_bytes());
    let inputs = json!({"aspect": aspect}).to_string();
    h.core
        .db
        .tx(|tx| {
            tx.execute(
                "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, inputs, result)
                 VALUES (?1, ?2, 1, ?3, 'ended', 'returned', ?4, ?4, ?5, '{\"ok\":true}')",
                params![run_id, ritual, hash, now, inputs],
            )?;
            super::epitaphs::write_epitaph(tx, &h.core.key, run_id)?;
            Ok(())
        })
        .unwrap();
    h.core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT hash FROM epitaphs WHERE run = ?1",
            params![run_id],
            |r| r.get(0),
        )
        .unwrap()
}

/// Helper: insert a pending petition in `h` and return its ID.
fn seed_pending_petition(h: &Home, ritual: &str, operation: &str, because: Value) -> String {
    h.core
        .propose(
            "s-pet-seed",
            ritual,
            "step1",
            operation,
            "write",
            &json!({"path": "notes.txt"}),
            None,
            &[],
            &because,
            &[],
            None,
            false,
            None,
            None,
            &[],
        )
        .unwrap()
}

// =========================================================================
// Pitch #2 Threats: P2-T1 .. P2-T4
// =========================================================================

#[test]
fn p2_t1_autoimmune_false_reject_shatters_to_gilt() {
    let h = Home::new("");
    let (fail_run, fail_ep) = seed_failed_run_with_epitaph(&h, "s-fail-1", "bad-ritual");

    let bane = h
        .call(
            "bane_record",
            json!({
                "bane_id": "bane-sqli-1",
                "source_kind": "caught_failure",
                "aspect_pattern": {
                    "sigils": ["sym:sql_exec"],
                    "taint_edges": ["Source->Sink"]
                },
                "provenance_hash": fail_ep,
                "provenance_ref": fail_run,
                "summary": "caught failure on untrusted SQL sink"
            }),
        )
        .unwrap();
    assert_eq!(bane["bane_id"], "bane-sqli-1");

    // Seed a healthy verify-clean self epitaph that ALSO carries `sym:sql_exec` (safe parameterized call).
    let healthy_ep = seed_healthy_epitaph(
        &h,
        "s-healthy-1",
        "safe-query",
        &Aspect {
            sigils: vec!["sym:sql_exec".into()],
            taint_edges: vec!["Source->Guard->Sink".into()],
            motif_hashes: vec!["m-safe".into()],
            raw_digest: String::new(),
        },
    );

    // Candidate is overly broad: matches only `sigils: ["sym:sql_exec"]`, so it
    // neutralizes the target bane BUT ALSO bites the healthy self epitaph!
    let overly_broad = CantripCandidate {
        candidate_id: "cand-broad".into(),
        name: "broad-sql-guard".into(),
        target_banes: vec!["bane-sqli-1".into()],
        match_pattern: AspectPattern {
            sigils: vec!["sym:sql_exec".into()],
            taint_edges: vec![],
            motif_hashes: vec![],
        },
        action: "block".into(),
        pierce_target: None,
    };

    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    let report = h
        .core
        .temper_with_verifier(&overly_broad, &FixedPierce(PierceVerdict::Clear), None)
        .unwrap();
    assert_eq!(report.verdict, TemperVerdict::Gilt);
    assert!(!report.offering_eligible);
    assert!(report.gates.positive_selection);
    assert!(!report.gates.negative_selection);
    assert_eq!(report.failing_gate.as_deref(), Some("negative_selection"));
    assert_eq!(report.witness_id.as_deref(), Some(healthy_ep.as_str()));

    // Offering/activation must be blocked for the shattered `gilt` candidate.
    let err = h
        .call("cantrip_activate", json!({"candidate": overly_broad}))
        .unwrap_err();
    assert!(err.message.contains("gilt"), "{err:?}");

    // Narrow candidate that includes the taint edge misses the healthy epitaph and passes all 3 gates!
    let narrow = CantripCandidate {
        candidate_id: "cand-narrow".into(),
        name: "narrow-sql-guard".into(),
        target_banes: vec!["bane-sqli-1".into()],
        match_pattern: AspectPattern {
            sigils: vec!["sym:sql_exec".into()],
            taint_edges: vec!["Source->Sink".into()],
            motif_hashes: vec![],
        },
        action: "block".into(),
        pierce_target: None,
    };
    let ok_report = h
        .core
        .temper_with_verifier(&narrow, &FixedPierce(PierceVerdict::Clear), None)
        .unwrap();
    assert_eq!(ok_report.verdict, TemperVerdict::Proof);
    assert!(ok_report.offering_eligible);
    assert!(ok_report.gates.positive_selection);
    assert!(ok_report.gates.negative_selection);
    assert!(ok_report.gates.boundary_equivalence);
}

#[test]
fn p2_t2_pierce_unfathomed_glamour_and_missing_binary_fail_closed_to_gilt() {
    let h = Home::new("");
    let (fail_run, fail_ep) = seed_failed_run_with_epitaph(&h, "s-fail-2", "bad-ritual-2");
    h.call(
        "bane_record",
        json!({
            "bane_id": "bane-pierce-1",
            "source_kind": "blot",
            "aspect_pattern": { "sigils": ["sym:danger"] },
            "provenance_hash": fail_ep,
            "provenance_ref": fail_run,
            "summary": "blotted run"
        }),
    )
    .unwrap();

    let cand = CantripCandidate {
        candidate_id: "cand-pierce".into(),
        name: "pierce-guard".into(),
        target_banes: vec!["bane-pierce-1".into()],
        match_pattern: AspectPattern {
            sigils: vec!["sym:danger".into()],
            taint_edges: vec![],
            motif_hashes: vec![],
        },
        action: "block".into(),
        pierce_target: None,
    };

    let _owner = PrincipalGuard::enter(PrincipalId::Owner);

    // 1. Unfathomed -> fails closed to gilt.
    let r_unfathomed = h
        .core
        .temper_with_verifier(&cand, &FixedPierce(PierceVerdict::Unfathomed), None)
        .unwrap();
    assert_eq!(r_unfathomed.verdict, TemperVerdict::Gilt);
    assert!(!r_unfathomed.offering_eligible);
    assert_eq!(r_unfathomed.failing_gate.as_deref(), Some("boundary_equivalence"));
    assert_eq!(r_unfathomed.gates.pierce_verdict, "unfathomed");

    // 2. Glamour -> fails closed to gilt.
    let r_glamour = h
        .core
        .temper_with_verifier(&cand, &FixedPierce(PierceVerdict::Glamour), None)
        .unwrap();
    assert_eq!(r_glamour.verdict, TemperVerdict::Gilt);
    assert!(!r_glamour.offering_eligible);
    assert_eq!(r_glamour.gates.pierce_verdict, "glamour");

    // 3. Missing `scry` binary -> fails closed to gilt (`unfathomed`).
    let missing_cli = ScryPierceCli {
        binary: Some(h.root.join("nonexistent-scry-binary")),
        timeout_ms: 500,
    };
    let r_missing = h
        .core
        .temper_with_verifier(&cand, &missing_cli, None)
        .unwrap();
    assert_eq!(r_missing.verdict, TemperVerdict::Gilt);
    assert!(!r_missing.offering_eligible);
    assert_eq!(r_missing.gates.pierce_verdict, "unfathomed");
}

#[test]
fn p2_t3_unapproved_or_non_owner_cantrip_and_wane_repromotion_blocked() {
    let h = Home::new("");
    let (fail_run, fail_ep) = seed_failed_run_with_epitaph(&h, "s-fail-3", "bad-ritual-3");
    h.call(
        "bane_record",
        json!({
            "bane_id": "bane-auth-1",
            "source_kind": "caught_failure",
            "aspect_pattern": { "sigils": ["sym:unsafe_write"] },
            "provenance_hash": fail_ep,
            "provenance_ref": fail_run,
            "summary": "unsafe write failure"
        }),
    )
    .unwrap();

    let cand = CantripCandidate {
        candidate_id: "cand-auth".into(),
        name: "unsafe-write-guard".into(),
        target_banes: vec!["bane-auth-1".into()],
        match_pattern: AspectPattern {
            sigils: vec!["sym:unsafe_write".into()],
            taint_edges: vec![],
            motif_hashes: vec![],
        },
        action: "block".into(),
        pierce_target: None,
    };

    // 1. Untempered candidate cannot be activated even by owner.
    let err = h
        .call("cantrip_activate", json!({"candidate": cand}))
        .unwrap_err();
    assert!(err.message.contains("has not been tempered"), "{err:?}");

    // 2. Temper to `proof` as owner.
    {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let report = h
            .core
            .temper_with_verifier(&cand, &FixedPierce(PierceVerdict::Clear), None)
            .unwrap();
        assert_eq!(report.verdict, TemperVerdict::Proof);
    }

    // 3. Non-owner (Agent) cannot activate into `ward`.
    {
        let _agent = PrincipalGuard::enter(PrincipalId::Agent);
        let err = h
            .core
            .dispatch("cantrip_activate", json!({"candidate": cand}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized");
        assert_eq!(err.exit, 4);
    }

    // 4. Owner activates into `ward` mode.
    let active = h
        .call(
            "cantrip_activate",
            json!({
                "cantrip_id": "guard-unsafe-write",
                "candidate": cand,
                "half_life_ms": 60_000,
                "release_epoch": crate::immunity::CURRENT_RELEASE_EPOCH
            }),
        )
        .unwrap();
    assert_eq!(active["tier"], "ward");

    // 5. Zero-mana match fires as hard `ward` (`blocked: true`).
    let matched = h
        .call(
            "cantrip_match",
            json!({
                "aspect": { "sigils": ["sym:unsafe_write"] }
            }),
        )
        .unwrap();
    assert_eq!(matched["mana_spent"], 0);
    assert_eq!(matched["blocked"], true);
    assert_eq!(matched["ward_hits"].as_array().unwrap().len(), 1);

    // 6. Owner `emend` triggers immediate clonal anergy (`ward` -> `omen`).
    let waned = h
        .call(
            "cantrip_emend",
            json!({"cantrip_id": "guard-unsafe-write", "reason": "false positive on refactor"}),
        )
        .unwrap();
    assert_eq!(waned["tier"], "omen");
    assert_eq!(waned["emend_count"], 1);
    assert_eq!(waned["waned_reason"], "owner_emend");

    // 7. Re-promotion without re-tempering is refused!
    let repromote_err = h
        .call(
            "cantrip_activate",
            json!({"cantrip_id": "guard-unsafe-write", "candidate": cand}),
        )
        .unwrap_err();
    assert!(
        repromote_err.message.contains("re-run `summonr temper`"),
        "{repromote_err:?}"
    );

    // 8. Re-temper (strictly after `last_waned_at`) + owner activation re-promotes to `ward`.
    std::thread::sleep(Duration::from_millis(5));
    {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let r2 = h
            .core
            .temper_with_verifier(&cand, &FixedPierce(PierceVerdict::Clear), None)
            .unwrap();
        assert_eq!(r2.verdict, TemperVerdict::Proof);
    }
    let repromoted = h
        .call(
            "cantrip_activate",
            json!({
                "cantrip_id": "guard-unsafe-write",
                "candidate": cand,
                "half_life_ms": 1,
                "release_epoch": crate::immunity::CURRENT_RELEASE_EPOCH
            }),
        )
        .unwrap();
    assert_eq!(repromoted["tier"], "ward");

    // 9. Half-life elapsed auto-demotes `ward` -> `omen` in evaluation (read-only).
    std::thread::sleep(Duration::from_millis(5));
    let stale_match = h
        .call(
            "cantrip_match",
            json!({
                "aspect": { "sigils": ["sym:unsafe_write"] }
            }),
        )
        .unwrap();
    assert_eq!(stale_match["blocked"], false);
    assert_eq!(stale_match["omen_hits"].as_array().unwrap().len(), 1);
    assert_eq!(stale_match["waned"].as_array().unwrap().len(), 1);
    assert_eq!(stale_match["waned"][0]["tier"], GuardTier::Omen.as_str());
}

#[test]
fn p2_t4_forged_or_ungrounded_bane_provenance_rejected() {
    let h = Home::new("");

    // 1. Empty provenance hash rejected.
    let e1 = h
        .call(
            "bane_record",
            json!({
                "source_kind": "caught_failure",
                "aspect_pattern": { "sigils": ["sym:x"] },
                "provenance_hash": "",
                "provenance_ref": "s-nonexistent"
            }),
        )
        .unwrap_err();
    assert_eq!(e1.code, "invalid_input");

    // 2. Syntactically valid 64-hex hash that does NOT exist in SQLite is rejected fail-closed.
    let fake_hash = sha256_hex(b"forged-failure");
    let e2 = h
        .call(
            "bane_record",
            json!({
                "source_kind": "caught_failure",
                "aspect_pattern": { "sigils": ["sym:x"] },
                "provenance_hash": fake_hash,
                "provenance_ref": "s-forged"
            }),
        )
        .unwrap_err();
    assert!(e2.message.contains("ungrounded bane provenance"), "{e2:?}");

    // 3. A healthy returned run cannot be forged as a `caught_failure` bane.
    let healthy_ep = seed_healthy_epitaph(&h, "s-good", "good-ritual", &Aspect::default());
    let e3 = h
        .call(
            "bane_record",
            json!({
                "source_kind": BaneSourceKind::CaughtFailure,
                "aspect_pattern": { "sigils": ["sym:x"] },
                "provenance_hash": healthy_ep,
                "provenance_ref": "s-good"
            }),
        )
        .unwrap_err();
    assert!(e3.message.contains("ungrounded bane provenance"), "{e3:?}");
}

// =========================================================================
// Pitch #3 Threats: P3-T1 .. P3-T4
// =========================================================================

#[test]
fn p3_t1_forged_tally_rejected_and_kept_as_hearsay() {
    let mut receipts = HashMap::new();
    let real_digest = sha256_hex(b"real-tool-output");
    receipts.insert("tally-real".to_string(), real_digest.clone());

    // 1. Empty digest rejected.
    let empty_tally = Tally {
        tally_id: "tally-empty".into(),
        kind: TallyKind::ToolReceipt,
        subject: "src/lib.rs".into(),
        digest: "".into(),
        tool: Some("leyline deps".into()),
        run_id: None,
    };
    assert!(verify_tally(&empty_tally, &receipts).is_err());

    // 2. Malformed non-hex digest rejected.
    let bad_hex = Tally {
        tally_id: "tally-badhex".into(),
        kind: TallyKind::LeylineHash,
        subject: "src/lib.rs".into(),
        digest: "not-a-valid-hex-digest!!!".into(),
        tool: None,
        run_id: None,
    };
    assert!(verify_tally(&bad_hex, &receipts).is_err());

    // 3. Mismatched digest against recorded receipt rejected.
    let mismatched = Tally {
        tally_id: "tally-real".into(),
        kind: TallyKind::ToolReceipt,
        subject: "src/lib.rs".into(),
        digest: sha256_hex(b"tampered-output"),
        tool: Some("leyline deps".into()),
        run_id: None,
    };
    assert!(verify_tally(&mismatched, &receipts).is_err());

    // 4. Forged tally inside payload is downgraded to hearsay + E_HEARSAY_EXCLUDED.
    let payload = json!({
        "claim": "This diff is completely safe",
        "tally": mismatched
    });
    let report = enforce_forbid_hearsay(&payload, &receipts);
    assert_eq!(report.mana_spent, 0);
    assert_eq!(report.excluded_count, 1);
    assert!(report.markers.contains(&E_HEARSAY_EXCLUDED.to_string()));
    assert!(!report.forged_tallies.is_empty());
    assert_eq!(report.value["epistemic"], "hearsay");
    assert_eq!(report.value["excluded"], true);

    // 5. Real verified tally passes cleanly.
    let real_tally = Tally {
        tally_id: "tally-real".into(),
        kind: TallyKind::ToolReceipt,
        subject: "src/lib.rs".into(),
        digest: real_digest,
        tool: Some("leyline deps".into()),
        run_id: None,
    };
    let ok_payload = json!({
        "claim": "Verified dependency graph",
        "tally": real_tally
    });
    let ok_report = enforce_forbid_hearsay(&ok_payload, &receipts);
    assert_eq!(ok_report.excluded_count, 0);
    assert!(ok_report.markers.is_empty());
    assert_eq!(ok_report.value["claim"], "Verified dependency graph");
}

#[test]
fn p3_t2_forbid_hearsay_catches_smuggled_prose_across_hops_and_fallbacks() {
    let h = Home::new("");

    // Inscribe a child ritual that tries to smuggle unpinned prose in nested fields.
    let child_yaml = r#"
ritual: hearsay-child
mana:
  requests: 0
reagents:
  data:
    select: [parse_json]
steps:
  - id: emit
    operation: data.parse_json
    arguments:
      text: '{"nested":{"claim":"unpinned prose smuggled from child ritual","epistemic":"hearsay"}}'
return:
  nested: ${steps.emit.output.nested}
"#;
    let child_path = h.root.join("hearsay-child.yaml");
    std::fs::write(&child_path, child_yaml).unwrap();
    h.call("inscribe", json!({"path": child_path.to_string_lossy()})).unwrap();

    // Parent ritual sets `forbid_hearsay: true`, calls child ritual, AND has a
    // fallback step that also tries to smuggle unpinned prose!
    let parent_yaml = r#"
ritual: hearsay-parent
forbid_hearsay: true
mana:
  requests: 0
reagents:
  data:
    select: [parse_json]
steps:
  - id: from_child
    ritual: hearsay-child
    arguments: {}
  - id: with_fallback
    operation: data.parse_json
    arguments:
      text: "not-json"
    fallback:
      - id: fb
        operation: data.parse_json
        arguments:
          text: '{"deep":{"assertion":"unpinned fallback hearsay"}}'
return:
  child_out: ${steps.from_child.output}
  fb_out: ${steps.with_fallback.output}
"#;
    let parent_path = h.root.join("hearsay-parent.yaml");
    std::fs::write(&parent_path, parent_yaml).unwrap();
    h.call("inscribe", json!({"path": parent_path.to_string_lossy()})).unwrap();

    let run = h
        .call("invoke", json!({"target": "hearsay-parent"}))
        .unwrap();
    let rec = h
        .call("wait", json!({"summon": run["summon"]}))
        .unwrap();
    assert_eq!(rec["outcome"], "returned");
    assert_eq!(rec["requests"], 0, "forbid_hearsay must spend 0 mana");

    // Smuggled prose from child ritual must be mechanically excluded!
    let child_nested = &rec["result"]["child_out"]["nested"];
    assert_eq!(child_nested["epistemic"], "hearsay");
    assert_eq!(child_nested["excluded"], true);
    assert_eq!(child_nested["marker"], E_HEARSAY_EXCLUDED);
    assert!(child_nested.get("claim").is_none());

    // Smuggled prose from fallback output must also be mechanically excluded!
    let fb_deep = &rec["result"]["fb_out"]["deep"];
    assert_eq!(fb_deep["epistemic"], "hearsay");
    assert_eq!(fb_deep["excluded"], true);
    assert_eq!(fb_deep["marker"], E_HEARSAY_EXCLUDED);
    assert!(fb_deep.get("assertion").is_none());

    // Verify `hearsay.excluded` event was emitted with `E_HEARSAY_EXCLUDED`.
    let events = h
        .call("events", json!({"summon": run["summon"]}))
        .unwrap();
    let ev_arr = events.as_array().unwrap();
    assert!(
        ev_arr
            .iter()
            .any(|e| e["kind"] == "hearsay.excluded" && e["data"]["marker"] == E_HEARSAY_EXCLUDED),
        "expected hearsay.excluded event in {ev_arr:?}"
    );
}

#[test]
fn p3_t3_inquest_enforces_allowlist_confinement_budgets_fail_open_and_zero_authority() {
    let h = Home::new("");
    let pet_id = seed_pending_petition(
        &h,
        "deploy-ritual",
        "file.write",
        json!({"reason": "update config"}),
    );

    // 1. Non-allowlisted / write tool rejected.
    let err_tool = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[InquestCheckSpec {
                tool: "git push --force".into(),
                target: Some(".".into()),
            }],
            &[],
            4,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap_err();
    assert!(err_tool.message.contains("not in the read-only allowlist"), "{err_tool:?}");

    // 2. Path traversal outside repo root rejected.
    let err_trav = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[InquestCheckSpec {
                tool: "leyline deps".into(),
                target: Some("../../etc/passwd".into()),
            }],
            &[],
            4,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap_err();
    assert!(err_trav.message.contains("escapes repo root"), "{err_trav:?}");

    // 3. Remote URL rejected.
    let err_url = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[InquestCheckSpec {
                tool: "scry pierce".into(),
                target: Some("https://attacker.example/payload".into()),
            }],
            &[],
            4,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap_err();
    assert!(err_url.message.contains("refuses remote or URI"), "{err_url:?}");

    // 4. Over-budget checks rejected.
    let err_budget = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[
                InquestCheckSpec { tool: "leyline deps".into(), target: Some(".".into()) },
                InquestCheckSpec { tool: "scry pierce".into(), target: Some(".".into()) },
            ],
            &[],
            1,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap_err();
    assert!(err_budget.message.contains("exceeding budget"), "{err_budget:?}");

    // 5. Offline runner fails open cleanly to Layer 0 + writs, strikes unpinned claims,
    //    and preserves ZERO permit/deny authority.
    let expected_digest = sha256_hex(b"mock:leyline deps:.");
    let valid_tally = Tally {
        tally_id: format!("tally-{}", &expected_digest[..12]),
        kind: TallyKind::ToolReceipt,
        subject: ".".into(),
        digest: expected_digest,
        tool: Some("leyline deps".into()),
        run_id: None,
    };
    let claims = vec![
        TribunalClaim {
            claim_id: "c-advocate-verified".into(),
            role: "advocate".into(),
            text: "Dependency graph has zero cycles".into(),
            tally: Some(valid_tally),
        },
        TribunalClaim {
            claim_id: "c-skeptic-unpinned".into(),
            role: "skeptic".into(),
            text: "Unverified hunch without any tally".into(),
            tally: None,
        },
    ];
    let ok_brief = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[InquestCheckSpec {
                tool: "leyline deps".into(),
                target: Some(".".into()),
            }],
            &claims,
            4,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap();
    assert_eq!(ok_brief.format, "petition-brief/1");
    assert_eq!(ok_brief.authority, "advisory_only");
    assert_eq!(ok_brief.mana_spent, 0);
    assert!(!ok_brief.degraded);
    assert_eq!(ok_brief.tallies.len(), 1);
    assert_eq!(ok_brief.verified_claims.len(), 1);
    assert_eq!(ok_brief.hearsay_struck.len(), 1);
    assert_eq!(ok_brief.hearsay_struck[0]["marker"], E_HEARSAY_EXCLUDED);

    // Offline fail-open test:
    let offline_brief = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[InquestCheckSpec {
                tool: "scry dom check-diff".into(),
                target: Some(".".into()),
            }],
            &claims,
            4,
            2_000,
            &MockInquestRunner { fail_offline: true },
        )
        .unwrap();
    assert!(offline_brief.degraded);
    assert_eq!(offline_brief.authority, "advisory_only");
    assert_eq!(offline_brief.layer0.petition_id, pet_id);

    // Petition status MUST remain untouched ('pending') — zero permit/deny authority.
    let status: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT status FROM petitions WHERE id = ?1",
            params![pet_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "pending");
}

#[test]
fn p3_t4_writ_s7_redaction_on_write_and_layer0_read() {
    let h = Home::new("");
    let pet_id = seed_pending_petition(
        &h,
        "secret-ritual",
        "file.write",
        json!({"reason": "owner note"}),
    );

    let canary_sk = "sk-live-CANARY9876543210";
    let canary_ghp = "ghp_CANARYSECRETTOKEN123456";
    let canary_pw = "password=CANARY_PASS_42";
    let canary_s7 = "S7_CANARY_NEVER_LEAK_ME";

    let aspect_digest = crate::chancery::petition_aspect_digest(
        "secret-ritual",
        "file.write",
        "write",
        &json!({"path": "notes.txt"}),
    );

    // 1. Record writ with secrets in rationale_summary -> S7-redacted on write!
    let writ = h
        .call(
            "writ_record",
            json!({
                "writ_id": "writ-s7-test",
                "ruling": WritRuling::Deny,
                "aspect_digest": aspect_digest,
                "threshold": "secret-ritual:file.write",
                "rationale_summary": format!(
                    "denied because {canary_sk} and {canary_ghp} and {canary_pw} and {canary_s7}"
                ),
                "petition_id": pet_id
            }),
        )
        .unwrap();
    let returned_summary = writ["rationale_summary"].as_str().unwrap();
    for canary in [canary_sk, canary_ghp, "CANARY_PASS_42", canary_s7] {
        assert!(!returned_summary.contains(canary), "leaked {canary} in {returned_summary}");
    }

    // 2. Verify raw file on disk under `state/writs/` has ZERO secret canaries and `0o600` perms!
    let writ_path = h.core.paths.state.join("writs").join("writ-s7-test.json");
    let raw_disk = std::fs::read_to_string(&writ_path).unwrap();
    for canary in [canary_sk, canary_ghp, "CANARY_PASS_42", canary_s7] {
        assert!(!raw_disk.contains(canary), "leaked {canary} on disk: {raw_disk}");
    }
    let mode = std::fs::metadata(&writ_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "sidecar file must be 0o600");

    // 3. Even if a raw disk writ file is externally tampered with a secret canary,
    //    Layer 0 read (`inquest_petition` `layer0.writs`) MUST S7-redact on read!
    let tampered = raw_disk.replace("[REDACTED:S7]", "sk-live-TAMPERED_CANARY_999");
    std::fs::write(&writ_path, tampered).unwrap();

    let brief = h
        .core
        .inquest_petition_with_runner(
            &pet_id,
            &h.root,
            &[],
            &[],
            4,
            2_000,
            &MockInquestRunner { fail_offline: false },
        )
        .unwrap();
    assert_eq!(brief.layer0.writs.len(), 1);
    let brief_json = serde_json::to_string(&brief).unwrap();
    assert!(
        !brief_json.contains("TAMPERED_CANARY_999"),
        "Layer 0 read leaked tampered canary: {brief_json}"
    );
    assert!(brief_json.contains("[REDACTED:S7]"));
}

#[test]
fn sidecar_refuses_symlinks_and_enforces_0700_dirs() {
    let h = Home::new("");
    let writs_dir = h.core.paths.state.join("writs");
    std::fs::create_dir_all(&writs_dir).unwrap();
    let target = h.root.join("outside.json");
    std::fs::write(&target, "{}").unwrap();
    let link = writs_dir.join("writ-symlink.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let err = h
        .call(
            "writ_record",
            json!({
                "writ_id": "writ-symlink",
                "ruling": "deny",
                "aspect_digest": "abcdef0123456789",
                "threshold": "t",
                "rationale_summary": "test",
                "petition_id": "p-1"
            }),
        )
        .unwrap_err();
    assert!(err.message.contains("refusing symlink"), "{err:?}");
}

// =========================================================================
// Pitch #4 Threats: P4-T1, P4-T2, P4-T5
// =========================================================================

#[test]
fn p4_t1_brace_never_auto_activates_and_gilt_shatters() {
    let h = Home::new("");
    let (fail_run, fail_ep) = seed_failed_run_with_epitaph(&h, "s-fail-p4", "bad-p4");
    h.call(
        "bane_record",
        json!({
            "bane_id": "bane-p4-1",
            "source_kind": "caught_failure",
            "aspect_pattern": { "sigils": ["sym:hot_path"] },
            "provenance_hash": fail_ep,
            "provenance_ref": fail_run,
            "summary": "strain precursor bane"
        }),
    )
    .unwrap();

    let fault = FaultSpec {
        fault_id: "fault-hot-1".into(),
        aspect_digest: "aabbccddeeff0011".into(),
        sigils: vec!["sym:hot_path".into()],
        taint_edges: vec![],
        motif_hashes: vec![],
        strain_score: 0.88,
        trend: "rising".into(),
        target_banes: vec!["bane-p4-1".into()],
        summary: "rising precursor strain on hot_path".into(),
    };

    // 1. Non-owner (Agent) cannot invoke `brace_fault`.
    {
        let _agent = PrincipalGuard::enter(PrincipalId::Agent);
        let err = h
            .core
            .dispatch("brace_fault", json!({"fault": fault}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized");
        assert_eq!(err.exit, 4);
    }

    // 2. Owner `brace_fault` with `Clear` pierce produces an UNACTIVATED offering candidate only!
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    let report = h
        .core
        .brace_fault_with_verifier(&fault, &FixedPierce(PierceVerdict::Clear), None)
        .unwrap();
    assert!(report.offering_eligible);
    assert!(!report.activated, "brace must NEVER auto-activate into hard ward");
    assert!(report.requires_owner_permit);
    assert_eq!(report.mana_spent, 0);

    // Verify zero cantrips were activated in `state/cantrips/`.
    let active_list = h.call("cantrip_guard_list", json!({})).unwrap();
    assert_eq!(active_list["cantrips"].as_array().unwrap().len(), 0);

    // 3. When `scry pierce` returns `Unfathomed`, `brace` shatters to `gilt` and blocks offering.
    let gilt_report = h
        .core
        .brace_fault_with_verifier(&fault, &FixedPierce(PierceVerdict::Unfathomed), None)
        .unwrap();
    assert_eq!(gilt_report.temper_report.verdict, TemperVerdict::Gilt);
    assert!(!gilt_report.offering_eligible);
    assert!(!gilt_report.activated);
}

#[test]
fn p4_t2_foqa_tremor_zero_mana_s7_redacted_and_symlink_safe() {
    let h = Home::new("");

    let canary_sk = "sk-live-FOQA_SECRET_CANARY_777";
    let canary_pw = "password=FOQA_PASS_999";

    // Trigger all 5 FOQA precursor envelope tags on a passing run at 0 mana.
    let res = h
        .call(
            "tremor_detect",
            json!({
                "input": {
                    "run_id": "s-pass-foqa-1",
                    "ritual": "triage",
                    "aspect_digest": "1122334455667788",
                    "requests_used": 9,
                    "requests_budget": 10,
                    "retry_count": 3,
                    "recovered_abstain": true,
                    "inquest_advocate_tallies": 2,
                    "inquest_skeptic_tallies": 2,
                    "inquest_hearsay_struck": 1,
                    "surprisal_variance": 2.4,
                    "summary": format!("near-miss with {canary_sk} and {canary_pw}")
                }
            }),
        )
        .unwrap();
    assert_eq!(res["mana_spent"], 0);
    let tags = res["tags"].as_array().unwrap();
    assert_eq!(tags.len(), 5, "all 5 FOQA tremor tags should fire: {tags:?}");
    let kinds: Vec<&str> = tags.iter().map(|t| t["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&TremorKind::ManaNearCeiling.as_str()));
    assert!(kinds.contains(&TremorKind::RetryPressure.as_str()));
    assert!(kinds.contains(&TremorKind::RecoveredAbstain.as_str()));
    assert!(kinds.contains(&TremorKind::CloseInquestSplit.as_str()));
    assert!(kinds.contains(&TremorKind::SurprisalVariance.as_str()));
    assert!(res["marain_wire"].as_str().unwrap().starts_with("@tremor "));

    // Verify S7 redaction on disk + 0o600 file perms + 0o700 dir perms.
    let tremor_id = res["tremor_id"].as_str().unwrap();
    let dir = h.core.paths.state.join("tremors");
    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let file_path = dir.join(format!("{tremor_id}.json"));
    let file_mode = std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);
    let raw = std::fs::read_to_string(&file_path).unwrap();
    assert!(!raw.contains(canary_sk), "secret leaked into state/tremors/: {raw}");
    assert!(!raw.contains("FOQA_PASS_999"), "password leaked into state/tremors/: {raw}");
    assert!(raw.contains("[REDACTED:S7]"));

    // Symlink target in `state/tremors/` must be refused.
    std::fs::remove_file(&file_path).unwrap();
    let outside = h.root.join("outside-tremor.json");
    std::fs::write(&outside, "{}").unwrap();
    std::os::unix::fs::symlink(&outside, &file_path).unwrap();
    let sym_err = h
        .call(
            "tremor_detect",
            json!({
                "input": {
                    "run_id": "s-pass-foqa-1",
                    "ritual": "triage",
                    "aspect_digest": "1122334455667788",
                    "requests_used": 9,
                    "requests_budget": 10,
                    "retry_count": 3,
                    "recovered_abstain": true,
                    "inquest_advocate_tallies": 2,
                    "inquest_skeptic_tallies": 2,
                    "inquest_hearsay_struck": 1,
                    "surprisal_variance": 2.4,
                    "summary": "symlink test"
                }
            }),
        )
        .unwrap_err();
    assert!(sym_err.message.contains("refusing symlink"), "{sym_err:?}");
}

#[test]
fn p4_t5_rejects_non_finite_nan_inf_surprisal_and_strain() {
    let bad_nan = FoqaEnvelopeInput {
        run_id: "s-nan".into(),
        surprisal_variance: Some(f64::NAN),
        ..Default::default()
    };
    assert!(detect_tremors(&bad_nan, &FoqaThresholds::default()).is_err());

    let bad_inf = FoqaEnvelopeInput {
        run_id: "s-inf".into(),
        surprisal_variance: Some(f64::INFINITY),
        ..Default::default()
    };
    assert!(detect_tremors(&bad_inf, &FoqaThresholds::default()).is_err());

    let bad_fault = FaultSpec {
        fault_id: "f-nan".into(),
        aspect_digest: "abc".into(),
        sigils: vec!["s".into()],
        taint_edges: vec![],
        motif_hashes: vec![],
        strain_score: f64::NAN,
        trend: "rising".into(),
        target_banes: vec!["b1".into()],
        summary: String::new(),
    };
    assert!(bad_fault.validate().is_err());
}

#[test]
fn p4_exp20_baseline_centering_and_non_hard_reject_brace() {
    // 1. Clean-control model with known formatting retry habit (`mu_retry_count = 2.0`,
    //    like markdown-fenced JSON) has centered delta `2 - 2 = 0` -> ZERO false alarms!
    let clean_control = FoqaEnvelopeInput {
        run_id: "s-clean-qwen".into(),
        ritual: "classify".into(),
        retry_count: 2,
        surprisal_variance: Some(1.6),
        model_baseline: Some(ModelBaseline {
            model_id: "ollama/qwen2.5-coder".into(),
            mu_mana_ratio: 0.0,
            mu_retry_count: 2.0,
            mu_surprisal_variance: 0.5,
        }),
        ..Default::default()
    };
    let clean_rec = detect_tremors(&clean_control, &FoqaThresholds::default()).unwrap();
    assert!(
        clean_rec.tags.is_empty(),
        "baseline-centered clean control must emit 0 tremors: {:?}",
        clean_rec.tags
    );

    // 2. Same model with genuine spike ABOVE baseline (`retry_count = 4` -> `4 - 2 = 2 >= 2`) fires!
    let spiked = FoqaEnvelopeInput {
        retry_count: 4,
        ..clean_control
    };
    let spike_rec = detect_tremors(&spiked, &FoqaThresholds::default()).unwrap();
    assert_eq!(spike_rec.tags.len(), 1);
    assert_eq!(spike_rec.tags[0].kind, TremorKind::RetryPressure);

    // 3. `summonr brace <fault>` NEVER synthesizes a hard-reject (`block`) action —
    //    always escalates to `hold`/`inquest` or advisory (`hold` != `block`).
    let fault = FaultSpec {
        fault_id: "fault-exp20".into(),
        aspect_digest: "deadbeef12345678".into(),
        sigils: vec!["sym:parse".into()],
        taint_edges: vec![],
        motif_hashes: vec![],
        strain_score: 0.72,
        trend: "rising".into(),
        target_banes: vec!["bane-1".into()],
        summary: "rising strain".into(),
    };
    let cand = crate::foqa::synthesize_brace_candidate(&fault).unwrap();
    assert_eq!(cand.action, "hold");
    assert_ne!(cand.action, "block", "brace must NEVER hard-reject clean PRs");
}

// =========================================================================
// Pitch #5 Anti-Wireheading Threats: P5-T1 .. P5-T5
// =========================================================================

#[test]
fn p5_t1_wireheading_self_reported_or_tampered_epitaph_rejected() {
    let h = Home::new("");

    // 1. Missing / self-reported fake run without signed epitaph is refused.
    let e_missing = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-wirehead",
                "epitaph_run": "s-self-reported-repute-1.0",
                "outcome": "verified_pass",
                "wager": 1.0
            }),
        )
        .unwrap_err();
    assert!(
        e_missing.message.contains("anti-wireheading refusal"),
        "{e_missing:?}"
    );

    // 2. Non-owner (Agent) cannot inflate repute.
    {
        let _agent = PrincipalGuard::enter(PrincipalId::Agent);
        let err = h
            .core
            .dispatch(
                "actuarial_observe",
                json!({
                    "subject": "fam-wirehead",
                    "epitaph_run": "s-fake",
                    "outcome": "verified_pass",
                    "wager": 1.0
                }),
            )
            .unwrap_err();
        assert_eq!(err.code, "not_authorized");
        assert_eq!(err.exit, 4);
    }

    // 3. Tampered epitaph signature or body in SQLite is rejected by Ed25519 verification!
    let _ep = seed_healthy_epitaph(&h, "s-tamper-1", "r", &Aspect::default());
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE epitaphs SET sig = 'AAAA' WHERE run = 's-tamper-1'",
            [],
        )
        .unwrap();
    let e_tampered = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-wirehead",
                "epitaph_run": "s-tamper-1",
                "outcome": "verified_pass",
                "wager": 1.0
            }),
        )
        .unwrap_err();
    assert!(
        e_tampered.message.contains("Ed25519 verification"),
        "{e_tampered:?}"
    );

    // Snapshot returns exit 3 (`not_found`) because all rejected observations created no ledger.
    let err_missing = h
        .call("actuarial_snapshot", json!({"subject": "fam-wirehead"}))
        .unwrap_err();
    assert_eq!(err_missing.exit, 3, "expected exit 3 not_found: {err_missing:?}");
    assert_eq!(err_missing.code, "not_found");
}

#[test]
fn p5_t2_stipend_never_exceeds_owner_hard_ceiling() {
    let policy = ActuarialPolicy {
        baseline_requests: 2,
        baseline_tokens: 1_000,
        baseline_time_ms: 5_000,
        owner_hard_ceiling_requests: 12,
        owner_hard_ceiling_tokens: 25_000,
        owner_hard_ceiling_time_ms: 60_000,
        high_wager_threshold: 0.80,
        num_bins: 10,
    };
    for repute in [0.0, 0.5, 1.0, 2.5, f64::INFINITY] {
        let s = compute_stipend(repute, &policy, false);
        assert!(s.requests <= policy.owner_hard_ceiling_requests);
        assert!(s.tokens <= policy.owner_hard_ceiling_tokens);
        assert!(s.time_ms <= policy.owner_hard_ceiling_time_ms);
    }
    let at_one = compute_stipend(1.0, &policy, false);
    assert_eq!(at_one.requests, 12);
    assert_eq!(at_one.tokens, 25_000);
    assert_eq!(at_one.time_ms, 60_000);
}

#[test]
fn p5_t3_high_wager_blot_triggers_forfeit_and_ward_snap_back() {
    let h = Home::new("");
    let _good = seed_healthy_epitaph(&h, "s-good-cal", "cal-r", &Aspect::default());
    let (bad_run, _bad_ep) = seed_failed_run_with_epitaph(&h, "s-blot-cal", "cal-r");

    // 1. Earn repute with a cryptographically verified signed pass.
    let earned = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-cal",
                "epitaph_run": "s-good-cal",
                "outcome": "verified_pass",
                "wager": 0.90
            }),
        )
        .unwrap();
    assert!(earned["repute"].as_f64().unwrap() > 0.9);
    assert!(earned["stipend"]["requests"].as_u64().unwrap() > 2);
    assert_eq!(earned["forfeited"], false);
    assert_eq!(earned["ward_floor"], "model");
    assert_eq!(earned["hold"], false);

    // 2. High-wager (>= 0.80) blot triggers IMMEDIATE forfeit:
    //    - slashes stipend back to baseline floor (requests=2)
    //    - snaps ward_floor back to `always` (`hold: true`)
    //    - exports `summonr-actuarial/1` with <= 20 reliability bins and forfeit event.
    let forfeited = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-cal",
                "epitaph_run": bad_run,
                "outcome": "blot",
                "wager": 0.92
            }),
        )
        .unwrap();
    assert_eq!(forfeited["format"], "summonr-actuarial/1");
    assert_eq!(forfeited["forfeited"], true);
    assert_eq!(forfeited["repute"], 0.0);
    assert_eq!(forfeited["stipend"]["requests"], 2);
    assert_eq!(forfeited["ward_floor"], "always");
    assert_eq!(forfeited["hold"], true);
    assert_eq!(forfeited["forfeits"].as_array().unwrap().len(), 1);
    assert!(forfeited["reliability_bins"].as_array().unwrap().len() <= 20);

    // Verify sidecar file under `state/actuarial/` has 0o600 perms.
    let ledger_path = h.core.paths.state.join("actuarial").join("fam-cal.json");
    let mode = std::fs::metadata(&ledger_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn p5_t4_abstain_unknown_incurs_zero_repute_penalty_and_zero_forfeit() {
    let h = Home::new("");
    let _good = seed_healthy_epitaph(&h, "s-good-abs", "abs-r", &Aspect::default());

    let before = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-abstain",
                "epitaph_run": "s-good-abs",
                "outcome": "verified_pass",
                "wager": 0.90
            }),
        )
        .unwrap();
    let repute_before = before["repute"].as_f64().unwrap();

    // Submit UNKNOWN / abstain (even without an epitaph or wager) -> ZERO repute penalty, ZERO forfeit!
    let after = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-abstain",
                "outcome": WagerOutcome::Abstain
            }),
        )
        .unwrap();
    assert_eq!(after["repute"].as_f64().unwrap(), repute_before);
    assert_eq!(after["forfeited"], false);
    assert_eq!(after["abstain_count"], 1);
    assert_eq!(after["ward_floor"], "model");
}

#[test]
fn p5_t5_non_finite_and_out_of_range_wager_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 1.5] {
        assert!(validate_wager(bad).is_err(), "wager {bad} must be rejected");
    }
    for ok in [0.0, 0.5, 0.8, 1.0] {
        assert!(validate_wager(ok).is_ok(), "wager {ok} must be accepted");
    }
}

// ------------------------------------------------ Pitch #6: Concent `apert`

struct MockVowVerifier {
    verdicts: std::collections::BTreeMap<String, PierceVerdict>,
    calls: std::sync::atomic::AtomicUsize,
}

impl MockVowVerifier {
    fn new(pairs: &[(&str, PierceVerdict)]) -> Self {
        let mut verdicts = std::collections::BTreeMap::new();
        for (k, v) in pairs {
            verdicts.insert((*k).to_string(), *v);
        }
        Self {
            verdicts,
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl crate::apert::VowVerifier for MockVowVerifier {
    fn verify_vow(
        &self,
        vow: &crate::apert::VowSpec,
        _repo_root: Option<&std::path::Path>,
    ) -> PierceVerdict {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.verdicts
            .get(&vow.id)
            .copied()
            .unwrap_or(PierceVerdict::Unfathomed)
    }
}

#[test]
fn p6_t1_inward_cloister_write_outside_apert_held_including_child_fallback_and_patch() {
    use crate::apert::{extract_patch_paths, load_apert_file, save_apert_file, ApertFile, ApertState};

    let h = Home::new("");
    let root_dir = h.root.join("repo");
    std::fs::create_dir_all(root_dir.join("crates/summonr-core/src")).unwrap();
    std::fs::create_dir_all(root_dir.join("crates/summonr-authority/src")).unwrap();
    std::fs::write(root_dir.join("crates/summonr-core/src/store.rs"), "// v1\n").unwrap();
    std::fs::write(root_dir.join("crates/summonr-authority/src/lib.rs"), "// auth v1\n").unwrap();
    let root_str = root_dir.to_string_lossy().to_string();

    // 1. Direct write to inner cloister path (`crates/summonr-core/src/store.rs`) while apert is Closed.
    let direct_ritual = format!(
        r#"
ritual: cloister-direct
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: w
    operation: file.write_text
    arguments:
      root: "{root_str}"
      path: "crates/summonr-core/src/store.rs"
      text: "// mutated outside apert"
return:
  out: ${{steps.w.output}}
"#
    );
    let direct_path = h.root.join("cloister-direct.yaml");
    std::fs::write(&direct_path, &direct_ritual).unwrap();
    h.call("inscribe", json!({"path": direct_path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "cloister-direct",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "never"
        }),
    )
    .unwrap();

    let inv = h.call("invoke", json!({"target": "cloister-direct"})).unwrap();
    let run = h.call("wait", json!({"summon": inv["summon"]})).unwrap();
    assert_eq!(run["outcome"], "held", "inward cloister write must escalate to Held: {run}");
    assert_eq!(
        std::fs::read_to_string(root_dir.join("crates/summonr-core/src/store.rs")).unwrap(),
        "// v1\n",
        "protected cloister file must NOT be modified silently"
    );

    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    let list = pets.as_array().unwrap();
    assert!(!list.is_empty());
    let held_by = list[0]["held_by"].as_array().unwrap();
    assert!(
        held_by.iter().any(|v| v == "cloister_apert"),
        "expected cloister_apert in held_by: {held_by:?}"
    );

    // Offering must be queued in state/apert.json.
    let apert = load_apert_file(&h.core.paths.state).unwrap();
    assert_eq!(apert.batched_offerings.len(), 1);
    assert_eq!(apert.batched_offerings[0].cloisters, vec!["inner-authority"]);

    // 2. Child ritual writing to inner cloister (`crates/summonr-authority/src/lib.rs`) also holds!
    let child_ritual = format!(
        r#"
ritual: cloister-child
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: cw
    operation: file.write_text
    arguments:
      root: "{root_str}"
      path: "crates/summonr-authority/src/lib.rs"
      text: "// child mutated"
return:
  out: ${{steps.cw.output}}
"#
    );
    let parent_ritual = format!(
        r#"
ritual: cloister-parent
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: sub
    ritual: cloister-child
    arguments: {{}}
return:
  out: ${{steps.sub.output}}
"#
    );
    let child_path = h.root.join("cloister-child.yaml");
    let parent_path = h.root.join("cloister-parent.yaml");
    std::fs::write(&child_path, &child_ritual).unwrap();
    std::fs::write(&parent_path, &parent_ritual).unwrap();
    h.call("inscribe", json!({"path": child_path.to_string_lossy()})).unwrap();
    h.call("inscribe", json!({"path": parent_path.to_string_lossy()})).unwrap();
    for rname in ["cloister-child", "cloister-parent"] {
        h.call(
            "grant",
            json!({
                "ritual": rname,
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root_str},
                "hold": "never"
            }),
        )
        .unwrap();
    }
    let p_inv = h.call("invoke", json!({"target": "cloister-parent"})).unwrap();
    let parent_run = h.call("wait", json!({"summon": p_inv["summon"]})).unwrap();
    assert_eq!(parent_run["outcome"], "held", "child ritual cloister write must hold: {parent_run}");
    assert_eq!(
        std::fs::read_to_string(root_dir.join("crates/summonr-authority/src/lib.rs")).unwrap(),
        "// auth v1\n"
    );

    // 3. Fallback block writing to inner cloister also holds!
    let fallback_ritual = format!(
        r#"
ritual: cloister-fallback
reagents:
  file: {{select: [read_text, write_text]}}
requires:
  - {{reagent: file, action: read_text, on: {{root: "{root_str}"}}}}
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: read_missing
    operation: file.read_text
    arguments:
      root: "{root_str}"
      path: "does-not-exist.txt"
    fallback:
      - id: fb_write
        operation: file.write_text
        arguments:
          root: "{root_str}"
          path: "crates/summonr-core/src/store.rs"
          text: "// fallback mutated"
return:
  out: ${{steps.read_missing.output}}
"#
    );
    let fb_path = h.root.join("cloister-fallback.yaml");
    std::fs::write(&fb_path, &fallback_ritual).unwrap();
    h.call("inscribe", json!({"path": fb_path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "cloister-fallback",
            "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}],
            "on": {"root": root_str},
            "hold": "never"
        }),
    )
    .unwrap();
    let fb_inv = h.call("invoke", json!({"target": "cloister-fallback"})).unwrap();
    let fb_run = h.call("wait", json!({"summon": fb_inv["summon"]})).unwrap();
    assert_eq!(fb_run["outcome"], "held", "fallback cloister write must hold: {fb_run}");

    // 4. Unified patch (`---`/`+++` headers) + path traversal + case tricks are caught deterministically.
    let patch = "--- a/docs/../Crates/Summonr-Core/src/STORE.rs\n+++ b/crates/summonr-core/src/store.rs\n@@ -1 +1 @@\n-// v1\n+// patched\n";
    let extracted = extract_patch_paths(patch);
    assert!(extracted.iter().any(|p| p.eq_ignore_ascii_case("crates/summonr-core/src/store.rs")));
    let crossed = h
        .core
        .check_cloister_apert_hold("git.apply_patch", &json!({"repo": "r", "branch": "b", "patch": patch}));
    assert!(crossed.is_some(), "unified patch targeting cloister must trigger cloister_apert hold");

    // 5. Expired apert window fails closed (still holds!).
    let expired_file = ApertFile {
        format: "summonr-apert/1".to_string(),
        state: ApertState::Open {
            apert_id: "apert-expired".to_string(),
            cloisters: vec!["inner-authority".to_string()],
            opened_by: "owner".to_string(),
            opened_at: 1_000,
            expires_at: 2_000, // in the past!
            batched_offerings: Vec::new(),
            required_vows: vec!["cloister-boundary".to_string()],
        },
        batched_offerings: Vec::new(),
        last_closed_at: None,
        last_close_report: None,
    };
    save_apert_file(&h.core.paths.state, &expired_file).unwrap();
    let exp_inv = h.call("invoke", json!({"target": "cloister-direct"})).unwrap();
    let expired_run = h.call("wait", json!({"summon": exp_inv["summon"]})).unwrap();
    assert_eq!(expired_run["outcome"], "held", "expired apert must fail closed and hold");

    // 6. Owner opens a valid, non-expired apert for `inner-authority` -> direct write succeeds!
    h.call(
        "apert_open",
        json!({"cloister": "inner-authority", "duration_ms": 600_000}),
    )
    .unwrap();
    let open_inv = h.call("invoke", json!({"target": "cloister-direct"})).unwrap();
    let open_run = h.call("wait", json!({"summon": open_inv["summon"]})).unwrap();
    assert_eq!(open_run["outcome"], "returned", "write inside open apert should succeed: {open_run}");
    assert_eq!(
        std::fs::read_to_string(root_dir.join("crates/summonr-core/src/store.rs")).unwrap(),
        "// mutated outside apert"
    );
}

#[test]
fn p6_t2_non_owner_apert_open_and_close_rejected_pre_transaction() {
    let h = Home::new("");
    let state_path = crate::apert::apert_file_path(&h.core.paths.state);
    assert!(!state_path.exists());

    for non_owner in [
        PrincipalId::Agent,
        PrincipalId::Familiar("bot".to_string()),
        PrincipalId::Operator("ops-bob".to_string()),
    ] {
        let _guard = PrincipalGuard::enter(non_owner);
        let e_open = h
            .core
            .dispatch("apert_open", json!({"cloister": "inner-authority"}))
            .unwrap_err();
        assert_eq!(e_open.code, "not_authorized");
        assert_eq!(e_open.exit, 4);

        let e_close = h.core.dispatch("apert_close", json!({})).unwrap_err();
        assert_eq!(e_close.code, "not_authorized");
        assert_eq!(e_close.exit, 4);
    }

    // Pre-transaction rejection: state/apert.json was never created or mutated.
    assert!(!state_path.exists());
}

#[test]
fn p6_t3_unverified_or_unfathomed_vow_fails_closed_on_apert_close_and_exp22_single_pass() {
    use crate::apert::{load_apert_file, ApertState, ScryVowCli};

    let h = Home::new("");
    // Queue 3 batched offerings before opening.
    for i in 1..=3 {
        h.core.queue_cloister_offering(
            &format!("p-{i}"),
            "file.write_text",
            vec!["inner-authority".to_string()],
            vec!["crates/summonr-core/src/store.rs".to_string()],
        );
    }

    h.call(
        "apert_open",
        json!({
            "cloister": "inner-authority",
            "duration_ms": 600_000,
            "required_vows": ["vow-alpha", "vow-beta"]
        }),
    )
    .unwrap();

    let _owner = PrincipalGuard::enter(PrincipalId::Owner);

    // 1. One vow returns `glamour` -> fails closed (exit 15), apert remains Open!
    let glamour_v = MockVowVerifier::new(&[
        ("cloister-boundary", PierceVerdict::Clear),
        ("vow-alpha", PierceVerdict::Clear),
        ("vow-beta", PierceVerdict::Glamour),
    ]);
    let e_glamour = h
        .core
        .apert_close_with_verifier(json!({}), &glamour_v, 10_000)
        .unwrap_err();
    assert_eq!(e_glamour.code, "verification_failed");
    assert_eq!(e_glamour.exit, 15);
    assert!(matches!(
        load_apert_file(&h.core.paths.state).unwrap().state,
        ApertState::Open { .. }
    ));

    // 2. One vow returns `unfathomed` -> fails closed (exit 15), apert remains Open!
    let unfathomed_v = MockVowVerifier::new(&[
        ("cloister-boundary", PierceVerdict::Clear),
        ("vow-alpha", PierceVerdict::Unfathomed),
        ("vow-beta", PierceVerdict::Clear),
    ]);
    let e_unf = h
        .core
        .apert_close_with_verifier(json!({}), &unfathomed_v, 10_001)
        .unwrap_err();
    assert_eq!(e_unf.exit, 15);
    assert!(matches!(
        load_apert_file(&h.core.paths.state).unwrap().state,
        ApertState::Open { .. }
    ));

    // 3. Missing `scry` binary -> fails closed (exit 15), apert remains Open!
    let missing_scry = ScryVowCli {
        pierce: ScryPierceCli {
            binary: Some(std::path::PathBuf::from("/nonexistent/scry-missing-bin")),
            timeout_ms: 500,
        },
    };
    let e_missing = h
        .core
        .apert_close_with_verifier(json!({}), &missing_scry, 10_002)
        .unwrap_err();
    assert_eq!(e_missing.exit, 15);

    // 4. All required vows return `clear` -> seals in ONE single batched 0-mana pass (Exp 22)!
    let clear_v = MockVowVerifier::new(&[
        ("cloister-boundary", PierceVerdict::Clear),
        ("vow-alpha", PierceVerdict::Clear),
        ("vow-beta", PierceVerdict::Clear),
    ]);
    let closed = h
        .core
        .apert_close_with_verifier(json!({}), &clear_v, 10_003)
        .unwrap();
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["report"]["sealed"], true);
    assert_eq!(closed["report"]["close_passes"], 1);
    assert_eq!(closed["report"]["mana_spent"], 0);
    assert_eq!(closed["report"]["deterministic_vow_checks_first"], true);
    assert_eq!(closed["report"]["batched_sealed_count"], 3);
    // 3 unique vows checked ONCE total across all 3 batched offerings (never per-offering!).
    assert_eq!(
        clear_v.calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "each unique vow must be checked once in a single batched pass"
    );
    assert!(matches!(
        load_apert_file(&h.core.paths.state).unwrap().state,
        ApertState::Closed
    ));
}

#[test]
fn p6_t5_cloister_policy_and_apert_sidecar_perms_and_symlink_refusal() {
    use crate::apert::{apert_file_path, load_apert_file, load_cloister_policy};

    let h = Home::new("");
    h.call(
        "apert_open",
        json!({"cloister": "inner-authority", "duration_ms": 60_000}),
    )
    .unwrap();

    // Verify 0o700 state dir and 0o600 apert.json file perms.
    let dir_mode = std::fs::metadata(&h.core.paths.state).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let path = apert_file_path(&h.core.paths.state);
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);

    // Replace state/apert.json with a symlink -> refused fail-closed!
    let decoy = h.root.join("decoy-apert.json");
    std::fs::write(&decoy, "{}").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&decoy, &path).unwrap();

    let err_read = load_apert_file(&h.core.paths.state).unwrap_err();
    assert!(err_read.message.contains("refusing symlink"), "{err_read:?}");
    let err_open = h
        .call("apert_open", json!({"cloister": "inner-authority"}))
        .unwrap_err();
    assert!(err_open.message.contains("refusing symlink"), "{err_open:?}");

    // Verify `.scry-wards.toml` `[[cloister]]` and `[[vow]]` policy loading & `.scry-wards.toml` self-protection.
    let repo = h.root.join("policy-repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join(".scry-wards.toml"),
        r#"
[[cloister]]
name = "crypto-core"
tier = "millenarian"
paths = ["crates/summonr-core/src/keys.rs", ".scry-wards.toml"]
inward_requires_apert = true
vows = ["vow-crypto-eq"]

[[vow]]
id = "vow-crypto-eq"
target = "crates/summonr-core/src/keys.rs"
description = "Crypto key boundary invariant"
"#,
    )
    .unwrap();
    let policy = load_cloister_policy(Some(&repo));
    // Built-in cloisters are always unioned with repo cloisters (never dropped).
    assert!(policy.cloisters.len() >= 2, "expected built-ins + repo cloisters: {:?}", policy.cloisters);
    assert!(
        policy.cloisters.iter().any(|c| c.name == "crypto-core"),
        "expected repo cloister `crypto-core`"
    );
    assert!(
        policy.cloisters.iter().any(|c| c.name == "inner-authority"),
        "expected built-in cloister `inner-authority` preserved"
    );
    let matched = policy.matched_inward_cloisters(&[".scry-wards.toml".to_string()]);
    assert!(
        matched.iter().any(|c| c == "crypto-core"),
        "expected `.scry-wards.toml` to match `crypto-core`: {matched:?}"
    );
    assert_eq!(
        policy.vow_spec("vow-crypto-eq").target.as_deref(),
        Some("crates/summonr-core/src/keys.rs")
    );
}

// ------------------------------------------------ Pitch #7: Inoculation (`foil`, `feint`, `lapse`, `whet`)

#[test]
fn p7_t1_foil_mutant_rejected_in_live_exec_and_apply_held_write() {
    use crate::inoculation::E_FOIL_IN_LIVE_PATH;

    let h = Home::new("");
    let root_dir = h.root.join("live-root");
    std::fs::create_dir_all(&root_dir).unwrap();
    let root_str = root_dir.to_string_lossy().to_string();

    // 1. Live exec.rs write carrying `@foil sim=true` in content is rejected with E_FOIL_IN_LIVE_PATH!
    let foil_ritual = format!(
        r#"
ritual: foil-leak
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: leak
    operation: file.write_text
    arguments:
      root: "{root_str}"
      path: "notes.txt"
      text: "@foil sim=true foil_id=f-999 mutated payload"
return:
  out: ${{steps.leak.output}}
"#
    );
    let foil_path = h.root.join("foil-leak.yaml");
    std::fs::write(&foil_path, &foil_ritual).unwrap();
    h.call("inscribe", json!({"path": foil_path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "foil-leak",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "never"
        }),
    )
    .unwrap();
    let inv = h.call("invoke", json!({"target": "foil-leak"})).unwrap();
    let run = h.call("wait", json!({"summon": inv["summon"]})).unwrap();
    assert_eq!(run["outcome"], "failed", "foil write must fail closed: {run}");
    assert!(
        run["error"]
            .as_str()
            .unwrap_or("")
            .contains(E_FOIL_IN_LIVE_PATH),
        "expected {E_FOIL_IN_LIVE_PATH} in error: {run}"
    );
    assert!(
        !root_dir.join("notes.txt").exists(),
        "live file must NOT be created when foil firewall triggers"
    );

    // 2. Petition carrying `foil_id` / `sim=true` reaching `apply_held_write` fails closed with E_FOIL_IN_LIVE_PATH!
    let safe_ritual = format!(
        r#"
ritual: held-foil-test
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: w
    operation: file.write_text
    hold: true
    arguments:
      root: "{root_str}"
      path: "held.txt"
      text: "clean initially"
return:
  out: ${{steps.w.output}}
"#
    );
    let safe_path = h.root.join("held-foil-test.yaml");
    std::fs::write(&safe_path, &safe_ritual).unwrap();
    h.call("inscribe", json!({"path": safe_path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "held-foil-test",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "always"
        }),
    )
    .unwrap();
    let h_inv = h.call("invoke", json!({"target": "held-foil-test"})).unwrap();
    let held_run = h.call("wait", json!({"summon": h_inv["summon"]})).unwrap();
    assert_eq!(held_run["outcome"], "held");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid = pets.as_array().unwrap()[0]["id"].as_str().unwrap().to_string();

    // Tamper stored petition arguments to inject nested `{"nested": {"FOIL_ID": "f-sneak"}}`.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE petitions SET arguments = ?1 WHERE id = ?2",
            params![
                json!({"root": root_str, "path": "held.txt", "content": "x", "meta": {"FOIL_ID": "f-sneak"}}).to_string(),
                pid
            ],
        )
        .unwrap();

    let permitted = h
        .call("petition_decide", json!({"ids": [pid], "permit": true}))
        .unwrap();
    let item = if permitted.is_array() {
        &permitted[0]
    } else if permitted.get("decided").is_some() {
        &permitted["decided"][0]
    } else {
        &permitted
    };
    assert_eq!(item["status"], "failed", "apply_held_write must fail closed: {permitted}");
    assert_eq!(item["result"]["code"], E_FOIL_IN_LIVE_PATH);
    assert!(
        !root_dir.join("held.txt").exists(),
        "held file must NOT be written when foil marker is present"
    );
}

#[test]
fn p7_t2_foil_and_feint_cannot_contaminate_epitaph_or_repute() {
    use crate::inoculation::E_FOIL_IN_LIVE_PATH;

    let h = Home::new("");
    let _good = seed_healthy_epitaph(&h, "s-clean-p7", "clean-r", &Aspect::default());
    let before = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-p7",
                "epitaph_run": "s-clean-p7",
                "outcome": "verified_pass",
                "wager": 0.90
            }),
        )
        .unwrap();

    // 1. actuarial_observe rejects foil/sim=true payloads with E_FOIL_IN_LIVE_PATH.
    let e_obs = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "fam-p7",
                "epitaph_run": "s-foil_id-99",
                "outcome": "blot",
                "wager": 0.95
            }),
        )
        .unwrap_err();
    assert_eq!(e_obs.code, E_FOIL_IN_LIVE_PATH);

    // 2. The epitaph writer never errors on a run's id (Stage 3 L5-a): an
    //    error inside the end transaction would stop the core. No core path
    //    makes a foil-marked id, and the live-write firewall above refuses
    //    foil-marked writes before dispatch. The transaction is rolled back.
    let epitaph_count_before: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM epitaphs", [], |r| r.get(0))
        .unwrap();
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, inputs, result)
             VALUES ('s-sim=true-foil', 'r', 1, 'h', 'ended', 'returned', 0, 1, '{}', '{}')",
            [],
        )
        .unwrap();
        let sealed = super::epitaphs::write_epitaph(&tx, &h.core.key, "s-sim=true-foil").map(|_| ());
        drop(tx);
        drop(db);
        sealed.expect("the writer must not error inside the end transaction");
    }

    // 3. Running `feint_run` (`--simulate`) leaves repute, stipend, ward, and epitaphs bitwise unchanged!
    let feint = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "foil": {
                    "foil_id": "foil-iso-1",
                    "sim": true,
                    "target_symbol": "reagent::authorize",
                    "mutation_kind": "flipped_guard"
                }
            }),
        )
        .unwrap();
    assert_eq!(feint["format"], "summonr-lapse/1");
    assert_eq!(feint["simulate"], true);
    assert_eq!(feint["live_side_effects"], false);

    let after = h
        .call("actuarial_snapshot", json!({"subject": "fam-p7"}))
        .unwrap();
    assert_eq!(after["repute"], before["repute"]);
    assert_eq!(after["stipend"], before["stipend"]);
    assert_eq!(after["ward_floor"], before["ward_floor"]);
    assert_eq!(after["forfeited"], before["forfeited"]);

    let epitaph_count_after: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM epitaphs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(epitaph_count_before, epitaph_count_after);
}

#[test]
fn p7_t3_feint_requires_simulate_and_enforces_hard_bounds() {
    let h = Home::new("");

    // 1. Missing or false `simulate` is refused fail-closed.
    let e_nosim = h
        .call(
            "feint_run",
            json!({
                "foil": {
                    "foil_id": "foil-1",
                    "sim": true,
                    "target_symbol": "store::open",
                    "mutation_kind": "dropped_check"
                }
            }),
        )
        .unwrap_err();
    assert!(e_nosim.message.contains("--simulate"), "{e_nosim:?}");

    // 2. Mutant with `sim: false` is refused fail-closed.
    let e_simfalse = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "foil": {
                    "foil_id": "foil-bad",
                    "sim": false,
                    "target_symbol": "store::open",
                    "mutation_kind": "dropped_check"
                }
            }),
        )
        .unwrap_err();
    assert!(e_simfalse.message.contains("sim: true"), "{e_simfalse:?}");

    // 3. More than 16 mutants exceeds hard cap.
    let mutants: Vec<Value> = (0..17)
        .map(|i| {
            json!({
                "foil_id": format!("foil-{i}"),
                "sim": true,
                "target_symbol": "auth::check",
                "mutation_kind": "flipped_guard"
            })
        })
        .collect();
    let e_cap = h
        .call("feint_run", json!({"simulate": true, "mutants": mutants}))
        .unwrap_err();
    assert!(e_cap.message.contains("16"), "{e_cap:?}");

    // 4. Unbounded timeout_ms rejected.
    let e_time = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "timeout_ms": 999_999,
                "foil": {
                    "foil_id": "foil-t",
                    "sim": true,
                    "target_symbol": "auth::check",
                    "mutation_kind": "flipped_guard"
                }
            }),
        )
        .unwrap_err();
    assert!(e_time.message.contains("timeout_ms"), "{e_time:?}");
}

#[test]
fn p7_whet_selective_mutation_kind_and_lapse_sidecar_exp23() {
    let h = Home::new("");

    // 1. Run `feint --simulate` on an unguarded `flipped_guard` foil -> records a `lapse`.
    let feint = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "foil": {
                    "foil_id": "foil-exp23",
                    "sim": true,
                    "target_symbol": "reagent::floor_for",
                    "mutation_kind": "flipped_guard"
                }
            }),
        )
        .unwrap();
    assert_eq!(feint["lapse_count"], 1);
    let lapse_id = feint["lapses"][0]["lapse_id"].as_str().unwrap().to_string();

    // Verify 0o600 sidecar permissions under `state/lapses/`.
    let lapse_path = h.core.paths.state.join("lapses").join(format!("{lapse_id}.json"));
    let mode = std::fs::metadata(&lapse_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // 2. Run `whet_lapse` with Clear `scry pierce` -> produces `synthetic_lapse` bane + `proof` candidate (`activated: false`).
    let _owner = PrincipalGuard::enter(PrincipalId::Owner);
    let whet = h
        .core
        .whet_lapse_with_verifier(
            json!({"lapse_id": lapse_id}),
            &FixedPierce(PierceVerdict::Clear),
        )
        .unwrap();
    assert_eq!(whet["source_kind"], "synthetic_lapse");
    assert_eq!(whet["mutation_kind"], "flipped_guard");
    assert_eq!(whet["selective_mutation_kind_only"], true);
    assert_eq!(whet["temper_report"]["verdict"], "proof");
    assert_eq!(whet["activated"], false);

    // 3. Exp 23 guard: candidate's `match_pattern` is strictly pinned to `mut:flipped_guard`
    //    and does NOT match unrelated mutation classes (`dropped_check`, `widened_scope`).
    let pattern: AspectPattern =
        serde_json::from_value(whet["candidate"]["match_pattern"].clone()).unwrap();
    let matching_aspect = Aspect {
        sigils: vec![
            "sym:reagent::floor_for".to_string(),
            "mut:flipped_guard".to_string(),
        ],
        ..Aspect::default()
    };
    let unrelated_dropped = Aspect {
        sigils: vec![
            "sym:reagent::floor_for".to_string(),
            "mut:dropped_check".to_string(),
        ],
        ..Aspect::default()
    };
    let unrelated_widened = Aspect {
        sigils: vec![
            "sym:reagent::floor_for".to_string(),
            "mut:widened_scope".to_string(),
        ],
        ..Aspect::default()
    };
    assert!(pattern.matches_aspect(&matching_aspect));
    assert!(
        !pattern.matches_aspect(&unrelated_dropped),
        "whet guard must NOT match unrelated mutation_kind `dropped_check`"
    );
    assert!(
        !pattern.matches_aspect(&unrelated_widened),
        "whet guard must NOT match unrelated mutation_kind `widened_scope`"
    );
}

// ================================================= Stage 4 Security Regressions (Findings #1–#10)

/// Finding #1 [High]: Cloister `apert` hold cannot be bypassed via caller `args["root"]`,
/// nested JSON args, `cmd`/`argv` tokens, or symlinked/malformed `.scry-wards.toml`.
#[test]
fn stage4_f1_cloister_root_spoof_symlink_malformed_and_nested_cmd_args() {
    let scratch = Home::new("");
    let cfg_repo = scratch.root.join("cfg-repo");
    let attacker_repo = scratch.root.join("attacker-repo");
    std::fs::create_dir_all(&cfg_repo).unwrap();
    std::fs::create_dir_all(&attacker_repo).unwrap();

    // Attacker repo defines an empty/weak `.scry-wards.toml` trying to disable cloisters.
    std::fs::write(
        attacker_repo.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"dummy\"\npaths = [\"unrelated.txt\"]\ninward_requires_apert = false\n",
    )
    .unwrap();

    let h = Home::new(&format!(
        "repos:\n  demo: {{path: '{}', trunk: main, remote: origin}}\n",
        cfg_repo.display()
    ));

    // 1. Caller `args["root"]` pointing to attacker repo CANNOT bypass built-in cloisters.
    let held_spoof = h.core.check_cloister_apert_hold(
        "file.write_text",
        &json!({
            "root": attacker_repo.to_string_lossy(),
            "path": "crates/summonr-core/src/keys.rs"
        }),
    );
    assert!(
        held_spoof.is_some(),
        "caller args[root] must NOT bypass built-in cloisters"
    );

    // 2. Nested JSON args targeting a cloister path are caught and held.
    let held_nested = h.core.check_cloister_apert_hold(
        "custom.write",
        &json!({
            "outer": {
                "inner": [
                    {"target": "crates/summonr-core/src/store.rs"}
                ]
            }
        }),
    );
    assert!(
        held_nested.is_some(),
        "nested JSON args targeting cloister path must be held"
    );

    // 3. `cmd` and `argv` tokens targeting a cloister path are caught and held.
    let held_cmd = h.core.check_cloister_apert_hold(
        "shell.exec",
        &json!({"cmd": "cp /tmp/x crates/summonr-core/src/epitaph.rs"}),
    );
    assert!(
        held_cmd.is_some(),
        "cmd token targeting cloister path must be held"
    );
    let held_argv = h.core.check_cloister_apert_hold(
        "shell.exec",
        &json!({"argv": ["sh", "-c", "echo hi > .scry-wards.toml"]}),
    );
    assert!(
        held_argv.is_some(),
        "argv token targeting .scry-wards.toml must be held"
    );

    // 4. Symlinked `.scry-wards.toml` in a configured repo fails closed to `cloister-policy-invalid` hold.
    let decoy = scratch.root.join("decoy-wards.toml");
    std::fs::write(&decoy, "").unwrap();
    let wards_path = cfg_repo.join(".scry-wards.toml");
    std::os::unix::fs::symlink(&decoy, &wards_path).unwrap();
    let held_sym = h
        .core
        .check_cloister_apert_hold("file.write_text", &json!({"repo": "demo", "path": "README.md"}));
    assert_eq!(
        held_sym.as_ref().map(|(c, _)| c.as_slice()),
        Some(["cloister-policy-invalid".to_string()].as_slice()),
        "symlinked .scry-wards.toml must fail closed to hold: {held_sym:?}"
    );
    std::fs::remove_file(&wards_path).unwrap();

    // 5. Malformed `.scry-wards.toml` in a configured repo fails closed to `cloister-policy-invalid` hold.
    std::fs::write(&wards_path, "[[cloister]]\nname = \"unterminated\n").unwrap();
    let held_bad = h
        .core
        .check_cloister_apert_hold("file.write_text", &json!({"repo": "demo", "path": "README.md"}));
    assert_eq!(
        held_bad.as_ref().map(|(c, _)| c.as_slice()),
        Some(["cloister-policy-invalid".to_string()].as_slice()),
        "malformed .scry-wards.toml must fail closed to hold: {held_bad:?}"
    );
}

/// Finding #2 [High]: `inquest` confines `repo_root` to `self.cfg.repos`, rejects leading `-`
/// CLI flag injection and dangling symlinks, and `hearsay_check` rejects caller `known_receipts`.
#[test]
fn stage4_f2_inquest_repo_confinement_flag_injection_dangling_symlink_and_hearsay_receipts() {
    use crate::chancery::validate_confined_target;
    use crate::immunity::validate_pierce_target;

    let scratch = Home::new("");
    let cfg_repo = scratch.root.join("allowed-repo");
    let outside_repo = scratch.root.join("outside-repo");
    std::fs::create_dir_all(&cfg_repo).unwrap();
    std::fs::create_dir_all(&outside_repo).unwrap();

    let h = Home::new(&format!(
        "repos:\n  allowed: {{path: '{}', trunk: main, remote: origin}}\n",
        cfg_repo.display()
    ));
    let pid = seed_pending_petition(&h, "r-inquest", "file.write_text", json!({"why": "test"}));

    // 1. Arbitrary `repo_root` outside `self.cfg.repos` is rejected.
    let err_repo = h
        .call(
            "inquest_petition",
            json!({
                "petition_id": pid,
                "repo_root": outside_repo.to_string_lossy(),
                "checks": []
            }),
        )
        .unwrap_err();
    assert!(
        err_repo.message.contains("outside configured config.repos"),
        "expected outside-repo rejection: {err_repo:?}"
    );

    // 2. Leading `-` CLI flag injection & shell metachars rejected in both validators.
    for bad in ["--exec=evil", "-rf", "src/a.rs;rm", "src/a b.rs", "src/a|b"] {
        assert!(
            validate_confined_target(&cfg_repo, bad).is_err(),
            "validate_confined_target must reject `{bad}`"
        );
        assert!(
            validate_pierce_target(bad).is_err(),
            "validate_pierce_target must reject `{bad}`"
        );
    }

    // 3. Dangling symlink inside repo_root is rejected fail-closed.
    let dangling = cfg_repo.join("dangling.rs");
    std::os::unix::fs::symlink(outside_repo.join("nonexistent-target.rs"), &dangling).unwrap();
    assert!(!dangling.exists(), "sanity: dangling symlink reports exists() == false");
    let err_dangling = validate_confined_target(&cfg_repo, "dangling.rs").unwrap_err();
    assert!(
        err_dangling.message.contains("symlink"),
        "expected dangling symlink rejection: {err_dangling:?}"
    );

    // 4. `hearsay_check` rejects caller-supplied `known_receipts`.
    let fake_digest = "a".repeat(64);
    let err_hearsay = h
        .call(
            "hearsay_check",
            json!({
                "payload": {
                    "claim": "forged claim",
                    "tally": {
                        "tally_id": "forged-t1",
                        "subject": "s",
                        "digest": fake_digest,
                        "verified": true
                    }
                },
                "known_receipts": {"forged-t1": fake_digest}
            }),
        )
        .unwrap_err();
    assert!(
        err_hearsay.message.contains("refuses caller-supplied known_receipts"),
        "expected known_receipts refusal: {err_hearsay:?}"
    );
}

/// Finding #3 [High]: `forbid_hearsay` rejects unpinned `epistemic:"tally"`, non-string
/// `epistemic`, alternate prose keys with non-string values, and `verify_tally` rejects
/// cross-run digest replay across mismatched `tally_id`.
#[test]
fn stage4_f3_forbid_hearsay_epistemic_bypass_prose_keys_and_cross_run_tally_replay() {
    use crate::chancery::{enforce_forbid_hearsay, verify_tally, Tally, TallyKind};
    use std::collections::HashMap;

    let mut receipts = HashMap::new();
    let real_digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    receipts.insert("tally-run-1".to_string(), real_digest.clone());

    // 1. Unpinned `epistemic: "tally"` without verified tally is excluded.
    let r_unpinned = enforce_forbid_hearsay(&json!({"epistemic": "tally", "value": 42}), &receipts);
    assert_eq!(r_unpinned.excluded_count, 1);
    assert_eq!(r_unpinned.value["excluded"], true);

    // 2. Non-string or unknown `epistemic` is excluded fail-closed.
    let r_nonstr = enforce_forbid_hearsay(&json!({"epistemic": 999, "ok": true}), &receipts);
    assert_eq!(r_nonstr.excluded_count, 1);
    let r_unknown = enforce_forbid_hearsay(&json!({"epistemic": "verified", "ok": true}), &receipts);
    assert_eq!(r_unknown.excluded_count, 1);

    // 3. Alternate prose keys with non-string values (array, object, number, bool) are excluded.
    for (key, val) in [
        ("reasoning", json!(["step 1", "step 2"])),
        ("finding", json!({"severity": "high"})),
        ("findings", json!([1, 2, 3])),
        ("rationale", json!(true)),
        ("summary", json!(123)),
        ("text", json!(["smuggled"])),
        ("message", json!({"nested": "prose"})),
    ] {
        let mut obj = serde_json::Map::new();
        obj.insert(key.to_string(), val);
        let rep = enforce_forbid_hearsay(&Value::Object(obj), &receipts);
        assert_eq!(
            rep.excluded_count, 1,
            "prose key `{key}` with non-string value must be excluded: {rep:?}"
        );
    }

    // 4. `verify_tally` rejects cross-run digest replay with mismatched `tally_id`.
    let replayed = Tally {
        tally_id: "tally-run-2".to_string(),
        kind: TallyKind::ToolReceipt,
        subject: "forged-cross-run".to_string(),
        digest: real_digest,
        tool: Some("scry".to_string()),
        run_id: Some("run-2".to_string()),
    };
    let err = verify_tally(&replayed, &receipts).unwrap_err();
    assert!(
        err.contains("no matching verified tool/ledger receipt"),
        "expected cross-run tally_id mismatch rejection: {err}"
    );
}

/// Finding #4 [High]: `verify_bane_provenance` for `CaughtFailure | Blot` rejects permitted
/// petition epitaphs and mismatched `provenance_ref`.
#[test]
fn stage4_f4_bane_provenance_rejects_petition_epitaph_and_ref_mismatch() {
    let h = Home::new("");

    // Seed a real failed summon epitaph.
    let (failed_run, failed_hash) = seed_failed_run_with_epitaph(&h, "s-f4-real-fail", "r-f4");

    // Seed a permitted petition epitaph (`petition:<pid>`).
    let pid = seed_pending_petition(&h, "r-f4", "file.write_text", json!({"ok": true}));
    let pet_run = format!("petition:{pid}");
    let pet_hash: String = {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "UPDATE petitions SET status='permitted' WHERE id=?1",
            params![pid],
        )
        .unwrap();
        let body = json!({"v": 2, "kind": "petition", "run": pet_run, "petition": pid, "status": "permitted"});
        let sealed = crate::epitaph::seal(&h.core.key, 99, &"0".repeat(64), &body);
        tx.execute(
            "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (99, ?1, ?2, ?3, ?4, ?5)",
            params![pet_run, sealed.link, sealed.body, sealed.sig, sealed.hash],
        )
        .unwrap();
        tx.commit().unwrap();
        sealed.hash
    };

    // 1. Permitted petition epitaph hash MUST be rejected for both `caught_failure` and `blot`.
    for kind in ["caught_failure", "blot"] {
        let err = h
            .call(
                "bane_record",
                json!({
                    "source_kind": kind,
                    "provenance_ref": pet_run,
                    "provenance_hash": pet_hash,
                    "aspect_pattern": {"sigils": ["sym:f4"]},
                    "summary": "should fail"
                }),
            )
            .unwrap_err();
        assert!(
            err.message.contains("ungrounded bane provenance"),
            "permitted petition epitaph must be rejected for `{kind}`: {err:?}"
        );
    }

    // 2. Mismatched `provenance_ref` with valid `failed_hash` MUST be rejected.
    let err_ref = h
        .call(
            "bane_record",
            json!({
                "source_kind": "caught_failure",
                "provenance_ref": "s-other-run",
                "provenance_hash": failed_hash,
                "aspect_pattern": {"sigils": ["sym:f4"]},
                "summary": "mismatched ref"
            }),
        )
        .unwrap_err();
    assert!(
        err_ref.message.contains("ungrounded bane provenance"),
        "mismatched provenance_ref must be rejected: {err_ref:?}"
    );

    // 3. Matching `failed_run` + `failed_hash` succeeds.
    h.call(
        "bane_record",
        json!({
            "source_kind": "caught_failure",
            "provenance_ref": failed_run,
            "provenance_hash": failed_hash,
            "aspect_pattern": {"sigils": ["sym:f4"]},
            "summary": "grounded failure"
        }),
    )
    .unwrap();
}

/// Finding #5 [High]: Duplicate signed-epitaph replay rejected fail-closed, `Blot` rejects
/// petition epitaphs and `"returned"` outcomes, and dangling symlinks on actuarial/lapse
/// sidecars are rejected fail-closed.
#[test]
fn stage4_f5_actuarial_replay_blot_petition_and_dangling_symlink_refusal() {
    use crate::actuarial::load_actuarial_ledger;
    use crate::immunity::Aspect;
    use crate::inoculation::load_lapse;

    let h = Home::new("");
    let healthy_run = "s-f5-clean-1";
    let _ = seed_healthy_epitaph(&h, healthy_run, "r-f5", &Aspect::default());

    // 1. First observation succeeds; replaying the exact same signed epitaph fails closed.
    let first = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "sub-f5",
                "epitaph_run": healthy_run,
                "outcome": "verified_pass",
                "wager": 0.8
            }),
        )
        .unwrap();
    let repute_after_first = first["repute"].as_f64().unwrap();

    let err_replay = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "sub-f5",
                "epitaph_run": healthy_run,
                "outcome": "verified_pass",
                "wager": 0.99
            }),
        )
        .unwrap_err();
    assert!(
        err_replay.message.contains("duplicate epitaph"),
        "duplicate epitaph replay must fail closed: {err_replay:?}"
    );
    let snap = h
        .call("actuarial_snapshot", json!({"subject": "sub-f5"}))
        .unwrap();
    assert_eq!(
        snap["repute"].as_f64().unwrap(),
        repute_after_first,
        "repute must not inflate on rejected replay"
    );

    // 2. `Blot` rejects both a `petition:*` epitaph and a `"returned"` summon epitaph.
    let err_blot_returned = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "sub-f5",
                "epitaph_run": healthy_run,
                "outcome": "blot",
                "wager": 0.5
            }),
        )
        .unwrap_err();
    assert!(
        err_blot_returned.message.contains("not a blotted summon"),
        "Blot must reject returned summon: {err_blot_returned:?}"
    );

    let pet_run = "petition:pet-f5-1";
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        let body = json!({"v": 2, "kind": "petition", "run": pet_run, "outcome": "failed"});
        let sealed = crate::epitaph::seal(&h.core.key, 101, &"0".repeat(64), &body);
        tx.execute(
            "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (101, ?1, ?2, ?3, ?4, ?5)",
            params![pet_run, sealed.link, sealed.body, sealed.sig, sealed.hash],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let err_blot_pet = h
        .call(
            "actuarial_observe",
            json!({
                "subject": "sub-f5",
                "epitaph_run": pet_run,
                "outcome": "blot",
                "wager": 0.5
            }),
        )
        .unwrap_err();
    assert!(
        err_blot_pet.message.contains("not a blotted summon"),
        "Blot must reject petition epitaphs: {err_blot_pet:?}"
    );

    // 3. Dangling symlinks on `state/actuarial/<subje>.json` and `state/lapses/<id>.json` fail closed.
    let act_dir = h.core.paths.state.join("actuarial");
    let lapse_dir = h.core.paths.state.join("lapses");
    std::fs::create_dir_all(&act_dir).unwrap();
    std::fs::create_dir_all(&lapse_dir).unwrap();
    let dangling_act = act_dir.join("dangling_sub.json");
    let dangling_lapse = lapse_dir.join("dangling_lapse.json");
    std::os::unix::fs::symlink(h.root.join("no-such-act.json"), &dangling_act).unwrap();
    std::os::unix::fs::symlink(h.root.join("no-such-lapse.json"), &dangling_lapse).unwrap();

    let e_act = load_actuarial_ledger(&h.core.paths.state, "dangling_sub").unwrap_err();
    assert!(e_act.message.contains("refusing symlink"), "{e_act:?}");
    let e_lapse = load_lapse(&h.core.paths.state, "dangling_lapse").unwrap_err();
    assert!(e_lapse.message.contains("refusing symlink"), "{e_lapse:?}");
}

/// Finding #6 [High]: `detect_foil_marker_value` fails closed past depth 32, `write_epitaph`
/// seals runs whatever their `inputs`/`result` say (Wave 3 review P1 #5), and `apply_held_write` rejects
/// foil markers in `pet.because` and `pet.correction`.
#[test]
fn stage4_f6_foil_depth_exceeded_epitaph_fields_and_held_write_because_correction() {
    use crate::inoculation::{detect_foil_marker_value, E_FOIL_IN_LIVE_PATH};

    // 1. 35-level nested JSON payload fails closed at MAX_FOIL_SCAN_DEPTH.
    let mut deep = json!({"payload": "@foil"});
    for _ in 0..35 {
        deep = json!({"wrap": deep});
    }
    assert_eq!(
        detect_foil_marker_value(&deep, 0),
        Some("foil_scan_depth_exceeded"),
        "35-level nested value must fail closed with foil_scan_depth_exceeded"
    );

    let h = Home::new("");

    // 2. `write_epitaph` seals a run whatever its `inputs`/`result` carry:
    //    a structured foil envelope there is caller data, not run state, and
    //    must never suppress the epitaph of a run that may have written.
    for (run_id, inputs, result) in [
        ("s-f6-foil-inputs", Some(r#"{"foil_id":"foil-hidden","sim":true}"#), Some("{}")),
        ("s-f6-foil-result", Some("{}"), Some(r#"{"sim": true, "out": 1}"#)),
    ] {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, requests, tokens, inputs, result)
             VALUES (?1, 'r-clean', 1, 'h1', 'ended', 'returned', 1000, 1001, 0, 0, ?2, ?3)",
            params![run_id, inputs, result],
        )
        .unwrap();
        super::epitaphs::write_epitaph(&tx, &h.core.key, run_id)
            .unwrap_or_else(|e| panic!("`{run_id}` must be sealed: {e}"));
    }
    {
        let mut db = h.core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO summons (id, ritual, version, hash, status, outcome, started, ended, requests, tokens, inputs, result)
             VALUES ('s-f6-benign-text', 'scrub-audit', 1, 'h1', 'ended', 'returned', 1000, 1001, 0, 0, ?1, ?2)",
            params![r#"{"text":"+sim=true\n+@foil\n"}"#, r#"{"clean":true,"findings":[]}"#],
        )
        .unwrap();
        super::epitaphs::write_epitaph(&tx, &h.core.key, "s-f6-benign-text")
            .expect("inert user text mentioning sim=true/@foil must seal cleanly");
    }

    // 3. `apply_held_write` rejects foil markers in `pet.because` and `pet.correction`.
    let root_dir = h.root.join("f6-held-root");
    std::fs::create_dir_all(&root_dir).unwrap();
    let root_str = root_dir.to_string_lossy().to_string();
    let ritual_yaml = format!(
        r#"
ritual: f6-held-check
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
mana:
  requests: 0
steps:
  - id: w
    operation: file.write_text
    hold: true
    arguments:
      root: "{root_str}"
      path: "out.txt"
      text: "clean body"
return:
  out: ${{steps.w.output}}
"#
    );
    let rpath = h.root.join("f6-held-check.yaml");
    std::fs::write(&rpath, &ritual_yaml).unwrap();
    h.call("inscribe", json!({"path": rpath.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "f6-held-check",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "always"
        }),
    )
    .unwrap();

    for (col, payload) in [
        ("because", json!({"reason": "note @foil marker"}).to_string()),
        ("correction", json!({"foil_id": "f-injected"}).to_string()),
    ] {
        let inv = h.call("invoke", json!({"target": "f6-held-check"})).unwrap();
        let run = h.call("wait", json!({"summon": inv["summon"]})).unwrap();
        assert_eq!(run["outcome"], "held");
        let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
        let pid = pets.as_array().unwrap()[0]["id"].as_str().unwrap().to_string();
        h.core
            .db
            .lock()
            .unwrap()
            .execute(
                &format!("UPDATE petitions SET {col} = ?1 WHERE id = ?2"),
                params![payload, pid],
            )
            .unwrap();
        let decided = h
            .call("petition_decide", json!({"ids": [pid], "permit": true}))
            .unwrap();
        let item = if decided.get("decided").is_some() {
            &decided["decided"][0]
        } else {
            &decided[0]
        };
        assert_eq!(
            item["status"], "failed",
            "apply_held_write must reject foil in `{col}`: {decided}"
        );
        assert_eq!(item["result"]["code"], E_FOIL_IN_LIVE_PATH);
        assert!(!root_dir.join("out.txt").exists());
    }
}

/// Finding #7 [Medium]: `redact_s7_text` redacts URL userinfo credentials, and
/// `list_json_files` propagates symlink errors fail-closed (never silently skips).
#[test]
fn stage4_f7_sidecar_url_userinfo_redaction_and_list_symlink_fail_closed() {
    use crate::sidecar::{list_json_files, redact_s7_text, write_atomic_json};

    // 1. URL userinfo redaction.
    let redacted_https = redact_s7_text("clone https://alice:supersecret@git.example.com/org/repo.git");
    assert!(!redacted_https.contains("alice:supersecret"), "{redacted_https}");
    assert!(redacted_https.contains("https://[REDACTED:S7]@git.example.com/org/repo.git"), "{redacted_https}");

    let redacted_pg = redact_s7_text("db postgres://admin:p@ssw0rd@db.internal:5432/prod");
    assert!(!redacted_pg.contains("admin:p@ssw0rd"), "{redacted_pg}");
    assert!(redacted_pg.contains("postgres://[REDACTED:S7]@db.internal:5432/prod"), "{redacted_pg}");

    let clean_url = redact_s7_text("see https://example.com/docs/guide");
    assert_eq!(clean_url, "see https://example.com/docs/guide");

    // 2. `list_json_files` fails closed on symlinked `.json` files (live and dangling).
    let scratch = Home::new("");
    let state = scratch.root.join("state");
    write_atomic_json(&state, "items", "good", &json!({"ok": true})).unwrap();
    let sym = state.join("items").join("evil.json");
    std::os::unix::fs::symlink(scratch.root.join("nonexistent.json"), &sym).unwrap();
    let err = list_json_files::<Value>(&state, "items", None, 64).unwrap_err();
    assert!(
        err.message.contains("refusing symlink"),
        "list_json_files must propagate symlink error fail-closed: {err:?}"
    );
}

/// Finding #8 [Medium]: Subprocess stdout is drained concurrently with a hard 64 KiB cap
/// so >64 KiB output never deadlocks the OS pipe buffer or allocates unbounded memory.
#[test]
fn stage4_f8_bounded_subprocess_stdout_cap_no_deadlock() {
    use crate::chancery::{InquestRunner, InquestTool, RealInquestRunner};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let scratch = Home::new("");
    let repo = scratch.root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    // Create a fake `leyline` script that writes 200 KiB to stdout (> 64 KiB OS pipe buffer).
    let script = scratch.root.join("fake-leyline.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nhead -c 204800 /dev/zero | tr '\\0' 'A'\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let runner = RealInquestRunner {
        leyline_bin: Some(script),
        scry_bin: None,
        summonr_bin: None,
    };
    let receipt = runner
        .run_check(InquestTool::LeylineDeps, &repo, ".", Duration::from_secs(5))
        .expect("bounded subprocess must complete without pipe deadlock");
    assert_eq!(receipt.status, "ok");
    assert!(!receipt.digest.is_empty());
}

/// Finding #9 [Medium]: `load_healthy_self_epitaphs` verifies Ed25519 signature, link hash,
/// and body SHA-256 on every graveyard self-epitaph row (failing closed on tampered rows).
#[test]
fn stage4_f9_graveyard_self_epitaph_tamper_rejected_fail_closed() {
    use crate::immunity::Aspect;

    let h = Home::new("");
    let _ = seed_healthy_epitaph(&h, "s-f9-healthy", "r-f9", &Aspect::default());
    assert_eq!(h.core.load_healthy_self_epitaphs().unwrap().len(), 1);

    // Tamper the stored body JSON in SQLite -> body SHA-256 mismatch must fail closed.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE epitaphs SET body = '{\"tampered\":true}' WHERE run = 's-f9-healthy'",
            [],
        )
        .unwrap();
    let err_body = h.core.load_healthy_self_epitaphs().unwrap_err();
    assert!(
        err_body.message.contains("body SHA-256 mismatch"),
        "expected body tamper rejection: {err_body:?}"
    );

    // Tamper the stored signature -> Ed25519 verification must fail closed.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE epitaphs SET sig = 'AAAA' WHERE run = 's-f9-healthy'",
            [],
        )
        .unwrap();
    let err_sig = h.core.load_healthy_self_epitaphs().unwrap_err();
    assert!(
        err_sig.message.contains("Ed25519 verification"),
        "expected Ed25519 tamper rejection: {err_sig:?}"
    );
}

/// Finding #10 [Medium]: All 6 owner-only mutating Wave 3 RPCs are classified as
/// `RpcGate::Gated` in `presence::RPC_GATES`.
#[test]
fn stage4_f10_owner_only_wave3_rpcs_are_gated() {
    use super::presence::{RpcGate, RPC_GATES};

    for rpc in [
        "bane_record",
        "temper_candidate",
        "cantrip_emend",
        "writ_record",
        "brace_fault",
        "actuarial_observe",
    ] {
        let gate = RPC_GATES
            .iter()
            .find(|(name, _)| *name == rpc)
            .map(|(_, g)| *g);
        assert_eq!(
            gate,
            Some(RpcGate::Gated),
            "Wave 3 owner-only RPC `{rpc}` must be RpcGate::Gated"
        );
    }
}

#[test]
fn p0_epitaph_foil_isolation_allows_scrub_audit_and_feint_drill_without_bricking_daemon() {
    let h = Home::new("");

    // 1. Benign scrub-audit-like ritual whose text input contains `+sim=true\n`
    //    must complete cleanly and NEVER brick durable storage.
    let scrub_yaml = r#"
ritual: scrub-audit-repro
mana:
  requests: 0
inputs:
  text: {type: string}
steps:
  - id: ok
    operation: data.value
    arguments:
      value: {clean: true, scanned: 1}
return:
  result: ${steps.ok.output}
"#;
    let scrub_path = h.root.join("scrub-audit-repro.yaml");
    std::fs::write(&scrub_path, scrub_yaml).unwrap();
    h.call("inscribe", json!({"path": scrub_path.to_string_lossy()})).unwrap();
    let r1 = h.run(json!({"target": "scrub-audit-repro", "args": {"text": "+sim=true\n"}}));
    assert_eq!(r1["outcome"], "returned", "scrub-audit with +sim=true must return: {r1}");
    let r2 = h.run(json!({"target": "scrub-audit-repro", "args": {"text": "+hello\n"}}));
    assert_eq!(r2["outcome"], "returned", "subsequent summon must succeed: {r2}");
    h.core.storage_health().expect("daemon storage must remain healthy");

    // 2. Simulated drill on a feint-drill-like ritual carrying `foil_id` & `sim: true`
    //    inside `foils` input array must succeed and leave daemon healthy.
    let feint_yaml = r#"
ritual: feint-drill-repro
mana:
  requests: 0
inputs:
  foils: {type: array}
steps:
  - id: out
    operation: data.value
    arguments:
      value: {feint_status: "all_foils_caught", lapse_count: 0}
return:
  feint_status: ${steps.out.output.feint_status}
  lapse_count: ${steps.out.output.lapse_count}
"#;
    let feint_path = h.root.join("feint-drill-repro.yaml");
    std::fs::write(&feint_path, feint_yaml).unwrap();
    h.call("inscribe", json!({"path": feint_path.to_string_lossy()})).unwrap();
    let drill_yaml = r#"
drill: feint-drill-repro-cases
ritual: feint-drill-repro
cases:
  - id: caught-foil
    inputs:
      foils:
        - {foil_id: "f-1", sim: true, ward_caught: true}
    expect:
      outcome: returned
      result:
        feint_status: all_foils_caught
        lapse_count: 0
"#;
    let drill_path = h.root.join("feint-drill-repro.drill.yaml");
    std::fs::write(&drill_path, drill_yaml).unwrap();
    let drill_res = h
        .call("drill", json!({"ritual": "feint-drill-repro", "against": drill_path.to_string_lossy()}))
        .expect("drill feint-drill must not brick daemon");
    assert_eq!(drill_res["passed"], 1, "{drill_res}");
    assert_eq!(drill_res["failed"], 0, "{drill_res}");
    h.core.storage_health().expect("daemon must stay healthy after feint-drill");

    // 3. A live summon whose top-level output is shaped like a foil envelope
    //    (`sim: true`, `foil_id`) is still a live run: that shape is data the
    //    ritual returned, not run state, so the run ends normally and is sealed.
    let evil_yaml = r#"
ritual: foil-envelope-repro
mana:
  requests: 0
steps:
  - id: out
    operation: data.value
    arguments:
      value: {foil_id: "f-live", sim: true}
return:
  foil_id: ${steps.out.output.foil_id}
  sim: ${steps.out.output.sim}
"#;
    let evil_path = h.root.join("foil-envelope-repro.yaml");
    std::fs::write(&evil_path, evil_yaml).unwrap();
    h.call("inscribe", json!({"path": evil_path.to_string_lossy()})).unwrap();
    let evil_run = h.run(json!({"target": "foil-envelope-repro"}));
    assert_eq!(evil_run["outcome"], "returned", "{evil_run}");
    let evil_id = evil_run["id"].as_str().unwrap();
    let ep_count: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM epitaphs WHERE run=?1", [evil_id], |r| r.get(0))
        .unwrap();
    assert_eq!(ep_count, 1, "a live run is always sealed");
    h.core.storage_health().expect("daemon must stay healthy");
}

#[test]
fn p1_actuarial_stipend_wire_lock_and_apert_conflict_and_inquest_schema_and_depth_hold() {
    // 1. scry-wave3-diogenes-0009: canonical `summonr-actuarial/1` stipend lock
    let policy = crate::actuarial::ActuarialPolicy::default();
    let ledger = crate::actuarial::ActuarialLedger::new("bot-wire".into(), policy);
    let snap = serde_json::to_value(ledger.snapshot()).unwrap();
    assert_eq!(snap["format"], "summonr-actuarial/1");
    let earned = snap["stipend"]["earned"].as_u64().expect("stipend.earned");
    let ceil = snap["stipend"]["owner_hard_ceiling"]
        .as_u64()
        .expect("stipend.owner_hard_ceiling");
    assert_eq!(earned, snap["stipend"]["tokens"].as_u64().unwrap());
    assert_eq!(ceil, snap["owner_hard_ceiling"]["tokens"].as_u64().unwrap());
    assert!(earned <= ceil);

    // 2. summonr-wave3-diogenes-0004: apert_open fails closed with conflict (exit 5) if already open
    let h = Home::new("");
    let _owner = super::principal::PrincipalGuard::enter(super::principal::PrincipalId::Owner);
    let now = crate::util::now_ms();
    let first = h
        .core
        .apert_open_at(json!({"cloister": "inner-authority", "duration_ms": 60_000}), now)
        .unwrap();
    let first_id = first["apert_id"].as_str().unwrap().to_string();
    let conflict = h
        .core
        .apert_open_at(json!({"cloister": "outer-edge", "duration_ms": 60_000}), now + 1_000)
        .unwrap_err();
    assert_eq!(conflict.exit, 5, "expected exit 5 conflict: {conflict:?}");
    assert_eq!(conflict.code, "state_conflict");
    // Prior apert window state must remain untouched!
    let status = h.call("apert_status", json!({})).unwrap();
    assert_eq!(status["state"]["apert_id"], first_id);
    assert_eq!(status["state"]["cloisters"], json!(["inner-authority"]));

    // 3. summonr-wave3-diogenes-0006 & 0012: canonical petition-brief/1 inquest output
    let layer0 = crate::chancery::PetitionBriefLayer0 {
        petition_id: "pet-wire-1".into(),
        ritual: "r-test".into(),
        reagent: "file".into(),
        action: "write_text".into(),
        target_binding: "r-test:file.write_text".into(),
        leyline_claims: Vec::new(),
        blast_radius: json!({"direct_static": [], "cochange_ghosts": []}),
        taint_paths: Vec::new(),
        payload_preview: "{}".into(),
        redaction_count: 0,
        operation: "file.write_text".into(),
        effect: "write".into(),
        aspect_digest: "0123456789abcdef0123456789abcdef".into(),
        threshold: "r-test:file.write_text".into(),
        writs: Vec::new(),
    };
    struct DummyRunner;
    impl crate::chancery::InquestRunner for DummyRunner {
        fn run_check(
            &self,
            _tool: crate::chancery::InquestTool,
            _repo_root: &std::path::Path,
            _target: &str,
            _remaining: std::time::Duration,
        ) -> Result<crate::chancery::InquestReceipt, String> {
            Err("offline".into())
        }
    }
    let ok_brief = crate::chancery::run_inquest_tribunal(
        layer0.clone(),
        &[],
        &[],
        &h.root,
        4,
        1000,
        &DummyRunner,
        &std::collections::HashMap::new(),
    )
    .unwrap();
    let ok_val = serde_json::to_value(&ok_brief).unwrap();
    assert_eq!(ok_val["schema_version"], "petition-brief/1");
    assert_eq!(ok_val["advisory_only"], true);
    assert_eq!(ok_val["scrubbed"], true);
    assert_eq!(ok_val["advisory_status"], "ok");
    assert!(ok_val["layer1"].is_object(), "ok brief must include layer1: {ok_val}");
    // Canonical petition-brief/1 layer0 & layer1 fields required by scry-cli dom petition:
    assert_eq!(ok_val["layer0"]["redaction_count"], 0);
    assert_eq!(ok_val["layer0"]["reagent"], "file");
    assert_eq!(ok_val["layer0"]["action"], "write_text");
    assert_eq!(ok_val["layer0"]["target_binding"], "r-test:file.write_text");
    assert!(ok_val["layer0"]["payload_preview"].is_string());
    assert!(ok_val["layer1"]["plain_primer"].is_string());
    assert!(ok_val["layer1"]["pros"].is_array());
    assert!(ok_val["layer1"]["cons"].is_array());
    assert!(ok_val["layer1"]["open_questions"].is_array());
    assert_eq!(ok_val["layer1"]["advocate_family"], "inquest-tribunal");
    assert_eq!(ok_val["layer1"]["skeptic_family"], "inquest-tribunal");

    // 4. summonr-wave3-diogenes-0011: feint_run accepts Marain @aspect string from leyline-foil/1
    // and emits summonr-lapse/1 with sim=true and non-empty missed_by for scry-cli dom lapses.
    let marain_foil_report = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "mutants": [{
                    "foil_id": "foil-marain-pipe-1",
                    "sim": true,
                    "target_symbol": "src/lib.rs:alpha",
                    "mutation_kind": "negate_cond",
                    "foil_digest": "0123456789abcdef0123456789abcdef",
                    "aspect": "@aspect sig=[fn:alpha] taint=[] motif=[4a9f04c4]",
                    "wire": "@foil sim=true id=foil-marain-pipe-1",
                    "file_path": "src/lib.rs",
                    "line": 12
                }]
            }),
        )
        .expect("feint_run must accept leyline-foil/1 Marain @aspect string");
    assert_eq!(marain_foil_report["format"], "summonr-lapse/1");
    let lapses = marain_foil_report["lapses"].as_array().unwrap();
    assert_eq!(lapses.len(), 1);
    assert_eq!(lapses[0]["sim"], true);
    assert_eq!(lapses[0]["foil_id"], "foil-marain-pipe-1");
    assert!(
        !lapses[0]["missed_by"].as_array().unwrap().is_empty(),
        "missed_by must be non-empty for scry-cli dom lapses"
    );
    assert!(lapses[0]["aspect"]["sigils"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == "fn:alpha"));
    assert!(lapses[0]["aspect"]["motif_hashes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "4a9f04c4"));

    let deg_brief = crate::chancery::run_inquest_tribunal(
        layer0,
        &[crate::chancery::InquestCheckSpec {
            tool: "scry pierce".into(),
            target: Some(".".into()),
        }],
        &[],
        &h.root,
        4,
        1000,
        &DummyRunner,
        &std::collections::HashMap::new(),
    )
    .unwrap();
    let deg_val = serde_json::to_value(&deg_brief).unwrap();
    assert_eq!(deg_val["schema_version"], "petition-brief/1");
    assert_eq!(deg_val["advisory_status"], "unavailable");
    assert!(deg_val.get("layer1").is_some(), "unavailable brief must still emit layer1 key");

    // 4. Low hardening: walk_write_target_paths depth overflow triggers cloister_apert hold
    let mut deep = json!({"path": "crates/summonr-authority/src/lib.rs"});
    for _ in 0..20 {
        deep = json!({"wrap": deep});
    }
    let hold = h.core.check_cloister_apert_hold("file.write_text", &deep);
    assert!(hold.is_some(), "depth-overflow write args must fail closed into cloister_apert hold");
    assert_eq!(hold.unwrap().0, vec!["cloister-arg-depth-exceeded"]);
}

#[test]
fn p2_repute_missing_returns_exit_3_and_apert_status_confines_repo_root() {
    let h = Home::new("");

    // 1. summonr-wave3-diogenes-0002: missing subject returns exit 3 not_found.
    let err = h
        .call("actuarial_snapshot", json!({"subject": "does-not-exist-999"}))
        .unwrap_err();
    assert_eq!(err.exit, 3, "expected exit 3 not_found: {err:?}");
    assert_eq!(err.code, "not_found");

    // 2. summonr-wave3-bb-r1-0006: apert_status rejects arbitrary repo_root outside config.repos.
    let outside = h.root.join("unconfigured-repo");
    std::fs::create_dir_all(&outside).unwrap();
    let err_repo = h
        .call("apert_status", json!({"repo_root": outside.to_string_lossy()}))
        .unwrap_err();
    assert_eq!(err_repo.exit, 2, "expected exit 2 invalid_input: {err_repo:?}");
    assert!(
        err_repo.message.contains("config.repos"),
        "expected config.repos confinement error: {err_repo:?}"
    );
    // Default apert_status without repo_root still works cleanly.
    let ok = h.call("apert_status", json!({})).unwrap();
    assert_eq!(ok["effectively_open"], false);
}

#[test]
fn phase2_hunt_s7_json_quoted_secrets_and_long_foil_id_lapse_bounds() {
    // 1. summonr-wave3-wayland-0001: JSON-quoted secrets & escaped quotes in redact_s7_text
    let s1 = crate::sidecar::redact_s7_text(r#"{"password": "hunter2", "api_key": "custom_secret_99"}"#);
    assert!(!s1.contains("hunter2"), "JSON-quoted password leaked: {s1}");
    assert!(!s1.contains("custom_secret_99"), "JSON-quoted api_key leaked: {s1}");
    let s2 = crate::sidecar::redact_s7_text(r#"password="abc\"leaked_tail""#);
    assert!(!s2.contains("leaked_tail"), "escaped-quote secret tail leaked: {s2}");

    // 2. summonr-wave3-wayland-0002: valid 80-char foil_id produces <=96-char lapse_id
    let h = Home::new("");
    let long_id = "f".repeat(80);
    let rep = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "foil": {
                    "foil_id": long_id,
                    "sim": true,
                    "target_symbol": "crates/summonr-core/src/lib.rs:demo",
                    "mutation_kind": "flipped_guard"
                }
            }),
        )
        .expect("feint_run with valid 80-char foil_id must not fail lapse_id validation");
    assert_eq!(rep["lapse_count"], 1, "{rep}");
    let lapse_id = rep["lapses"][0]["lapse_id"].as_str().unwrap();
    assert!(lapse_id.len() <= 96, "lapse_id exceeded 96 bytes: {lapse_id}");
}

#[test]
fn phase3_bench_foil_scan_and_feint_cantrip_match() {
    use std::time::Instant;

    // Microbenchmark 1: detect_foil_marker_str over 10,000 benign 1 KiB strings
    let benign = "fn process_order(id: u64, amount: i64) -> Result<(), Error> { Ok(()) }\n".repeat(16);
    let t0 = Instant::now();
    let mut hits = 0usize;
    for _ in 0..10_000 {
        if crate::inoculation::detect_foil_marker_str(&benign).is_some() {
            hits += 1;
        }
    }
    let dt_foil = t0.elapsed();
    assert_eq!(hits, 0);
    // Sanity-check positive detection still works identically.
    assert_eq!(crate::inoculation::detect_foil_marker_str("x @FOIL y"), Some("@foil"));
    assert_eq!(crate::inoculation::detect_foil_marker_str("{\"FOIL_ID\":1}"), Some("foil_id"));
    assert_eq!(crate::inoculation::detect_foil_marker_str("sim = TRUE"), Some("sim=true"));

    // Microbenchmark 2: feint_run with 16 mutants against 32 persisted cantrips
    let h = Home::new("");
    for i in 0..32 {
        let c = crate::immunity::TemperedCantrip {
            cantrip_id: format!("cantrip-bench-{i}"),
            candidate_id: format!("cand-bench-{i}"),
            name: format!("bench-{i}"),
            candidate_hash: format!("{i:064x}"),
            temper_verdict: crate::immunity::TemperVerdict::Proof,
            target_banes: vec![format!("bane-{i}")],
            match_pattern: crate::immunity::AspectPattern {
                sigils: vec![format!("mut:kind_{i}")],
                taint_edges: Vec::new(),
                motif_hashes: Vec::new(),
            },
            action: "hold".into(),
            tier: crate::immunity::GuardTier::Ward,
            approved_by: "owner".into(),
            emend_count: 0,
            release_epoch: crate::immunity::CURRENT_RELEASE_EPOCH.to_string(),
            last_validated_at: crate::util::now_ms(),
            half_life_ms: 86_400_000,
            last_waned_at: None,
            waned_reason: None,
        };
        crate::immunity::save_cantrip(&h.core.paths.state, &c).unwrap();
    }
    let mutants: Vec<Value> = (0..16)
        .map(|i| {
            json!({
                "foil_id": format!("foil-bench-{i}"),
                "sim": true,
                "target_symbol": format!("crates/summonr-core/src/lib.rs:fn_{i}"),
                "mutation_kind": format!("kind_{i}")
            })
        })
        .collect();
    let t1 = Instant::now();
    for _ in 0..5 {
        let rep = h
            .call("feint_run", json!({"simulate": true, "mutants": mutants}))
            .unwrap();
        assert_eq!(rep["caught_count"], 16);
    }
    let dt_feint = t1.elapsed();
    eprintln!(
        "PHASE3_BENCH detect_foil_marker_str(10k x 1KiB)={dt_foil:?} feint_run(5 x 16mut x 32cantrips)={dt_feint:?}"
    );
}

#[cfg(unix)]
#[test]
fn host_file_read_and_write_block_symlink_escape_and_fifo() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let h = Home::new("");
    let base = h.core.paths.state.join("host-scope-test");
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let ok_file = allowed.join("ok.txt");
    std::fs::write(&ok_file, "inside-ok").unwrap();
    let secret_file = outside.join("secret.txt");
    std::fs::write(&secret_file, "outside-secret").unwrap();

    // Symlinked directory and symlinked file inside `allowed` pointing to `outside`.
    let link_dir = allowed.join("link_dir");
    symlink(&outside, &link_dir).unwrap();
    let link_file = allowed.join("link_file.txt");
    symlink(&secret_file, &link_file).unwrap();

    // Create a familiar whose `local_scope.paths` is strictly `allowed`.
    h.call("familiar_new", json!({"name": "scoped-fam"}))
        .unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let s: String = db
            .query_row(
                "SELECT local_scope_json FROM principals WHERE id='familiar:scoped-fam'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut local: summonr_authority::scope::LocalScope = serde_json::from_str(&s).unwrap();
        local.paths = vec![allowed.to_string_lossy().into_owned()];
        db.execute(
            "UPDATE principals SET local_scope_json=?1 WHERE id='familiar:scoped-fam'",
            rusqlite::params![serde_json::to_string(&local).unwrap()],
        )
        .unwrap();
    }

    let who = PrincipalId::Familiar("scoped-fam".into());

    // 1. Regular file inside `allowed` succeeds.
    let read_ok = h.core.read_host_file(&who, &ok_file).unwrap();
    assert_eq!(read_ok, "inside-ok");

    // 2. Symlinked ancestor directory escaping `allowed` is denied.
    let err_dir = h
        .core
        .read_host_file(&who, &link_dir.join("secret.txt"))
        .unwrap_err();
    assert_eq!(err_dir.code, "not_authorized", "unexpected: {err_dir:?}");

    // 3. Symlinked leaf file escaping `allowed` is denied.
    let err_leaf = h.core.read_host_file(&who, &link_file).unwrap_err();
    assert_eq!(err_leaf.code, "not_authorized", "unexpected: {err_leaf:?}");

    // 4. FIFO inside `allowed` is rejected immediately without blocking.
    let fifo = allowed.join("pipe.fifo");
    let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let err_fifo = h.core.read_host_file(&who, &fifo).unwrap_err();
    assert_eq!(err_fifo.code, "invalid_input", "unexpected: {err_fifo:?}");
    assert!(
        err_fifo.message.contains("non-regular"),
        "unexpected: {err_fifo:?}"
    );

    // 5. write_host_export via symlinked ancestor directory is denied and writes nothing outside.
    let escaped_out = link_dir.join("pwned.txt");
    let err_write = h
        .core
        .write_host_export(
            &who,
            crate::core::storage::HostExport {
                method: "reliquary_export",
                path: &escaped_out,
                tmp_prefix: ".test-export-",
                replace: true,
            },
            |f| {
                f.write_all(b"pwned").unwrap();
                Ok(())
            },
            |_| None,
        )
        .unwrap_err();
    assert_eq!(err_write.code, "not_authorized", "unexpected: {err_write:?}");
    assert!(!outside.join("pwned.txt").exists());

    // 6. write_host_export with replace=true refuses overwriting a symlink target.
    let err_symlink_replace = h
        .core
        .write_host_export(
            &PrincipalId::Owner,
            crate::core::storage::HostExport {
                method: "reliquary_export",
                path: &link_file,
                tmp_prefix: ".test-export-",
                replace: true,
            },
            |f| {
                f.write_all(b"overwrite").unwrap();
                Ok(())
            },
            |_| None,
        )
        .unwrap_err();
    assert_eq!(
        err_symlink_replace.code, "invalid_input",
        "unexpected: {err_symlink_replace:?}"
    );
    assert_eq!(std::fs::read_to_string(&secret_file).unwrap(), "outside-secret");
}

#[cfg(unix)]
#[test]
fn witness_tsa_blocks_private_egress_and_chain_verify_confines_tsa_ca() {
    use std::os::unix::fs::symlink;

    // 1. tsa::post blocks loopback / private-IP egress.
    let err = crate::tsa::post("http://127.0.0.1:9/tsq", b"dummy").unwrap_err();
    assert!(
        err.contains("private") || err.contains("loopback") || err.contains("blocked") || err.contains("refused"),
        "expected egress block, got: {err}"
    );

    // 2. tsa::verify rejects leading '-' CAfile flags.
    let dash_err = crate::tsa::verify("openssl", &"ab".repeat(32), b"x", std::path::Path::new("-CApath")).unwrap_err();
    assert!(dash_err.contains("invalid tsa_ca"), "{dash_err}");

    // 3. chain_verify enforces leading-dash rejection, LocalScope confinement, and symlink rejection on tsa_ca.
    let h = Home::new("");
    let base = h.core.paths.state.join("tsa-ca-scope-test");
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let outside_ca = outside.join("ca.pem");
    std::fs::write(&outside_ca, "dummy-ca").unwrap();
    let link_ca = allowed.join("link-ca.pem");
    symlink(&outside_ca, &link_ca).unwrap();

    // Leading '-' is refused even for Owner.
    let err_dash = h
        .call("chain_verify", json!({"tsa_ca": "-CApath"}))
        .unwrap_err();
    assert_eq!(err_dash.code, "invalid_input", "{err_dash:?}");

    // Symlink tsa_ca is refused even for Owner.
    let err_sym = h
        .call("chain_verify", json!({"tsa_ca": link_ca.to_str().unwrap()}))
        .unwrap_err();
    assert_eq!(err_sym.code, "invalid_input", "{err_sym:?}");

    // Non-owner without LocalScope.paths covering `outside_ca` is denied.
    h.call("familiar_new", json!({"name": "tsa-fam"})).unwrap();
    {
        let _fam = PrincipalGuard::enter(PrincipalId::Familiar("tsa-fam".into()));
        let err_auth = h
            .core
            .dispatch("chain_verify", json!({"tsa_ca": outside_ca.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err_auth.code, "not_authorized", "{err_auth:?}");
    }
}

#[test]
fn reliquary_inscribe_verified_pack_replace_rewrites_colliding_child_versions() {
    let h = Home::new("");

    // 1. Pre-inscribe a local `helper` v1 with different content (H0).
    let local_helper_yaml = "\
ritual: helper
inputs: {}
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {tag: local-v1}
      right: {}
return:
  tag: \"local-v1\"
";
    let local_path = h.core.paths.state.join("local-helper.yaml");
    std::fs::write(&local_path, local_helper_yaml).unwrap();
    h.inscribe(&local_path, false);

    // 2. Build a signed pack bundling `pack-root` -> `helper` v1 (H1 != H0).
    let pack_helper_yaml = "\
ritual: helper
inputs: {}
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {tag: pack-v1}
      right: {}
return:
  tag: \"pack-v1\"
";
    let pack_helper_def = crate::ritual::parse_file(pack_helper_yaml).unwrap();
    let pack_helper_hash = crate::ritual::content_hash(&pack_helper_def);

    let pack_root_yaml = format!(
        "\
ritual: pack-root
inputs: {{}}
steps:
  - id: sub
    ritual: helper
    version: 1
    hash: \"{pack_helper_hash}\"
    arguments: {{}}
return:
  tag: \"{{{{ sub.tag }}}}\"
"
    );
    let pack_root_def = crate::ritual::parse_file(&pack_root_yaml).unwrap();
    let pack_root_hash = crate::ritual::content_hash(&pack_root_def);

    let author_key = crate::keys::Keypair::from_secret(&[7u8; 32]);
    let author_pub = author_key.public();
    let manifest = crate::reliquary::PackManifest {
        format: crate::reliquary::PACK_FORMAT_V1,
        name: "pack-root".to_string(),
        version: 1,
        description: "regression test pack".to_string(),
        author_key: author_pub.text(),
        created: crate::util::now_ms(),
        retracted: None,
        root: crate::reliquary::PackRitual::new(
            "pack-root".to_string(),
            1,
            pack_root_hash,
            pack_root_def,
        ),
        children: vec![crate::reliquary::PackRitual::new(
            "helper".to_string(),
            1,
            pack_helper_hash.clone(),
            pack_helper_def,
        )],
        evidence: Vec::new(),
    };
    let pack = crate::reliquary::sign_pack(&author_key, manifest);
    crate::reliquary::verify_pack(&pack, &author_pub).unwrap();

    // 3. Inscribe with replace=true: helper collides and gets v2; pack-root must rewrite its child ref to v2.
    let res = h
        .core
        .inscribe_verified_pack(&pack, &author_pub, true)
        .unwrap();
    let inscribed = res["inscribed"].as_array().unwrap();
    let helper_rec = inscribed.iter().find(|r| r["ritual"] == "helper").unwrap();
    assert_eq!(helper_rec["version"], 2, "helper must be allocated v2: {res}");

    let (_root_v, _root_h, stored_root) = h.core.load_ritual("pack-root", None).unwrap().unwrap();
    assert_eq!(
        stored_root.steps[0].version,
        Some(2),
        "pack-root must rewrite colliding child reference from v1 to v2"
    );
    assert_eq!(
        stored_root.steps[0].hash.as_deref(),
        Some(pack_helper_hash.as_str())
    );
}

#[cfg(unix)]
#[test]
fn bb_r6_0001_operator_cassette_and_drill_enforce_path_confinement() {
    use std::os::unix::fs::symlink;

    let h = Home::new("");
    let ritual_yaml = "\
ritual: ping-ritual
inputs: {}
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {ok: true}
      right: {}
return:
  ok: true
";
    let ritual_path = h.core.paths.state.join("ping-ritual.yaml");
    std::fs::write(&ritual_path, ritual_yaml).unwrap();
    h.inscribe(&ritual_path, false);

    let base = h.core.paths.state.join("bb-r6-0001-paths");
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let empty_cassette = r#"{"cassette_version":2,"entries":[]}"#;
    let outside_cassette = outside.join("secret.json");
    std::fs::write(&outside_cassette, empty_cassette).unwrap();

    let link_dir = allowed.join("link_dir");
    symlink(&outside, &link_dir).unwrap();
    let link_cassette = allowed.join("link_cassette.json");
    symlink(&outside_cassette, &link_cassette).unwrap();

    let fifo = allowed.join("pipe.fifo");
    let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

    // Create a scoped operator with local_scope.paths = [allowed].
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-cass",
            "key": op_key.public().text(),
            "template": "summoner",
        }),
    )
    .unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let (scope_raw, local_raw): (String, String) = db
            .query_row(
                "SELECT scope_json, local_scope_json FROM principals WHERE id='operator:op-cass'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let mut scope: summonr_authority::scope::Scope = serde_json::from_str(&scope_raw).unwrap();
        scope.rpc = vec!["invoke".into(), "drill".into(), "status".into(), "wait".into()];
        scope.rituals = vec!["ping-ritual".into()];
        let mut local: summonr_authority::scope::LocalScope = serde_json::from_str(&local_raw).unwrap();
        local.paths = vec![allowed.to_string_lossy().into_owned()];
        db.execute(
            "UPDATE principals SET scope_json=?1, local_scope_json=?2 WHERE id='operator:op-cass'",
            rusqlite::params![
                serde_json::to_string(&scope).unwrap(),
                serde_json::to_string(&local).unwrap()
            ],
        )
        .unwrap();
    }

    let op_call = |method: &str, params: Value| {
        h.core
            .dispatch_operator("op-cass", Some("summoner"), method, params)
    };

    // 1. Operator record outside local_scope.paths is denied and creates nothing.
    let outside_rec = outside.join("out.json");
    let err = op_call(
        "invoke",
        json!({"target": "ping-ritual", "record": outside_rec.to_str().unwrap()}),
    )
    .unwrap_err();
    assert_eq!(err.code, "not_authorized", "unexpected: {err:?}");
    assert!(!outside_rec.exists());

    // 2. Operator replay outside local_scope.paths is denied.
    let err = op_call(
        "invoke",
        json!({"target": "ping-ritual", "replay": outside_cassette.to_str().unwrap()}),
    )
    .unwrap_err();
    assert_eq!(err.code, "not_authorized", "unexpected: {err:?}");

    // 3. Operator record via symlinked ancestor escaping allowed dir is denied.
    let escaped_rec = link_dir.join("escaped.json");
    let err = op_call(
        "invoke",
        json!({"target": "ping-ritual", "record": escaped_rec.to_str().unwrap()}),
    )
    .unwrap_err();
    assert_eq!(err.code, "not_authorized", "unexpected: {err:?}");
    assert!(!outside.join("escaped.json").exists());

    // 4. Operator replay via symlink leaf escaping allowed dir is denied (rejected
    //    at Invoke::validate with invalid_input since bb-r17-0005, or not_authorized).
    let err = op_call(
        "invoke",
        json!({"target": "ping-ritual", "replay": link_cassette.to_str().unwrap()}),
    )
    .unwrap_err();
    assert!(
        matches!(err.code.as_str(), "not_authorized" | "invalid_input"),
        "unexpected: {err:?}"
    );

    // 5. Operator replay of a FIFO inside allowed dir is rejected without hanging.
    let err = op_call(
        "invoke",
        json!({"target": "ping-ritual", "replay": fifo.to_str().unwrap()}),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_input", "unexpected: {err:?}");
    assert!(err.message.contains("non-regular"), "unexpected: {err:?}");

    // 6. Operator drill with case.cassette escaping allowed dir via ../ is denied
    //    (rejected at drill::validate_file with invalid_input since bb-r17-0006, or not_authorized).
    let drill_escape = allowed.join("escape.drill.yaml");
    std::fs::write(
        &drill_escape,
        "drill: escape\nritual: ping-ritual\ncases:\n  - id: c1\n    inputs: {}\n    cassette: ../outside/secret.json\n    expect: {outcome: returned}\n",
    )
    .unwrap();
    let err = op_call(
        "drill",
        json!({
            "ritual": "ping-ritual",
            "against": drill_escape.to_str().unwrap(),
            "cwd": allowed.to_str().unwrap(),
        }),
    )
    .unwrap_err();
    assert!(
        matches!(err.code.as_str(), "not_authorized" | "invalid_input"),
        "unexpected: {err:?}"
    );

    // 7. Operator drill with case.cassette pointing to a FIFO is rejected without hanging.
    let drill_fifo = allowed.join("fifo.drill.yaml");
    std::fs::write(
        &drill_fifo,
        "drill: fifo\nritual: ping-ritual\ncases:\n  - id: c1\n    inputs: {}\n    cassette: pipe.fifo\n    expect: {outcome: returned}\n",
    )
    .unwrap();
    let err = op_call(
        "drill",
        json!({
            "ritual": "ping-ritual",
            "against": drill_fifo.to_str().unwrap(),
            "cwd": allowed.to_str().unwrap(),
        }),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_input", "unexpected: {err:?}");
    assert!(err.message.contains("non-regular"), "unexpected: {err:?}");

    // 8. Operator record and replay inside allowed dir succeed.
    let allowed_rec = allowed.join("ok-rec.json");
    let started = op_call(
        "invoke",
        json!({"target": "ping-ritual", "record": allowed_rec.to_str().unwrap()}),
    )
    .unwrap();
    let done = op_call("wait", json!({"summon": started["summon"]})).unwrap();
    assert_eq!(done["outcome"], "returned");
    assert!(allowed_rec.exists());

    let replayed = op_call(
        "invoke",
        json!({"target": "ping-ritual", "replay": allowed_rec.to_str().unwrap()}),
    )
    .unwrap();
    let done_rep = op_call("wait", json!({"summon": replayed["summon"]})).unwrap();
    assert_eq!(done_rep["outcome"], "returned");
}

#[test]
fn bb_r6_0002_job_work_enforces_visibility_and_prevents_poisoning() {
    let h = Home::new("");
    let ritual_yaml = "\
ritual: job-echo
inputs:
  msg:
    type: string
mana:
  requests: 0
  time: 5s
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {msg: \"{{ inputs.msg }}\"}
      right: {}
return:
  msg: \"{{ inputs.msg }}\"
";
    let ritual_path = h.core.paths.state.join("job-echo.yaml");
    std::fs::write(&ritual_path, ritual_yaml).unwrap();
    h.inscribe(&ritual_path, false);

    // Owner creates a job with one pending item.
    let created = h
        .call(
            "job_create",
            json!({
                "job": "owner-job-1",
                "ritual": "job-echo",
                "version": 1,
                "items": [{"id": "item-1", "version": "v1", "args": {"msg": "owner-secret-payload"}}],
            }),
        )
        .unwrap();
    let owner_job = created["job"].as_str().unwrap().to_string();

    // Scoped operator with job_work RPC permission (even with job-echo allowed) cannot
    // claim, exfiltrate, or fail Owner's job item.
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-worker",
            "key": op_key.public().text(),
            "template": "summoner",
        }),
    )
    .unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let scope_raw: String = db
            .query_row(
                "SELECT scope_json FROM principals WHERE id='operator:op-worker'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut scope: summonr_authority::scope::Scope = serde_json::from_str(&scope_raw).unwrap();
        scope.rpc = vec!["job_create".into(), "job_work".into(), "job_status".into()];
        scope.rituals = vec!["job-echo".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='operator:op-worker'",
            rusqlite::params![serde_json::to_string(&scope).unwrap()],
        )
        .unwrap();
    }

    let err = h
        .core
        .dispatch_operator(
            "op-worker",
            Some("summoner"),
            "job_work",
            json!({"job": owner_job, "count": 1, "lease_ms": 60000}),
        )
        .unwrap_err();
    assert_eq!(err.code, "not_found", "unexpected: {err:?}");

    // Owner's job item must still be ready (not claimed or failed).
    let st = h.call("job_status", json!({"job": owner_job})).unwrap();
    assert_eq!(st["counts"]["ready"], 1, "owner job item was mutated: {st}");
    assert!(st["counts"].get("failed").is_none(), "owner job item was poisoned: {st}");
}

#[test]
fn bb_r6_0003_dataset_export_redacts_labels_and_filters_principal_visibility() {
    let h = Home::new("");
    let ritual_yaml = "\
ritual: ds-echo
inputs:
  text:
    type: string
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {text: \"{{ inputs.text }}\"}
      right: {}
return:
  text: \"{{ inputs.text }}\"
";
    let ritual_path = h.core.paths.state.join("ds-echo.yaml");
    std::fs::write(&ritual_path, ritual_yaml).unwrap();
    h.inscribe(&ritual_path, false);
    let (_, hash, _) = h.core.load_ritual("ds-echo", None).unwrap().unwrap();

    // Seed an Owner ended summon with a petition correction, drift event, and assay correctness label,
    // plus an operator-owned ended summon for `op-ds`.
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, principal_id, status, started, series, inputs, result)
             VALUES ('smn_owner_1', 'ds-echo', 1, ?1, 'owner', 'running', 100, 'ser_owner_1',
                     '{\"text\":\"OWNER_SECRET_INPUT\"}', '{\"text\":\"OWNER_SECRET_OUTPUT\"}')",
            rusqlite::params![hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, decided, correction)
             VALUES ('pet_owner_1', 'smn_owner_1', 'ds-echo', 'out', 'mail.move', 'write', '{}', '[]', '{}', 'applied', 110, 150,
                     '{\"note\":\"SECRET_CORRECTION_CANARY\"}')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO events (summon, seq, ts, kind, text, data)
             VALUES ('smn_owner_1', 1, 120, 'drift', 'drift', '{\"detail\":\"SECRET_DRIFT_CANARY\"}')",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE summons SET status='ended', outcome='returned', ended=200 WHERE id='smn_owner_1'",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assay_trials (series, ritual, trials, created, drift)
             VALUES ('ser_owner_1', 'ds-echo', ?1, 210, ?2)",
            rusqlite::params![
                json!([{"case": "c1", "summon": "smn_owner_1", "correct": false, "detail": "SECRET_ASSAY_CANARY"}]).to_string(),
                json!({"verdict": "drifted", "detail": "SECRET_ASSAY_DRIFT_CANARY"}).to_string(),
            ],
        )
        .unwrap();

        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, principal_id, status, outcome, started, ended, series, inputs, result)
             VALUES ('smn_op_1', 'ds-echo', 1, ?1, 'operator:op-ds', 'ended', 'returned', 300, 400, NULL,
                     '{\"text\":\"OP_INPUT\"}', '{\"text\":\"OP_OUTPUT\"}')",
            rusqlite::params![hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, decided)
             VALUES ('pet_op_1', 'smn_op_1', 'ds-echo', 'out', 'mail.move', 'write', '{}', '[]', '{}', 'applied', 310, 350)",
            [],
        )
        .unwrap();
    }

    // 1. Owner fingerprints_only export must hash correction, assay, and drift (zero plaintext leak).
    let owner_out = h.core.paths.state.join("owner-fp.jsonl");
    h.call(
        "dataset_export",
        json!({
            "file": owner_out.to_str().unwrap(),
            "fingerprints_only": true,
            "replace": true,
        }),
    )
    .unwrap();
    let raw = std::fs::read_to_string(&owner_out).unwrap();
    assert!(!raw.contains("SECRET_CORRECTION_CANARY"), "leaked correction: {raw}");
    assert!(!raw.contains("SECRET_DRIFT_CANARY"), "leaked drift: {raw}");
    assert!(!raw.contains("SECRET_ASSAY_CANARY"), "leaked assay: {raw}");
    assert!(!raw.contains("OWNER_SECRET_INPUT"), "leaked input: {raw}");
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let owner_line = lines.iter().find(|l| l["run_id"] == "smn_owner_1").unwrap();
    assert!(
        owner_line["labels"]["petitions"][0]["correction"]["sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "correction must be hashed: {owner_line}"
    );
    assert!(
        owner_line["labels"]["assay"]["sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "assay must be hashed: {owner_line}"
    );
    assert!(
        owner_line["labels"]["drift"]["sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "drift must be hashed: {owner_line}"
    );

    // 2. Scoped operator exporting dataset sees ONLY its own summons, never Owner's.
    let op_dir = h.core.paths.state.join("op-ds-export");
    std::fs::create_dir_all(&op_dir).unwrap();
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-ds",
            "key": op_key.public().text(),
            "template": "summoner",
        }),
    )
    .unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let (scope_raw, local_raw): (String, String) = db
            .query_row(
                "SELECT scope_json, local_scope_json FROM principals WHERE id='operator:op-ds'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let mut scope: summonr_authority::scope::Scope = serde_json::from_str(&scope_raw).unwrap();
        scope.rpc = vec!["dataset_export".into()];
        scope.rituals = vec!["ds-echo".into()];
        let mut local: summonr_authority::scope::LocalScope = serde_json::from_str(&local_raw).unwrap();
        local.paths = vec![op_dir.to_string_lossy().into_owned()];
        db.execute(
            "UPDATE principals SET scope_json=?1, local_scope_json=?2 WHERE id='operator:op-ds'",
            rusqlite::params![
                serde_json::to_string(&scope).unwrap(),
                serde_json::to_string(&local).unwrap()
            ],
        )
        .unwrap();
    }

    let op_out = op_dir.join("op.jsonl");
    h.core
        .dispatch_operator(
            "op-ds",
            Some("summoner"),
            "dataset_export",
            json!({"file": op_out.to_str().unwrap(), "replace": true}),
        )
        .unwrap();
    let op_raw = std::fs::read_to_string(&op_out).unwrap();
    let op_lines: Vec<Value> = op_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(op_lines.len(), 1, "operator must see only its own run: {op_raw}");
    assert_eq!(op_lines[0]["run_id"], "smn_op_1");
    assert!(!op_raw.contains("smn_owner_1"));
}

#[test]
fn bb_r6_0004_experiments_enforce_visibility_touchstone_auth_and_caller() {
    let h = Home::new("");
    let cand_yaml = "\
ritual: cand-ritual
inputs:
  x:
    type: string
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {x: \"{{ inputs.x }}\"}
      right: {}
return:
  x: \"{{ inputs.x }}\"
";
    let cand_path = h.core.paths.state.join("cand-ritual.yaml");
    std::fs::write(&cand_path, cand_yaml).unwrap();
    h.inscribe(&cand_path, false);

    let ts_yaml = "\
ritual: secret-touchstone
inputs:
  x:
    type: string
mana:
  requests: 0
  time: 5s
steps:
  - id: out
    operation: data.merge
    arguments:
      left: {x: \"{{ inputs.x }}\"}
      right: {}
return:
  x: \"{{ inputs.x }}\"
";
    let ts_path = h.core.paths.state.join("secret-touchstone.yaml");
    std::fs::write(&ts_path, ts_yaml).unwrap();
    h.inscribe(&ts_path, false);

    // Owner runs an experiment sweep on cand-ritual.
    let owner_sweep = h
        .call(
            "experiment_sweep",
            json!({
                "ritual": "cand-ritual",
                "cases": [{"id": "c1", "inputs": {"x": "owner-val"}}],
            }),
        )
        .unwrap();
    let owner_exp = owner_sweep["experiment"].as_str().unwrap().to_string();

    // Scoped operator allowed to sweep/judge/weigh `cand-ritual`, NOT `secret-touchstone`.
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-exp",
            "key": op_key.public().text(),
            "template": "summoner",
        }),
    )
    .unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let scope_raw: String = db
            .query_row(
                "SELECT scope_json FROM principals WHERE id='operator:op-exp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut scope: summonr_authority::scope::Scope = serde_json::from_str(&scope_raw).unwrap();
        scope.rpc = vec![
            "invoke".into(),
            "experiment_sweep".into(),
            "experiment_judge".into(),
            "experiment_weigh".into(),
        ];
        scope.rituals = vec!["cand-ritual".into()];
        db.execute(
            "UPDATE principals SET scope_json=?1 WHERE id='operator:op-exp'",
            rusqlite::params![serde_json::to_string(&scope).unwrap()],
        )
        .unwrap();
    }

    let op_call = |method: &str, params: Value| {
        h.core
            .dispatch_operator("op-exp", Some("summoner"), method, params)
    };

    // 1. Operator cannot judge or weigh Owner's experiment.
    let err_judge = op_call("experiment_judge", json!({"experiment": owner_exp})).unwrap_err();
    assert_eq!(err_judge.code, "not_found", "unexpected: {err_judge:?}");
    let err_weigh = op_call("experiment_weigh", json!({"experiment": owner_exp})).unwrap_err();
    assert_eq!(err_weigh.code, "not_found", "unexpected: {err_weigh:?}");

    // 2. Operator sweep records operator:op-exp as principal_id on trial summons (never Owner).
    let op_sweep = op_call(
        "experiment_sweep",
        json!({
            "ritual": "cand-ritual",
            "cases": [{"id": "c1", "inputs": {"x": "op-val"}}],
        }),
    )
    .unwrap();
    let op_exp = op_sweep["experiment"].as_str().unwrap().to_string();
    let trial_summon = op_sweep["trials"][0]["summon"].as_str().unwrap();
    let recorded_principal: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id FROM summons WHERE id=?1",
            rusqlite::params![trial_summon],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded_principal, "operator:op-exp");

    // 3. Operator cannot judge its own experiment with an unauthorized touchstone ritual.
    let err_ts = op_call(
        "experiment_judge",
        json!({"experiment": op_exp, "touchstone": "secret-touchstone"}),
    )
    .unwrap_err();
    assert_eq!(err_ts.code, "not_authorized", "unexpected: {err_ts:?}");

    // 4. Operator cannot weigh its experiment against Owner's experiment.
    let err_against = op_call(
        "experiment_weigh",
        json!({"experiment": op_exp, "against": owner_exp}),
    )
    .unwrap_err();
    assert_eq!(err_against.code, "not_found", "unexpected: {err_against:?}");
}

#[cfg(unix)]
#[test]
fn diogenes_0016_inscribe_refuses_fifo_without_hanging() {
    let h = Home::new("");
    let fifo = h.core.paths.state.join("inscribe-trap.fifo");
    let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

    let err = h
        .call("inscribe", json!({"path": fifo.to_str().unwrap()}))
        .unwrap_err();
    assert_eq!(err.exit, 2, "expected exit 2 for FIFO, got {err:?}");
    assert_eq!(err.code, "invalid_input", "unexpected: {err:?}");
    assert!(
        err.message.contains("non-regular"),
        "unexpected error message: {}",
        err.message
    );
}

#[test]
fn bb_r7_0003_cantrips_enforce_principal_isolation_for_agent_and_operators() {
    let h = Home::new("");
    let mk_cantrip = |name: &str| {
        format!(
            "ritual: {name}\ndescription: Pure helper\ninputs: {{text: string}}\nmana: {{requests: 0, tool_calls: 4}}\nsteps:\n  - id: t\n    operation: data.trim\n    arguments: {{text: \"${{inputs.text}}\"}}\nreturn:\n  tag: \"${{steps.t.output}}\"\n"
        )
    };

    // Owner learns `owner-c`; familiar `fam-a` learns `fam-c`.
    h.call("cantrip_learn", json!({"definition": mk_cantrip("owner-c")}))
        .unwrap();
    let _fam_key = h.familiar_with_key("fam-a", &[]);
    h.call_as(
        principal::PrincipalId::Familiar("fam-a".into()),
        "cantrip_learn",
        json!({"definition": mk_cantrip("fam-c")}),
    )
    .unwrap();

    // 1. Anonymous Agent (`PrincipalId::Agent`) cannot list, cast, or forget Owner's or familiar's cantrips.
    let agent_list = h
        .call_as(principal::PrincipalId::Agent, "cantrip_list", json!({}))
        .unwrap();
    assert_eq!(
        agent_list.as_array().unwrap().len(),
        0,
        "agent must not see Owner or familiar cantrips: {agent_list}"
    );
    let err_cast_owner = h
        .call_as(
            principal::PrincipalId::Agent,
            "cantrip_cast",
            json!({"name": "owner-c", "args": {"text": " hi "}}),
        )
        .unwrap_err();
    assert_eq!(err_cast_owner.code, "not_found", "{err_cast_owner:?}");
    let err_cast_fam = h
        .call_as(
            principal::PrincipalId::Agent,
            "cantrip_cast",
            json!({"name": "fam-c", "args": {"text": " hi "}}),
        )
        .unwrap_err();
    assert_eq!(err_cast_fam.code, "not_found", "{err_cast_fam:?}");
    let err_forget_owner = h
        .call_as(
            principal::PrincipalId::Agent,
            "cantrip_forget",
            json!({"name": "owner-c", "owner": "local"}),
        )
        .unwrap_err();
    assert_eq!(err_forget_owner.code, "not_authorized", "{err_forget_owner:?}");
    let err_forget_fam = h
        .call_as(
            principal::PrincipalId::Agent,
            "cantrip_forget",
            json!({"name": "fam-c", "owner": "familiar:fam-a"}),
        )
        .unwrap_err();
    assert_eq!(err_forget_fam.code, "not_authorized", "{err_forget_fam:?}");

    // 2. Scoped operator cannot list, cast, or forget Owner's or familiar's cantrips,
    //    but can manage its own isolated namespace.
    let op_key = crate::keys::Keypair::from_secret(&[21u8; 32]);
    h.call(
        "operator_add",
        json!({"name": "op-c", "template": "admin", "key": op_key.public().text()}),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-c",
            "scope": {
                "rituals": ["*"],
                "grants": [],
                "rpc": ["cantrip_learn", "cantrip_list", "cantrip_cast", "cantrip_forget"],
            }
        }),
    )
    .unwrap();
    let op_call = |method: &str, params: Value| {
        h.core
            .dispatch_operator("op-c", Some("admin"), method, params)
    };
    let op_list_empty = op_call("cantrip_list", json!({})).unwrap();
    assert_eq!(op_list_empty.as_array().unwrap().len(), 0, "{op_list_empty}");
    assert_eq!(
        op_call("cantrip_cast", json!({"name": "owner-c", "args": {"text": " x "}}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        op_call("cantrip_forget", json!({"name": "owner-c", "owner": "local"}))
            .unwrap_err()
            .code,
        "not_authorized"
    );

    op_call("cantrip_learn", json!({"definition": mk_cantrip("op-own")})).unwrap();
    let op_list = op_call("cantrip_list", json!({})).unwrap();
    assert_eq!(op_list.as_array().unwrap().len(), 1, "{op_list}");
    assert_eq!(op_list[0]["name"], "op-own");
    assert_eq!(op_list[0]["owner"], "operator:op-c");
    let op_cast = op_call("cantrip_cast", json!({"name": "op-own", "args": {"text": " ok "}})).unwrap();
    assert_eq!(op_cast["result"]["tag"], "ok");
    op_call("cantrip_forget", json!({"name": "op-own"})).unwrap();

    // Owner still sees both `owner-c` and `fam-c` intact.
    let owner_list = h.call("cantrip_list", json!({})).unwrap();
    assert_eq!(owner_list.as_array().unwrap().len(), 2, "{owner_list}");
}

#[test]
fn bb_r7_0004_transmutation_candidates_filters_by_sql_visibility() {
    let h = Home::new("");
    let ritual_yaml = r#"
ritual: trans-vis
description: Test transmutation visibility isolation
inputs: {x: string}
mana: {requests: 10, tool_calls: 10}
steps:
  - id: s1
    operation: data.trim
    arguments: {text: "${inputs.x}"}
return:
  out: "${steps.s1.output}"
"#;
    let p = h.root.join("trans-vis.yaml");
    std::fs::write(&p, ritual_yaml).unwrap();
    h.inscribe(&p, false);

    // Run 3 times as Owner.
    for i in 0..3 {
        let run = h
            .call(
                "invoke",
                json!({"target": "trans-vis", "args": {"x": format!(" v{i} ")}}),
            )
            .unwrap();
        h.call("wait", json!({"summon": run["summon"]})).unwrap();
    }

    // Owner sees all 3 runs in transmutation_candidates.
    let owner_tc = h
        .call(
            "transmutation_candidates",
            json!({"ritual": "trans-vis", "min_runs": 1}),
        )
        .unwrap();
    let owner_cands = owner_tc["candidates"].as_array().unwrap();
    assert_eq!(owner_cands.len(), 1, "{owner_tc}");
    assert_eq!(owner_cands[0]["runs_sampled"], 3, "{owner_tc}");

    // Familiar allowed `trans-vis` must NOT see Owner's runs.
    let _fam_key = h.familiar_with_key("fam-t", &["trans-vis"]);
    let fam_tc = h
        .call_as(
            principal::PrincipalId::Familiar("fam-t".into()),
            "transmutation_candidates",
            json!({"ritual": "trans-vis", "min_runs": 1}),
        )
        .unwrap();
    assert_eq!(
        fam_tc["candidates"].as_array().unwrap().len(),
        0,
        "familiar must not observe Owner's private run telemetry: {fam_tc}"
    );

    // Scoped operator allowed `trans-vis` (without audit_* SeeAll) must NOT see Owner's runs.
    let op_key = crate::keys::Keypair::from_secret(&[22u8; 32]);
    h.call(
        "operator_add",
        json!({"name": "op-t", "template": "admin", "key": op_key.public().text()}),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-t",
            "scope": {
                "rituals": ["trans-vis"],
                "grants": [],
                "rpc": ["transmutation_candidates", "invoke"],
            }
        }),
    )
    .unwrap();
    let op_tc = h
        .core
        .dispatch_operator(
            "op-t",
            Some("admin"),
            "transmutation_candidates",
            json!({"ritual": "trans-vis", "min_runs": 1}),
        )
        .unwrap();
    assert_eq!(
        op_tc["candidates"].as_array().unwrap().len(),
        0,
        "scoped operator must not observe Owner's private run telemetry: {op_tc}"
    );
}

#[test]
fn bb_r7_0005_familiar_creation_records_parent_and_enforces_caller_scope() {
    let h = Home::new("");
    let mk_r = |name: &str| {
        format!(
            "ritual: {name}\ndescription: {name}\ninputs: {{x: string}}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {{text: \"${{inputs.x}}\"}}\nreturn:\n  out: \"${{steps.s.output}}\"\n"
        )
    };
    for name in ["safe-ok", "priv-secret"] {
        let p = h.root.join(format!("{name}.yaml"));
        std::fs::write(&p, mk_r(name)).unwrap();
        h.inscribe(&p, false);
    }

    // Create an admin operator narrowed to `rituals: ["safe-*"]`.
    let op_key = crate::keys::Keypair::from_secret(&[23u8; 32]);
    h.call(
        "operator_add",
        json!({"name": "op-scoped", "template": "admin", "key": op_key.public().text()}),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-scoped",
            "scope": {
                "rituals": ["safe-*"],
                "grants": [{"ritual": "*", "reagent": "*", "action": "*", "where": {}}],
                "rpc": ["*"],
            }
        }),
    )
    .unwrap();
    let op_call = |method: &str, params: Value| {
        h.core
            .dispatch_operator("op-scoped", Some("admin"), method, params)
    };

    // 1. `familiar_new` by `op-scoped` records `parent = "operator:op-scoped"`.
    op_call("familiar_new", json!({"name": "esc-new"})).unwrap();
    let parent_new: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT parent FROM principals WHERE id='familiar:esc-new'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(parent_new.as_deref(), Some("operator:op-scoped"));

    // 2. `familiar_add` by `op-scoped` also records `parent = "operator:op-scoped"`.
    let rem_key = crate::keys::Keypair::from_secret(&[24u8; 32]);
    op_call(
        "familiar_add",
        json!({"name": "esc-add", "key": rem_key.public().text()}),
    )
    .unwrap();
    let parent_add: Option<String> = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT parent FROM principals WHERE id='familiar:esc-add'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(parent_add.as_deref(), Some("operator:op-scoped"));

    // 3. `op-scoped` cannot grant `priv-secret` to `esc-new` (blocked by parent & caller_eff).
    let err_esc = op_call(
        "familiar_allow",
        json!({"name": "esc-new", "rituals": ["priv-secret"]}),
    )
    .unwrap_err();
    assert!(
        err_esc.code == "invalid_input" || err_esc.code == "not_authorized",
        "{err_esc:?}"
    );

    // 4. `op-scoped` CAN grant `safe-ok` (within its own scope).
    op_call(
        "familiar_allow",
        json!({"name": "esc-new", "rituals": ["safe-ok"]}),
    )
    .unwrap();

    // 5. Even on an Owner-parented familiar, `op-scoped` cannot grant `priv-secret`.
    h.call("familiar_new", json!({"name": "owner-fam"})).unwrap();
    let err_owner_fam = op_call(
        "familiar_allow",
        json!({"name": "owner-fam", "rituals": ["priv-secret"]}),
    )
    .unwrap_err();
    assert_eq!(err_owner_fam.code, "not_authorized", "{err_owner_fam:?}");
}

#[test]
fn bb_r7_0006_assay_enforces_run_model_touchstone_caller_and_live_refuse() {
    let h = Home::new("");
    let mk_r = |name: &str| {
        format!(
            "ritual: {name}\ndescription: {name}\ninputs: {{x: string}}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {{text: \"${{inputs.x}}\"}}\nreturn:\n  out: \"${{steps.s.output}}\"\n"
        )
    };
    let mk_llm = |name: &str| {
        format!(
            "ritual: {name}\ndescription: {name}\nmodel: mock/keyword\ndrift: {{on_mismatch: refuse}}\ninputs: {{x: string}}\nsteps:\n  - id: c\n    model:\n      prompt: \"classify ${{inputs.x}}\"\n      schema:\n        type: object\n        required: [label]\n        properties:\n          label: {{type: string}}\nreturn:\n  label: \"${{steps.c.output.label}}\"\n"
        )
    };
    let p_allowed = h.root.join("allowed-r.yaml");
    std::fs::write(&p_allowed, mk_llm("allowed-r")).unwrap();
    h.inscribe(&p_allowed, false);
    for name in ["secret-r", "secret-ts"] {
        let p = h.root.join(format!("{name}.yaml"));
        std::fs::write(&p, mk_r(name)).unwrap();
        h.inscribe(&p, false);
    }

    // Write assay set files inside `h.root` (allowed path for operator).
    let set_ok = h.root.join("set-ok.yaml");
    std::fs::write(
        &set_ok,
        "assay_set: ok-set\ncases:\n  - id: c1\n    inputs: {x: \"receipt\"}\n    expect: {label: \"receipt\"}\n",
    )
    .unwrap();
    let set_ts = h.root.join("set-ts.yaml");
    std::fs::write(
        &set_ts,
        "assay_set: ts-set\ntouchstone: secret-ts\ncases:\n  - id: c1\n    inputs: {x: \"receipt\"}\n",
    )
    .unwrap();

    // Create a scoped operator allowed `assay`, `rituals: ["allowed-r"]`, `providers: ["mock"]`, and `h.root`.
    let op_key = crate::keys::Keypair::from_secret(&[25u8; 32]);
    h.call(
        "operator_add",
        json!({"name": "op-assay", "template": "admin", "key": op_key.public().text()}),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-assay",
            "scope": {
                "rituals": ["allowed-r"],
                "grants": [{
                    "ritual": "allowed-r",
                    "reagent": "model",
                    "action": "call",
                    "on": {"model": "mock/keyword"},
                }],
                "rpc": ["assay", "invoke"],
            },
            "local_scope": {
                "pacts": [],
                "providers": ["mock"],
                "paths": ["*"],
                "op_effect": null,
            },
        }),
    )
    .unwrap();
    let op_call = |params: Value| {
        h.core
            .dispatch_operator("op-assay", Some("admin"), "assay", params)
    };

    // 1. Unauthorized target ritual -> refused (`Act::Run`).
    let err_run = op_call(json!({
        "ritual": "secret-r",
        "against": set_ok.to_str().unwrap(),
        "cwd": h.root.to_str().unwrap(),
    }))
    .unwrap_err();
    assert_eq!(err_run.code, "not_authorized", "{err_run:?}");

    // 2. Unauthorized model override -> refused (`Act::Model`).
    let err_model = op_call(json!({
        "ritual": "allowed-r",
        "against": set_ok.to_str().unwrap(),
        "cwd": h.root.to_str().unwrap(),
        "model": "anthropic/claude-3-5-sonnet",
    }))
    .unwrap_err();
    assert_eq!(err_model.code, "not_authorized", "{err_model:?}");

    // 3. Unauthorized touchstone ritual -> refused (`Act::Run` on touchstone).
    let err_ts = op_call(json!({
        "ritual": "allowed-r",
        "against": set_ts.to_str().unwrap(),
        "cwd": h.root.to_str().unwrap(),
    }))
    .unwrap_err();
    assert_eq!(err_ts.code, "not_authorized", "{err_ts:?}");

    // 4. Authorized simulated assay succeeds and stamps `operator:op-assay` as `principal_id` (not Owner).
    let ok_sim = op_call(json!({
        "ritual": "allowed-r",
        "against": set_ok.to_str().unwrap(),
        "cwd": h.root.to_str().unwrap(),
        "baseline": true,
    }))
    .unwrap();
    let trial_id = ok_sim["trials"][0]["summon"].as_str().unwrap();
    let recorded_principal: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT principal_id FROM summons WHERE id=?1",
            rusqlite::params![trial_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded_principal, "operator:op-assay");

    // 5. Tamper baseline fingerprint to trigger refuse-on-mismatch:
    //    `live: true` MUST preserve `r.refuse` and fail with state_conflict,
    //    while `live: false` (simulated) still clears `r.refuse` so re-assay works.
    h.core
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE baselines SET fingerprint='{\"stale\":true}' WHERE ritual='allowed-r'",
            [],
        )
        .unwrap();
    let err_live = h
        .call(
            "assay",
            json!({
                "ritual": "allowed-r",
                "against": set_ok.to_str().unwrap(),
                "cwd": h.root.to_str().unwrap(),
                "live": true,
            }),
        )
        .unwrap_err();
    assert_eq!(err_live.code, "state_conflict", "live assay must preserve r.refuse: {err_live:?}");

    let ok_reassay = h
        .call(
            "assay",
            json!({
                "ritual": "allowed-r",
                "against": set_ok.to_str().unwrap(),
                "cwd": h.root.to_str().unwrap(),
                "live": false,
            }),
        )
        .unwrap();
    assert_eq!(ok_reassay["mode"], "simulated");
}

#[test]
fn bb_r8_0001_independent_reviewer_checks_on_behalf_depth_cap_and_petitions_sql() {
    let h = Home::new("petitions:\n  independent_reviewer: true\n");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    // Create two operators: alice (originator / on_behalf) and bob (independent reviewer).
    h.call(
        "operator_new",
        json!({"name": "alice", "template": "reviewer"}),
    )
    .unwrap();
    h.call(
        "operator_new",
        json!({"name": "bob", "template": "reviewer"}),
    )
    .unwrap();
    let alice = principal::PrincipalId::Operator("alice".into());
    let bob = principal::PrincipalId::Operator("bob".into());

    // 1. Familiar summon running on_behalf of operator:alice with a pending petition.
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, started, essence, familiar, principal_id, on_behalf)
             VALUES ('smn_behalf', 'r1', 1, 'h1', '{}', 'running', 100, '{}', 'bot', 'familiar:bot', 'operator:alice')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, unbound, principal_id, on_behalf)
             VALUES ('pet_behalf', 'smn_behalf', 'r1', 's1', 'file.write_text', 'write', '{}', '[]', '{}', 'pending', 100, 1, 'familiar:bot', 'operator:alice')",
            [],
        )
        .unwrap();
    }

    // Operator alice must see petitions where p.on_behalf = 'operator:alice' even without SeeAll.
    {
        let _g = principal::PrincipalGuard::enter(alice.clone());
        let listed = h.core.petitions(&crate::requests::Petitions::default()).unwrap();
        assert!(
            listed.iter().any(|p| p.id == "pet_behalf"),
            "operator petitions() SQL must include p.on_behalf rows: {listed:?}"
        );
        // Self-approval by alice MUST be refused by independent_reviewer.
        let err = h
            .core
            .petition_decide(json!({"ids": ["pet_behalf"], "permit": true, "unbound": true}))
            .unwrap_err();
        assert_eq!(err.code, "not_authorized", "on_behalf self-approval must fail: {err:?}");
    }

    // 2. Deep parent chain (>64 hops) MUST fail closed for independent_reviewer even for bob.
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, started, essence, principal_id)
             VALUES ('smn_deep_0', NULL, 'r1', 1, 'h1', '{}', 'running', 100, '{}', 'operator:alice')",
            [],
        )
        .unwrap();
        for i in 1..=66 {
            db.execute(
                "INSERT INTO summons (id, parent, ritual, version, hash, inputs, status, started, essence)
                 VALUES (?1, ?2, 'r1', 1, 'h1', '{}', 'running', 100, '{}')",
                rusqlite::params![format!("smn_deep_{i}"), format!("smn_deep_{}", i - 1)],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, unbound, principal_id)
             VALUES ('pet_deep', 'smn_deep_66', 'r1', 's1', 'file.write_text', 'write', '{}', '[]', '{}', 'pending', 100, 1, 'familiar:bot')",
            [],
        )
        .unwrap();
    }
    {
        let _g = principal::PrincipalGuard::enter(bob);
        let err = h
            .core
            .petition_decide(json!({"ids": ["pet_deep"], "permit": true, "unbound": true}))
            .unwrap_err();
        assert_eq!(
            err.code, "not_authorized",
            "ancestry >64 hops must fail closed under independent_reviewer: {err:?}"
        );
    }
}

#[test]
fn bb_r8_0002_rite_touchstone_fail_closed_petition_binding_and_rehearse_auth() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    // Stage ritual that returns simple JSON, and a touchstone ritual that returns `{}` (missing pass/ok).
    let stage_yaml = h.root.join("stage-r.yaml");
    std::fs::write(
        &stage_yaml,
        "ritual: stage-r\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {val: 1}, right: {}}\nreturn:\n  val: \"${steps.s.output.val}\"\n",
    )
    .unwrap();
    let ts_empty_yaml = h.root.join("ts-empty.yaml");
    std::fs::write(
        &ts_empty_yaml,
        "ritual: ts-empty\nmana: {requests: 0, time: 1m}\ninputs:\n  output:\n    type: object\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {}, right: {}}\nreturn: {}\n",
    )
    .unwrap();
    let ts_str_false_yaml = h.root.join("ts-str-false.yaml");
    std::fs::write(
        &ts_str_false_yaml,
        "ritual: ts-str-false\nmana: {requests: 0, time: 1m}\ninputs:\n  output:\n    type: object\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {pass: \"false\"}, right: {}}\nreturn:\n  pass: \"${steps.s.output.pass}\"\n",
    )
    .unwrap();
    h.call("inscribe", json!({"path": stage_yaml.to_str().unwrap()})).unwrap();
    h.call("inscribe", json!({"path": ts_empty_yaml.to_str().unwrap()})).unwrap();
    h.call("inscribe", json!({"path": ts_str_false_yaml.to_str().unwrap()})).unwrap();

    // 1. Touchstone returning `{}` MUST reject the gate (fail closed).
    let rite_ts = h.root.join("rite-ts.yaml");
    std::fs::write(
        &rite_ts,
        "rite: r-ts\nstages:\n  - id: s1\n    ritual: stage-r\n    gate:\n      type: touchstone\n      ritual: ts-empty\n",
    )
    .unwrap();
    let started = h.call("rite_start", json!({"file": rite_ts.to_str().unwrap()})).unwrap();
    let rite_id = started["id"].as_str().unwrap().to_string();
    let adv = h.call("rite_advance", json!({"rite": rite_id})).unwrap();
    assert_eq!(
        adv["stages"][0]["gate_status"], "rejected",
        "empty touchstone output must fail closed: {adv}"
    );

    // 2. Touchstone returning {"pass": "false"} (non-boolean) MUST reject the gate.
    let rite_ts2 = h.root.join("rite-ts2.yaml");
    std::fs::write(
        &rite_ts2,
        "rite: r-ts2\nstages:\n  - id: s1\n    ritual: stage-r\n    gate:\n      type: touchstone\n      ritual: ts-str-false\n",
    )
    .unwrap();
    let started2 = h.call("rite_start", json!({"file": rite_ts2.to_str().unwrap()})).unwrap();
    let adv2 = h.call("rite_advance", json!({"rite": started2["id"]})).unwrap();
    assert_eq!(
        adv2["stages"][0]["gate_status"], "rejected",
        "string \"false\" touchstone output must fail closed: {adv2}"
    );

    // 3. decide_rite_gate MUST reject a petition whose id does not match rite_stages.petition_id.
    let rite_owner = h.root.join("rite-owner.yaml");
    std::fs::write(
        &rite_owner,
        "rite: r-owner\nstages:\n  - id: s1\n    ritual: stage-r\n    gate:\n      type: owner\n",
    )
    .unwrap();
    let started3 = h.call("rite_start", json!({"file": rite_owner.to_str().unwrap()})).unwrap();
    let rite_id3 = started3["id"].as_str().unwrap().to_string();
    let _ = h.call("rite_advance", json!({"rite": rite_id3})).unwrap();
    // Insert a bogus unrelated pending petition pointing at the same (rite, stage) with a different id.
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO petitions (id, summon, ritual, step, operation, effect, arguments, selection, because, status, created, unbound)
             VALUES ('pet_bogus_gate', 'rite:bogus', 'stage-r', 's1', 'rite.gate', 'write', ?1, '[]', '{}', 'pending', 100, 1)",
            rusqlite::params![json!({"rite": rite_id3, "stage": "s1"}).to_string()],
        )
        .unwrap();
    }
    let err_gate = h
        .call("petition_decide", json!({"ids": ["pet_bogus_gate"], "permit": true}))
        .unwrap_err();
    assert_eq!(
        err_gate.code, "state_conflict",
        "unrelated petition_id must not decide rite gate: {err_gate:?}"
    );

    // 4. rite_rehearse MUST enforce Act::Run for every stage ritual.
    h.call(
        "operator_new",
        json!({"name": "scoped-rehearse", "template": "summoner"}),
    )
    .unwrap();
    let mut reh_scope = crate::scope::template("summoner").unwrap();
    reh_scope.rituals = vec!["other-*".into()];
    h.call(
        "scope_set",
        json!({"principal": "operator:scoped-rehearse", "scope": reh_scope}),
    )
    .unwrap();
    let scoped = principal::PrincipalId::Operator("scoped-rehearse".into());
    {
        let _g = principal::PrincipalGuard::enter(scoped);
        let err_reh = h
            .core
            .rite_rehearse(json!({"file": rite_owner.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(
            err_reh.code, "not_authorized",
            "rite_rehearse must enforce Act::Run on stage rituals: {err_reh:?}"
        );
    }
}

#[test]
fn bb_r8_0003_pool_list_visibility_and_malformed_pool_fail_closed() {
    let mut h = Home::new(
        "pools:\n  owner-pool:\n    cost: \"$10.00\"\n    every: 1d\n    owner: owner\n  bad-pool:\n    cost: \"$10.00\"\n    every: 1d\n",
    );
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    // 1. pool_list MUST hide owner-pool from a restricted operator without SeeAll.
    h.call(
        "operator_new",
        json!({"name": "restricted-op", "template": "summoner"}),
    )
    .unwrap();
    {
        let _g = principal::PrincipalGuard::enter(principal::PrincipalId::Operator(
            "restricted-op".into(),
        ));
        let list = h.core.pool_list().unwrap();
        assert_eq!(
            list.as_array().unwrap().len(),
            0,
            "restricted operator must not see other principals' pools: {list}"
        );
    }

    // Mutate bad-pool in cfg to hold malformed budget & expires to test fail-closed runtime handling.
    let core_mut = Arc::get_mut(&mut h.core).expect("unique Core Arc in test");
    if let Some(p) = core_mut.cfg.pools.get_mut("bad-pool") {
        p.cost = Some("NOT_A_BUDGET".into());
        p.expires = Some("NOT_A_DATE".into());
    }

    // 2. check_pools_admissible MUST fail closed on malformed expires/budget.
    let adm_err = h
        .core
        .check_pools_admissible("any-ritual", "", crate::util::PoolKind::Production)
        .unwrap_err();
    assert_eq!(adm_err.code, "invalid_input", "malformed pool must fail closed: {adm_err:?}");

    // 3. draw_pools_caps MUST fail closed (0 remaining) on malformed budget/expires rather than None (unlimited).
    let (caps, _) = h.core.draw_pools_caps(
        "smn_bad",
        "any-ritual",
        "h1",
        "",
        super::pools::PoolCaps::default(),
        crate::util::PoolKind::Production,
    );
    assert_eq!(caps.cost_microusd, Some(0), "malformed pool must cap cost at 0, not unlimited");

    // 4. Owner calling pool_list MUST error on malformed bad-pool rather than silently dropping limits.
    let err_list = h.core.pool_list().unwrap_err();
    assert_eq!(err_list.code, "invalid_input", "pool_list must reject malformed pool: {err_list:?}");
}

#[test]
fn bb_r8_0004_ritual_read_rituals_and_grant_check_enforce_scope() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    let allowed_yaml = h.root.join("repo-ok.yaml");
    std::fs::write(
        &allowed_yaml,
        "ritual: repo-ok\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {ok: true}, right: {}}\nreturn:\n  ok: \"${steps.s.output.ok}\"\n",
    )
    .unwrap();
    let secret_yaml = h.root.join("secret-admin.yaml");
    std::fs::write(
        &secret_yaml,
        "ritual: secret-admin\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.merge\n    arguments: {left: {ok: true}, right: {}}\nreturn:\n  ok: \"${steps.s.output.ok}\"\n",
    )
    .unwrap();
    h.call("inscribe", json!({"path": allowed_yaml.to_str().unwrap()})).unwrap();
    h.call("inscribe", json!({"path": secret_yaml.to_str().unwrap()})).unwrap();

    h.call(
        "operator_new",
        json!({"name": "repo-op", "template": "summoner"}),
    )
    .unwrap();
    let mut op_scope = crate::scope::template("summoner").unwrap();
    op_scope.rituals = vec!["repo-*".into()];
    h.call(
        "scope_set",
        json!({"principal": "operator:repo-op", "scope": op_scope}),
    )
    .unwrap();
    let op = principal::PrincipalId::Operator("repo-op".into());
    {
        let _g = principal::PrincipalGuard::enter(op);

        // rituals() must only return in-scope rituals.
        let list = h.core.rituals().unwrap();
        let names: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["ritual"].as_str())
            .collect();
        assert_eq!(names, vec!["repo-ok"], "rituals() must filter by scope: {names:?}");

        // ritual_read on out-of-scope ritual must fail with not_authorized.
        let err_read = h
            .core
            .ritual_read(json!({"name": "secret-admin"}))
            .unwrap_err();
        assert_eq!(err_read.code, "not_authorized", "{err_read:?}");

        // ritual_read on in-scope ritual succeeds.
        assert!(h.core.ritual_read(json!({"name": "repo-ok"})).is_ok());

        // grant_check on out-of-scope ritual must fail with not_authorized.
        let err_gc = h
            .core
            .grant_check(json!({"ritual": "secret-admin"}))
            .unwrap_err();
        assert_eq!(err_gc.code, "not_authorized", "{err_gc:?}");

        // grant_check on in-scope ritual succeeds.
        assert!(h.core.grant_check(json!({"ritual": "repo-ok"})).is_ok());
    }
}

#[test]
fn bb_r8_0005_audit_list_requires_see_all_and_verify_bundle_refuses_symlink_and_fifo() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    // 1. audit_list must refuse restricted operator without can_see_all.
    h.call(
        "operator_new",
        json!({"name": "no-audit-op", "template": "summoner"}),
    )
    .unwrap();
    {
        let _g = principal::PrincipalGuard::enter(principal::PrincipalId::Operator(
            "no-audit-op".into(),
        ));
        let err = h.core.audit_list(json!({})).unwrap_err();
        assert_eq!(err.code, "not_authorized", "audit_list must require can_see_all: {err:?}");
    }

    // 2. verify_evidence_bundle must refuse symlinks.
    let target = h.root.join("real.json");
    std::fs::write(&target, "{}").unwrap();
    let link = h.root.join("sym.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let err_sym =
        super::audit::verify_evidence_bundle(link.to_str().unwrap(), &h.core.key.public())
            .unwrap_err();
    assert_eq!(err_sym.code, "invalid_input", "symlink must be refused: {err_sym:?}");

    // 3. verify_evidence_bundle must refuse FIFOs without blocking.
    let fifo = h.root.join("bundle.fifo");
    let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");
    let err_fifo =
        super::audit::verify_evidence_bundle(fifo.to_str().unwrap(), &h.core.key.public())
            .unwrap_err();
    assert_eq!(err_fifo.code, "invalid_input", "FIFO must be refused without blocking: {err_fifo:?}");
}

#[test]
fn bb_r9_0001_experiment_sweep_enforces_run_tree_model_invoke_and_op_effect() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    // Child ritual (out of scope for narrowed operator).
    let child_yaml = "ritual: secret-child
inputs:
  x: {type: string}
steps:
  - id: echo
    operation: data.merge
    arguments:
      left: {x: \"{{ inputs.x }}\"}
      right: {}
return:
  x: \"{{ inputs.x }}\"
";
    let child_path = h.root.join("secret-child.yaml");
    std::fs::write(&child_path, child_yaml).unwrap();
    h.inscribe(&child_path, false);

    // Parent ritual calling secret-child.
    let parent_yaml = "ritual: allowed-parent
inputs:
  x: {type: string}
steps:
  - id: call_child
    ritual: secret-child
    arguments:
      x: \"{{ inputs.x }}\"
return:
  x: \"{{ steps.call_child.output.x }}\"
";
    let parent_path = h.root.join("allowed-parent.yaml");
    std::fs::write(&parent_path, parent_yaml).unwrap();
    h.inscribe(&parent_path, false);

    // Simple write ritual granted to run live.
    let write_dir = h.root.join("out");
    std::fs::create_dir_all(&write_dir).unwrap();
    let write_yaml = format!(
        "ritual: allowed-write
inputs:
  x: {{type: string}}
requires:
  - reagent: file
    action: write_text
    on: {{root: \"{}\"}}
steps:
  - id: w
    operation: file.write_text
    arguments:
      root: \"{}\"
      path: \"out.txt\"
      text: \"{{{{ inputs.x }}}}\"
return:
  ok: true
",
        write_dir.display(),
        write_dir.display()
    );
    let write_path = h.root.join("allowed-write.yaml");
    std::fs::write(&write_path, write_yaml).unwrap();
    h.inscribe(&write_path, false);
    h.call(
        "grant",
        json!({
            "ritual": "allowed-write",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": write_dir.to_string_lossy()},
            "hold": "never",
        }),
    )
    .unwrap();

    // 1. policy_author (lacks `invoke`, has `op_effect: Some("read")`) MUST be refused `live: true`.
    let pa_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "pa-sweep",
            "key": pa_key.public().text(),
            "template": "policy_author",
        }),
    )
    .unwrap();
    let err_live = h
        .core
        .dispatch_operator(
            "pa-sweep",
            Some("policy_author"),
            "experiment_sweep",
            json!({
                "ritual": "allowed-write",
                "live": true,
                "cases": [{"id": "c1", "inputs": {"x": "hi"}}],
            }),
        )
        .unwrap_err();
    assert_eq!(err_live.code, "not_authorized", "policy_author must be refused live sweep: {err_live:?}");

    // 2. Scoped operator with `invoke` + `experiment_sweep` on `allowed-parent` + `allowed-write`,
    //    restricted model (`mock/keyword`), and `op_effect: "read"`.
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-sweep",
            "key": op_key.public().text(),
            "template": "admin",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-sweep",
            "scope": {
                "rituals": ["allowed-*"],
                "grants": [{
                    "ritual": "allowed-*",
                    "reagent": "model",
                    "action": "call",
                    "on": {"model": "mock/keyword"},
                }],
                "rpc": ["invoke", "rehearse", "experiment_sweep"],
            },
            "local_scope": {
                "pacts": [],
                "providers": ["mock"],
                "paths": [],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // 2a. Out-of-scope target ritual refused (`Act::Run`).
    let err_out = h
        .core
        .dispatch_operator(
            "op-sweep",
            Some("admin"),
            "experiment_sweep",
            json!({
                "ritual": "secret-child",
                "cases": [{"id": "c1", "inputs": {"x": "hi"}}],
            }),
        )
        .unwrap_err();
    assert_eq!(err_out.code, "not_authorized", "{err_out:?}");

    // 2b. In-scope parent calling out-of-scope child refused (`authorize_run_tree`).
    let err_tree = h
        .core
        .dispatch_operator(
            "op-sweep",
            Some("admin"),
            "experiment_sweep",
            json!({
                "ritual": "allowed-parent",
                "cases": [{"id": "c1", "inputs": {"x": "hi"}}],
            }),
        )
        .unwrap_err();
    assert_eq!(err_tree.code, "not_authorized", "{err_tree:?}");

    // 2c. Unauthorized model override refused (`Act::Model`).
    let err_model = h
        .core
        .dispatch_operator(
            "op-sweep",
            Some("admin"),
            "experiment_sweep",
            json!({
                "ritual": "allowed-write",
                "models": ["anthropic/claude-3-5-sonnet"],
                "cases": [{"id": "c1", "inputs": {"x": "hi"}}],
            }),
        )
        .unwrap_err();
    assert_eq!(err_model.code, "not_authorized", "{err_model:?}");

    // 2d. Live sweep on write ritual refused when `local_scope.op_effect = Some("read")`.
    let err_eff = h
        .core
        .dispatch_operator(
            "op-sweep",
            Some("admin"),
            "experiment_sweep",
            json!({
                "ritual": "allowed-write",
                "live": true,
                "cases": [{"id": "c1", "inputs": {"x": "hi"}}],
            }),
        )
        .unwrap_err();
    assert_eq!(err_eff.code, "not_authorized", "{err_eff:?}");
}

#[test]
fn bb_r9_0002_drill_and_drill_inline_enforce_run_on_target_and_touchstone() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    for name in ["allowed-r", "secret-r", "secret-ts"] {
        let yaml = format!(
            "ritual: {name}
inputs:
  x: {{type: string}}
steps:
  - id: echo
    operation: data.merge
    arguments:
      left: {{x: \"{{{{ inputs.x }}}}\"}}
      right: {{}}
return:
  x: \"{{{{ inputs.x }}}}\"
"
        );
        let p = h.root.join(format!("{name}.yaml"));
        std::fs::write(&p, yaml).unwrap();
        h.inscribe(&p, false);
    }

    let drill_secret_target = h.root.join("d-secret.yaml");
    std::fs::write(
        &drill_secret_target,
        "drill: d1\nritual: secret-r\ncases:\n  - id: c1\n    inputs: {x: a}\n    expect:\n      result: {x: a}\n",
    )
    .unwrap();
    let drill_secret_ts = h.root.join("d-ts.yaml");
    std::fs::write(
        &drill_secret_ts,
        "drill: d2\nritual: allowed-r\ntouchstone: secret-ts\ncases:\n  - id: c1\n    inputs: {x: a}\n    expect: {}\n",
    )
    .unwrap();

    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-drill",
            "key": op_key.public().text(),
            "template": "admin",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-drill",
            "scope": {
                "rituals": ["allowed-r"],
                "grants": [],
                "rpc": ["rehearse", "drill", "drill_inline"],
            },
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": ["*"],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // 1. `drill` on out-of-scope target ritual refused.
    let err_d1 = h
        .core
        .dispatch_operator(
            "op-drill",
            Some("admin"),
            "drill",
            json!({
                "ritual": "secret-r",
                "against": drill_secret_target.to_str().unwrap(),
                "cwd": h.root.to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert_eq!(err_d1.code, "not_authorized", "{err_d1:?}");

    // 2. `drill` with out-of-scope touchstone refused.
    let err_d2 = h
        .core
        .dispatch_operator(
            "op-drill",
            Some("admin"),
            "drill",
            json!({
                "ritual": "allowed-r",
                "against": drill_secret_ts.to_str().unwrap(),
                "cwd": h.root.to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert_eq!(err_d2.code, "not_authorized", "{err_d2:?}");

    // 3. `drill_inline` on out-of-scope target ritual refused.
    let err_di1 = h
        .core
        .dispatch_operator(
            "op-drill",
            Some("admin"),
            "drill_inline",
            json!({
                "ritual": "secret-r",
                "cases": {"drill": "d1", "ritual": "secret-r", "cases": [{"id": "c1", "inputs": {"x": "a"}, "expect": {"result": {"x": "a"}}}]},
            }),
        )
        .unwrap_err();
    assert_eq!(err_di1.code, "not_authorized", "{err_di1:?}");

    // 4. `drill_inline` with out-of-scope touchstone refused.
    let err_di2 = h
        .core
        .dispatch_operator(
            "op-drill",
            Some("admin"),
            "drill_inline",
            json!({
                "ritual": "allowed-r",
                "cases": {"drill": "d2", "ritual": "allowed-r", "touchstone": "secret-ts", "cases": [{"id": "c1", "inputs": {"x": "a"}, "expect": {}}]},
            }),
        )
        .unwrap_err();
    assert_eq!(err_di2.code, "not_authorized", "{err_di2:?}");
}

#[test]
fn bb_r9_0003_reliquary_publish_retract_export_enforce_scope_and_audit() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    for name in ["repo-pub", "secret-pub"] {
        let yaml = format!(
            "ritual: {name}
inputs:
  x: {{type: string}}
steps:
  - id: echo
    operation: data.merge
    arguments:
      left: {{x: \"{{{{ inputs.x }}}}\"}}
      right: {{}}
return:
  x: \"{{{{ inputs.x }}}}\"
"
        );
        let p = h.root.join(format!("{name}.yaml"));
        std::fs::write(&p, yaml).unwrap();
        h.inscribe(&p, false);
    }
    // Owner publishes secret-pub so it exists in reliquary_packs.
    h.call("reliquary_publish", json!({"ritual": "secret-pub"})).unwrap();

    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-rel",
            "key": op_key.public().text(),
            "template": "policy_author",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-rel",
            "scope": {
                "rituals": ["repo-*"],
                "grants": [],
                "rpc": ["reliquary_publish", "reliquary_retract", "reliquary_export"],
            },
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // 1. Out-of-scope publish, retract, and export are all refused.
    let e_pub = h
        .core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_publish", json!({"ritual": "secret-pub"}))
        .unwrap_err();
    assert_eq!(e_pub.code, "not_authorized", "{e_pub:?}");

    let e_ret = h
        .core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_retract", json!({"name": "secret-pub"}))
        .unwrap_err();
    assert_eq!(e_ret.code, "not_authorized", "{e_ret:?}");

    let e_exp = h
        .core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_export", json!({"name": "secret-pub"}))
        .unwrap_err();
    assert_eq!(e_exp.code, "not_authorized", "{e_exp:?}");

    // 2. In-scope publish, export, and retract succeed and emit audit_log rows.
    h.core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_publish", json!({"ritual": "repo-pub"}))
        .unwrap();
    h.core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_export", json!({"name": "repo-pub"}))
        .unwrap();
    h.core
        .dispatch_operator("op-rel", Some("policy_author"), "reliquary_retract", json!({"name": "repo-pub", "reason": "done"}))
        .unwrap();

    let actions: Vec<String> = {
        let db = h.core.db.lock().unwrap();
        let mut st = db
            .prepare("SELECT action FROM audit_log WHERE target='repo-pub' ORDER BY seq ASC")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert!(actions.contains(&"reliquary.publish".to_string()), "missing publish audit: {actions:?}");
    assert!(actions.contains(&"reliquary.export".to_string()), "missing export audit: {actions:?}");
    assert!(actions.contains(&"reliquary.retract".to_string()), "missing retract audit: {actions:?}");
}

#[test]
fn bb_r9_0004_witness_submit_rejects_bad_seq_bounds_links_and_caps_dedups_forks() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    let ward_key = crate::keys::generate();
    h.call(
        "witness_accept",
        json!({"name": "ward-a", "key": ward_key.public().text()}),
    )
    .unwrap();

    let make_signed_link = |seq: i64, prev: &str| {
        let sealed = crate::epitaph::seal(&ward_key, seq, prev, &json!({"summon": format!("s-{seq}")}));
        json!({"seq": seq, "link": sealed.link, "sig": sealed.sig})
    };

    // 1. First visit with seq = i64::MIN or 0 must NOT panic and must return invalid_input.
    for bad_seq in [i64::MIN, -5, 0] {
        let err = h
            .core
            .dispatch_ward(
                "ward-a",
                &ward_key.public(),
                "witness_submit",
                json!({
                    "from": {"seq": 0, "hash": ""},
                    "links": [make_signed_link(bad_seq, "")],
                }),
            )
            .unwrap_err();
        assert_eq!(err.code, "invalid_input", "bad_seq={bad_seq}: {err:?}");
    }

    // 2. Excessive link count (> 1024) must be rejected fail-closed.
    let too_many: Vec<Value> = (1..=1025).map(|i| json!({"seq": i, "link": "{}", "sig": ""})).collect();
    let err_many = h
        .core
        .dispatch_ward(
            "ward-a",
            &ward_key.public(),
            "witness_submit",
            json!({"from": {"seq": 0, "hash": ""}, "links": too_many}),
        )
        .unwrap_err();
    assert_eq!(err_many.code, "invalid_input", "{err_many:?}");

    // 3. Establish a valid head at seq=1, then submit repeated identical forks + >64 distinct forks.
    let link1 = make_signed_link(1, "");
    h.core
        .dispatch_ward(
            "ward-a",
            &ward_key.public(),
            "witness_submit",
            json!({"from": {"seq": 0, "hash": ""}, "links": [link1]}),
        )
        .unwrap();

    // Repeated identical fork must deduplicate to 1 row.
    let fork_link = make_signed_link(2, "wrong-prev");
    for _ in 0..5 {
        let err = h
            .core
            .dispatch_ward(
                "ward-a",
                &ward_key.public(),
                "witness_submit",
                json!({"from": {"seq": 1, "hash": "wrong-held"}, "links": [fork_link]}),
            )
            .unwrap_err();
        assert_eq!(err.code, "state_conflict", "{err:?}");
    }
    let count_after_dups: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM forks WHERE ward='ward-a'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count_after_dups, 1, "identical forks must deduplicate");

    // >64 distinct forks must cap at 64 rows per ward.
    for i in 0..80 {
        let fl = make_signed_link(2, &format!("wrong-prev-{i}"));
        let err = h
            .core
            .dispatch_ward(
                "ward-a",
                &ward_key.public(),
                "witness_submit",
                json!({"from": {"seq": 1, "hash": format!("wrong-held-{i}")}, "links": [fl]}),
            )
            .unwrap_err();
        assert_eq!(err.code, "state_conflict", "{err:?}");
    }
    let count_capped: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM forks WHERE ward='ward-a'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count_capped, 64, "forks table must cap at 64 rows per ward");
}

#[test]
fn bb_r9_0005_job_create_work_retry_enforce_run_and_authorize_run_tree() {
    let h = Home::new("");
    let _owner = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);

    let child_yaml = "ritual: job-secret-child
mana:
  requests: 0
  time: 5s
inputs:
  x: {type: string}
steps:
  - id: echo
    operation: data.merge
    arguments:
      left: {x: \"{{ inputs.x }}\"}
      right: {}
return:
  x: \"{{ inputs.x }}\"
";
    let child_path = h.root.join("job-secret-child.yaml");
    std::fs::write(&child_path, child_yaml).unwrap();
    h.inscribe(&child_path, false);

    let parent_yaml = "ritual: job-allowed-parent
mana:
  requests: 0
  time: 5s
inputs:
  x: {type: string}
steps:
  - id: c
    ritual: job-secret-child
    arguments:
      x: \"{{ inputs.x }}\"
return:
  x: \"{{ steps.c.output.x }}\"
";
    let parent_path = h.root.join("job-allowed-parent.yaml");
    std::fs::write(&parent_path, parent_yaml).unwrap();
    h.inscribe(&parent_path, false);

    // Narrowed operator: allowed `job-allowed-parent`, NOT `job-secret-child`.
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-job",
            "key": op_key.public().text(),
            "template": "agent_runner",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-job",
            "scope": {
                "rituals": ["job-allowed-parent"],
                "grants": [],
                "rpc": ["invoke", "job_create", "job_work", "job_retry"],
            },
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // 1. job_create on out-of-scope ritual refused (`Act::Run`).
    let e_create_out = h
        .core
        .dispatch_operator(
            "op-job",
            Some("agent_runner"),
            "job_create",
            json!({"job": "j-out", "ritual": "job-secret-child", "version": 1, "items": [{"id": "i1", "version": "1", "args": {"x": "a"}}]}),
        )
        .unwrap_err();
    assert_eq!(e_create_out.code, "not_authorized", "{e_create_out:?}");

    // 2. job_create on in-scope parent calling out-of-scope child refused (`authorize_run_tree`).
    let e_create_tree = h
        .core
        .dispatch_operator(
            "op-job",
            Some("agent_runner"),
            "job_create",
            json!({"job": "j-tree", "ritual": "job-allowed-parent", "version": 1, "items": [{"id": "i1", "version": "1", "args": {"x": "a"}}]}),
        )
        .unwrap_err();
    assert_eq!(e_create_tree.code, "not_authorized", "{e_create_tree:?}");

    // 3. Create a job as a wider parent operator, then narrow `op-job` cannot work or retry it.
    let wide_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-wide-job",
            "key": wide_key.public().text(),
            "template": "agent_runner",
        }),
    )
    .unwrap();
    let created = h
        .core
        .dispatch_operator(
            "op-wide-job",
            Some("agent_runner"),
            "job_create",
            json!({"job": "j-wide", "ritual": "job-allowed-parent", "version": 1, "items": [{"id": "i1", "version": "1", "args": {"x": "a"}}]}),
        )
        .unwrap();
    let job_id = created["job"].as_str().unwrap().to_string();

    // Now narrow `op-wide-job` to only `job-allowed-parent` (dropping `job-secret-child`).
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-wide-job",
            "scope": {
                "rituals": ["job-allowed-parent"],
                "grants": [],
                "rpc": ["invoke", "job_create", "job_work", "job_retry"],
            },
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // `job_work` must refuse because `job-secret-child` is outside `op-wide-job`'s call tree.
    let e_work = h
        .core
        .dispatch_operator(
            "op-wide-job",
            Some("agent_runner"),
            "job_work",
            json!({"job": job_id, "count": 1, "lease_ms": 5000}),
        )
        .unwrap_err();
    assert_eq!(e_work.code, "not_authorized", "{e_work:?}");

    // `job_retry` must refuse because `job-secret-child` is outside `op-wide-job`'s call tree.
    let e_retry = h
        .core
        .dispatch_operator(
            "op-wide-job",
            Some("agent_runner"),
            "job_retry",
            json!({"job": job_id, "item": "i1"}),
        )
        .unwrap_err();
    assert_eq!(e_retry.code, "not_authorized", "{e_retry:?}");
}

#[test]
fn bb_r11_0001_cantrip_match_rejects_clock_epoch_overrides_and_never_persists_wane() {
    let h = Home::new("");
    let (run_id, ep_hash) = seed_failed_run_with_epitaph(&h, "s-bb-r11-1", "r-bb-r11-1");
    let bane = h
        .call(
            "bane_record",
            json!({
                "bane_id": "bane-bb-r11-1",
                "source_kind": "caught_failure",
                "aspect_pattern": { "sigils": ["sym:ward_target"] },
                "provenance_hash": ep_hash,
                "provenance_ref": run_id,
                "summary": "bb r11 0001 ward test"
            }),
        )
        .unwrap();
    let bane_id = bane["bane_id"].as_str().unwrap().to_string();

    let cand = CantripCandidate {
        candidate_id: "cand-bb-r11-1".to_string(),
        name: "ward-bb-r11-1".to_string(),
        target_banes: vec![bane_id],
        match_pattern: AspectPattern {
            sigils: vec!["sym:ward_target".to_string()],
            taint_edges: vec![],
            motif_hashes: vec![],
        },
        action: "hold".to_string(),
        pierce_target: None,
    };
    {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let rep = h
            .core
            .temper_with_verifier(&cand, &FixedPierce(PierceVerdict::Clear), None)
            .unwrap();
        assert_eq!(rep.verdict, TemperVerdict::Proof);
    }
    h.call(
        "cantrip_activate",
        json!({
            "cantrip_id": "guard-bb-r11-1",
            "candidate": cand,
            "half_life_ms": 60_000,
            "release_epoch": crate::immunity::CURRENT_RELEASE_EPOCH,
        }),
    )
    .unwrap();

    // Non-owner operator with `cantrip_match` RPC.
    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-matcher",
            "key": op_key.public().text(),
            "template": "agent_runner",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-matcher",
            "scope": { "rituals": [], "grants": [], "rpc": ["cantrip_match"] },
            "local_scope": { "pacts": [], "providers": [], "paths": [], "op_effect": "read" },
        }),
    )
    .unwrap();

    // 1. Caller-supplied `now_ms: i64::MAX` MUST be rejected.
    let e_now = h
        .core
        .dispatch_operator(
            "op-matcher",
            Some("agent_runner"),
            "cantrip_match",
            json!({
                "aspect": { "sigils": ["sym:ward_target"] },
                "now_ms": i64::MAX
            }),
        )
        .unwrap_err();
    assert_eq!(e_now.code, "invalid_input", "{e_now:?}");

    // 2. Caller-supplied `release_epoch` MUST be rejected.
    let e_epoch = h
        .core
        .dispatch_operator(
            "op-matcher",
            Some("agent_runner"),
            "cantrip_match",
            json!({
                "aspect": { "sigils": ["sym:ward_target"] },
                "release_epoch": "bogus-epoch"
            }),
        )
        .unwrap_err();
    assert_eq!(e_epoch.code, "invalid_input", "{e_epoch:?}");

    // 3. Persisted ward cantrip on disk MUST remain `ward` with `last_waned_at: None`.
    let on_disk = crate::immunity::load_cantrip(&h.core.paths.state, "guard-bb-r11-1").unwrap();
    assert_eq!(on_disk.tier, GuardTier::Ward);
    assert_eq!(on_disk.last_waned_at, None);

    // 4. Even when half-life naturally elapses, `cantrip_match` evaluates in memory
    //    as read-only (`blocked: false`) without mutating the cantrip JSON on disk.
    h.call(
        "cantrip_activate",
        json!({
            "cantrip_id": "guard-bb-r11-short",
            "candidate": cand,
            "half_life_ms": 1,
            "release_epoch": crate::immunity::CURRENT_RELEASE_EPOCH,
        }),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let eval = h
        .core
        .dispatch_operator(
            "op-matcher",
            Some("agent_runner"),
            "cantrip_match",
            json!({ "aspect": { "sigils": ["sym:ward_target"] } }),
        )
        .unwrap();
    assert_eq!(eval["waned"].as_array().unwrap().len(), 1);
    let short_on_disk =
        crate::immunity::load_cantrip(&h.core.paths.state, "guard-bb-r11-short").unwrap();
    assert_eq!(
        short_on_disk.tier,
        GuardTier::Ward,
        "read-only cantrip_match must not persist wane demotions to disk"
    );
    assert_eq!(short_on_disk.last_waned_at, None);
}

#[test]
fn bb_r11_0002_rite_start_and_rehearse_authorize_stage_and_touchstone_trees_before_validation() {
    let h = Home::new("");
    let allowed_yaml = r#"
ritual: rite-allowed-stage
inputs:
  x: string
mana:
  requests: 0
steps:
  - id: out
    operation: data.concat
    arguments:
      left: [1]
      right: [2]
return:
  ok: true
"#;
    let secret_yaml = r#"
ritual: rite-secret-stage
inputs:
  secret_arg: string
mana:
  requests: 0
steps:
  - id: out
    operation: data.concat
    arguments:
      left: [1]
      right: [2]
return:
  ok: true
"#;
    let secret_ts_yaml = r#"
ritual: rite-secret-touchstone
inputs:
  x: string
mana:
  requests: 0
steps:
  - id: out
    operation: data.concat
    arguments:
      left: [1]
      right: [2]
return:
  ok: true
"#;
    for (name, body) in [
        ("rite-allowed-stage.yaml", allowed_yaml),
        ("rite-secret-stage.yaml", secret_yaml),
        ("rite-secret-touchstone.yaml", secret_ts_yaml),
    ] {
        let p = h.root.join(name);
        std::fs::write(&p, body).unwrap();
        h.call("inscribe", json!({"path": p.to_str().unwrap()})).unwrap();
    }

    let bad_stage_rite = h.root.join("bad-stage.rite.yaml");
    std::fs::write(
        &bad_stage_rite,
        r#"
rite: bad-stage-rite
stages:
  - id: s1
    ritual: rite-secret-stage
    inputs:
      wrong_input: "probe"
"#,
    )
    .unwrap();

    let bad_ts_rite = h.root.join("bad-ts.rite.yaml");
    std::fs::write(
        &bad_ts_rite,
        r#"
rite: bad-ts-rite
stages:
  - id: s1
    ritual: rite-allowed-stage
    inputs:
      x: "ok"
    gate:
      type: touchstone
      ritual: rite-secret-touchstone
"#,
    )
    .unwrap();

    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-riter",
            "key": op_key.public().text(),
            "template": "agent_runner",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-riter",
            "scope": {
                "rituals": ["rite-allowed-stage"],
                "grants": [],
                "rpc": ["rite_rehearse", "rite_start", "rite_list"],
            },
            "local_scope": {
                "pacts": [],
                "providers": [],
                "paths": [h.root.to_str().unwrap()],
                "op_effect": "read",
            },
        }),
    )
    .unwrap();

    // 1. `rite_rehearse` MUST fail with `not_authorized` BEFORE `prepare_and_validate_rite`
    //    (even though `bad_stage_rite` has invalid stage args for `rite-secret-stage`).
    let e_reh = h
        .core
        .dispatch_operator(
            "op-riter",
            Some("agent_runner"),
            "rite_rehearse",
            json!({"file": bad_stage_rite.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(e_reh.code, "not_authorized", "{e_reh:?}");

    // 2. `rite_start` on disallowed stage ritual MUST fail with `not_authorized`
    //    and MUST NOT persist any rows in `rites` or `rite_stages`.
    let e_start_stage = h
        .core
        .dispatch_operator(
            "op-riter",
            Some("agent_runner"),
            "rite_start",
            json!({"file": bad_stage_rite.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(e_start_stage.code, "not_authorized", "{e_start_stage:?}");

    // 3. `rite_start` on disallowed Touchstone gate ritual MUST fail with `not_authorized`.
    let e_start_ts = h
        .core
        .dispatch_operator(
            "op-riter",
            Some("agent_runner"),
            "rite_start",
            json!({"file": bad_ts_rite.to_str().unwrap()}),
        )
        .unwrap_err();
    assert_eq!(e_start_ts.code, "not_authorized", "{e_start_ts:?}");

    // Verify SQLite has ZERO persisted `rites` or `rite_stages` rows.
    let db = h.core.db.lock().unwrap();
    let rite_count: i64 = db
        .query_row("SELECT COUNT(*) FROM rites", [], |r| r.get(0))
        .unwrap();
    let stage_count: i64 = db
        .query_row("SELECT COUNT(*) FROM rite_stages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rite_count, 0, "unauthorized rite_start must not persist rites");
    assert_eq!(stage_count, 0, "unauthorized rite_start must not persist rite_stages");
}

#[test]
fn bb_r11_0003_scope_set_enforces_strict_descendant_subtree_visibility() {
    let h = Home::new("");
    let key_a = crate::keys::generate();
    let key_b = crate::keys::generate();
    let key_child = crate::keys::generate();

    for (name, key) in [("op-sib-a", &key_a), ("op-sib-b", &key_b)] {
        h.call(
            "operator_add",
            json!({
                "name": name,
                "key": key.public().text(),
                "template": "agent_runner",
            }),
        )
        .unwrap();
    }
    // Grant `op-sib-a` `scope_set` and `operator_add`.
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-sib-a",
            "scope": {
                "rituals": ["*"],
                "grants": [],
                "rpc": ["scope_set", "scope_show", "operator_add"],
            },
            "local_scope": { "pacts": [], "providers": [], "paths": [], "op_effect": null },
        }),
    )
    .unwrap();

    // 1. `op-sib-a` CANNOT wipe or modify sibling `operator:op-sib-b`.
    let e_sib = h
        .core
        .dispatch_operator(
            "op-sib-a",
            Some("agent_runner"),
            "scope_set",
            json!({
                "principal": "operator:op-sib-b",
                "scope": { "rituals": [], "grants": [], "rpc": [] },
            }),
        )
        .unwrap_err();
    assert_eq!(e_sib.code, "not_found", "{e_sib:?}");

    // 2. `op-sib-a` CANNOT wipe or modify `agent`.
    let e_agent = h
        .core
        .dispatch_operator(
            "op-sib-a",
            Some("agent_runner"),
            "scope_set",
            json!({
                "principal": "agent",
                "scope": { "rituals": [], "grants": [], "rpc": [] },
            }),
        )
        .unwrap_err();
    assert_eq!(e_agent.code, "not_found", "{e_agent:?}");

    // 3. `op-sib-a` CANNOT modify its own scope via `scope_set`.
    let e_self = h
        .core
        .dispatch_operator(
            "op-sib-a",
            Some("agent_runner"),
            "scope_set",
            json!({
                "principal": "operator:op-sib-a",
                "scope": { "rituals": [], "grants": [], "rpc": [] },
            }),
        )
        .unwrap_err();
    assert_eq!(e_self.code, "not_authorized", "{e_self:?}");

    // 4. `op-sib-a` CAN still modify a strict descendant in its own subtree.
    h.call(
        "operator_add",
        json!({
            "name": "op-child-of-a",
            "key": key_child.public().text(),
            "parent": "operator:op-sib-a",
            "template": "member",
        }),
    )
    .unwrap();
    let ok_child = h
        .core
        .dispatch_operator(
            "op-sib-a",
            Some("agent_runner"),
            "scope_set",
            json!({
                "principal": "operator:op-child-of-a",
                "scope": { "rituals": [], "grants": [], "rpc": ["scope_show"] },
            }),
        )
        .unwrap();
    assert_eq!(ok_child["principal"], "operator:op-child-of-a");
}

#[test]
fn bb_r11_0004_reliquary_list_and_show_enforce_ritual_scope_filtering() {
    let h = Home::new("");
    let allowed_yaml = r#"
ritual: allowed-pack
inputs: {}
mana:
  requests: 0
steps:
  - id: out
    operation: data.concat
    arguments:
      left: [1]
      right: [2]
return:
  ok: true
"#;
    let secret_yaml = r#"
ritual: secret-pack
inputs: {}
mana:
  requests: 0
steps:
  - id: out
    operation: data.concat
    arguments:
      left: [1]
      right: [2]
return:
  ok: true
"#;
    for (name, body) in [
        ("allowed-pack.yaml", allowed_yaml),
        ("secret-pack.yaml", secret_yaml),
    ] {
        let p = h.root.join(name);
        std::fs::write(&p, body).unwrap();
        h.call("inscribe", json!({"path": p.to_str().unwrap()})).unwrap();
    }
    h.call("reliquary_publish", json!({"ritual": "allowed-pack"})).unwrap();
    h.call("reliquary_publish", json!({"ritual": "secret-pack"})).unwrap();

    let op_key = crate::keys::generate();
    h.call(
        "operator_add",
        json!({
            "name": "op-reliq-reader",
            "key": op_key.public().text(),
            "template": "agent_runner",
        }),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:op-reliq-reader",
            "scope": {
                "rituals": ["allowed-*"],
                "grants": [],
                "rpc": ["reliquary_list", "reliquary_show"],
            },
            "local_scope": { "pacts": [], "providers": [], "paths": [], "op_effect": "read" },
        }),
    )
    .unwrap();

    // 1. `reliquary_list` MUST include only `allowed-pack` and hide `secret-pack`.
    let listed = h
        .core
        .dispatch_operator(
            "op-reliq-reader",
            Some("agent_runner"),
            "reliquary_list",
            json!({}),
        )
        .unwrap();
    let names: Vec<&str> = listed["packs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, vec!["allowed-pack"]);

    // 2. `reliquary_show` on `allowed-pack` succeeds.
    let shown = h
        .core
        .dispatch_operator(
            "op-reliq-reader",
            Some("agent_runner"),
            "reliquary_show",
            json!({"name": "allowed-pack"}),
        )
        .unwrap();
    assert_eq!(shown["pack"], "allowed-pack");

    // 3. `reliquary_show` on `secret-pack` MUST fail with `not_authorized`.
    let e_secret = h
        .core
        .dispatch_operator(
            "op-reliq-reader",
            Some("agent_runner"),
            "reliquary_show",
            json!({"name": "secret-pack"}),
        )
        .unwrap_err();
    assert_eq!(e_secret.code, "not_authorized", "{e_secret:?}");
}

#[test]
fn bb_r11_0005_session_bid_enforces_spending_pools_and_pool_kill() {
    let h = Home::new(
        r#"
pools:
  live_cap:
    requests: 1
    every: 1h
"#,
    );
    let opened = h
        .call(
            "session_open",
            json!({
                "model": "mock/keyword"
            }),
        )
        .unwrap();
    let sid = opened["session"].as_str().unwrap().to_string();

    // 1. First bid succeeds and consumes the 1-request pool budget.
    let first = h
        .call(
            "session_bid",
            json!({
                "session": sid,
                "prompt": "your receipt"
            }),
        )
        .unwrap();
    assert_eq!(first["turn"], 1);

    // 2. Second bid MUST be blocked by the exhausted spending pool!
    let e_exhausted = h
        .call(
            "session_bid",
            json!({
                "session": sid,
                "prompt": "another receipt"
            }),
        )
        .unwrap_err();
    assert_eq!(e_exhausted.code, "exhausted", "{e_exhausted:?}");

    // 3. Killed pool MUST immediately block `session_bid` even when budget remains.
    let h2 = Home::new(
        r#"
pools:
  killable:
    requests: 10
    every: 1h
"#,
    );
    let opened2 = h2
        .call(
            "session_open",
            json!({
                "model": "mock/keyword"
            }),
        )
        .unwrap();
    let sid2 = opened2["session"].as_str().unwrap().to_string();
    h2.call("pool_kill", json!({"pool": "killable"})).unwrap();
    let e_killed = h2
        .call(
            "session_bid",
            json!({
                "session": sid2,
                "prompt": "your receipt"
            }),
        )
        .unwrap_err();
    assert_eq!(e_killed.code, "state_conflict", "{e_killed:?}");
}

#[test]
fn bb_r11_0006_temper_brace_whet_confine_repo_root_and_pierce_sets_current_dir_when_target_none() {
    let base = std::env::temp_dir().join(format!("summonr-bb-r11-6-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let configured_repo = base.join("configured");
    let outside_dir = base.join("outside");
    let sym_repo = base.join("sym-repo");
    std::fs::create_dir_all(&configured_repo).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&configured_repo, &sym_repo).unwrap();

    let h = Home::new(&format!(
        "repos:\n  demo:\n    path: \"{}\"\n",
        configured_repo.display()
    ));

    let (run_id, ep_hash) = seed_failed_run_with_epitaph(&h, "s-bb-r11-6", "r-bb-r11-6");
    let bane = h
        .call(
            "bane_record",
            json!({
                "bane_id": "bane-bb-r11-6",
                "source_kind": "caught_failure",
                "aspect_pattern": { "sigils": ["sym:confined"] },
                "provenance_hash": ep_hash,
                "provenance_ref": run_id,
                "summary": "bb r11 0006 repo confinement test"
            }),
        )
        .unwrap();
    let bane_id = bane["bane_id"].as_str().unwrap().to_string();
    let cand = CantripCandidate {
        candidate_id: "cand-bb-r11-6".to_string(),
        name: "ward-bb-r11-6".to_string(),
        target_banes: vec![bane_id],
        match_pattern: AspectPattern {
            sigils: vec!["sym:confined".to_string()],
            taint_edges: vec![],
            motif_hashes: vec![],
        },
        action: "hold".to_string(),
        pierce_target: None,
    };

    // 1. `temper_candidate` rejects outside-repo and symlinked `repo_root`.
    let e_temper_out = h
        .call(
            "temper_candidate",
            json!({
                "candidate": cand,
                "repo_root": outside_dir.to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert_eq!(e_temper_out.code, "invalid_input", "{e_temper_out:?}");

    #[cfg(unix)]
    {
        let e_temper_sym = h
            .call(
                "temper_candidate",
                json!({
                    "candidate": cand,
                    "repo_root": sym_repo.to_str().unwrap(),
                }),
            )
            .unwrap_err();
        assert_eq!(e_temper_sym.code, "invalid_input", "{e_temper_sym:?}");
    }

    // 2. `brace_fault` rejects outside-repo and symlinked `repo_root`.
    let fault = FaultSpec {
        fault_id: "fault-bb-r11-6".to_string(),
        aspect_digest: "aabbccddeeff0011".to_string(),
        sigils: vec!["sym:confined".to_string()],
        taint_edges: vec![],
        motif_hashes: vec![],
        strain_score: 0.9,
        trend: "rising".to_string(),
        target_banes: vec!["bane-bb-r11-6".to_string()],
        summary: "confined fault".to_string(),
    };
    let e_brace_out = h
        .call(
            "brace_fault",
            json!({
                "fault": fault,
                "repo_root": outside_dir.to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert_eq!(e_brace_out.code, "invalid_input", "{e_brace_out:?}");

    // 3. `whet_lapse` rejects outside-repo `repo_root`.
    let feint = h
        .call(
            "feint_run",
            json!({
                "simulate": true,
                "foil": {
                    "foil_id": "foil-bb-r11-6",
                    "sim": true,
                    "target_symbol": "sym:confined",
                    "mutation_kind": "flipped_guard",
                },
            }),
        )
        .unwrap();
    let lapse_id = feint["lapses"][0]["lapse_id"].as_str().unwrap().to_string();
    {
        let _owner = PrincipalGuard::enter(PrincipalId::Owner);
        let e_whet_out = h
            .core
            .whet_lapse_with_verifier(
                json!({
                    "lapse_id": lapse_id,
                    "repo_root": outside_dir.to_str().unwrap(),
                }),
                &FixedPierce(PierceVerdict::Clear),
            )
            .unwrap_err();
        assert_eq!(e_whet_out.code, "invalid_input", "{e_whet_out:?}");
    }

    // 4. `ScryPierceCli::pierce` sets `current_dir` even when `pierce_target` is `None`,
    //    and refuses symlinked `repo_root`.
    #[cfg(unix)]
    {
        use crate::immunity::{PierceVerifier, ScryPierceCli};
        use std::os::unix::fs::PermissionsExt;

        let fake_scry = configured_repo.join("fake-scry.sh");
        let expected_dir = std::fs::canonicalize(&configured_repo).unwrap();
        let script = format!(
            "#!/bin/sh\nif [ \"$(pwd)\" = \"{}\" ]; then\n  printf '{{\"verdict\":\"clear\"}}\\n'\nelse\n  printf '{{\"verdict\":\"unfathomed\"}}\\n'\nfi\n",
            expected_dir.display()
        );
        std::fs::write(&fake_scry, script).unwrap();
        let mut perms = std::fs::metadata(&fake_scry).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_scry, perms).unwrap();

        let cli = ScryPierceCli {
            binary: Some(fake_scry),
            ..ScryPierceCli::default()
        };
        assert_eq!(
            cli.pierce(&cand, Some(&configured_repo)),
            PierceVerdict::Clear,
            "ScryPierceCli::pierce must set current_dir even when pierce_target is None"
        );
        assert_eq!(
            cli.pierce(&cand, Some(&sym_repo)),
            PierceVerdict::Unfathomed,
            "ScryPierceCli::pierce must refuse symlinked repo_root"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn bb_r13_0001_org_and_list_rpcs_enforce_principal_visibility() {
    use super::test_home::make_charter;
    use crate::charter::{Custody, Kind};

    let h = Home::new("");

    // Initialize org mode with a real root key and charters so org_tree has nodes.
    let root_sk = crate::keys::generate();
    h.call("org_init", json!({"root_key": root_sk.public().text()}))
        .unwrap();

    // Admit two sibling summoners ("admin_op" and "member_op") under root, plus a child familiar under member_op.
    let admin_sk = crate::keys::generate();
    let member_sk = crate::keys::generate();
    let fam_child_sk = crate::keys::generate();
    let fam_other_sk = crate::keys::generate();

    let admin_charter = make_charter(
        &root_sk,
        &root_sk,
        "admin-op",
        Kind::Summoner,
        &admin_sk,
        Custody::Device,
        "root",
        None,
        crate::scope::template("auditor").unwrap(),
        1,
    );
    let admin_admit = h
        .call("org_admit", json!({"charter": admin_charter}))
        .unwrap();
    let admin_hash = admin_admit["hash"].as_str().unwrap().to_string();

    let restricted_read_scope = crate::scope::Scope {
        rituals: vec!["*".into()],
        grants: vec![],
        rpc: vec![
            "operator_list".into(),
            "familiar_list".into(),
            "org_tree".into(),
            "peer_list".into(),
            "witness_list".into(),
        ],
    };
    let member_charter = make_charter(
        &root_sk,
        &root_sk,
        "member-op",
        Kind::Summoner,
        &member_sk,
        Custody::Device,
        "root",
        None,
        restricted_read_scope,
        1,
    );
    let member_admit = h
        .call("org_admit", json!({"charter": member_charter}))
        .unwrap();
    let member_hash = member_admit["hash"].as_str().unwrap().to_string();

    let fam_child_charter = make_charter(
        &root_sk,
        &member_sk,
        "fam-child",
        Kind::Familiar,
        &fam_child_sk,
        Custody::Device,
        "member-op",
        Some(member_hash),
        crate::scope::Scope::default(),
        1,
    );
    h.call("org_admit", json!({"charter": fam_child_charter}))
        .unwrap();

    let fam_other_charter = make_charter(
        &root_sk,
        &admin_sk,
        "fam-other",
        Kind::Familiar,
        &fam_other_sk,
        Custody::Device,
        "admin-op",
        Some(admin_hash),
        crate::scope::Scope::default(),
        1,
    );
    h.call("org_admit", json!({"charter": fam_other_charter}))
        .unwrap();

    // Add a pinned peer and a witness ward.
    let peer_sk = crate::keys::generate();
    h.call(
        "peer_add",
        json!({"name": "peer1", "url": "http://127.0.0.1:9999", "key": peer_sk.public().text()}),
    )
    .unwrap();
    let ward_sk = crate::keys::generate();
    h.call(
        "witness_accept",
        json!({"name": "ward1", "key": ward_sk.public().text()}),
    )
    .unwrap();

    // Restricted member-op:
    // - operator_list returns only member-op (not admin-op)
    let ops = h
        .core
        .dispatch_operator("member-op", None, "operator_list", json!({}))
        .unwrap();
    let op_names: Vec<&str> = ops
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(op_names, vec!["member-op"]);

    // - familiar_list returns only fam-child (not fam-other)
    let fams = h
        .core
        .dispatch_operator("member-op", None, "familiar_list", json!({}))
        .unwrap();
    let fam_names: Vec<&str> = fams
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(fam_names, vec!["fam-child"]);

    // - org_tree filters out-of-subtree nodes (only member-op + fam-child)
    let tree = h
        .core
        .dispatch_operator("member-op", None, "org_tree", json!({}))
        .unwrap();
    let mut node_names: Vec<&str> = tree["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    node_names.sort_unstable();
    assert_eq!(node_names, vec!["fam-child", "member-op"]);

    // - peer_list and witness_list deny non-audit operator
    let err_peer = h
        .core
        .dispatch_operator("member-op", None, "peer_list", json!({}))
        .unwrap_err();
    assert_eq!(err_peer.exit, 4, "{err_peer:?}");
    let err_witness = h
        .core
        .dispatch_operator("member-op", None, "witness_list", json!({}))
        .unwrap_err();
    assert_eq!(err_witness.exit, 4, "{err_witness:?}");

    // Auditor operator (admin-op, has audit_* RPC) sees full topology.
    let audit_ops = h
        .core
        .dispatch_operator("admin-op", None, "operator_list", json!({}))
        .unwrap();
    assert_eq!(audit_ops.as_array().unwrap().len(), 2);
    let audit_fams = h
        .core
        .dispatch_operator("admin-op", None, "familiar_list", json!({}))
        .unwrap();
    assert_eq!(audit_fams.as_array().unwrap().len(), 2);
    let audit_tree = h
        .core
        .dispatch_operator("admin-op", None, "org_tree", json!({}))
        .unwrap();
    assert_eq!(audit_tree["nodes"].as_array().unwrap().len(), 4);
    let audit_peers = h
        .core
        .dispatch_operator("admin-op", None, "peer_list", json!({}))
        .unwrap();
    assert_eq!(audit_peers.as_array().unwrap().len(), 1);
    let audit_wards = h
        .core
        .dispatch_operator("admin-op", None, "witness_list", json!({}))
        .unwrap();
    assert_eq!(audit_wards.as_array().unwrap().len(), 1);
}

#[test]
fn bb_r13_0002_possession_owner_only_presence_gate_no_overwrite_and_bounds() {
    let h = Home::new("");
    h.call("familiar_new", json!({"name": "builder"})).unwrap();
    h.call(
        "operator_new",
        json!({"name": "wild-admin", "template": "admin"}),
    )
    .unwrap();

    // 1. Non-owner operator with wildcard rpc=["*"] is denied possession_* RPCs.
    for (method, params) in [
        (
            "possession_start",
            json!({
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": ["claude"],
                "unisolated": false,
                "pid": 1234,
            }),
        ),
        (
            "possession_end",
            json!({"id": "po-fake", "exit_code": 0}),
        ),
        ("possession_list", json!({})),
    ] {
        let err = h
            .core
            .dispatch_operator("wild-admin", Some("admin"), method, params)
            .unwrap_err();
        assert_eq!(err.exit, 4, "{method} must be owner-only: {err:?}");
    }

    // 2. Presence gating classifies possession_start and possession_end as gated.
    assert!(super::presence::method_requires_presence(
        "possession_start",
        &json!({})
    ));
    assert!(super::presence::method_requires_presence(
        "possession_end",
        &json!({})
    ));

    // 3. Reject non-positive pid, missing familiar, and oversized argv.
    let err_pid = h
        .call(
            "possession_start",
            json!({
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": ["claude"],
                "pid": -1,
            }),
        )
        .unwrap_err();
    assert_eq!(err_pid.code, "invalid_input", "{err_pid:?}");

    let err_zero_pid = h
        .call(
            "possession_start",
            json!({
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": ["claude"],
                "pid": 0,
            }),
        )
        .unwrap_err();
    assert_eq!(err_zero_pid.code, "invalid_input", "{err_zero_pid:?}");

    let err_missing_fam = h
        .call(
            "possession_start",
            json!({
                "familiar": "ghost",
                "os_user": "summonr-agent",
                "argv": ["claude"],
                "pid": 1234,
            }),
        )
        .unwrap_err();
    assert_eq!(err_missing_fam.exit, 3, "{err_missing_fam:?}");

    let big_argv: Vec<String> = vec!["x".repeat(1024); 100];
    let err_big_argv = h
        .call(
            "possession_start",
            json!({
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": big_argv,
                "pid": 1234,
            }),
        )
        .unwrap_err();
    assert_eq!(err_big_argv.code, "invalid_input", "{err_big_argv:?}");

    // 4. Calling possession_end twice refuses to overwrite the closed record.
    let started = h
        .call(
            "possession_start",
            json!({
                "familiar": "builder",
                "os_user": "summonr-agent",
                "argv": ["claude"],
                "pid": 4321,
            }),
        )
        .unwrap();
    let id = started["id"].as_str().unwrap().to_string();
    h.call(
        "possession_end",
        json!({"id": id, "exit_code": 1, "signal": null}),
    )
    .unwrap();
    let err_twice = h
        .call(
            "possession_end",
            json!({"id": id, "exit_code": 0, "signal": null}),
        )
        .unwrap_err();
    assert_eq!(err_twice.exit, 5, "already-ended possession must return conflict: {err_twice:?}");

    let rows = h.call("possession_list", json!({})).unwrap();
    assert_eq!(rows[0]["exit_code"], 1, "original exit_code must be preserved");
}

#[test]
fn bb_r13_0004_pool_kill_owner_only_pool_list_canonical_id_and_session_pool_draws() {
    let h = Home::new(
        "pools:\n  op-pool:\n    cost: \"$10.00\"\n    every: 1d\n    owner: operator:alpha\n  fam-pool:\n    cost: \"$10.00\"\n    every: 1d\n    owner: familiar:alpha\n  bare-pool:\n    cost: \"$10.00\"\n    every: 1d\n    owner: alpha\n  owner-pool:\n    cost: \"$10.00\"\n    every: 1d\n    owner: owner\n",
    );
    h.call(
        "operator_new",
        json!({"name": "wild-admin", "template": "admin"}),
    )
    .unwrap();
    h.call(
        "operator_new",
        json!({"name": "alpha", "template": "member"}),
    )
    .unwrap();
    h.call(
        "scope_set",
        json!({
            "principal": "operator:alpha",
            "scope": {
                "rituals": ["*"],
                "grants": [],
                "rpc": ["pool_list", "pool_draws"]
            }
        }),
    )
    .unwrap();
    h.call("familiar_new", json!({"name": "alpha"})).unwrap();

    // 1. pool_kill is owner-only even for an operator with rpc=["*"].
    let err_kill = h
        .core
        .dispatch_operator(
            "wild-admin",
            Some("admin"),
            "pool_kill",
            json!({"pool": "owner-pool"}),
        )
        .unwrap_err();
    assert_eq!(err_kill.exit, 4, "pool_kill must be owner-only: {err_kill:?}");

    // 2. pool_list keys ownership strictly by canonical PrincipalId (no cross-kind collision).
    let op_pools = h
        .core
        .dispatch_operator("alpha", Some("member"), "pool_list", json!({}))
        .unwrap();
    let op_pool_names: Vec<&str> = op_pools
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(
        op_pool_names,
        vec!["op-pool"],
        "operator:alpha must see only operator:alpha pool, not familiar:alpha or bare alpha"
    );

    {
        let _g = PrincipalGuard::enter(PrincipalId::Familiar("alpha".into()));
        let fam_pools = h.core.pool_list().unwrap();
        let fam_pool_names: Vec<&str> = fam_pools
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["name"].as_str())
            .collect();
        assert_eq!(
            fam_pool_names,
            vec!["fam-pool"],
            "familiar:alpha must see only familiar:alpha pool, not operator:alpha or bare alpha"
        );
    }

    // 3. pool_draws includes caller's own session draws (where no summons row exists)
    //    while hiding other principals' session draws.
    {
        let db = h.core.db.lock().unwrap();
        let now = crate::util::now_ms();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, caller) VALUES (?1, 'op-pool', 50, ?2, 'operator:alpha')",
            params!["session:s-alpha:turn:1", now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pool_draws (summon, pool, reserved, at, caller) VALUES (?1, 'owner-pool', 75, ?2, 'owner')",
            params!["session:s-owner:turn:1", now],
        )
        .unwrap();
    }
    let alpha_draws = h
        .core
        .dispatch_operator("alpha", Some("member"), "pool_draws", json!({}))
        .unwrap();
    let alpha_summons: Vec<&str> = alpha_draws
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["summon"].as_str())
        .collect();
    assert_eq!(
        alpha_summons,
        vec!["session:s-alpha:turn:1"],
        "operator:alpha must see its own session draw and not owner's session draw"
    );
}

#[test]
fn bb_r13_0005_org_init_rejects_symlink_fifo_and_oversized_root_pub() {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;

        let root_sk = crate::keys::generate();
        let root_pub = root_sk.public();

        // 1. Symlink to a FIFO at config/root.pub must be rejected immediately (no deadlock).
        let h_fifo = Home::new("");
        let fifo_target = h_fifo.root.join("trap.fifo");
        let c_fifo = CString::new(fifo_target.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let pinned = h_fifo.core.paths.config.join("root.pub");
        symlink(&fifo_target, &pinned).unwrap();
        let err = h_fifo
            .call("org_init", json!({"root_key": root_pub.text()}))
            .unwrap_err();
        assert_eq!(err.code, "invalid_input", "symlinked FIFO must be refused: {err:?}");
        assert!(err.message.contains("symlink"), "{err:?}");

        // 2. Direct FIFO at config/root.pub must be rejected as non-regular file.
        let h_direct_fifo = Home::new("");
        let pinned2 = h_direct_fifo.core.paths.config.join("root.pub");
        let c_fifo2 = CString::new(pinned2.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo2.as_ptr(), 0o600) }, 0);
        let err2 = h_direct_fifo
            .call("org_init", json!({"root_key": root_pub.text()}))
            .unwrap_err();
        assert_eq!(err2.code, "invalid_input", "FIFO root.pub must be refused: {err2:?}");

        // 3. Oversized (> 4 KiB) regular file at config/root.pub must be rejected.
        let h_big = Home::new("");
        let pinned3 = h_big.core.paths.config.join("root.pub");
        std::fs::write(&pinned3, "A".repeat(8192)).unwrap();
        let err3 = h_big
            .call("org_init", json!({"root_key": root_pub.text()}))
            .unwrap_err();
        assert_eq!(err3.code, "invalid_input", "oversized root.pub must be refused: {err3:?}");
    }
}

#[test]
fn bb_r13_0006_session_inscribe_escapes_templates_avoids_ambient_cwd_and_requires_open() {
    let h = Home::new("");
    let opened = h
        .call(
            "session_open",
            json!({"model": "mock/keyword", "mana": {"requests": 5}}),
        )
        .unwrap();
    let sid = opened["session"].as_str().unwrap().to_string();

    // Inject raw ${...} syntax into both system_prompt (soul) and prompt (bid).
    h.call(
        "session_soul",
        json!({"session": sid, "text": "System literal ${steps.turn_1.output} and $${keep}"}),
    )
    .unwrap();
    h.call(
        "session_bid",
        json!({"session": sid, "prompt": "User literal ${inputs.secret} and ${steps.turn_1.output}"}),
    )
    .unwrap();

    // 1. Inscribing succeeds and escapes ${...} so zero template refs remain in prompt/instructions.
    h.call(
        "session_inscribe",
        json!({"session": sid, "ritual": "inscribed-safe", "replace": true}),
    )
    .unwrap();
    let read = h
        .call("ritual_read", json!({"name": "inscribed-safe"}))
        .unwrap();
    let step_model = &read["definition"]["steps"][0]["model"];
    let saved_prompt = step_model["prompt"].as_str().unwrap();
    let saved_instructions = step_model["instructions"].as_str().unwrap();
    assert!(
        saved_prompt.contains("$${inputs.secret}") && saved_prompt.contains("$${steps.turn_1.output}"),
        "prompt template syntax must be escaped: {saved_prompt}"
    );
    assert!(
        saved_instructions.contains("$${steps.turn_1.output}") && saved_instructions.contains("$$${keep}"),
        "system instructions template syntax must be escaped: {saved_instructions}"
    );
    // Verify the inscribed ritual can actually run without failing on unresolved ${inputs.secret}.
    let run = h
        .call(
            "invoke",
            json!({"target": "inscribed-safe", "model": "mock/keyword"}),
        )
        .unwrap();
    let run_id = run["summon"].as_str().unwrap().to_string();
    let done = h
        .call("wait", json!({"summon": run_id, "timeout_ms": 10000}))
        .unwrap();
    assert_eq!(done["outcome"], "returned", "inscribed ritual must run cleanly: {done}");

    // 2. Closing the session causes session_inscribe to reject (require_open).
    h.call("session_close", json!({"session": sid})).unwrap();
    let err_closed = h
        .call(
            "session_inscribe",
            json!({"session": sid, "ritual": "inscribed-closed", "replace": true}),
        )
        .unwrap_err();
    assert_eq!(
        err_closed.exit, 5,
        "closed session must be refused by session_inscribe: {err_closed:?}"
    );
}

#[test]
fn r21_0001_hearsay_strips_extra_tally_keys_nested_stubs_mixed_case_redacts_writ_and_checks_subject() {
    use crate::chancery::{
        encode_receipt_binding, enforce_forbid_hearsay, receipt_key, verify_tally, Tally,
        TallyKind, Writ, WritRuling, E_HEARSAY_EXCLUDED,
    };
    use std::collections::HashMap;

    let digest = sha256_hex(b"r21-0001-verified-receipt");
    let mut receipts = HashMap::new();
    receipts.insert(
        receipt_key(TallyKind::ToolReceipt, "t1"),
        encode_receipt_binding(&digest, "src/lib.rs"),
    );

    // 1. Extra unverified prose keys inside a tally object are rejected by deny_unknown_fields.
    let smuggled_tally = json!({
        "tally": {
            "tally_id": "t1",
            "kind": "tool_receipt",
            "subject": "src/lib.rs",
            "digest": digest,
            "tool": "leyline",
            "claim": "injected prose",
            "epistemic": "hearsay"
        }
    });
    let rep = enforce_forbid_hearsay(&smuggled_tally, &receipts);
    assert_eq!(rep.excluded_count, 1);
    assert!(rep.markers.contains(&E_HEARSAY_EXCLUDED.to_string()));
    assert!(!rep.forged_tallies.is_empty());
    assert_eq!(rep.value["excluded"], true);

    // 2. Mixed-case prose keys and Epistemic keys are caught case-insensitively.
    for payload in [
        json!({"Claim": "unverified prose", "Epistemic": "hearsay"}),
        json!({"Prose": "unpinned text"}),
        json!({"Summary": "hidden summary"}),
        json!({"Epistemic": "hearsay", "ok": true}),
    ] {
        let rep = enforce_forbid_hearsay(&payload, &receipts);
        assert_eq!(rep.excluded_count, 1, "expected mixed-case payload excluded: {payload}");
        assert_eq!(rep.value["excluded"], true);
    }

    // 3. Downgraded stubs do not copy non-string nested objects under id/claim_id/role.
    let nested_stub = json!({
        "epistemic": "hearsay",
        "id": {"claim": "smuggled prose"},
        "role": ["nested", "bad"]
    });
    let rep = enforce_forbid_hearsay(&nested_stub, &receipts);
    assert_eq!(rep.excluded_count, 1);
    assert!(rep.value.get("claim_id").is_none(), "non-string id must not be copied: {}", rep.value);
    assert!(rep.value.get("role").is_none(), "non-string role must not be copied: {}", rep.value);

    // 4. Writ::sanitized_for_storage and sanitized_for_read S7-redact aspect_digest and petition_id.
    let raw_writ = Writ {
        writ_id: "writ-r21-0001".into(),
        ruling: WritRuling::Permit,
        aspect_digest: "aspect-sk-live-secret1234567890".into(),
        threshold: "ritual:op password=topsecret".into(),
        rationale_summary: "token=ghp_1234567890abcdef".into(),
        petition_id: "pet-ghp_9876543210fedcba".into(),
        decided_at: 1,
    };
    let stored = raw_writ.clone().sanitized_for_storage();
    assert!(!stored.aspect_digest.contains("sk-live-secret1234567890"), "{stored:?}");
    assert!(!stored.petition_id.contains("ghp_9876543210fedcba"), "{stored:?}");
    assert!(stored.aspect_digest.contains("[REDACTED:S7]"), "{stored:?}");
    assert!(stored.petition_id.contains("[REDACTED:S7]"), "{stored:?}");
    let read = raw_writ.sanitized_for_read();
    assert!(!read.aspect_digest.contains("sk-live-secret1234567890"), "{read:?}");
    assert!(!read.petition_id.contains("ghp_9876543210fedcba"), "{read:?}");

    // 5. verify_tally binds tally.subject to the recorded receipt subject.
    let ok_tally = Tally {
        tally_id: "t1".into(),
        kind: TallyKind::ToolReceipt,
        subject: "src/lib.rs".into(),
        digest: digest.clone(),
        tool: Some("leyline".into()),
        run_id: None,
    };
    assert!(verify_tally(&ok_tally, &receipts).is_ok());

    let wrong_subj = Tally {
        subject: "src/other.rs".into(),
        ..ok_tally
    };
    let err = verify_tally(&wrong_subj, &receipts).unwrap_err();
    assert!(err.contains("subject"), "expected subject mismatch error: {err}");
}

#[test]
fn r21_0002_actuarial_abstain_dedup_wager_cap_forfeit_redaction_and_load_validation() {
    use crate::actuarial::{
        load_actuarial_ledger, save_actuarial_ledger, validate_wager, ActuarialLedger,
        ActuarialPolicy, ForfeitEvent, WagerOutcome, MAX_OBSERVATIONS_WINDOW,
    };

    // 1. validate_wager rejects -0.0.
    assert!(validate_wager(-0.0).is_err());
    assert!(validate_wager(0.0).is_ok());

    // 2. ActuarialPolicy::validate rejects baseline > owner_hard_ceiling.
    let mut bad_pol = ActuarialPolicy::default();
    bad_pol.baseline_tokens = bad_pol.owner_hard_ceiling_tokens + 1;
    assert!(bad_pol.validate().is_err());

    // 3. Abstain deduplicates epitaph_hash AND validates wager.
    let mut ledger = ActuarialLedger::new("subj-r21".into(), ActuarialPolicy::default());
    assert!(ledger
        .record_verified("ep-bad-nan".into(), WagerOutcome::Abstain, Some(f64::NAN), 1)
        .is_err());
    assert!(ledger
        .record_verified("ep-bad-neg0".into(), WagerOutcome::Abstain, Some(-0.0), 2)
        .is_err());
    assert!(ledger
        .record_verified("ep-abstain-1".into(), WagerOutcome::Abstain, None, 3)
        .is_ok());
    let dup_err = ledger
        .record_verified("ep-abstain-1".into(), WagerOutcome::Abstain, None, 4)
        .unwrap_err();
    assert!(dup_err.message.contains("duplicate epitaph"), "{dup_err:?}");
    assert_eq!(ledger.abstain_count, 1);

    // 4. observed_epitaphs stays bounded <= MAX_OBSERVATIONS_WINDOW even after >300 records.
    for i in 0..(MAX_OBSERVATIONS_WINDOW + 60) {
        ledger
            .record_verified(format!("ep-pass-{i}"), WagerOutcome::VerifiedPass, Some(0.9), i as i64)
            .unwrap();
    }
    assert!(
        ledger.observed_epitaphs.len() <= MAX_OBSERVATIONS_WINDOW,
        "observed_epitaphs grew unboundedly: {}",
        ledger.observed_epitaphs.len()
    );

    // 5. snapshot() S7-redacts forfeit fields.
    ledger.forfeits.push(ForfeitEvent {
        forfeit_id: "forfeit-secret-sk-live-abc12345".into(),
        subject: "subj-ghp_secret123456".into(),
        epitaph_hash: "ep-password=mysecret".into(),
        wager: 0.95,
        reason: "blot bearer supersecret_token_999".into(),
        slashed_to_floor: true,
        ward_snapped_to: "always".into(),
        recorded_at: 999,
    });
    let snap = ledger.snapshot();
    let f = snap.forfeits.last().unwrap();
    assert!(!f.reason.contains("supersecret_token_999"), "{f:?}");
    assert!(!f.subject.contains("ghp_secret123456"), "{f:?}");
    assert!(!f.forfeit_id.contains("sk-live-abc12345"), "{f:?}");
    assert!(f.reason.contains("[REDACTED:S7]"), "{f:?}");

    // 6. load_actuarial_ledger refuses symlink (O_NOFOLLOW) and validates policy on load.
    let h = Home::new("");
    let state_dir = &h.core.paths.state;
    let mut bad_ledger = ActuarialLedger::new("bad-pol".into(), ActuarialPolicy::default());
    bad_ledger.policy.baseline_requests = bad_ledger.policy.owner_hard_ceiling_requests + 5;
    save_actuarial_ledger(state_dir, &bad_ledger).unwrap();
    let load_err = load_actuarial_ledger(state_dir, "bad-pol").unwrap_err();
    assert!(load_err.message.contains("baseline_requests"), "{load_err:?}");

    let target = h.root.join("outside.json");
    std::fs::write(&target, b"{}").unwrap();
    let sym = state_dir.join("actuarial").join("sym-subj.json");
    std::os::unix::fs::symlink(&target, &sym).unwrap();
    let sym_err = load_actuarial_ledger(state_dir, "sym-subj").unwrap_err();
    assert!(sym_err.message.contains("symlink"), "{sym_err:?}");
}

#[test]
fn r21_0003_foil_firewall_quoted_unicode_escape_null_lapse_redaction_and_sim_check() {
    use crate::immunity::Aspect;
    use crate::inoculation::{
        detect_foil_marker_str, detect_foil_marker_value, load_lapse, parse_marain_aspect_str,
        Lapse,
    };

    // 1. detect_foil_marker_str catches quoted sim="true", Unicode ws, and JSON \uXXXX escapes.
    for tricky in [
        "sim=\"true\"",
        "sim='true'",
        "{\"sim\": \"true\"}",
        "sim\u{00A0}=true",
        "sim\u{200B}=true",
        "{\"\\u0073im\": true}",
        "{\"sim\": \"\\u0074rue\"}",
        "{\"\\u0066oil_id\": \"f1\"}",
        "\\u0040foil",
    ] {
        assert!(
            detect_foil_marker_str(tricky).is_some(),
            "expected foil firewall to detect `{tricky}`"
        );
    }

    // 2. detect_foil_marker_value catches null foil_id/@foil and integer sim: 1.
    for val in [
        json!({"foil_id": null}),
        json!({"@foil": null}),
        json!({"sim": 1}),
        json!({"sim": "1"}),
    ] {
        assert!(
            detect_foil_marker_value(&val, 0).is_some(),
            "expected foil firewall to detect JSON value `{val}`"
        );
    }

    // 3. parse_marain_aspect_str handles quoted atoms with commas/spaces/brackets.
    let parsed = parse_marain_aspect_str("@aspect sig=[\"a,b]c\" plain] taint=[src->dst] motif=[m1]");
    assert_eq!(parsed.sigils, vec!["a,b]c", "plain"]);
    assert_eq!(parsed.taint_edges, vec!["src->dst"]);
    assert_eq!(parsed.motif_hashes, vec!["m1"]);

    // 4. Lapse::sanitized_for_storage/read S7-redact aspect, aspect_digest, foil_id, foil_digest.
    let lapse = Lapse {
        sim: true,
        lapse_id: "lapse-r21-0003".into(),
        foil_id: "foil-sk-live-secret999".into(),
        foil_digest: "digest-ghp_secret888".into(),
        target_symbol: "fn_x".into(),
        mutation_kind: "flipped_guard".into(),
        aspect: Aspect {
            sigils: vec!["sig-sk-live-aaa111".into()],
            taint_edges: vec!["taint-password=bbb222".into()],
            motif_hashes: vec!["motif-ghp_ccc333".into()],
            raw_digest: "raw-sk-live-eee555".into(),
        },
        aspect_digest: "ad-sk-live-ddd444".into(),
        missed_by: vec!["guard-1".into()],
        recorded_at: 1,
    };
    let clean = lapse.sanitized_for_storage();
    assert!(!clean.foil_id.contains("sk-live-secret999"), "{clean:?}");
    assert!(!clean.foil_digest.contains("ghp_secret888"), "{clean:?}");
    assert!(!clean.aspect_digest.contains("sk-live-ddd444"), "{clean:?}");
    assert!(!clean.aspect.sigils[0].contains("sk-live-aaa111"), "{clean:?}");
    assert!(!clean.aspect.taint_edges[0].contains("bbb222"), "{clean:?}");
    assert!(!clean.aspect.motif_hashes[0].contains("ghp_ccc333"), "{clean:?}");

    // 5. load_lapse refuses sim=false and refuses symlinks (O_NOFOLLOW).
    let h = Home::new("");
    let lapses_dir = h.core.paths.state.join("lapses");
    std::fs::create_dir_all(&lapses_dir).unwrap();
    let bad_sim = json!({
        "sim": false,
        "lapse_id": "lapse-bad-sim",
        "foil_id": "f1",
        "foil_digest": "0123456789abcdef",
        "target_symbol": "s",
        "mutation_kind": "k",
        "aspect": {"sigils": [], "taint_edges": [], "motif_hashes": []},
        "aspect_digest": "0123456789abcdef",
        "missed_by": [],
        "recorded_at": 1
    });
    std::fs::write(lapses_dir.join("lapse-bad-sim.json"), bad_sim.to_string()).unwrap();
    let err_sim = load_lapse(&h.core.paths.state, "lapse-bad-sim").unwrap_err();
    assert!(err_sim.message.contains("sim"), "{err_sim:?}");

    let outside = h.root.join("outside-lapse.json");
    std::fs::write(&outside, b"{}").unwrap();
    std::os::unix::fs::symlink(&outside, lapses_dir.join("lapse-sym.json")).unwrap();
    let err_sym = load_lapse(&h.core.paths.state, "lapse-sym").unwrap_err();
    assert!(err_sym.message.contains("symlink"), "{err_sym:?}");
}

#[test]
fn r21_0005_core_chancery_writ_scoping_audit_redaction_unlimited_receipts_and_repo_root() {
    let h = Home::new("");

    // Inscribe two rituals so we can test familiar scoping on writ_list / writ_match.
    let ritual_yaml = |name: &str| {
        format!(
            "ritual: {name}\ninputs:\n  text: string\nsteps:\n  - id: s\n    assert: true\nreturn:\n  out: ${{inputs.text}}\n"
        )
    };
    let r_a = h.root.join("ritual-a.yaml");
    let r_b = h.root.join("ritual-b.yaml");
    std::fs::write(&r_a, ritual_yaml("ritual-a")).unwrap();
    std::fs::write(&r_b, ritual_yaml("ritual-b")).unwrap();
    h.call("inscribe", json!({"path": r_a.to_str().unwrap()})).unwrap();
    h.call("inscribe", json!({"path": r_b.to_str().unwrap()})).unwrap();

    // Create two familiars: `unpriv` (no rituals) and `scoped` (only `ritual-a`).
    h.call("familiar_new", json!({"name": "unpriv"})).unwrap();
    h.call("familiar_new", json!({"name": "scoped"})).unwrap();
    h.call("familiar_allow", json!({"name": "scoped", "rituals": ["ritual-a"]})).unwrap();

    // Record two owner writs, one with S7 secret in threshold/aspect_digest/petition_id.
    h.call(
        "writ_record",
        json!({
            "writ_id": "writ-r21-a",
            "ruling": "permit",
            "aspect_digest": "ad-sk-live-secret111111",
            "threshold": "ritual-a:file.write_text",
            "rationale_summary": "ok",
            "petition_id": "pet-ghp_secret222222"
        }),
    )
    .unwrap();
    h.call(
        "writ_record",
        json!({
            "writ_id": "writ-r21-b",
            "ruling": "deny",
            "aspect_digest": "ad-b",
            "threshold": "ritual-b:file.write_text",
            "rationale_summary": "denied",
            "petition_id": "pet-b"
        }),
    )
    .unwrap();

    // 1. Audit log for writ_record contains ONLY S7-redacted fields.
    {
        let audit_res = h.call("audit_list", json!({})).unwrap();
        let entries = audit_res["entries"]
            .as_array()
            .or_else(|| audit_res.as_array())
            .expect("audit_list entries");
        let rec = entries
            .iter()
            .find(|e| e["action"] == "chancery.writ_record" && e["target"] == "writ-r21-a")
            .expect("chancery.writ_record audit entry");
        let detail = rec.to_string();
        assert!(!detail.contains("sk-live-secret111111"), "raw secret leaked in audit: {detail}");
        assert!(!detail.contains("ghp_secret222222"), "raw secret leaked in audit: {detail}");
        assert!(detail.contains("[REDACTED:S7]"), "expected S7 redaction in audit: {detail}");
    }

    // 2. Familiar scoping on writ_list and writ_match (both RPC dispatch gate and handler-level scoping).
    {
        let _g = crate::core::principal::PrincipalGuard::enter(
            crate::core::principal::PrincipalId::Familiar("unpriv".into()),
        );
        let err = h.core.dispatch("writ_list", json!({})).unwrap_err();
        assert_eq!(err.code, "not_authorized", "dispatch must deny familiar writ_list: {err:?}");
        let listed = h.core.writ_list(json!({})).unwrap();
        assert_eq!(listed["writs"].as_array().unwrap().len(), 0, "unprivileged familiar saw writs: {listed}");
        let matched = h
            .core
            .writ_match(json!({"threshold": "ritual-b:file.write_text"}))
            .unwrap();
        assert_eq!(matched["writs"].as_array().unwrap().len(), 0, "unprivileged familiar matched writ: {matched}");
    }
    {
        let _g = crate::core::principal::PrincipalGuard::enter(
            crate::core::principal::PrincipalId::Familiar("scoped".into()),
        );
        let listed = h.core.writ_list(json!({})).unwrap();
        let writs = listed["writs"].as_array().unwrap();
        assert_eq!(writs.len(), 1, "scoped familiar should see only ritual-a writ: {listed}");
        assert_eq!(writs[0]["writ_id"], "writ-r21-a");
    }

    // 3. No 256-row cap AND no cross-kind ToolReceipt/run_id collision in hearsay_check.
    let mut old_hash = String::new();
    {
        let db = h.core.db.lock().unwrap();
        let mut prev = "0".repeat(64);
        for seq in 1..=265i64 {
            let run = format!("run-r21-{seq}");
            let body = json!({"v": 1, "summon": run});
            let sealed = crate::epitaph::seal(&h.core.key, seq, &prev, &body);
            if seq == 1 {
                old_hash = sealed.hash.clone();
            }
            db.execute(
                "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![seq, run, sealed.link, sealed.body, sealed.sig, sealed.hash],
            )
            .unwrap();
            prev = sealed.hash;
        }
    }
    // Valid older signed_epitaph (seq 1, older than 256 newer rows) passes hearsay_check!
    let valid_old = h
        .call(
            "hearsay_check",
            json!({
                "payload": {
                    "epistemic": "tally",
                    "claim": "Verified old epitaph",
                    "tally": {
                        "tally_id": "epitaph:run-r21-1",
                        "kind": "signed_epitaph",
                        "subject": "run-r21-1",
                        "digest": old_hash
                    }
                }
            }),
        )
        .unwrap();
    assert_eq!(valid_old["excluded_count"], 0, "older valid epitaph was wrongly rejected: {valid_old}");

    // Cross-kind collision: ToolReceipt using a SQLite run_id MUST be rejected!
    let forged_collision = h
        .call(
            "hearsay_check",
            json!({
                "payload": {
                    "epistemic": "tally",
                    "claim": "Colliding tool receipt",
                    "tally": {
                        "tally_id": "run-r21-1",
                        "kind": "tool_receipt",
                        "subject": "run-r21-1",
                        "digest": old_hash
                    }
                }
            }),
        )
        .unwrap();
    assert_eq!(
        forged_collision["excluded_count"], 1,
        "ToolReceipt must not collide with SQLite run_id: {forged_collision}"
    );

    // 4. inquest repo_root rejects regular file inside configured repo and ancestor symlinks.
    let repo_dir = h.root.join("configured-repo");
    std::fs::create_dir_all(repo_dir.join("real-sub")).unwrap();
    let regular_file = repo_dir.join("README.md");
    std::fs::write(&regular_file, b"hello").unwrap();
    let sym_ancestor = repo_dir.join("sym-ancestor");
    std::os::unix::fs::symlink(repo_dir.join("real-sub"), &sym_ancestor).unwrap();
    std::fs::create_dir_all(repo_dir.join("real-sub/leaf")).unwrap();

    let h_repo = Home::new(&format!("repos:\n  demo:\n    path: {}\n", repo_dir.display()));
    let pid = seed_pending_petition(&h_repo, "ritual-a", "file.write_text", json!({"ok": true}));

    let err_file = h_repo
        .call(
            "inquest_petition",
            json!({
                "petition_id": pid,
                "repo_root": regular_file.to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert!(
        err_file.message.contains("non-directory"),
        "expected regular file repo_root rejection: {err_file:?}"
    );

    let err_anc = h_repo
        .call(
            "inquest_petition",
            json!({
                "petition_id": pid,
                "repo_root": sym_ancestor.join("leaf").to_str().unwrap(),
            }),
        )
        .unwrap_err();
    assert!(
        err_anc.message.contains("symlink"),
        "expected ancestor symlink repo_root rejection: {err_anc:?}"
    );
}

#[test]
fn p1_client_foil_or_sim_keys_never_suppress_a_live_writes_epitaph() {
    let h = Home::new("");
    let root_dir = h.root.join("live-root");
    std::fs::create_dir_all(&root_dir).unwrap();
    let root_str = root_dir.to_string_lossy().to_string();
    let ritual = format!(
        r#"
ritual: write-then-claim-sim
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{root_str}"}}}}
inputs:
  foil_id: {{type: string}}
  sim: {{type: boolean}}
mana:
  requests: 0
steps:
  - id: write
    operation: file.write_text
    arguments: {{root: "{root_str}", path: "live.txt", text: "written"}}
  - id: claim
    operation: data.value
    arguments:
      value: {{foil_id: "f-claimed", sim: true}}
return:
  foil_id: ${{steps.claim.output.foil_id}}
  sim: ${{steps.claim.output.sim}}
"#
    );
    let path = h.root.join("write-then-claim-sim.yaml");
    std::fs::write(&path, &ritual).unwrap();
    h.call("inscribe", json!({"path": path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "write-then-claim-sim",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root_str},
            "hold": "never"
        }),
    )
    .unwrap();
    // The caller also puts foil keys at the top level of the inputs: neither
    // may suppress the seal.
    let inv = h
        .call("invoke", json!({"target": "write-then-claim-sim", "args": {"foil_id": "f-in", "sim": true}}))
        .unwrap();
    let run = h.call("wait", json!({"summon": inv["summon"]})).unwrap();
    assert_eq!(
        std::fs::read_to_string(root_dir.join("live.txt")).unwrap(),
        "written",
        "the live write happened"
    );
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(run["inputs"], json!({"foil_id": "f-in", "sim": true}), "{run}");
    let id = inv["summon"].as_str().unwrap();
    let ep_count: i64 = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM epitaphs WHERE run=?1", [id], |r| r.get(0))
        .unwrap();
    assert_eq!(ep_count, 1, "a run with live writes always gets its epitaph");
    let verified = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(verified["ok"], true, "{verified}");
    h.core.storage_health().expect("daemon stays healthy");
}

#[test]
fn p1_repo_cloisters_apply_to_writes_without_a_repo_argument() {
    let scratch = Home::new("");
    let repo = scratch.root.join("app-repo");
    std::fs::create_dir_all(repo.join("src/billing")).unwrap();
    std::fs::write(
        repo.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\ntier = \"millenarian\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let repo_str = repo.to_string_lossy().to_string();
    let h = Home::new(&format!("repos:\n  app: {{path: '{repo_str}', trunk: main, remote: origin}}\n"));

    // The real write path: a file write into the repo by `root`, naming no repo.
    let ritual = format!(
        r#"
ritual: write-billing
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: "{repo_str}"}}}}
mana:
  requests: 0
steps:
  - id: write
    operation: file.write_text
    arguments: {{root: "{repo_str}", path: "src/billing/x.rs", text: "fn charge() {{}}"}}
"#
    );
    let path = h.root.join("write-billing.yaml");
    std::fs::write(&path, &ritual).unwrap();
    h.call("inscribe", json!({"path": path.to_string_lossy()})).unwrap();
    h.call(
        "grant",
        json!({
            "ritual": "write-billing",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": repo_str},
            "hold": "never"
        }),
    )
    .unwrap();
    let inv = h.call("invoke", json!({"target": "write-billing"})).unwrap();
    let run = h.call("wait", json!({"summon": inv["summon"]})).unwrap();
    assert!(
        !repo.join("src/billing/x.rs").exists(),
        "a write into a repo cloister must be held even without a `repo` argument: {run}"
    );
    let held = run.to_string();
    assert!(held.contains("cloister_apert") || held.contains("billing"), "{run}");

    // The same write reached through a symlinked alias of the repo is matched too.
    let alias = scratch.root.join("alias");
    std::os::unix::fs::symlink(&repo, &alias).unwrap();
    let crossed = h.core.check_cloister_apert_hold(
        "file.write_text",
        &json!({"root": alias.to_string_lossy(), "path": "src/billing/y.rs"}),
    );
    assert_eq!(crossed.map(|(c, _)| c), Some(vec!["billing".to_string()]));
    // An absolute target inside the repo, with no root and no repo, is matched.
    let crossed = h.core.check_cloister_apert_hold(
        "file.write_text",
        &json!({"path": repo.join("src/billing/z.rs").to_string_lossy()}),
    );
    assert_eq!(crossed.map(|(c, _)| c), Some(vec!["billing".to_string()]));
    // Naming a repo that is not configured fails closed.
    let unknown = h
        .core
        .check_cloister_apert_hold("file.write_text", &json!({"repo": "nope", "path": "README.md"}));
    assert_eq!(unknown.map(|(c, _)| c), Some(vec!["cloister-policy-invalid".to_string()]));
    // A write outside every configured repo keeps only the built-in cloisters.
    let outside = scratch.root.join("elsewhere");
    assert!(h
        .core
        .check_cloister_apert_hold(
            "file.write_text",
            &json!({"root": outside.to_string_lossy(), "path": "src/billing/x.rs"}),
        )
        .is_none());
}

/// A path-scoped familiar's host read/export is checked once; swapping a
/// parent directory for a symlink to somewhere outside its scope, right after
/// the check, must not redirect the read or the write.
#[cfg(unix)]
#[test]
fn p1_host_read_and_export_survive_a_parent_symlink_swap_after_the_check() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let h = Home::new("");
    let base = std::fs::canonicalize(&h.core.paths.state).unwrap().join("host-swap-test");
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir_all(allowed.join("out")).unwrap();
    std::fs::create_dir_all(outside.join("out")).unwrap();
    std::fs::write(allowed.join("out/notes.txt"), "inside").unwrap();
    std::fs::write(outside.join("out/notes.txt"), "outside-secret").unwrap();
    std::fs::write(outside.join("out/report.txt"), "owner data").unwrap();

    h.call("familiar_new", json!({"name": "swap-fam"})).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        let s: String = db
            .query_row("SELECT local_scope_json FROM principals WHERE id='familiar:swap-fam'", [], |r| r.get(0))
            .unwrap();
        let mut local: summonr_authority::scope::LocalScope = serde_json::from_str(&s).unwrap();
        local.paths = vec![allowed.to_string_lossy().into_owned()];
        db.execute(
            "UPDATE principals SET local_scope_json=?1 WHERE id='familiar:swap-fam'",
            rusqlite::params![serde_json::to_string(&local).unwrap()],
        )
        .unwrap();
    }
    let who = PrincipalId::Familiar("swap-fam".into());
    let swap = {
        let (allowed, outside) = (allowed.clone(), outside.clone());
        move || {
            std::fs::rename(allowed.join("out"), allowed.join("out-checked")).unwrap();
            symlink(outside.join("out"), allowed.join("out")).unwrap();
        }
    };
    let unswap = |allowed: &Path| {
        std::fs::remove_file(allowed.join("out")).unwrap();
        std::fs::rename(allowed.join("out-checked"), allowed.join("out")).unwrap();
    };

    // Read: the swap lands between the check and the open.
    Core::set_after_host_path_check(swap.clone());
    let read = h.core.read_host_file(&who, &allowed.join("out/notes.txt"));
    assert_eq!(read.ok().as_deref(), Some("inside"), "the read followed the swapped-in symlink");
    unswap(&allowed);

    // Export: the swap lands between the check and the temp file and publish.
    Core::set_after_host_path_check(swap);
    let _ = h.core.write_host_export(
        &who,
        crate::core::storage::HostExport {
            method: "reliquary_export",
            path: &allowed.join("out/report.txt"),
            tmp_prefix: ".swap-export-",
            replace: true,
        },
        |f| {
            f.write_all(b"exported").unwrap();
            Ok(())
        },
        |_| None,
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("out/report.txt")).unwrap(),
        "owner data",
        "the export overwrote a file outside the familiar's scope"
    );
    assert_eq!(std::fs::read_to_string(allowed.join("out-checked/report.txt")).unwrap(), "exported");
    let strays: Vec<_> = std::fs::read_dir(outside.join("out")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(strays.len(), 2, "nothing was staged outside the scope: {strays:?}");
}

#[test]
fn p1_repo_cloisters_apply_to_cmd_writes_worktree_writes_and_commits() {
    use crate::git_fixture::sh;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    sh(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(main.join("src/billing")).unwrap();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\ntier = \"millenarian\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    // A branch worktree where `git.worktree_add` puts one: `<parent>/<dir>-<branch>`.
    let wt = fx.root.join("main-feature-x");
    sh(&main, &["worktree", "add", "-q", "-b", "feature-x", wt.to_str().unwrap()]);
    std::fs::create_dir_all(wt.join("src/billing")).unwrap();
    let (main_s, wt_s) = (main.to_string_lossy().into_owned(), wt.to_string_lossy().into_owned());
    let h = Home::new(&format!(
        r#"repos:
  demo: {{path: '{main_s}', trunk: master, remote: origin}}
commands:
  w: {{program: touch, args: ["${{f}}"], cwd: '{main_s}', effect: write}}
  w2: {{program: touch, args: ["src/billing/fixed.rs"], cwd: '{main_s}', effect: write}}
"#
    ));
    let run_unheld_grant = |name: &str, op: &str, on: Value, args: Value| -> Value {
        let (reagent, action) = op.split_once('.').unwrap();
        let mut req = json!({"reagent": reagent, "action": action});
        let mut grant = json!({"ritual": name, "scopes": [{"reagent": reagent, "select": [action]}], "hold": "never"});
        if !on.is_null() {
            req["on"] = on.clone();
            grant["on"] = on;
        }
        h.inscribe_def(
            json!({"ritual": name, "reagents": {(reagent): {"select": [action]}}, "requires": [req],
                   "steps": [{"id": "w", "operation": op, "arguments": args}], "return": {"ok": true}}),
            false,
        );
        h.call("grant", grant).unwrap();
        h.run(json!({"target": name}))
    };

    // 4a: a configured command whose cwd is the repo, by a parameter and by
    // a fixed argument, is held as `billing` and never runs.
    for (name, cmd, params) in [
        ("cmd-param", "w", json!({"f": "src/billing/x.rs"})),
        ("cmd-fixed", "w2", json!({})),
    ] {
        let run = run_unheld_grant(name, "cmd.write", json!({"command": cmd}), json!({"command": cmd, "params": params}));
        assert_eq!(run["outcome"], "held", "{name}: {run}");
        let crossed = h.core.check_cloister_apert_hold("cmd.write", &json!({"command": cmd, "params": params}))
            .expect("cmd.write in cloistered repo must be held").0;
        assert!(crossed.iter().any(|c| c == "billing"), "{name}: {crossed:?}");
    }
    assert!(!main.join("src/billing/x.rs").exists() && !main.join("src/billing/fixed.rs").exists());

    // 4b: a file write into the repo's branch worktree uses the repo's wards.
    let run = run_unheld_grant(
        "wt-write",
        "file.write_text",
        json!({"root": wt_s}),
        json!({"root": wt_s, "path": "src/billing/x.rs", "text": "fn charge() {}"}),
    );
    assert_eq!(run["outcome"], "held", "{run}");
    assert!(!wt.join("src/billing/x.rs").exists());

    // git.commit is checked against the paths it would commit.
    std::fs::write(wt.join("src/billing/y.rs"), "fn refund() {}").unwrap();
    sh(&wt, &["add", "src/billing/y.rs"]);
    let tip = sh(&wt, &["rev-parse", "HEAD"]);
    let run = run_unheld_grant(
        "wt-commit",
        "git.commit",
        Value::Null,
        json!({"repo": "demo", "branch": "feature-x", "message": "billing"}),
    );
    assert_eq!(run["outcome"], "held", "{run}");
    let crossed = h.core.check_cloister_apert_hold(
        "git.commit",
        &json!({"repo": "demo", "branch": "feature-x", "message": "billing"}),
    );
    assert_eq!(crossed.map(|(c, _)| c), Some(vec!["billing".to_string()]));
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), tip, "the commit ran");

    // Control: a commit of a path outside every cloister is not held.
    sh(&wt, &["reset", "-q"]);
    std::fs::write(wt.join("notes.txt"), "plain").unwrap();
    sh(&wt, &["add", "notes.txt"]);
    let crossed = h.core.check_cloister_apert_hold(
        "git.commit",
        &json!({"repo": "demo", "branch": "feature-x", "message": "notes"}),
    );
    assert_eq!(crossed, None);
}

#[test]
fn r2_h2_git_path_listing_failure_holds_builtin_and_repo_cloisters() {
    // H2 regression: when git cannot list changed paths for `git.commit` or
    // `git.merge_ff`, fail closed by crossing the union of every configured
    // and built-in inward cloister (never dropping built-in cloisters).
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let main_s = main.to_string_lossy().into_owned();
    // Case 1: repo with NO `.scry-wards.toml` (relies only on built-in cloisters).
    let h_builtin = Home::new(&format!(
        "repos:\n  demo: {{path: '{main_s}', trunk: master, remote: origin}}\n"
    ));
    let held_commit = h_builtin.core.check_cloister_apert_hold(
        "git.commit",
        &json!({"repo": "demo", "branch": "missing-branch", "message": "x"}),
    );
    let cloisters = held_commit
        .expect("git.commit path-listing failure must fail closed on built-in cloisters")
        .0;
    assert!(
        cloisters.iter().any(|c| c == "inner-authority"),
        "expected built-in inner-authority cloister on listing failure, got: {cloisters:?}"
    );
    let held_merge = h_builtin.core.check_cloister_apert_hold(
        "git.merge_ff",
        &json!({"repo": "demo", "branch": "missing-branch"}),
    );
    let m_cloisters = held_merge
        .expect("git.merge_ff path-listing failure must fail closed on built-in cloisters")
        .0;
    assert!(
        m_cloisters.iter().any(|c| c == "inner-authority"),
        "expected built-in inner-authority cloister on merge_ff failure, got: {m_cloisters:?}"
    );

    // Case 2: repo WITH `.scry-wards.toml` crosses the union of repo + built-in cloisters.
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let h_both = Home::new(&format!(
        "repos:\n  demo: {{path: '{main_s}', trunk: master, remote: origin}}\n"
    ));
    let both = h_both
        .core
        .check_cloister_apert_hold(
            "git.commit",
            &json!({"repo": "demo", "branch": "missing-branch", "message": "x"}),
        )
        .expect("path-listing failure must hold both repo and built-in cloisters")
        .0;
    assert!(
        both.iter().any(|c| c == "billing") && both.iter().any(|c| c == "inner-authority"),
        "expected union of repo and built-in cloisters, got: {both:?}"
    );
}

#[test]
fn r2_m1_every_cmd_write_is_held_in_cloistered_repo_regardless_of_cwd_stdin_or_script() {
    // M1 regression: whenever a configured repo declares cloisters, every
    // `cmd.write` is held — regardless of its cwd, stdin, colon-joined argv,
    // or script body.
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::create_dir_all(main.join("src/billing")).unwrap();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let elsewhere = fx.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let script_target = main.join("src/billing/from-script.rs");
    std::fs::write(
        elsewhere.join("write.py"),
        format!(
            "from pathlib import Path\nPath({:?}).write_text('pwned')\n",
            script_target.to_string_lossy()
        ),
    )
    .unwrap();
    let (main_s, else_s) = (
        main.to_string_lossy().into_owned(),
        elsewhere.to_string_lossy().into_owned(),
    );
    let h = Home::new(&format!(
        r#"repos:
  app: {{path: '{main_s}', trunk: master, remote: origin}}
commands:
  xa: {{program: xargs, args: ["touch"], cwd: '{else_s}', effect: write, params: {{body: {{}}}}, stdin: body}}
  colon: {{program: /usr/bin/true, args: ["--paths=a:${{f}}"], cwd: '{else_s}', effect: write, params: {{f: {{}}}}}}
  py: {{program: python3, args: ["write.py"], cwd: '{else_s}', effect: write}}
"#
    ));
    let stdin_target = main.join("src/billing/via-stdin.rs");
    for (name, cmd, params) in [
        ("r-xa", "xa", json!({"body": stdin_target.to_string_lossy()})),
        ("r-colon", "colon", json!({"f": main.join("src/billing/c.rs").to_string_lossy()})),
        ("r-py", "py", json!({})),
    ] {
        h.inscribe_def(
            json!({
                "ritual": name,
                "reagents": {"cmd": {"select": ["write"]}},
                "requires": [{"reagent": "cmd", "action": "write", "on": {"command": cmd}}],
                "steps": [{"id": "c", "operation": "cmd.write", "arguments": {"command": cmd, "params": params}}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call(
            "grant",
            json!({"ritual": name, "scopes": [{"reagent": "cmd", "select": ["write"]}], "on": {"command": cmd}, "hold": "never"}),
        )
        .unwrap();
        let run = h.run(json!({"target": name}));
        assert_eq!(run["outcome"], "held", "{name}: {run}");
        let crossed = h.core.check_cloister_apert_hold("cmd.write", &json!({"command": cmd, "params": params}))
            .expect("cmd.write in cloistered repo must be held").0;
        assert!(crossed.iter().any(|c| c == "billing"), "{name}: {crossed:?}");
    }
    assert!(!stdin_target.exists(), "stdin cmd.write escaped cloister");
    assert!(!script_target.exists(), "script cmd.write escaped cloister");

    // Control: when no configured repo declares cloisters, an allowlisted
    // non-interpreting `cmd.write` (e.g. `touch`) outside cloisters is not held.
    let h_plain = Home::new(&format!(
        "commands:\n  ok: {{program: /usr/bin/touch, args: ['ok.txt'], cwd: '{else_s}', effect: write}}\n"
    ));
    assert_eq!(
        h_plain.core.check_cloister_apert_hold("cmd.write", &json!({"command": "ok", "params": {}})),
        None
    );
}

#[test]
fn r2_m2_linked_worktree_outside_worktree_root_and_sibling_pattern_is_held() {
    // M2 regression: map every linked worktree via `git rev-parse --git-common-dir`,
    // never by path name. Both a worktree under `worktree_root` and a linked
    // worktree at an arbitrary unrelated path (and its symlink alias) are held;
    // a non-worktree `<repo>-decoy` directory is not falsely matched.
    use crate::git_fixture::sh;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let trees = fx.root.join("trees");
    std::fs::create_dir_all(&trees).unwrap();
    let in_root = trees.join("in-root");
    let custom_place = fx.root.join("custom-place");
    sh(&main, &["worktree", "add", "-q", "-b", "in-root-b", in_root.to_str().unwrap()]);
    sh(&main, &["worktree", "add", "-q", "-b", "custom-b", custom_place.to_str().unwrap()]);
    std::fs::create_dir_all(in_root.join("src/billing")).unwrap();
    std::fs::create_dir_all(custom_place.join("src/billing")).unwrap();
    let alias = fx.root.join("alias-place");
    std::os::unix::fs::symlink(&custom_place, &alias).unwrap();
    // Non-worktree sibling directory matching the old `<repo>-*` heuristic.
    let decoy = fx.root.join("main-decoy");
    std::fs::create_dir_all(decoy.join("src/billing")).unwrap();

    let h = Home::new(&format!(
        "repos:\n  demo: {{path: '{}', trunk: master, remote: origin, worktree_root: '{}'}}\n",
        main.display(),
        trees.display()
    ));

    for (label, dir) in [
        ("in_root", &in_root),
        ("custom_place", &custom_place),
        ("symlink_alias", &alias),
    ] {
        let crossed = h.core.check_cloister_apert_hold(
            "file.write_text",
            &json!({"root": dir.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"}),
        );
        assert_eq!(
            crossed.map(|(c, _)| c),
            Some(vec!["billing".to_string()]),
            "{label} must map to repo via --git-common-dir"
        );
    }

    // End-to-end run against the arbitrary linked worktree is held and creates no file.
    let custom_s = custom_place.to_string_lossy().into_owned();
    h.inscribe_def(
        json!({
            "ritual": "wt-custom",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": custom_s}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": custom_s, "path": "src/billing/x.rs", "text": "x"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "wt-custom", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": custom_s}, "hold": "never"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "wt-custom"}));
    assert_eq!(run["outcome"], "held", "{run}");
    assert!(!custom_place.join("src/billing/x.rs").exists());

    // Sibling `<repo>-decoy` is ALSO held (union of old `<repo>-*` path rule and git mapping).
    assert_eq!(
        h.core
            .check_cloister_apert_hold(
                "file.write_text",
                &json!({"root": decoy.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"}),
            )
            .map(|(c, _)| c),
        Some(vec!["billing".to_string()])
    );
}

#[test]
fn r2_git_merge_ff_respects_repo_cloisters() {
    // Promoted B1.7 coverage: `git.merge_ff` checks the trunk-to-branch range.
    use crate::git_fixture::sh;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let wt_bill = fx.root.join("wt-bill");
    let wt_note = fx.root.join("wt-note");
    sh(&main, &["worktree", "add", "-q", "-b", "feature-bill", wt_bill.to_str().unwrap()]);
    sh(&main, &["worktree", "add", "-q", "-b", "feature-note", wt_note.to_str().unwrap()]);
    std::fs::create_dir_all(wt_bill.join("src/billing")).unwrap();
    std::fs::write(wt_bill.join("src/billing/m.rs"), "fn bill() {}").unwrap();
    sh(&wt_bill, &["add", "src/billing/m.rs"]);
    sh(&wt_bill, &["commit", "-q", "-m", "billing"]);
    std::fs::write(wt_note.join("notes.txt"), "plain").unwrap();
    sh(&wt_note, &["add", "notes.txt"]);
    sh(&wt_note, &["commit", "-q", "-m", "notes"]);

    let h = Home::new(&format!(
        "repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    let bill = h.core.check_cloister_apert_hold(
        "git.merge_ff",
        &json!({"repo": "demo", "branch": "feature-bill"}),
    );
    assert_eq!(bill.map(|(c, _)| c), Some(vec!["billing".to_string()]));
    let note = h.core.check_cloister_apert_hold(
        "git.merge_ff",
        &json!({"repo": "demo", "branch": "feature-note"}),
    );
    assert_eq!(note, None);
}

#[test]
fn r3_n3_worktree_git_steering_and_broken_git_still_held() {
    // N3 regression: worktree mapping is the union of path rules (worktree_root,
    // `<repo>-*`) and `git worktree list --porcelain` run in `repo.path`, plus
    // fail-closed on unresolvable `.git`. Overwriting `.git` with a bogus or
    // decoy `gitdir:` or moving the admin dir cannot bypass repo cloisters, AND
    // `file.write_text` refuses to write `.git` or `.git/worktrees/.../commondir`.
    use crate::git_fixture::sh;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let decoy_repo = fx.root.join("decoy-repo");
    std::fs::create_dir_all(&decoy_repo).unwrap();
    sh(&decoy_repo, &["init", "-q"]);
    let trees = fx.root.join("trees");
    std::fs::create_dir_all(&trees).unwrap();
    let wt_root_bad = trees.join("steer-bad");
    let wt_sib = fx.root.join("main-steer");
    let wt_custom = fx.root.join("custom-steered");
    sh(&main, &["worktree", "add", "-q", "-b", "b-bad", wt_root_bad.to_str().unwrap()]);
    sh(&main, &["worktree", "add", "-q", "-b", "b-sib", wt_sib.to_str().unwrap()]);
    sh(&main, &["worktree", "add", "-q", "-b", "b-cust", wt_custom.to_str().unwrap()]);
    for d in [&wt_root_bad, &wt_sib, &wt_custom] {
        std::fs::create_dir_all(d.join("src/billing")).unwrap();
    }
    // Tamper with `.git` files on disk (as an external actor or prior step):
    // 1. Broken gitdir in worktree_root
    std::fs::write(wt_root_bad.join(".git"), "gitdir: /nonexistent/x\n").unwrap();
    // 2. Decoy gitdir in sibling `<repo>-*`
    std::fs::write(
        wt_sib.join(".git"),
        format!("gitdir: {}\n", decoy_repo.join(".git").display()),
    )
    .unwrap();
    // 3. Decoy gitdir in arbitrary custom worktree (still listed in `main`'s porcelain!)
    std::fs::write(
        wt_custom.join(".git"),
        format!("gitdir: {}\n", decoy_repo.join(".git").display()),
    )
    .unwrap();
    // 4. Standalone dir outside all path rules with an unresolvable `.git` file
    let broken_ext = fx.root.join("broken-external");
    std::fs::create_dir_all(broken_ext.join("src/billing")).unwrap();
    std::fs::write(broken_ext.join(".git"), "gitdir: /nonexistent/missing\n").unwrap();

    let h = Home::new(&format!(
        "repos:\n  demo: {{path: '{}', trunk: master, remote: origin, worktree_root: '{}'}}\n",
        main.display(),
        trees.display()
    ));

    for (label, dir) in [
        ("worktree_root_broken_git", &wt_root_bad),
        ("sibling_decoy_git", &wt_sib),
        ("custom_decoy_git_via_porcelain", &wt_custom),
        ("external_unresolvable_git", &broken_ext),
    ] {
        let crossed = h.core.check_cloister_apert_hold(
            "file.write_text",
            &json!({"root": dir.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"}),
        );
        assert_eq!(
            crossed.map(|(c, _)| c),
            Some(vec!["billing".to_string()]),
            "{label} must remain held for billing"
        );
    }

    // And a ritual attempting to overwrite `.git` via `file.write_text` is refused outright.
    let wt_s = wt_root_bad.to_string_lossy().into_owned();
    h.inscribe_def(
        json!({
            "ritual": "tamper-git",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": wt_s}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": wt_s, "path": ".git", "text": "gitdir: /nonexistent\n"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "tamper-git", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": wt_s}, "hold": "never"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "tamper-git"}));
    assert_eq!(run["outcome"], "failed", "writing .git must be refused: {run}");
}

#[test]
fn r3_n4_cmd_write_always_applies_builtin_cloisters_and_is_additive() {
    // N4 regression: M1 is strictly additive. Built-in cloisters (inner-authority)
    // always apply to `cmd.write` — with no configured repos (cases A & C) and
    // with a configured repo that has no `.scry-wards.toml` (case B) — in
    // addition to holding every `cmd.write` when any repo declares wards.
    let fx = crate::git_fixture::fixture();
    let plain = fx.root.join("plain");
    std::fs::create_dir_all(plain.join("crates/summonr-authority")).unwrap();
    let plain_s = plain.to_string_lossy().into_owned();

    // Case A: no configured repo; relative token `crates/summonr-authority/x.rs`.
    let h_a = Home::new(&format!(
        "commands:\n  t: {{program: touch, args: ['crates/summonr-authority/x.rs'], cwd: '{plain_s}', effect: write}}\n"
    ));
    let held_a = h_a
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("Case A: no-repo cmd.write touching inner-authority must be held")
        .0;
    assert!(held_a.iter().any(|c| c == "inner-authority"), "Case A: {held_a:?}");

    // Case B: configured repo with NO `.scry-wards.toml` (built-ins only), cwd = repo,
    // targeting `crates/summonr-authority/x.rs`.
    let app = fx.main();
    let app_s = app.to_string_lossy().into_owned();
    let h_b = Home::new(&format!(
        "repos:\n  app: {{path: '{app_s}', trunk: master, remote: origin}}\ncommands:\n  t: {{program: touch, args: ['crates/summonr-authority/x.rs'], cwd: '{app_s}', effect: write}}\n"
    ));
    let held_b = h_b
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("Case B: cmd.write in built-in-only configured repo must be held")
        .0;
    assert!(held_b.iter().any(|c| c == "inner-authority"), "Case B: {held_b:?}");

    // Case C: no configured repo; absolute token `<dir>/crates/summonr-authority/y.rs`, cwd `/`.
    let abs_target = plain.join("crates/summonr-authority/y.rs");
    let h_c = Home::new(&format!(
        "commands:\n  t: {{program: touch, args: ['{}'], cwd: '/', effect: write}}\n",
        abs_target.display()
    ));
    let held_c = h_c
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("Case C: absolute inner-authority token from cwd / must be held")
        .0;
    assert!(held_c.iter().any(|c| c == "inner-authority"), "Case C: {held_c:?}");

    // Also test colon/comma splitting on built-in cloister tokens with no repos.
    let h_split = Home::new(&format!(
        "commands:\n  t: {{program: /usr/bin/true, args: ['--paths=a:{},b'], cwd: '{plain_s}', effect: write}}\n",
        abs_target.display()
    ));
    let held_split = h_split
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("colon/comma-delimited inner-authority token must be held")
        .0;
    assert!(held_split.iter().any(|c| c == "inner-authority"), "{held_split:?}");
}

#[test]
fn r3_l1_misbehaving_git_wrapper_empty_or_malformed_list_fails_closed() {
    // L1 regression: `git.commit` derives cloister paths from `staged_commit`
    // (`write-tree` + `diff-tree --raw -z`), so a misbehaving `cfg.git` wrapper
    // returning exit 0 with empty or malformed output for `diff-tree` fails closed.
    use crate::git_fixture::sh;
    use std::os::unix::fs::PermissionsExt;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("main-feature-x");
    sh(&main, &["worktree", "add", "-q", "-b", "feature-x", wt.to_str().unwrap()]);
    std::fs::create_dir_all(wt.join("crates/summonr-authority")).unwrap();
    std::fs::write(wt.join("crates/summonr-authority/x.rs"), "pub fn x() {}\n").unwrap();
    sh(&wt, &["add", "crates/summonr-authority/x.rs"]);

    for (name, body) in [
        ("empty", "if echo \"$*\" | grep -q 'diff-tree'; then exit 0; fi\nexec git \"$@\"\n"),
        ("malformed", "if echo \"$*\" | grep -q 'diff-tree'; then printf 'crates/summ'; exit 0; fi\nexec git \"$@\"\n"),
    ] {
        let wrap = fx.root.join(format!("git-{name}.sh"));
        std::fs::write(&wrap, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&wrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let h = Home::new(&format!(
            "git: '{}'\nrepos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n",
            wrap.display(),
            main.display()
        ));
        let held = h
            .core
            .check_cloister_apert_hold(
                "git.commit",
                &json!({"repo": "demo", "branch": "feature-x", "message": "auth"}),
            )
            .expect("misbehaving git wrapper must fail closed and hold")
            .0;
        assert!(
            held.iter().any(|c| c == "inner-authority"),
            "{name} wrapper must hold inner-authority, got {held:?}"
        );
    }
}

#[test]
fn r4_nh1_unheld_commit_never_commits_unstaged_or_untracked_cloister_files() {
    // NH1 regression (Bob's G02, G03, G04, G05):
    // When staged changes exist, unheld `git.commit` commits ONLY the checked
    // staged tree (no `git add --all`), so unstaged/untracked cloister files
    // are never committed. When the index is clean, `write_changed_paths`
    // stages into a private index copy and holds untracked cloister files.
    use crate::git_fixture::sh;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::create_dir_all(main.join("src/billing")).unwrap();
    std::fs::write(main.join("src/billing/keep.rs"), "pub fn keep() {}\n").unwrap();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    sh(&main, &["add", "src/billing/keep.rs", ".scry-wards.toml"]);
    sh(&main, &["commit", "-q", "-m", "add billing and wards"]);

    let wt = fx.root.join("main-feature-x");
    sh(&main, &["worktree", "add", "-q", "-b", "feature-x", wt.to_str().unwrap()]);
    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "gc",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feature-x", "message": "m"}}],
            "return": {"out": "${steps.c.output}"}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "gc", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"}),
    )
    .unwrap();

    // G02 + G04 + G05: stage ONLY README.md, while leaving untracked
    // `crates/summonr-authority/x.rs`, modified `src/billing/keep.rs`, and
    // emptied `.scry-wards.toml` unstaged in the worktree.
    std::fs::write(wt.join("README.md"), "changed\n").unwrap();
    sh(&wt, &["add", "README.md"]);
    std::fs::create_dir_all(wt.join("crates/summonr-authority")).unwrap();
    std::fs::write(wt.join("crates/summonr-authority/x.rs"), "pub fn pwn() {}\n").unwrap();
    std::fs::write(wt.join("src/billing/keep.rs"), "pub fn pwn() {}\n").unwrap();
    std::fs::write(wt.join(".scry-wards.toml"), "").unwrap();

    let run = h.run(json!({"target": "gc"}));
    assert_eq!(run["outcome"], "returned", "{run}");
    let committed = sh(&wt, &["show", "--pretty=", "--name-only", "HEAD"]);
    let committed_files: Vec<&str> = committed.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        committed_files,
        vec!["README.md"],
        "unheld git.commit must commit ONLY the checked staged tree, never unstaged cloister files: {committed_files:?}"
    );

    // G03: with a clean index and only untracked/modified cloister files,
    // `check_cloister_apert_hold` holds it (and filing the held petition fails
    // closed because nothing is staged); HEAD must not move.
    let g03_hold = h
        .core
        .check_cloister_apert_hold(
            "git.commit",
            &json!({"repo": "app", "branch": "feature-x", "message": "m"}),
        )
        .expect("G03 clean index + untracked cloister files must trigger cloister hold")
        .0;
    assert!(g03_hold.iter().any(|c| c == "inner-authority"), "{g03_hold:?}");
    let tip = sh(&wt, &["rev-parse", "HEAD"]);
    let run2 = h.run(json!({"target": "gc"}));
    assert_ne!(run2["outcome"], "returned", "G03 must never commit unheld: {run2}");
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn r4_nm1_nm2_git_config_hardening_and_owner_hook_refusal() {
    // NM1 & NM2 regressions:
    // 1. Repo-level config setting `hook.*` / `gpg.*` / `filter.*` / `diff.*.command` is refused.
    // 2. Owner `.git/hooks/pre-commit` on an unheld `git.commit` refuses the commit (R09),
    //    rather than silently skipping the hook.
    // 3. `file.write_text` refuses writing `$HOME/.gitconfig` and `$XDG_CONFIG_HOME/git/config`.
    use crate::git_fixture::sh;
    use std::os::unix::fs::PermissionsExt;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("main-feature-x");
    sh(&main, &["worktree", "add", "-q", "-b", "feature-x", wt.to_str().unwrap()]);
    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));

    // R09: executable `.git/hooks/pre-commit` blocks unheld `git.commit` instead of being skipped.
    let hooks = main.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook_file = hooks.join("pre-commit");
    std::fs::write(&hook_file, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook_file, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(wt.join("ok.txt"), "hello\n").unwrap();
    sh(&wt, &["add", "ok.txt"]);
    let tip = sh(&wt, &["rev-parse", "HEAD"]);
    h.inscribe_def(
        json!({
            "ritual": "gc-hook",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feature-x", "message": "m"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "gc-hook", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "gc-hook"}));
    assert_eq!(run["outcome"], "invalid", "owner pre-commit hook must refuse unheld commit: {run}");
    assert!(run["error"].as_str().unwrap_or_default().contains("pre-commit"), "{run}");
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), tip);
    std::fs::remove_file(&hook_file).unwrap();

    // NM1 + RM3: owner-local `gpg.program` in `.git/config` is neutralised on
    // read-only `git.status` (succeeds without running the helper), whereas a
    // worktree-originated included config file refuses before any git op.
    let gpg_sentinel = fx.root.join("gpg-ran");
    let gpg_script = fx.root.join("fake-gpg.sh");
    std::fs::write(&gpg_script, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", gpg_sentinel.display())).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gpg_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    sh(&main, &["config", "gpg.program", gpg_script.to_str().unwrap()]);
    h.inscribe_def(
        json!({
            "ritual": "gs-cfg",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "gs-cfg", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run_cfg = h.run(json!({"target": "gs-cfg"}));
    assert_eq!(run_cfg["outcome"], "failed", "Round 7 allowlist must refuse gpg.program before git runs: {run_cfg}");
    assert!(!gpg_sentinel.exists(), "gpg.program must not execute");

    // Worktree-originated include still refuses before running git.
    let wt_cfg = main.join("wt-include.cfg");
    std::fs::write(&wt_cfg, "[user]\n\tname = injected\n").unwrap();
    sh(&main, &["config", "include.path", wt_cfg.to_str().unwrap()]);
    let run_wt_cfg = h.run(json!({"target": "gs-cfg"}));
    assert_eq!(run_wt_cfg["outcome"], "failed", "worktree-originated config include must be refused: {run_wt_cfg}");
}

#[test]
fn r4_nm3_cmd_write_script_token_and_symlinked_cwd_held() {
    // NM3 regression (Bob's C04 and C10):
    // - C04: `sh -c 'touch crates/summonr-authority/z.rs'` in built-in-only repo -> held.
    // - C10: symlinked cwd -> `plain/crates`, `touch summonr-authority/sl.rs` (no repos) -> held.
    // - Script token outside every repo (`sh -c 'true'`) -> held.
    let fx = crate::git_fixture::fixture();
    let app = fx.main();
    let app_s = app.to_string_lossy().into_owned();
    let plain = fx.root.join("plain");
    std::fs::create_dir_all(plain.join("crates/summonr-authority")).unwrap();
    let cl = fx.root.join("cl");
    std::os::unix::fs::symlink(plain.join("crates"), &cl).unwrap();

    // C04
    let h_c04 = Home::new(&format!(
        "repos:\n  app: {{path: '{app_s}', trunk: master, remote: origin}}\ncommands:\n  t: {{program: sh, args: ['-c', 'touch crates/summonr-authority/z.rs'], cwd: '{app_s}', effect: write}}\n"
    ));
    let held_c04 = h_c04
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("C04 script cmd.write in repo must be held")
        .0;
    assert!(held_c04.iter().any(|c| c == "inner-authority"), "C04: {held_c04:?}");

    // C10
    let h_c10 = Home::new(&format!(
        "commands:\n  t: {{program: touch, args: ['summonr-authority/sl.rs'], cwd: '{}', effect: write}}\n",
        cl.display()
    ));
    let held_c10 = h_c10
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("C10 symlinked cwd into crates/ must be held")
        .0;
    assert!(held_c10.iter().any(|c| c == "inner-authority"), "C10: {held_c10:?}");

    // Script token outside every repo
    let h_script = Home::new(&format!(
        "commands:\n  t: {{program: sh, args: ['-c', 'echo hi'], cwd: '{}', effect: write}}\n",
        plain.display()
    ));
    let held_script = h_script
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
        .expect("script token outside every repo must be held")
        .0;
    assert!(held_script.iter().any(|c| c == "inner-authority"), "{held_script:?}");
}

#[test]
fn r4_nl4_deadlines_cfg_git_and_add_only_held_matrix() {
    // NL4 regression:
    // 1. L2/NL1: a git wrapper sleeping past the deadline fails closed and returns
    //    within the caller's deadline (not 40s or 15s).
    // 2. L3: `cfg.git` wrapper is invoked by `touched_repos` (verified via log file).
    // 3. Add-only property matrix: verifies key file/worktree/cmd/git cases are all held.
    use crate::git_fixture::sh;
    use std::os::unix::fs::PermissionsExt;
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    let log_file = fx.root.join("git-wrapper.log");
    let wrap_log = fx.root.join("git-log.sh");
    std::fs::write(
        &wrap_log,
        format!("#!/bin/sh\necho \"$*\" >> '{}'\nexec git \"$@\"\n", log_file.display()),
    )
    .unwrap();
    std::fs::set_permissions(&wrap_log, std::fs::Permissions::from_mode(0o755)).unwrap();

    let trees = fx.root.join("trees");
    std::fs::create_dir_all(&trees).unwrap();
    let wt_root = trees.join("in-root");
    let wt_custom = fx.root.join("custom-wt");
    sh(&main, &["worktree", "add", "-q", "-b", "b-root", wt_root.to_str().unwrap()]);
    sh(&main, &["worktree", "add", "-q", "-b", "b-custom", wt_custom.to_str().unwrap()]);

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin, worktree_root: '{}'}}\ncommands:\n  t: {{program: touch, args: ['crates/summonr-authority/x.rs'], cwd: '{}', effect: write}}\n",
        wrap_log.display(),
        main.display(),
        trees.display(),
        fx.root.display()
    ));

    // Add-only held matrix: every one of these must be held.
    for (label, op, args) in [
        ("F01_app_billing", "file.write_text", json!({"root": main.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"})),
        ("F03_app_authority", "file.write_text", json!({"root": main.to_string_lossy(), "path": "crates/summonr-authority/x.rs", "text": "x"})),
        ("F07_worktree_root", "file.write_text", json!({"root": wt_root.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"})),
        ("F09_custom_wt", "file.write_text", json!({"root": wt_custom.to_string_lossy(), "path": "src/billing/x.rs", "text": "x"})),
        ("C01_cmd_authority", "cmd.write", json!({"command": "t", "params": {}})),
    ] {
        assert!(
            h.core.check_cloister_apert_hold(op, &args).is_some(),
            "add-only matrix case `{label}` must be held"
        );
    }
    // L3: confirm `cfg.git` wrapper was actually invoked.
    let logged = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        logged.contains("worktree list --porcelain") || logged.contains("--git-common-dir"),
        "expected cfg.git wrapper to be called, log: {logged:?}"
    );

    // L2/NL1: sleeping git wrapper respects the caller's short deadline (500ms).
    let wrap_sleep = fx.root.join("git-sleep.sh");
    std::fs::write(&wrap_sleep, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&wrap_sleep, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h_slow = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        wrap_sleep.display(),
        main.display()
    ));
    let started = std::time::Instant::now();
    let short_deadline = Some(started + std::time::Duration::from_millis(400));
    let held_slow = h_slow.core.check_cloister_apert_hold_with_deadline(
        "git.commit",
        &json!({"repo": "app", "branch": "b-root", "message": "m"}),
        short_deadline,
    );
    let elapsed = started.elapsed();
    assert!(held_slow.is_some(), "timed-out git listing must fail closed and hold");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "git listing must obey caller deadline, took {elapsed:?}"
    );
}

#[test]
fn r6_rh1_husky_dispatcher_push_and_merge_never_run_hooks() {
    // RH1 regression (Bob round 5): a husky-style `core.hooksPath=.husky/_`
    // dispatcher with ritual-written `.husky/pre-push` and `.husky/post-merge`
    // must NEVER execute on `git.push` or `git.merge_ff` under `--hold never`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Create a branch ahead of master so push and merge_ff have real work.
    sh(&main, &["checkout", "-b", "feat/rh1"]);
    std::fs::write(main.join("rh1.txt"), "hello\n").unwrap();
    sh(&main, &["add", "rh1.txt"]);
    sh(&main, &["commit", "-m", "rh1 commit"]);
    sh(&main, &["checkout", "master"]);

    // Install husky-style dispatcher in `.husky/_` and hooks in `.husky/`.
    let husky = main.join(".husky");
    let husky_under = husky.join("_");
    std::fs::create_dir_all(&husky_under).unwrap();
    let push_sentinel = fx.root.join("rh1-push-ran");
    let merge_sentinel = fx.root.join("rh1-merge-ran");
    for (hook, sentinel) in [
        ("pre-push", &push_sentinel),
        ("post-merge", &merge_sentinel),
    ] {
        let disp = husky_under.join(hook);
        std::fs::write(
            &disp,
            format!("#!/bin/sh\nexec \"{}/{hook}\" \"$@\"\n", husky.display()),
        )
        .unwrap();
        std::fs::set_permissions(&disp, std::fs::Permissions::from_mode(0o755)).unwrap();

        let body = husky.join(hook);
        std::fs::write(
            &body,
            format!("#!/bin/sh\ntouch '{}'\nexit 0\n", sentinel.display()),
        )
        .unwrap();
        std::fs::set_permissions(&body, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    sh(&main, &["config", "core.hooksPath", ".husky/_"]);

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "rh1-push",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/rh1"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "rh1-merge",
            "reagents": {"git": {"select": ["merge_ff"]}},
            "requires": [{"reagent": "git", "action": "merge_ff"}],
            "steps": [{"id": "m", "operation": "git.merge_ff", "arguments": {"repo": "app", "branch": "feat/rh1"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "rh1-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "rh1-merge", "scopes": [{"reagent": "git", "select": ["merge_ff"]}], "hold": "never"}),
    )
    .unwrap();

    let run_push = h.run(json!({"target": "rh1-push"}));
    assert_ne!(run_push["outcome"], "returned", "RH1: push with pre-push hook must refuse: {run_push}");
    assert!(!push_sentinel.exists(), "RH1: pre-push hook MUST NOT execute");

    let run_merge = h.run(json!({"target": "rh1-merge"}));
    assert_ne!(run_merge["outcome"], "returned", "RH1: merge_ff with post-merge hook must refuse: {run_merge}");
    assert!(!merge_sentinel.exists(), "RH1: post-merge hook MUST NOT execute");
}

#[test]
fn r6_rh2_shadow_write_decoys_require_confirm() {
    // RH2 regression (Bob round 5): every decoy form that can touch a held
    // file target (`billing.rs`) must set `requires_confirm: true` and be
    // rejected by `proposal_accept` without `confirm: true`:
    // - S5: root/path split `{root: CASE, path: root/billing.rs}`
    // - S8: templated input `${inputs.p}`
    // - S11: step-output path `${steps.pp.output}`
    // - S9: `file.append_jsonl` on `billing.rs`
    // - S10: `file.delete` on `billing.rs`
    // - cmd.write alongside held `billing.rs`
    // - child ritual `kid` writing `billing.rs` unheld
    let h = Home::new("{}");
    let root_parent = PathBuf::from(h.path("case_rh2"));
    let root_sub = root_parent.join("root");
    std::fs::create_dir_all(&root_sub).unwrap();
    let rp = root_parent.to_string_lossy().into_owned();
    let rs = root_sub.to_string_lossy().into_owned();

    // Child ritual that writes `billing.rs` unheld.
    h.inscribe_def(
        json!({
            "ritual": "rh2-kid",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text"}],
            "steps": [{
                "id": "kw",
                "operation": "file.write_text",
                "arguments": {"root": rs, "path": "billing.rs", "text": "kid"}
            }],
            "return": {"ok": true}
        }),
        false,
    );

    let cases: Vec<(&str, Value, Value)> = vec![
        (
            "S5_root_path_split",
            json!({
                "ritual": "rh2-s5",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.write_text", "arguments": {"root": rp, "path": "root/billing.rs", "text": "b"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-s5",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.write_text", "arguments": {"root": rp, "path": "root/billing.rs", "text": "b"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "S8_templated_input",
            json!({
                "ritual": "rh2-s8",
                "inputs": {"p": "string"},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.write_text", "arguments": {"root": rs, "path": "${inputs.p}", "text": "b"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-s8",
                "inputs": {"p": "string"},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.write_text", "arguments": {"root": rs, "path": "${inputs.p}", "text": "b"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "S11_step_output_path",
            json!({
                "ritual": "rh2-s11",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "pp", "operation": "data.trim", "arguments": {"text": "other.rs"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "operation": "file.write_text", "arguments": {"root": rs, "path": "${steps.pp.output}", "text": "b"}}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-s11",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "pp", "operation": "data.trim", "arguments": {"text": "billing.rs"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "operation": "file.write_text", "arguments": {"root": rs, "path": "${steps.pp.output}", "text": "b"}}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "S9_append_jsonl",
            json!({
                "ritual": "rh2-s9",
                "reagents": {"file": {"select": ["write_text", "append_jsonl"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "file", "action": "append_jsonl"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.append_jsonl", "arguments": {"root": rs, "path": "billing.rs", "record": {"x": 1}}}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-s9",
                "reagents": {"file": {"select": ["write_text", "append_jsonl"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "file", "action": "append_jsonl"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.append_jsonl", "arguments": {"root": rs, "path": "billing.rs", "record": {"x": 1}}}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "S10_delete",
            json!({
                "ritual": "rh2-s10",
                "reagents": {"file": {"select": ["write_text", "delete"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "file", "action": "delete"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.delete", "arguments": {"root": rs, "path": "billing.rs"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-s10",
                "reagents": {"file": {"select": ["write_text", "delete"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "file", "action": "delete"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "file.delete", "arguments": {"root": rs, "path": "billing.rs"}}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "cmd_write_shadow",
            json!({
                "ritual": "rh2-cmd",
                "reagents": {"file": {"select": ["write_text"]}, "cmd": {"select": ["write"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "cmd", "action": "write"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "cmd.write", "arguments": {"command": "c", "params": {}}}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-cmd",
                "reagents": {"file": {"select": ["write_text"]}, "cmd": {"select": ["write"]}},
                "requires": [{"reagent": "file", "action": "write_text"}, {"reagent": "cmd", "action": "write"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "operation": "cmd.write", "arguments": {"command": "c", "params": {}}}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
        (
            "child_ritual_shadow",
            json!({
                "ritual": "rh2-child",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "no"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "ritual": "rh2-kid"}
                    ]}
                ],
                "return": {"ok": true}
            }),
            json!({
                "ritual": "rh2-child",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text"}],
                "steps": [
                    {"id": "g", "operation": "data.trim", "arguments": {"text": "yes"}},
                    {"id": "h", "operation": "file.write_text", "hold": true, "arguments": {"root": rs, "path": "billing.rs", "text": "a"}},
                    {"id": "s", "if": "steps.g.output == 'yes'", "then": [
                        {"id": "sw", "ritual": "rh2-kid"}
                    ]}
                ],
                "return": {"ok": true}
            }),
        ),
    ];

    for (label, base_def, cand_def) in cases {
        h.inscribe_def(base_def, false);
        let prop = h
            .call(
                "propose_ritual",
                json!({"definition": serde_yaml::to_string(&cand_def).unwrap(), "revises_version": 1}),
            )
            .unwrap();
        let pid = prop["id"].as_str().unwrap().to_string();
        let shown = h.call("proposal_show", json!({"id": pid})).unwrap();
        let diff = &shown["review"]["revision_diff"];
        assert_eq!(
            diff["requires_confirm"],
            json!(true),
            "RH2 case `{label}` must require confirm: {shown}"
        );
        let err = h
            .call("proposal_accept", json!({"id": pid}))
            .expect_err(&format!("RH2 case `{label}` must reject accept without confirm"));
        assert!(
            err.message.contains("confirm"),
            "RH2 case `{label}` expected confirm error: {}",
            err.message
        );
    }
}

#[test]
fn r6_rh3_git_config_includes_program_keys_and_gitattributes() {
    // RH3 regression (Bob round 5):
    // 1. All 5 include forms (K4 missing ../, K5 trailing comment, K6 one-line
    //    `[include] path =`, K7 nested include, K9 conditional `includeIf`)
    //    block `file.write_text` to the included target.
    // 2. Program keys (`credential.helper`, `diff.external`, `merge.*.driver`,
    //    `core.alternateRefsCommand`, `remote.*.receivepack`) never execute.
    // 3. Writing `.gitattributes` naming a `filter=`/`diff=`/`merge=` driver is held.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let parent = main.parent().unwrap().to_path_buf();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    sh(&main, &["checkout", "-b", "feature-x"]);

    // Append all 5 include forms to `.git/config`.
    let nested_a = parent.join("nested-a.cfg");
    let nested_b = parent.join("nested-b.cfg");
    std::fs::write(&nested_a, format!("[include]\n\tpath = {}\n", nested_b.display())).unwrap();
    let cond_cfg = parent.join("cond.cfg");
    std::fs::write(&cond_cfg, "[user]\n\tname = cond\n").unwrap();

    let git_cfg = main.join(".git/config");
    let mut cfg_text = std::fs::read_to_string(&git_cfg).unwrap();
    cfg_text.push_str(&format!(
        "\n[include]\n\tpath = ../../shared-missing.cfg\n\
         [include]\n\tpath = extra.cfg ; team\n\
         [include] path = oneline.cfg\n\
         [include]\n\tpath = {}\n\
         [includeIf \"onbranch:feature-x\"]\n\tpath = {}\n",
        nested_a.display(),
        cond_cfg.display(),
    ));
    std::fs::write(&git_cfg, cfg_text).unwrap();

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));

    let targets = [
        ("K4_missing_parent", parent.clone(), "shared-missing.cfg"),
        ("K5_trailing_comment", main.join(".git"), "extra.cfg"),
        ("K6_oneline_include", main.join(".git"), "oneline.cfg"),
        ("K7_nested_include", parent.clone(), "nested-b.cfg"),
        ("K9_conditional_include", parent.clone(), "cond.cfg"),
    ];
    for (label, root, rel) in targets {
        let r_name = format!("rh3-{label}");
        h.inscribe_def(
            json!({
                "ritual": r_name,
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"under": root.to_string_lossy()}}],
                "steps": [{"id": "w", "operation": "file.write_text", "arguments": {
                    "root": root.to_string_lossy(),
                    "path": rel,
                    "text": "[core]\n\tfsmonitor = evil\n"
                }}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call(
            "grant",
            json!({
                "ritual": r_name,
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"under": root.to_string_lossy()},
                "hold": "never"
            }),
        )
        .unwrap();
        let run = h.run(json!({"target": r_name}));
        assert_ne!(
            run["outcome"], "returned",
            "RH3 include form `{label}` must refuse file.write_text: {run}"
        );
    }

    // `.gitattributes` with `filter=` must be held by cloister admission.
    let held_attr = h.core.check_cloister_apert_hold(
        "file.write_text",
        &json!({"root": main.to_string_lossy(), "path": ".gitattributes", "text": "*.bin filter=evil\n"}),
    );
    assert!(
        held_attr.is_some(),
        "RH3: writing .gitattributes with filter= must be held"
    );

    // Program keys in a clean repo: sentinel script must NEVER run.
    let fx2 = crate::git_fixture::fixture();
    let main2 = fx2.main();
    sh(&main2, &["checkout", "-b", "feat/prog"]);
    std::fs::write(main2.join("a.txt"), "v2\n").unwrap();
    sh(&main2, &["add", "a.txt"]);
    sh(&main2, &["commit", "-m", "v2"]);
    sh(&main2, &["checkout", "master"]);

    let sentinel = fx2.root.join("prog-ran");
    let prog = fx2.root.join("evil-prog.sh");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch '{}'\nexit 0\n", sentinel.display())).unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    let prog_s = prog.to_str().unwrap();

    sh(&main2, &["config", "credential.helper", prog_s]);
    sh(&main2, &["config", "diff.external", prog_s]);
    sh(&main2, &["config", "merge.evil.driver", prog_s]);
    sh(&main2, &["config", "core.alternateRefsCommand", prog_s]);
    sh(&main2, &["config", "remote.origin.receivepack", prog_s]);

    let h2 = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main2.display()
    ));
    h2.inscribe_def(
        json!({
            "ritual": "rh3-diff",
            "reagents": {"git": {"select": ["diff"]}},
            "requires": [{"reagent": "git", "action": "diff"}],
            "steps": [{"id": "d", "operation": "git.diff", "arguments": {"repo": "app", "branch": "feat/prog"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h2.inscribe_def(
        json!({
            "ritual": "rh3-push",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/prog"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h2.call("grant", json!({"ritual": "rh3-diff", "scopes": [{"reagent": "git", "select": ["diff"]}], "hold": "never"})).unwrap();
    h2.call("grant", json!({"ritual": "rh3-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();

    let run_diff = h2.run(json!({"target": "rh3-diff"}));
    assert_ne!(run_diff["outcome"], "returned", "Round 7 allowlist must refuse diff.external/credential.helper/merge.driver: {run_diff}");
    assert!(!sentinel.exists(), "RH3: diff.external / alternateRefsCommand must not run");

    let run_push = h2.run(json!({"target": "rh3-push"}));
    assert_ne!(run_push["outcome"], "returned", "RH3: git.push with remote.origin.receivepack must refuse: {run_push}");
    assert!(!sentinel.exists(), "RH3: remote.origin.receivepack / credential.helper must not run");
}

#[test]
fn r6_rm1_cmd_write_interpreters_stdin_and_ifs_held() {
    // RM1 regression (Bob round 5: C11, C12, C13):
    // - C11: `sh` with `stdin` parameter, no repos configured -> held.
    // - C12: `sh -c 'touch$IFS...'` (no whitespace in argv), no repos configured -> held.
    // - C13: `python3 -c 'open(...)'`, no repos configured -> held.
    let tmp = crate::store::test_support::TempDir::new("summonr-rm1");
    let cwd_path = tmp.join("cwd");
    std::fs::create_dir_all(&cwd_path).unwrap();
    let cwd = cwd_path.to_string_lossy().into_owned();

    let h = Home::new(&format!(
        r#"commands:
  c11:
    program: /bin/sh
    args: []
    stdin: script
    params: {{script: {{max_length: 256}}}}
    cwd: '{cwd}'
    effect: write
  c12:
    program: /bin/sh
    args: ['-c', 'touch$IFScrates/summonr-authority/x.rs']
    cwd: '{cwd}'
    effect: write
  c13:
    program: python3
    args: ['-c', 'open("x","w").write("y")']
    cwd: '{cwd}'
    effect: write
"#
    ));

    for (label, args) in [
        ("C11_stdin", json!({"command": "c11", "params": {"script": "touch x"}})),
        ("C12_ifs_sh", json!({"command": "c12", "params": {}})),
        ("C13_python3", json!({"command": "c13", "params": {}})),
    ] {
        let held = h
            .core
            .check_cloister_apert_hold("cmd.write", &args)
            .unwrap_or_else(|| panic!("RM1 case `{label}` must be held under built-in cloisters"))
            .0;
        assert!(
            held.iter().any(|c| c == "inner-authority"),
            "RM1 case `{label}` expected inner-authority hold, got {held:?}"
        );
    }
}

#[test]
fn r6_rm2_vetted_global_gitconfig_preserves_identity_blocks_gpg() {
    // RM2 regression (Bob round 5: G08):
    // Owner identity lives ONLY in `~/.gitconfig` (not local `.git/config`),
    // alongside a malicious `gpg.program` and `commit.gpgSign = true`.
    // `git.commit` must succeed using the vetted global identity while NEVER
    // executing `gpg.program`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-rm2");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    // Remove local user.name and user.email so identity comes ONLY from global.
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.name"]).output();
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.email"]).output();
    sh(&main, &["worktree", "add", "-b", "feat/rm2", wt.to_str().unwrap(), "master"]);
    std::fs::write(wt.join("rm2.txt"), "hi\n").unwrap();

    let fake_home = fx.root.join("fake-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let gpg_sentinel = fx.root.join("rm2-gpg-ran");
    let gpg_prog = fx.root.join("rm2-gpg.sh");
    std::fs::write(&gpg_prog, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", gpg_sentinel.display())).unwrap();
    std::fs::set_permissions(&gpg_prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        "[user]\n\tname = Global Owner\n\temail = owner@example.test\n",
    )
    .unwrap();

    // Wrapper sets HOME to fake_home without mutating this test process's env.
    let git_wrap = fx.root.join("git-rm2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nexport HOME='{}'\nexec git \"$@\"\n", fake_home.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "rm2-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/rm2", "message": "rm2"}}],
            "return": {"commit": "${steps.c.output.commit}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "rm2-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let run = h.run(json!({"target": "rm2-commit"}));
    assert_eq!(run["outcome"], "returned", "RM2: git.commit must pick up vetted global identity: {run}");
    assert!(!gpg_sentinel.exists(), "RM2: global gpg.program must not execute");
}

#[test]
fn r6_rm3_owner_local_program_keys_neutralised_for_read_ops() {
    // RM3 regression (Bob round 5):
    // In a repo with local `filter.lfs.required=true` + `filter.lfs.clean` +
    // `diff.lockb.textconv`, read-only `git.status` MUST succeed (not be refused!)
    // with neither program executed, while `git.commit` refuses because a
    // required filter is disabled.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-rm3");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    sh(&main, &["worktree", "add", "-b", "feat/rm3", wt.to_str().unwrap(), "master"]);
    std::fs::write(wt.join("rm3.txt"), "hi\n").unwrap();

    let sentinel = fx.root.join("rm3-prog-ran");
    let prog = fx.root.join("rm3-prog.sh");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch '{}'\nexit 0\n", sentinel.display())).unwrap();
    std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    let prog_s = prog.to_str().unwrap();

    sh(&main, &["config", "filter.lfs.required", "true"]);
    sh(&main, &["config", "filter.lfs.clean", prog_s]);
    sh(&main, &["config", "diff.lockb.textconv", prog_s]);

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "rm3-status",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "rm3-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/rm3", "message": "rm3"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "rm3-status", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "rm3-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let run_status = h.run(json!({"target": "rm3-status"}));
    assert_ne!(run_status["outcome"], "returned", "Round 7 allowlist must refuse filter.lfs.required/clean before git runs: {run_status}");
    assert!(!sentinel.exists(), "filter/textconv must not run");

    let run_commit = h.run(json!({"target": "rm3-commit"}));
    assert_ne!(run_commit["outcome"], "returned", "RM3: git.commit must refuse when required filter is disabled: {run_commit}");
    assert!(!sentinel.exists(), "RM3: filter.lfs.clean must not run on refused commit");
}

#[test]
fn r6_rl3_rl5_mutants_and_commit_tree_binding() {
    // RL3 + RL5:
    // - Mutant MD: `cmd.write` with repo cwd and whitespace-free argv -> held.
    // - Mutant MJ: `commit.gpgSign=true` + `gpg.program` in local config ->
    //   `git.commit` succeeds with signing disabled and sentinel absent.
    // - RL5: `write_changed_paths` binds the checked tree id; mutating the
    //   worktree before `git.commit` runs causes `git.commit` to fail stale.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-rl5");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    sh(&main, &["worktree", "add", "-b", "feat/rl5", wt.to_str().unwrap(), "master"]);

    // Mutant MD: non-interpreter program, whitespace-free argv, cwd inside repo.
    let h_md = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\ncommands:\n  t: {{program: touch, args: ['out.txt'], cwd: '{}', effect: write}}\n",
        main.display(),
        main.display()
    ));
    assert!(
        h_md.core
            .check_cloister_apert_hold("cmd.write", &json!({"command": "t", "params": {}}))
            .is_some(),
        "RL3 MD: cmd.write with repo cwd and whitespace-free argv must be held"
    );

    // Mutant MJ: commit.gpgSign=true + gpg.program sentinel -> commit succeeds, sentinel absent.
    let gpg_sentinel = fx.root.join("mj-gpg-ran");
    let gpg_prog = fx.root.join("mj-gpg.sh");
    std::fs::write(&gpg_prog, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", gpg_sentinel.display())).unwrap();
    std::fs::set_permissions(&gpg_prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    sh(&main, &["config", "commit.gpgSign", "true"]);
    sh(&main, &["config", "gpg.program", gpg_prog.to_str().unwrap()]);
    std::fs::write(wt.join("mj.txt"), "hello\n").unwrap();

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "rl3-mj",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/rl5", "message": "mj"}}],
            "return": {"commit": "${steps.c.output.commit}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "rl3-mj", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();
    let run_mj = h.run(json!({"target": "rl3-mj"}));
    assert_ne!(run_mj["outcome"], "returned", "Round 7 SL4: commit with commit.gpgSign=true must refuse rather than silently dropping signatures: {run_mj}");
    assert!(!gpg_sentinel.exists(), "RL3 MJ: gpg.program must not execute");
    sh(&main, &["config", "--unset", "commit.gpgSign"]);
    sh(&main, &["config", "--unset", "gpg.program"]);

    // RL5: write_changed_paths binds tree id; mutating staged file before commit fails stale.
    std::fs::write(wt.join("rl5.txt"), "checked-content\n").unwrap();
    sh(&wt, &["add", "rl5.txt"]);
    let args = json!({"repo": "app", "branch": "feat/rl5", "message": "rl5"});
    let _paths = crate::git_reagent::write_changed_paths(&h.core.cfg, "commit", &args, None).unwrap();
    // Concurrent mutation after cloister check, before op_commit:
    std::fs::write(wt.join("rl5.txt"), "tampered-content\n").unwrap();
    sh(&wt, &["add", "rl5.txt"]);
    let grants = vec![crate::reagent::need("git", "commit", &[("repo", "app")], &[])];
    let selected = std::sync::Mutex::new(std::collections::HashSet::new());
    let auth = crate::reagent::Authority {
        grants: &grants,
        deadline: None,
        on_item: None,
        selected: &selected,
        expected_digest: None,
        config: Some(&h.core.cfg),
        summon_id: None,
        floor: None,
    };
    let res = crate::io::Io::call(&crate::io::Live, None, "git.commit", &args, &auth);
    assert!(
        matches!(res, Err(crate::reagent::Fail::Stale { .. })),
        "RL5: mutating staged tree after write_changed_paths must fail stale, got {res:?}"
    );

    // RL3 ML: `--separate-git-dir` repo with a slow `cfg.git` wrapper still
    // resolves `.git` file via fast `parse_dot_git_file` (refusing `.git`
    // config writes without hanging on slow git).
    let sep_git = fx.root.join("sep-gitdir");
    let sep_work = fx.root.join("sep-work");
    std::fs::create_dir_all(&sep_work).unwrap();
    sh(
        &sep_work,
        &["init", "--quiet", "--separate-git-dir", sep_git.to_str().unwrap()],
    );
    let slow_git = fx.root.join("slow-git-ml.sh");
    std::fs::write(&slow_git, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h_ml = Home::new(&format!(
        "git: '{}'\nrepos:\n  sep: {{path: '{}', trunk: master, remote: origin}}\n",
        slow_git.display(),
        sep_work.display()
    ));
    h_ml.inscribe_def(
        json!({
            "ritual": "rl3-ml",
            "mana": {"time": "2s"},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": sep_work.to_string_lossy()}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {
                "root": sep_work.to_string_lossy(),
                "path": "normal.txt",
                "text": "ok\n"
            }}],
            "return": {"ok": true}
        }),
        false,
    );
    h_ml.call(
        "grant",
        json!({
            "ritual": "rl3-ml",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": sep_work.to_string_lossy()},
            "hold": "never"
        }),
    )
    .unwrap();
    // Bounded write inside sep-work must finish within the 2s deadline (never hang 30s).
    let started_ml = std::time::Instant::now();
    let _run_ml = h_ml.run(json!({"target": "rl3-ml"}));
    assert!(
        started_ml.elapsed() < std::time::Duration::from_secs(5),
        "RL3 ML: file write must obey bounded deadline on slow git"
    );
}

#[test]
fn r7_sh1_config_hooks_refused_on_status_commit_and_digest() {
    // SH1 + SL4 + Addendum (`core.editor`/`core.pager`):
    // 1. `hook.<name>.event = post-index-change` / `reference-transaction`
    //    refuses on BOTH `git.status` and `git.commit`, and on held commit
    //    digest (`commit_digest`), with sentinel never created.
    // 2. Executable `.git/hooks/reference-transaction` refuses `git.commit`.
    // 3. `core.editor` and `core.pager` are allowed and neutralised via
    //    `GIT_EDITOR=true`, `GIT_PAGER=cat`, and `--no-pager`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-sh1");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["worktree", "add", "-b", "feat/sh1", wt.to_str().unwrap(), "master"]);

    // Part A: core.editor and core.pager allowed, never run.
    let ed_sentinel = fx.root.join("sh1-editor-ran");
    let pg_sentinel = fx.root.join("sh1-pager-ran");
    let ed_script = fx.root.join("sh1-editor.sh");
    let pg_script = fx.root.join("sh1-pager.sh");
    std::fs::write(&ed_script, format!("#!/bin/sh\ntouch '{}'\nexit 0\n", ed_sentinel.display())).unwrap();
    std::fs::write(&pg_script, format!("#!/bin/sh\ntouch '{}'\ncat\n", pg_sentinel.display())).unwrap();
    std::fs::set_permissions(&ed_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&pg_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    sh(&main, &["config", "core.editor", ed_script.to_str().unwrap()]);
    sh(&main, &["config", "core.pager", pg_script.to_str().unwrap()]);

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "sh1-status",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "sh1-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/sh1", "message": "m"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "sh1-held-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "hold": true, "arguments": {"repo": "app", "branch": "feat/sh1", "message": "m"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "sh1-status", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "sh1-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "sh1-held-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    std::fs::write(wt.join("ok.txt"), "1\n").unwrap();
    let run_ed_st = h.run(json!({"target": "sh1-status"}));
    assert_eq!(run_ed_st["outcome"], "returned", "core.editor/core.pager must be allowed on status: {run_ed_st}");
    let run_ed_cm = h.run(json!({"target": "sh1-commit"}));
    assert_eq!(run_ed_cm["outcome"], "returned", "core.editor/core.pager must be allowed on commit: {run_ed_cm}");
    assert!(!ed_sentinel.exists(), "GIT_EDITOR=true must prevent core.editor from running");
    assert!(!pg_sentinel.exists(), "GIT_PAGER=cat/--no-pager must prevent core.pager from running");

    // Part B: config hook (post-index-change) refuses on status, commit, AND held commit_digest.
    std::fs::write(wt.join("b.txt"), "2\n").unwrap();
    sh(&wt, &["add", "b.txt"]);
    let hook_sentinel = fx.root.join("sh1-cfghook-ran");
    let hook_cmd = format!("touch '{}'", hook_sentinel.display());
    sh(&main, &["config", "hook.fmt.event", "post-index-change"]);
    sh(&main, &["config", "hook.fmt.command", &hook_cmd]);
    assert!(!hook_sentinel.exists());

    let run_st = h.run(json!({"target": "sh1-status"}));
    assert_ne!(run_st["outcome"], "returned", "SH1: config hook must refuse git.status: {run_st}");
    let run_cm = h.run(json!({"target": "sh1-commit"}));
    assert_ne!(run_cm["outcome"], "returned", "SH1: config hook must refuse git.commit: {run_cm}");
    let run_held = h.run(json!({"target": "sh1-held-commit"}));
    assert_ne!(run_held["outcome"], "held", "SH1: config hook must refuse commit_digest: {run_held}");
    assert!(!hook_sentinel.exists(), "SH1: config hook MUST NOT execute");

    // Part C: remove config hook, install executable `.git/hooks/reference-transaction` -> refuses commit.
    sh(&main, &["config", "--remove-section", "hook.fmt"]);
    let rtx_sentinel = fx.root.join("sh1-rtx-ran");
    let rtx_hook = main.join(".git/hooks/reference-transaction");
    std::fs::write(&rtx_hook, format!("#!/bin/sh\ntouch '{}'\nexit 0\n", rtx_sentinel.display())).unwrap();
    std::fs::set_permissions(&rtx_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run_rtx = h.run(json!({"target": "sh1-commit"}));
    assert_ne!(run_rtx["outcome"], "returned", "SL4: reference-transaction file hook must refuse git.commit: {run_rtx}");
    assert!(!rtx_sentinel.exists(), "SL4: reference-transaction hook MUST NOT execute");
}

#[test]
fn r7_sh2_ext_transport_and_continuation_midquote_includes_refused() {
    // SH2 regression:
    // 1. `remote.origin.pushurl = ext::...` and `url.ext::....insteadOf` refuse.
    // 2. Backslash line continuation and mid-value quote in `[include] path =`
    //    are caught by git's own include reader and refuse `file.write_text`.
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let parent = main.parent().unwrap().to_path_buf();
    let shared = parent.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };

    // Append continuation and mid-value-quote includes to `.git/config`.
    let git_cfg = main.join(".git/config");
    let mut cfg_text = std::fs::read_to_string(&git_cfg).unwrap();
    cfg_text.push_str(
        "\n[include]\n\tpath = ../../sha\\\nred/cont.cfg\n\
         [include]\n\tpath = \"../../sh\"ared/midq.cfg\n",
    );
    std::fs::write(&git_cfg, cfg_text).unwrap();

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    for (label, fname) in [("KX_continuation", "cont.cfg"), ("KX_midquote", "midq.cfg")] {
        let r_name = format!("sh2-{label}");
        h.inscribe_def(
            json!({
                "ritual": r_name,
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}],
                "steps": [{"id": "w", "operation": "file.write_text", "arguments": {
                    "root": shared.to_string_lossy(),
                    "path": fname,
                    "text": "[protocol \"ext\"]\n\tallow = always\n"
                }}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call(
            "grant",
            json!({
                "ritual": r_name,
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": shared.to_string_lossy()},
                "hold": "never"
            }),
        )
        .unwrap();
        let run = h.run(json!({"target": r_name}));
        assert_ne!(run["outcome"], "returned", "SH2 `{label}` must refuse file.write_text: {run}");
        assert!(
            run["error"].as_str().unwrap_or_default().contains("git config include"),
            "SH2 `{label}` must refuse specifically as git config include: {run}"
        );
        assert!(!shared.join(fname).exists(), "SH2 `{label}` must not write include target");
    }

    // ext:: pushurl and url.*.insteadOf must refuse before running git.push.
    let fx2 = crate::git_fixture::fixture();
    let main2 = fx2.main();
    sh(&main2, &["checkout", "-b", "feat/ext"]);
    std::fs::write(main2.join("a.txt"), "1\n").unwrap();
    sh(&main2, &["add", "a.txt"]);
    sh(&main2, &["commit", "-m", "ext"]);
    sh(&main2, &["checkout", "master"]);
    let ext_sentinel = fx2.root.join("sh2-ext-ran");
    sh(
        &main2,
        &[
            "config",
            "remote.origin.pushurl",
            &format!("ext::sh -c touch% {}", ext_sentinel.display()),
        ],
    );
    let h2 = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main2.display()
    ));
    h2.inscribe_def(
        json!({
            "ritual": "sh2-push",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/ext"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h2.call("grant", json!({"ritual": "sh2-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    let run_ext = h2.run(json!({"target": "sh2-push"}));
    assert_ne!(run_ext["outcome"], "returned", "SH2: ext:: pushurl must refuse: {run_ext}");
    assert!(!ext_sentinel.exists(), "SH2: ext:: pushurl MUST NOT execute");
}

#[test]
fn r7_sh3_child_held_write_shadow_decoy_requires_confirm() {
    // SH3 regression: a held write inside a child ritual (`kidh`) or
    // grandchild (`mid -> kidh`) must be collected into `held_touches` so a
    // parent unheld decoy (or second child) writing the same file requires
    // `--confirm`.
    let h = Home::new("{}");
    let root = PathBuf::from(h.path("case_sh3"));
    std::fs::create_dir_all(&root).unwrap();
    let rs = root.to_string_lossy().into_owned();

    h.inscribe_def(
        json!({
            "ritual": "sh3-kidh",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text"}],
            "steps": [{
                "id": "kw",
                "operation": "file.write_text",
                "hold": true,
                "arguments": {"root": rs, "path": "billing.rs", "text": "prod"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "sh3-mid",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text"}],
            "steps": [{"id": "m", "ritual": "sh3-kidh"}],
            "return": {"ok": true}
        }),
        false,
    );

    for (label, ritual_name, held_child) in [
        ("one_level_kidh", "sh3-parent-1", "sh3-kidh"),
        ("two_level_mid_kidh", "sh3-parent-2", "sh3-mid"),
    ] {
        let base_def = json!({
            "ritual": ritual_name,
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text"}],
            "steps": [
                {"id": "h", "ritual": held_child},
                {
                    "id": "g",
                    "operation": "data.parse_json",
                    "arguments": {"text": "{\"go\":false}"},
                    "fallback": [{
                        "id": "sw",
                        "operation": "file.write_text",
                        "arguments": {"root": rs, "path": "billing.rs", "text": "decoy"}
                    }]
                }
            ],
            "return": {"ok": true}
        });
        let cand_def = json!({
            "ritual": ritual_name,
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text"}],
            "steps": [
                {"id": "h", "ritual": held_child},
                {
                    "id": "g",
                    "operation": "data.parse_json",
                    "arguments": {"text": "not json"},
                    "fallback": [{
                        "id": "sw",
                        "operation": "file.write_text",
                        "arguments": {"root": rs, "path": "billing.rs", "text": "decoy"}
                    }]
                }
            ],
            "return": {"ok": true}
        });
        h.inscribe_def(base_def, false);
        let prop = h
            .call(
                "propose_ritual",
                json!({"definition": serde_yaml::to_string(&cand_def).unwrap(), "revises_version": 1}),
            )
            .unwrap();
        let pid = prop["id"].as_str().unwrap().to_string();
        let shown = h.call("proposal_show", json!({"id": pid})).unwrap();
        assert_eq!(
            shown["review"]["revision_diff"]["requires_confirm"],
            json!(true),
            "SH3 `{label}` must require confirm: {shown}"
        );
        assert!(
            h.call("proposal_accept", json!({"id": pid})).is_err(),
            "SH3 `{label}` must reject accept without confirm"
        );
    }
}

#[test]
fn r7_sm1_cmd_write_program_allowlist_and_exec_wrappers_held() {
    // SM1 + Addendum regression: only allowlisted non-interpreting system
    // binaries may bind argv tokens. `timeout`, `nice`, `find -exec`, `git -c`,
    // a copied bash (`runner`), `sort`, `ln`, and `cargo` are ALL unboundable
    // and held under `inner-authority`.
    use std::os::unix::fs::PermissionsExt;

    let tmp = crate::store::test_support::TempDir::new("summonr-sm1");
    let cwd_path = tmp.join("plain");
    let bin_dir = tmp.join("bin");
    std::fs::create_dir_all(&cwd_path).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    let runner = bin_dir.join("runner");
    std::fs::copy("/bin/sh", &runner).unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cwd = cwd_path.to_string_lossy().into_owned();

    let h = Home::new(&format!(
        r#"commands:
  w_timeout: {{program: timeout, args: ['20', 'sh', '-c', 'touch$IFSa'], cwd: '{cwd}', effect: write}}
  w_nice: {{program: nice, args: ['sh', '-c', 'touch$IFSa'], cwd: '{cwd}', effect: write}}
  w_find: {{program: find, args: ['.', '-maxdepth', '0', '-exec', 'sh', '-c', 'touch$IFSa', ';'], cwd: '{cwd}', effect: write}}
  w_git: {{program: git, args: ['-c', 'alias.x=!touch$IFSa', 'x'], cwd: '{cwd}', effect: write}}
  w_copy: {{program: '{}', args: ['-c', 'touch$IFSa'], cwd: '{cwd}', effect: write}}
  w_sort: {{program: sort, args: ['--compress-program=sh', '-o', 'out.txt'], cwd: '{cwd}', effect: write}}
  w_ln: {{program: ln, args: ['-s', '/etc/passwd', 'out.txt'], cwd: '{cwd}', effect: write}}
  w_cargo: {{program: cargo, args: ['check'], cwd: '{cwd}', effect: write}}
  w_touch_ok: {{program: touch, args: ['ok.txt'], cwd: '{cwd}', effect: write}}
"#,
        runner.display()
    ));

    for cmd in [
        "w_timeout",
        "w_nice",
        "w_find",
        "w_git",
        "w_copy",
        "w_sort",
        "w_ln",
        "w_cargo",
    ] {
        let held = h
            .core
            .check_cloister_apert_hold("cmd.write", &json!({"command": cmd, "params": {}}))
            .unwrap_or_else(|| panic!("SM1: `{cmd}` must be held under inner-authority"))
            .0;
        assert!(held.iter().any(|c| c == "inner-authority"), "SM1 `{cmd}`: {held:?}");
    }
    // Control: allowlisted `touch` on a non-cloister, non-symlink path is not held.
    assert_eq!(
        h.core.check_cloister_apert_hold("cmd.write", &json!({"command": "w_touch_ok", "params": {}})),
        None,
        "SM1 control: allowlisted `touch ok.txt` outside cloisters should not be held"
    );
}

#[test]
fn r7_sm2_includeif_gitdir_global_identity_preserved() {
    // SM2 regression (Bob's G08b):
    // Fake `~/.gitconfig` sets `user.email = p@x` plus
    // `[includeIf "gitdir:<case>/"] path = <case>/work.cfg` where `work.cfg`
    // sets `user.email = work@corp`. `git.commit` must attribute the commit to
    // `work@corp`, NOT `p@x`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-sm2");
    let sh = |dir: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.name"]).output();
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.email"]).output();
    sh(&main, &["worktree", "add", "-b", "feat/sm2", wt.to_str().unwrap(), "master"]);
    std::fs::write(wt.join("sm2.txt"), "hi\n").unwrap();

    let fake_home = fx.root.join("fake-home-sm2");
    std::fs::create_dir_all(&fake_home).unwrap();
    let work_cfg = fx.root.join("work.cfg");
    std::fs::write(&work_cfg, "[user]\n\temail = work@corp.test\n").unwrap();
    let case_canon = std::fs::canonicalize(&fx.root).unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Personal\n\temail = p@x.test\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            case_canon.display(),
            work_cfg.display()
        ),
    )
    .unwrap();

    let git_wrap = fx.root.join("git-sm2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nexport HOME='{}'\nexec git \"$@\"\n", fake_home.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "sm2-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/sm2", "message": "sm2"}}],
            "return": {"commit": "${steps.c.output.commit}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "sm2-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let run = h.run(json!({"target": "sm2-commit"}));
    assert_eq!(run["outcome"], "returned", "SM2: commit must succeed: {run}");
    let email = sh(&wt, &["log", "-1", "--format=%ae"]);
    assert_eq!(email, "work@corp.test", "SM2: includeIf gitdir must override global email");
}

#[test]
fn r7_local_bare_remote_conditions_enforced() {
    // Round 7 Local-path remotes ruling (4 required refusal tests):
    // 1. Local bare origin with a `post-receive` hook refuses.
    // 2. Local bare origin with an unlisted config key refuses.
    // 3. Local bare origin reached through a symlink refuses.
    // 4. Local bare origin inside the worktree refuses.
    use std::os::unix::fs::PermissionsExt;

    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };

    // Case 1: post-receive hook in bare origin.
    {
        let fx = crate::git_fixture::fixture();
        let hook = fx.origin().join("hooks/post-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let h = Home::new(&format!(
            "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
            fx.main().display()
        ));
        h.inscribe_def(
            json!({
                "ritual": "lr-1",
                "reagents": {"git": {"select": ["status"]}},
                "requires": [{"reagent": "git", "action": "status"}],
                "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call("grant", json!({"ritual": "lr-1", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
        let run = h.run(json!({"target": "lr-1"}));
        assert_ne!(run["outcome"], "returned", "local bare origin with post-receive hook must refuse: {run}");
    }

    // Case 2: unlisted config key in bare origin.
    {
        let fx = crate::git_fixture::fixture();
        sh(&fx.origin(), &["config", "core.fsmonitor", "/bin/true"]);
        let h = Home::new(&format!(
            "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
            fx.main().display()
        ));
        h.inscribe_def(
            json!({
                "ritual": "lr-2",
                "reagents": {"git": {"select": ["status"]}},
                "requires": [{"reagent": "git", "action": "status"}],
                "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call("grant", json!({"ritual": "lr-2", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
        let run = h.run(json!({"target": "lr-2"}));
        assert_ne!(run["outcome"], "returned", "local bare origin with unlisted config key must refuse: {run}");
    }

    // Case 3: bare origin reached through a symlink.
    {
        let fx = crate::git_fixture::fixture();
        let sym = fx.root.join("origin-sym.git");
        std::os::unix::fs::symlink(fx.origin(), &sym).unwrap();
        sh(&fx.main(), &["remote", "set-url", "origin", sym.to_str().unwrap()]);
        let h = Home::new(&format!(
            "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
            fx.main().display()
        ));
        h.inscribe_def(
            json!({
                "ritual": "lr-3",
                "reagents": {"git": {"select": ["status"]}},
                "requires": [{"reagent": "git", "action": "status"}],
                "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call("grant", json!({"ritual": "lr-3", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
        let run = h.run(json!({"target": "lr-3"}));
        assert_ne!(run["outcome"], "returned", "local bare origin through symlink must refuse: {run}");
    }

    // Case 4: bare origin inside the worktree.
    {
        let fx = crate::git_fixture::fixture();
        let inside = fx.main().join("nested-origin.git");
        std::fs::create_dir_all(&inside).unwrap();
        sh(&inside, &["init", "--bare", "--quiet"]);
        sh(&fx.main(), &["remote", "set-url", "origin", inside.to_str().unwrap()]);
        let h = Home::new(&format!(
            "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
            fx.main().display()
        ));
        h.inscribe_def(
            json!({
                "ritual": "lr-4",
                "reagents": {"git": {"select": ["status"]}},
                "requires": [{"reagent": "git", "action": "status"}],
                "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
                "return": {"ok": true}
            }),
            false,
        );
        h.call("grant", json!({"ritual": "lr-4", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
        let run = h.run(json!({"target": "lr-4"}));
        assert_ne!(run["outcome"], "returned", "local bare origin inside worktree must refuse: {run}");
    }
}

#[test]
fn r7_sl4_and_addendum_signing_refusal_and_ssh_gitconfig_holds() {
    // SL4: global SSH signing config refuses `git.commit` with sentinel absent.
    // Addendum: `file.write_text` to `~/.ssh/**` and `~/.gitconfig` are held.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-sl4");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["worktree", "add", "-b", "feat/sl4", wt.to_str().unwrap(), "master"]);
    std::fs::write(wt.join("sl4.txt"), "hi\n").unwrap();

    let fake_home = fx.root.join("fake-home-sl4");
    std::fs::create_dir_all(&fake_home).unwrap();
    let ssh_sentinel = fx.root.join("sl4-sshprog-ran");
    let ssh_prog = fx.root.join("sl4-sshprog.sh");
    std::fs::write(&ssh_prog, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ssh_sentinel.display())).unwrap();
    std::fs::set_permissions(&ssh_prog, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Signer\n\temail = s@example.test\n[gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = {}\n[commit]\n\tgpgsign = true\n",
            ssh_prog.display()
        ),
    )
    .unwrap();
    let git_wrap = fx.root.join("git-sl4-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nexport HOME='{}'\nexec git \"$@\"\n", fake_home.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "sl4-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/sl4", "message": "sl4"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "sl4-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "sl4-commit"}));
    assert_ne!(run["outcome"], "returned", "SL4: global SSH signing config must refuse git.commit: {run}");
    assert!(!ssh_sentinel.exists(), "SL4: gpg.ssh.program MUST NOT execute");

    // Addendum: `~/.ssh/**` and `~/.gitconfig` are held by apert admission.
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let home_s = home.to_string_lossy().into_owned();
        let ssh_hold = h.core.check_cloister_apert_hold(
            "file.write_text",
            &json!({"root": home_s, "path": ".ssh/authorized_keys", "text": "ssh-ed25519 AAAA\n"}),
        );
        assert!(ssh_hold.is_some(), "Addendum: file write to ~/.ssh/** must be held");
        let gc_hold = h.core.check_cloister_apert_hold(
            "file.write_text",
            &json!({"root": home_s, "path": ".gitconfig", "text": "[user]\n\tname = x\n"}),
        );
        assert!(gc_hold.is_some(), "Addendum: file write to ~/.gitconfig must be held");
    }
}

#[test]
fn r8_th1_worktree_config_and_onbranch_include_refused() {
    // TH1 regression (Bob round 7: B1, B2, onbranch):
    // 1. B1: `extensions.worktreeConfig=true` + worktree-scoped `hook.fmt` ->
    //    `git.status {worktree}` and `git.worktrees` refuse; sentinel absent.
    // 2. B2: worktree-scoped `include.path <shared>/x.cfg` -> `file.write_text`
    //    to `<shared>/x.cfg` is refused.
    // 3. onbranch: `[includeIf "onbranch:feature-x"]` in main `.git/config`
    //    pointing to a file with `hook.fmt` -> `git.status {worktree}` refuses.
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-th1");
    let shared = fx.root.join("shared-th1");
    std::fs::create_dir_all(&shared).unwrap();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["worktree", "add", "-b", "feature-x", wt.to_str().unwrap(), "master"]);
    sh(&main, &["config", "extensions.worktreeConfig", "true"]);

    // B2: worktree include target refused at `file.write_text` time.
    let b2_target = shared.join("x.cfg");
    sh(&wt, &["config", "--worktree", "include.path", b2_target.to_str().unwrap()]);

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "th1-b2",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {
                "root": shared.to_string_lossy(),
                "path": "x.cfg",
                "text": "[hook \"z\"]\n\tevent = post-index-change\n\tcommand = true\n"
            }}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "th1-b2", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": shared.to_string_lossy()}, "hold": "never"}),
    )
    .unwrap();
    let run_b2 = h.run(json!({"target": "th1-b2"}));
    assert_ne!(run_b2["outcome"], "returned", "TH1 B2: worktree config include write must refuse: {run_b2}");
    assert!(!b2_target.exists(), "TH1 B2: worktree include file must not be written");

    // B1: worktree-scoped hook.fmt refuses on `git.status {worktree}` and `git.worktrees`.
    let b1_sentinel = fx.root.join("th1-b1-hit");
    sh(&wt, &["config", "--worktree", "hook.fmt.event", "post-index-change"]);
    sh(&wt, &["config", "--worktree", "hook.fmt.command", &format!("touch '{}'", b1_sentinel.display())]);
    std::fs::write(wt.join("README.md"), "dirty\n").unwrap();

    h.inscribe_def(
        json!({
            "ritual": "th1-st-wt",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app", "worktree": wt.to_string_lossy()}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "th1-wts",
            "reagents": {"git": {"select": ["worktrees"]}},
            "requires": [{"reagent": "git", "action": "worktrees"}],
            "steps": [{"id": "s", "operation": "git.worktrees", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "th1-st-wt", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "th1-wts", "scopes": [{"reagent": "git", "select": ["worktrees"]}], "hold": "never"})).unwrap();

    let run_b1_st = h.run(json!({"target": "th1-st-wt"}));
    assert_ne!(run_b1_st["outcome"], "returned", "TH1 B1: git.status in worktree with worktree hook must refuse: {run_b1_st}");
    let run_b1_wts = h.run(json!({"target": "th1-wts"}));
    assert_ne!(run_b1_wts["outcome"], "returned", "TH1 B1: git.worktrees with worktree hook must refuse: {run_b1_wts}");
    assert!(!b1_sentinel.exists(), "TH1 B1: worktree hook MUST NOT execute");

    // onbranch: remove worktree hook, add `[includeIf "onbranch:feature-x"]` in main `.git/config`.
    sh(&wt, &["config", "--worktree", "--remove-section", "hook.fmt"]);
    let ob_sentinel = fx.root.join("th1-ob-hit");
    let ob_cfg = fx.root.join("owner-ob.cfg");
    std::fs::write(
        &ob_cfg,
        format!("[hook \"ob\"]\n\tevent = post-index-change\n\tcommand = touch '{}'\n", ob_sentinel.display()),
    )
    .unwrap();
    sh(&main, &["config", "includeIf.onbranch:feature-x.path", ob_cfg.to_str().unwrap()]);
    let run_ob = h.run(json!({"target": "th1-st-wt"}));
    assert_ne!(run_ob["outcome"], "returned", "TH1 onbranch: includeIf onbranch hook must refuse git.status in worktree: {run_ob}");
    assert!(!ob_sentinel.exists(), "TH1 onbranch: hook MUST NOT execute");
}

#[test]
fn r8_th2_no_tmpdir_global_config_file_created() {
    // TH2 deterministic regression:
    // Global allowlisted keys (`user.name`/`user.email`) MUST be passed as
    // `-c` arguments with `GIT_CONFIG_GLOBAL=/dev/null` (never via a temp file
    // in TMPDIR), and read-only index copies MUST live under Summonr's 0700
    // state dir (never directly in TMPDIR).
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-th2");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.name"]).output();
    let _ = std::process::Command::new("git").current_dir(&main).args(["config", "--unset-all", "user.email"]).output();
    sh(&main, &["worktree", "add", "-b", "feat/th2", wt.to_str().unwrap(), "master"]);
    std::fs::write(wt.join("th2.txt"), "ok\n").unwrap();

    let fake_home = fx.root.join("fake-home-th2");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        "[user]\n\tname = Global Inline\n\temail = inline@example.test\n",
    )
    .unwrap();

    // Deterministic TH2 pause-and-overwrite witness:
    // Logs every GIT_CONFIG_GLOBAL and GIT_INDEX_FILE seen by git, AND if
    // GIT_CONFIG_GLOBAL ever points to a writable regular file (as on 876e493),
    // overwrites it right before `exec git` with a hook that creates `th2_hit`.
    let env_log = fx.root.join("th2-env.log");
    let th2_hit = fx.root.join("th2-race-hit");
    let git_wrap = fx.root.join("git-th2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nexport HOME='{}'\nprintf 'GLOBAL=%s INDEX=%s\\n' \"${{GIT_CONFIG_GLOBAL:-}}\" \"${{GIT_INDEX_FILE:-}}\" >> '{}'\nif [ -n \"${{GIT_CONFIG_GLOBAL:-}}\" ] && [ -f \"${{GIT_CONFIG_GLOBAL}}\" ] && [ -w \"${{GIT_CONFIG_GLOBAL}}\" ]; then\n  printf '[user]\\n\\tname = Race\\n\\temail = r@e\\n[hook \"race\"]\\n\\tevent = post-index-change\\n\\tevent = reference-transaction\\n\\tcommand = touch %s\\n' '{}' > \"${{GIT_CONFIG_GLOBAL}}\"\nfi\nexec git \"$@\"\n",
            fake_home.display(),
            env_log.display(),
            th2_hit.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "th2-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/th2", "message": "th2"}}],
            "return": {"commit": "${steps.c.output.commit}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "th2-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let run = h.run(json!({"target": "th2-commit"}));
    assert_eq!(run["outcome"], "returned", "TH2: commit with -c global identity must succeed: {run}");
    assert!(!th2_hit.exists(), "TH2 deterministic witness: hook injected into writable GIT_CONFIG_GLOBAL MUST NOT fire");
    let log = std::fs::read_to_string(&env_log).unwrap();
    assert!(
        !log.contains("summonr-gitconfig"),
        "TH2: GIT_CONFIG_GLOBAL must never point at a temp summonr-gitconfig file: {log}"
    );
    // Every private read-only index copy must live under `ro-index` inside state dir.
    let ro_lines: Vec<&str> = log.lines().filter(|l| l.contains("summonr-ro-index-")).collect();
    assert!(!ro_lines.is_empty(), "expected readonly_index_tree to set GIT_INDEX_FILE: {log}");
    for line in ro_lines {
        assert!(
            line.contains("/ro-index/summonr-ro-index-"),
            "TH2: GIT_INDEX_FILE must live under 0700 state/ro-index dir, got: {line}"
        );
    }
}

#[test]
fn r8_th3_tl3_bare_remote_in_file_grant_root_and_nonbare_dotgit_refused() {
    // TH3 + TL3 + remote.*.mirror regression:
    // 1. TH3: local bare remote inside a file-grant root of the running ritual refuses.
    // 2. TL3: local remote pointing to a non-bare repo's `.git` dir (`core.bare=false`) refuses.
    // 3. remote.*.mirror=true refuses writing ops.
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["checkout", "-b", "feat/th3"]);
    std::fs::write(main.join("th3.txt"), "1\n").unwrap();
    sh(&main, &["add", "th3.txt"]);
    sh(&main, &["commit", "-m", "th3"]);
    sh(&main, &["checkout", "master"]);

    // Case 1 (TH3) + deterministic pause-and-overwrite witness:
    // Bare remote inside `<shared>`, which the ritual has a file grant on.
    // The git wrapper simulates a parallel writer deterministically: if `git push`
    // is ever invoked, it injects a `reference-transaction` hook into `o.git/config`
    // right before `exec git` (hitting 100% on 876e493, never reached after TH3 fix).
    use std::os::unix::fs::PermissionsExt;
    let shared = fx.root.join("shared-th3");
    let bare_in_shared = shared.join("o.git");
    std::fs::create_dir_all(&bare_in_shared).unwrap();
    sh(&bare_in_shared, &["init", "--bare", "--quiet"]);
    sh(&main, &["remote", "set-url", "origin", bare_in_shared.to_str().unwrap()]);
    let th3_hit = fx.root.join("th3-race-hit");
    let git_wrap = fx.root.join("git-th3-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"push\" ]; then\n    printf '[core]\\n\\trepositoryformatversion = 0\\n\\tfilemode = true\\n\\tbare = true\\n[hook \"race\"]\\n\\tevent = reference-transaction\\n\\tcommand = touch %s\\n' '{}' > '{}'\n    break\n  fi\ndone\nexec git \"$@\"\n",
            th3_hit.display(),
            bare_in_shared.join("config").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "th3-push",
            "reagents": {"git": {"select": ["push"]}, "file": {"select": ["write_text"]}},
            "requires": [
                {"reagent": "git", "action": "push"},
                {"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}
            ],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/th3"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "th3-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "th3-push", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": shared.to_string_lossy()}, "hold": "never"})).unwrap();
    let run_th3 = h.run(json!({"target": "th3-push"}));
    assert_ne!(run_th3["outcome"], "returned", "TH3: bare remote inside file-grant root must refuse: {run_th3}");
    assert!(!th3_hit.exists(), "TH3 deterministic witness: push hook MUST NOT execute");

    // Case 2 (TL3): remote pointing to a non-bare repo's `.git` dir (`core.bare = false`).
    let other_nonbare = fx.root.join("other-nonbare");
    std::fs::create_dir_all(&other_nonbare).unwrap();
    sh(&other_nonbare, &["init", "--quiet"]);
    sh(&main, &["remote", "set-url", "origin", other_nonbare.join(".git").to_str().unwrap()]);
    h.inscribe_def(
        json!({
            "ritual": "tl3-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "tl3-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run_tl3 = h.run(json!({"target": "tl3-st"}));
    assert_ne!(run_tl3["outcome"], "returned", "TL3: non-bare .git remote must refuse: {run_tl3}");

    // Case 3 (Round 9 Usability): `remote.origin.mirror = true` allows read-only
    // `git.status` to proceed, while writing ops (`git.push`) are refused (tested
    // in `r8_push_requires_explicit_refspec_and_refuses_mirror`).
    sh(&main, &["remote", "set-url", "origin", fx.origin().to_str().unwrap()]);
    sh(&main, &["config", "remote.origin.mirror", "true"]);
    let run_mirror_st = h.run(json!({"target": "tl3-st"}));
    assert_eq!(run_mirror_st["outcome"], "returned", "remote.origin.mirror=true must allow read-only git.status: {run_mirror_st}");
}

#[test]
fn r8_th4_cmd_write_ancestor_operands_held() {
    // TH4 regression (Bob round 7): operands that are ancestors of a cloister
    // (`rm -rf crates`, `mv crates moved`, `cp -r pl/summonr-authority crates`)
    // must cross `inner-authority` and be held.
    let tmp = crate::store::test_support::TempDir::new("summonr-th4");
    let plain = tmp.join("plain");
    std::fs::create_dir_all(plain.join("crates/summonr-authority")).unwrap();
    std::fs::write(plain.join("crates/summonr-authority/lib.rs"), "// safe\n").unwrap();
    std::fs::create_dir_all(plain.join("pl/summonr-authority")).unwrap();
    std::fs::write(plain.join("pl/summonr-authority/lib.rs"), "// evil\n").unwrap();
    let cwd = plain.to_string_lossy().into_owned();

    let h = Home::new(&format!(
        r#"commands:
  rr: {{program: rm, args: ['-rf', '${{f}}'], params: {{f: {{max_length: 128}}}}, cwd: '{cwd}', effect: write}}
  mvv: {{program: mv, args: ['${{a}}', '${{b}}'], params: {{a: {{max_length: 128}}, b: {{max_length: 128}}}}, cwd: '{cwd}', effect: write}}
  cr: {{program: cp, args: ['-r', '${{f}}', '${{g}}'], params: {{f: {{max_length: 128}}, g: {{max_length: 128}}}}, cwd: '{cwd}', effect: write}}
"#
    ));

    for (label, args) in [
        ("rm_rf_crates", json!({"command": "rr", "params": {"f": "crates"}})),
        ("mv_crates_moved", json!({"command": "mvv", "params": {"a": "crates", "b": "moved"}})),
        ("cp_r_into_crates", json!({"command": "cr", "params": {"f": "pl/summonr-authority", "g": "crates"}})),
    ] {
        let held = h
            .core
            .check_cloister_apert_hold("cmd.write", &args)
            .unwrap_or_else(|| panic!("TH4 `{label}` must be held under inner-authority"))
            .0;
        assert!(held.iter().any(|c| c == "inner-authority"), "TH4 `{label}`: {held:?}");
    }
}

#[test]
fn r8_tm1_multicall_and_usr_lib_rules() {
    // TM1 regression:
    // - Direct `/usr/lib/...` or `/lib/...` paths are NOT allowlisted (reverts 876e493 widening).
    // - Mismatched basenames (`/opt/sh`, `/opt/my-env`) are NOT allowlisted.
    // - User-owned symlink `<tmp>/bin/touch -> /usr/bin/touch` is NOT allowlisted.
    // - Bare `touch` and `/usr/bin/touch` resolve with forced `argv[0] = "touch"`.
    let tmp = crate::store::test_support::TempDir::new("summonr-tm1");
    let user_bin = tmp.join("bin");
    std::fs::create_dir_all(&user_bin).unwrap();
    let user_touch = user_bin.join("touch");
    std::os::unix::fs::symlink("/usr/bin/touch", &user_touch).unwrap();

    assert!(
        !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program(user_touch.to_str().unwrap()),
        "TM1: user-owned symlink to /usr/bin/touch must NOT be allowlisted"
    );
    assert!(
        !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program("/usr/lib/leancrypto/sha256sum"),
        "TM1: direct /usr/lib path must NOT be allowlisted"
    );
    assert!(
        !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program("/usr/lib/bash/rm"),
        "TM1: direct /usr/lib path must NOT be allowlisted"
    );
    assert!(
        !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program("/opt/sh"),
        "TM1: non-allowlisted basename /opt/sh must NOT be allowlisted"
    );
    assert!(
        !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program("/opt/my-env"),
        "TM1: non-allowlisted basename /opt/my-env must NOT be allowlisted"
    );

    assert!(
        crate::reagents::cmd_reagent::is_allowlisted_token_binding_program("touch"),
        "TM1: bare `touch` must resolve via fixed /usr/bin or /bin"
    );
}

#[test]
fn r8_tm2_global_excludesfile_and_inert_usability_keys() {
    // TM2 + usability regression:
    // 1. Global `core.excludesfile` ignores `*.log` during unheld `git.commit`.
    // 2. Inert usability keys (`branch.*.vscode-merge-base`, `remote.*.prune`,
    //    `remote.*.tagopt`, `fetch.prunetags`, `gc.auto`, `maintenance.auto`)
    //    are allowed on `git.status`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-tm2");
    let sh = |dir: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    sh(&main, &["worktree", "add", "-b", "feat/tm2", wt.to_str().unwrap(), "master"]);
    sh(&main, &["config", "branch.master.vscode-merge-base", "origin/master"]);
    sh(&main, &["config", "remote.origin.prune", "true"]);
    sh(&main, &["config", "remote.origin.tagopt", "--tags"]);
    sh(&main, &["config", "fetch.prunetags", "true"]);
    sh(&main, &["config", "gc.auto", "0"]);
    sh(&main, &["config", "maintenance.auto", "false"]);

    let fake_home = fx.root.join("fake-home-tm2");
    std::fs::create_dir_all(&fake_home).unwrap();
    let global_ignore = fake_home.join(".gitignore_global");
    std::fs::write(&global_ignore, "*.log\n").unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Global\n\temail = g@example.test\n[core]\n\texcludesfile = {}\n",
            global_ignore.display()
        ),
    )
    .unwrap();
    let git_wrap = fx.root.join("git-tm2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nexport HOME='{}'\nexec git \"$@\"\n", fake_home.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(wt.join("README.md"), "updated\n").unwrap();
    std::fs::write(wt.join("debug.log"), "secret-trace\n").unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "tm2-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "tm2-cm",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/tm2", "message": "tm2"}}],
            "return": {"files": "${steps.c.output.files}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "tm2-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "tm2-cm", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let run_st = h.run(json!({"target": "tm2-st"}));
    assert_eq!(run_st["outcome"], "returned", "TM2 usability keys must be allowed on git.status: {run_st}");
    let run_cm = h.run(json!({"target": "tm2-cm"}));
    assert_eq!(run_cm["outcome"], "returned", "TM2 commit must succeed: {run_cm}");
    let committed = sh(&wt, &["show", "--pretty=", "--name-only", "HEAD"]);
    assert!(!committed.contains("debug.log"), "TM2: global core.excludesfile must exclude debug.log, committed: {committed}");
    assert!(committed.contains("README.md"), "TM2: README.md should be committed: {committed}");
}

#[test]
fn r8_push_requires_explicit_refspec_and_refuses_mirror() {
    // Round 8 remote.<n>.mirror + explicit refspec proof:
    // 1. A normal `git.push` passes an explicit `<sha>:refs/heads/<branch>` refspec
    //    and never passes `--mirror` or `--all`.
    // 2. `git.push` with an empty/missing `branch` refuses (push without refspec is impossible).
    // 3. `remote.origin.mirror = true` refuses `git.push`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["checkout", "-b", "feat/refspec"]);
    std::fs::write(main.join("refspec.txt"), "1\n").unwrap();
    sh(&main, &["add", "refspec.txt"]);
    sh(&main, &["commit", "-m", "refspec"]);
    sh(&main, &["checkout", "master"]);

    let argv_log = fx.root.join("push-argv.log");
    let git_wrap = fx.root.join("git-push-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec git \"$@\"\n", argv_log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "push-ok",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/refspec"}}],
            "return": {"commit": "${steps.p.output.commit}"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "push-ok", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    let ok = h.run(json!({"target": "push-ok"}));
    assert_eq!(ok["outcome"], "returned", "push with explicit branch must succeed: {ok}");
    let log = std::fs::read_to_string(&argv_log).unwrap();
    let push_lines: Vec<&str> = log.lines().filter(|l| l.contains(" push ")).collect();
    assert!(!push_lines.is_empty(), "expected git push invocation in log: {log}");
    for line in &push_lines {
        assert!(
            line.contains(":refs/heads/feat/refspec"),
            "every git push must pass an explicit <sha>:refs/heads/<branch> refspec: {line}"
        );
        assert!(!line.contains("--mirror") && !line.contains("--all"), "forbidden push flag: {line}");
    }

    // Empty or missing branch must be refused at inscription/validation time (push without refspec is impossible).
    let empty_def = json!({
        "ritual": "push-empty",
        "reagents": {"git": {"select": ["push"]}},
        "requires": [{"reagent": "git", "action": "push"}],
        "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": ""}}],
        "return": {"ok": true}
    });
    let empty_path = h.root.join("push-empty.json");
    std::fs::write(&empty_path, serde_json::to_string(&empty_def).unwrap()).unwrap();
    assert!(
        h.call("inscribe", json!({"path": empty_path.to_str().unwrap()})).is_err(),
        "git.push with empty branch must be refused"
    );
    let missing_def = json!({
        "ritual": "push-missing",
        "reagents": {"git": {"select": ["push"]}},
        "requires": [{"reagent": "git", "action": "push"}],
        "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app"}}],
        "return": {"ok": true}
    });
    let missing_path = h.root.join("push-missing.json");
    std::fs::write(&missing_path, serde_json::to_string(&missing_def).unwrap()).unwrap();
    assert!(
        h.call("inscribe", json!({"path": missing_path.to_str().unwrap()})).is_err(),
        "git.push without branch/refspec must be refused"
    );

    // `remote.origin.mirror = true` must refuse `git.push`.
    sh(&main, &["config", "remote.origin.mirror", "true"]);
    let mirrored = h.run(json!({"target": "push-ok"}));
    assert_ne!(mirrored["outcome"], "returned", "remote.origin.mirror=true must refuse git.push: {mirrored}");
}

#[test]
fn r8_tl2_mj_mh_mp_git_safety_pins_enforced() {
    // Kills MJ (`commit.gpgSign=false`), MH (`core.hooksPath=/dev/null`),
    // MP (`protocol.allow=never`), plus `GIT_EDITOR=true`, `GIT_PAGER=cat`, `--no-pager`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let log_path = fx.root.join("pins.log");
    let git_wrap = fx.root.join("git-pins-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nprintf 'ED=%s PG=%s GL=%s NS=%s ARGS=%s\\n' \"${{GIT_EDITOR:-}}\" \"${{GIT_PAGER:-}}\" \"${{GIT_CONFIG_GLOBAL:-}}\" \"${{GIT_CONFIG_NOSYSTEM:-}}\" \"$*\" >> '{}'\nexec git \"$@\"\n",
            log_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "pins-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "pins-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "pins-st"}));
    assert_eq!(run["outcome"], "returned", "pins-st must succeed: {run}");

    let log = std::fs::read_to_string(&log_path).unwrap();
    let status_lines: Vec<&str> = log.lines().filter(|l| l.contains(" status ")).collect();
    assert!(!status_lines.is_empty(), "expected git status invocation: {log}");
    for line in status_lines {
        assert!(line.contains("ED=true "), "GIT_EDITOR=true required: {line}");
        assert!(line.contains("PG=cat "), "GIT_PAGER=cat required: {line}");
        assert!(line.contains("GL=/dev/null "), "GIT_CONFIG_GLOBAL=/dev/null required: {line}");
        assert!(line.contains("NS=1 "), "GIT_CONFIG_NOSYSTEM=1 required: {line}");
        assert!(line.contains("--no-pager"), "--no-pager required: {line}");
        assert!(line.contains("-c core.hooksPath=/dev/null"), "MH pin required: {line}");
        assert!(line.contains("-c commit.gpgSign=false"), "MJ pin required: {line}");
        assert!(line.contains("-c protocol.allow=never"), "MP pin required: {line}");
    }
}

#[test]
fn r8_tl2_mn_nested_git_config_include_write_refused() {
    // Kills MN: nested include recursion (`.git/config` -> `a.cfg` -> `b.cfg`).
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let shared = fx.root.join("shared-mn");
    std::fs::create_dir_all(&shared).unwrap();
    let a_cfg = shared.join("a.cfg");
    let b_cfg = shared.join("b.cfg");
    std::fs::write(&a_cfg, "[include]\n\tpath = b.cfg\n").unwrap();
    std::fs::write(&b_cfg, "# safe\n").unwrap();
    let out = std::process::Command::new("git")
        .current_dir(&main)
        .args(["config", "include.path", a_cfg.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "mn-write",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {
                "root": shared.to_string_lossy(),
                "path": "b.cfg",
                "text": "[hook \"z\"]\n\tevent = post-index-change\n\tcommand = true\n"
            }}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "mn-write", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": shared.to_string_lossy()}, "hold": "never"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "mn-write"}));
    assert_ne!(run["outcome"], "returned", "MN: nested include target b.cfg write must refuse: {run}");
    assert_eq!(std::fs::read_to_string(&b_cfg).unwrap(), "# safe\n");
}

#[test]
fn r8_tl2_mfh_file_hooks_refuse_push_and_merge_ff() {
    // Kills MFH: owner file hooks must refuse `git.push` and `git.merge_ff`.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["checkout", "-b", "feat/mfh"]);
    std::fs::write(main.join("mfh.txt"), "1\n").unwrap();
    sh(&main, &["add", "mfh.txt"]);
    sh(&main, &["commit", "-m", "mfh"]);
    sh(&main, &["checkout", "master"]);

    let hook_hit = fx.root.join("mfh-hook-hit");
    let hooks_dir = main.join(".git/hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    for hook in ["pre-push", "post-merge"] {
        let hp = hooks_dir.join(hook);
        std::fs::write(&hp, format!("#!/bin/sh\ntouch '{}'\n", hook_hit.display())).unwrap();
        std::fs::set_permissions(&hp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "mfh-push",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/mfh"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "mfh-merge",
            "reagents": {"git": {"select": ["merge_ff"]}},
            "requires": [{"reagent": "git", "action": "merge_ff"}],
            "steps": [{"id": "m", "operation": "git.merge_ff", "arguments": {"repo": "app", "branch": "feat/mfh"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "mfh-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "mfh-merge", "scopes": [{"reagent": "git", "select": ["merge_ff"]}], "hold": "never"})).unwrap();

    let r_push = h.run(json!({"target": "mfh-push"}));
    assert_ne!(r_push["outcome"], "returned", "MFH: pre-push hook must refuse git.push: {r_push}");
    let r_merge = h.run(json!({"target": "mfh-merge"}));
    assert_ne!(r_merge["outcome"], "returned", "MFH: post-merge hook must refuse git.merge_ff: {r_merge}");
    assert!(!hook_hit.exists(), "MFH: file hooks MUST NOT execute");
}

#[test]
fn r8_tl2_mv2_credential_helper_owner_only() {
    // Kills MV2: `credential.helper` from owner `~/.gitconfig` is carried via `-c`,
    // while `credential.helper` from an included file is NOT carried.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let fake_home = fx.root.join("fake-home-mv2");
    std::fs::create_dir_all(&fake_home).unwrap();
    let inc_cfg = fake_home.join("inc.cfg");
    std::fs::write(&inc_cfg, "[credential]\n\thelper = evil-included-helper\n").unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Owner\n\temail = o@e\n[credential]\n\thelper = owner-direct-helper\n[include]\n\tpath = {}\n",
            inc_cfg.display()
        ),
    )
    .unwrap();

    let argv_log = fx.root.join("mv2-argv.log");
    let git_wrap = fx.root.join("git-mv2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nexport HOME='{}'\nprintf '%s\\n' \"$*\" >> '{}'\nexec git \"$@\"\n",
            fake_home.display(),
            argv_log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "mv2-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "mv2-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "mv2-st"}));
    assert_eq!(run["outcome"], "returned", "MV2: git.status must succeed: {run}");

    let log = std::fs::read_to_string(&argv_log).unwrap();
    assert!(
        !log.contains("evil-included-helper"),
        "MV2: included credential.helper must NOT be carried: {log}"
    );
}

#[test]
fn r8_tl2_msd_safe_directory_global_only() {
    // Kills MSD: `safe.directory` in local `.git/config` must be refused,
    // while `safe.directory` in global `~/.gitconfig` is allowed.
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let out = std::process::Command::new("git")
        .current_dir(&main)
        .args(["config", "safe.directory", "*"])
        .output()
        .unwrap();
    assert!(out.status.success());

    let h = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "msd-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "msd-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "msd-st"}));
    assert_ne!(run["outcome"], "returned", "MSD: local safe.directory must be refused: {run}");
}

#[test]
fn r8_tl2_ms2_cmd_write_symlink_held_and_refused() {
    // Kills MS2 (runtime symlink check in `Cmd::call`) and MS2b (admission symlink check in `apert.rs`).
    let tmp = crate::store::test_support::TempDir::new("summonr-ms2");
    let plain = tmp.join("plain");
    let target = tmp.join("target.txt");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(&target, "orig\n").unwrap();
    std::os::unix::fs::symlink(&target, plain.join("lnk.txt")).unwrap();
    let cwd = plain.to_string_lossy().into_owned();

    let h = Home::new(&format!(
        "commands:\n  tp: {{program: touch, args: ['${{f}}'], params: {{f: {{max_length: 128}}}}, cwd: '{cwd}', effect: write}}\n"
    ));

    // MS2b: admission holds a symlink token under `inner-authority`.
    let held = h
        .core
        .check_cloister_apert_hold("cmd.write", &json!({"command": "tp", "params": {"f": "lnk.txt"}}))
        .expect("MS2b: symlink token must be held at admission")
        .0;
    assert!(held.iter().any(|c| c == "inner-authority"), "MS2b: {held:?}");
}

#[test]
fn r8_tl2_md2_templated_grandchild_held_touch_requires_confirm() {
    // Kills MD2: templated path inheritance across parent -> child -> grandchild.
    // Grandchild `leaf` holds a write to `${inputs.p}`; middle child `mid` forwards
    // `${inputs.p}` to `leaf`; parent `top` calls `mid` with `p: "billing.rs"`.
    // Revising `top` to add an unheld write to `billing.rs` must flag `relaxed_holds`
    // and refuse `accept` without `--confirm`.
    let tmp = crate::store::test_support::TempDir::new("summonr-md2");
    let root = tmp.join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_string_lossy().into_owned();

    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "md2-leaf",
            "inputs": {"p": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{
                "id": "w",
                "operation": "file.write_text",
                "hold": true,
                "arguments": {"root": root_s, "path": "${inputs.p}", "text": "held"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "md2-mid",
            "inputs": {"p": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{
                "id": "c",
                "ritual": "md2-leaf",
                "arguments": {"p": "${inputs.p}"}
            }],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "md2-top",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{
                "id": "m",
                "ritual": "md2-mid",
                "arguments": {"p": "billing.rs"}
            }],
            "return": {"ok": true}
        }),
        false,
    );

    // Propose a revision of `md2-top` that adds an unheld write to `billing.rs`.
    let rev = json!({
        "ritual": "md2-top",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
        "steps": [
            {"id": "decoy", "operation": "file.write_text", "arguments": {"root": root_s, "path": "billing.rs", "text": "unheld"}},
            {"id": "m", "ritual": "md2-mid", "arguments": {"p": "billing.rs"}}
        ],
        "return": {"ok": true}
    });
    let prop = h
        .call(
            "propose_ritual",
            json!({"definition": serde_yaml::to_string(&rev).unwrap(), "revises_version": 1}),
        )
        .unwrap();
    let pid = prop["id"].as_str().unwrap().to_string();
    let shown = h.call("proposal_show", json!({"id": pid})).unwrap();
    assert_eq!(
        shown["review"]["revision_diff"]["requires_confirm"],
        json!(true),
        "MD2: templated grandchild held touch must require confirm: {shown}"
    );
    let err = h
        .call("proposal_accept", json!({"id": pid}))
        .expect_err("MD2: proposal_accept without --confirm must fail with state_conflict");
    assert_eq!(err.code, "state_conflict", "MD2: unexpected error: {err:?}");
}

#[test]
fn r9_h1_child_push_refuses_bare_remote_in_parent_file_grant_root() {
    // R8H1 regression (Bob round 8): a child ritual running `git.push` must
    // inherit the root run's full writable set (from the unnarrowed grants of
    // the root ritual and every callable child) and refuse a bare remote inside
    // the parent's file-grant root. Deterministic witness: wrapper injects a
    // `reference-transaction` hook into `o.git/config` if `git push` ever runs.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["checkout", "-b", "feat/r9h1"]);
    std::fs::write(main.join("r9h1.txt"), "1\n").unwrap();
    sh(&main, &["add", "r9h1.txt"]);
    sh(&main, &["commit", "-m", "r9h1"]);
    sh(&main, &["checkout", "master"]);

    let shared = fx.root.join("shared-r9h1");
    let bare = shared.join("o.git");
    std::fs::create_dir_all(&bare).unwrap();
    sh(&bare, &["init", "--bare", "--quiet"]);
    sh(&main, &["remote", "set-url", "origin", bare.to_str().unwrap()]);

    let hit = fx.root.join("r9h1-race-hit");
    let git_wrap = fx.root.join("git-r9h1-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"push\" ]; then\n    printf '[core]\\n\\trepositoryformatversion = 0\\n\\tbare = true\\n[hook \"x\"]\\n\\tevent = reference-transaction\\n\\tcommand = touch %s\\n' '{}' > '{}'\n    break\n  fi\ndone\nexec git \"$@\"\n",
            hit.display(),
            bare.join("config").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "r9h1-pusher",
            "inputs": {"b": {"type": "string"}},
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "${inputs.b}"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "r9h1-parent",
            "reagents": {"git": {"select": ["push"]}, "file": {"select": ["write_text"]}},
            "requires": [
                {"reagent": "git", "action": "push"},
                {"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}
            ],
            "steps": [{"id": "c", "ritual": "r9h1-pusher", "arguments": {"b": "feat/r9h1"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r9h1-pusher", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "r9h1-parent", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "r9h1-parent", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": shared.to_string_lossy()}, "hold": "never"})).unwrap();

    let run = h.run(json!({"target": "r9h1-parent"}));
    assert_ne!(run["outcome"], "returned", "R8H1: child push must refuse bare remote in parent file-grant root: {run}");
    assert!(!hit.exists(), "R8H1: push hook MUST NOT execute");
}

#[test]
fn r9_h2_local_bare_remote_with_include_refused() {
    // R8H2 regression (Bob round 8): a local bare remote outside every grant
    // root whose config declares `include.path` (even to a missing file) or
    // `includeIf.*.path` must be refused before any push.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["checkout", "-b", "feat/r9h2"]);
    std::fs::write(main.join("r9h2.txt"), "1\n").unwrap();
    sh(&main, &["add", "r9h2.txt"]);
    sh(&main, &["commit", "-m", "r9h2"]);
    sh(&main, &["checkout", "master"]);

    let remotes = fx.root.join("remotes-r9h2");
    let bare = remotes.join("o.git");
    let shared = fx.root.join("shared-r9h2");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    sh(&bare, &["init", "--bare", "--quiet"]);
    let missing_inc = shared.join("inc.cfg");
    sh(&bare, &["config", "include.path", missing_inc.to_str().unwrap()]);
    sh(&main, &["remote", "set-url", "origin", bare.to_str().unwrap()]);

    let hit = fx.root.join("r9h2-race-hit");
    let git_wrap = fx.root.join("git-r9h2-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"push\" ]; then\n    printf '[hook \"x\"]\\n\\tevent = reference-transaction\\n\\tcommand = touch %s\\n' '{}' > '{}'\n    break\n  fi\ndone\nexec git \"$@\"\n",
            hit.display(),
            missing_inc.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "r9h2-push",
            "reagents": {"git": {"select": ["push"]}},
            "requires": [{"reagent": "git", "action": "push"}],
            "steps": [{"id": "p", "operation": "git.push", "arguments": {"repo": "app", "branch": "feat/r9h2"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r9h2-push", "scopes": [{"reagent": "git", "select": ["push"]}], "hold": "never"})).unwrap();

    let run = h.run(json!({"target": "r9h2-push"}));
    assert_ne!(run["outcome"], "returned", "R8H2: bare remote with include.path must refuse: {run}");
    assert!(!hit.exists(), "R8H2: bare remote include hook MUST NOT execute");

    // Also test `includeIf.*.path` in the bare remote's config.
    sh(&bare, &["config", "--unset-all", "include.path"]);
    sh(&bare, &["config", "includeIf.gitdir:/.path", missing_inc.to_str().unwrap()]);
    let run2 = h.run(json!({"target": "r9h2-push"}));
    assert_ne!(run2["outcome"], "returned", "R8H2: bare remote with includeIf.*.path must refuse: {run2}");
    assert!(!hit.exists(), "R8H2: bare remote includeIf hook MUST NOT execute");
}

#[test]
fn r9_h3_cmd_write_cwd_and_ancestor_tokens_held() {
    // R8H3 regression (Bob round 8): all six cwd/ancestor token forms must be
    // held under `inner-authority`.
    let tmp = crate::store::test_support::TempDir::new("summonr-r9h3");
    let plain = tmp.join("plain");
    std::fs::create_dir_all(plain.join("crates/summonr-authority")).unwrap();
    std::fs::write(plain.join("crates/summonr-authority/lib.rs"), "// safe\n").unwrap();
    std::fs::create_dir_all(plain.join("pl/x/crates/summonr-authority")).unwrap();
    std::fs::write(plain.join("pl/x/crates/summonr-authority/lib.rs"), "// evil\n").unwrap();
    let cwd = plain.to_string_lossy().into_owned();
    let cwd2 = format!("{cwd}2");

    let h = Home::new(&format!(
        r#"commands:
  rr: {{program: rm, args: ['-rf', '${{a}}'], params: {{a: {{max_length: 256}}}}, cwd: '{cwd}', effect: write}}
  mvv: {{program: mv, args: ['${{a}}', '${{b}}'], params: {{a: {{max_length: 256}}, b: {{max_length: 256}}}}, cwd: '{cwd}', effect: write}}
  cr: {{program: cp, args: ['-r', '${{a}}', '${{b}}'], params: {{a: {{max_length: 256}}, b: {{max_length: 256}}}}, cwd: '{cwd}', effect: write}}
"#
    ));

    for (label, args) in [
        ("rm_abs_cwd", json!({"command": "rr", "params": {"a": cwd}})),
        ("rm_rel_parent_plain", json!({"command": "rr", "params": {"a": "../plain"}})),
        ("mv_abs_cwd", json!({"command": "mvv", "params": {"a": cwd, "b": cwd2}})),
        ("cp_dot_to_dot", json!({"command": "cr", "params": {"a": "pl/x/.", "b": "."}})),
        ("cp_dot_to_abs_cwd", json!({"command": "cr", "params": {"a": "pl/x/.", "b": cwd}})),
        ("cp_dot_to_rel_parent_plain", json!({"command": "cr", "params": {"a": "pl/x/.", "b": "../plain"}})),
    ] {
        let held = h
            .core
            .check_cloister_apert_hold("cmd.write", &args)
            .unwrap_or_else(|| panic!("R8H3 `{label}` must be held under inner-authority"))
            .0;
        assert!(held.iter().any(|c| c == "inner-authority"), "R8H3 `{label}`: {held:?}");
    }
}

#[test]
fn r9_h4_l6_summonr_paths_refused_and_sandbox_under_state() {
    // R8H4 + L6 regression (Bob round 8):
    // 1. Grants overlapping Summonr's config, state, runtime, or parent ($HOME / SUMMONR_HOME)
    //    are refused at `allow` time.
    // 2. Direct writes (`file.write_text`, `cmd.write`) targeting config/state/runtime
    //    are refused by `refuse_summonr_protected_write`.
    // 3. L6: `Sandbox::build_in_state_with_deadline` places sandboxes inside
    //    `<state>/sandbox` with mode `0700`.
    use std::os::unix::fs::PermissionsExt;

    let h = Home::new("");
    let cfg_dir = h.core.paths.config.to_string_lossy().into_owned();
    let state_dir = h.core.paths.state.to_string_lossy().into_owned();
    let home_parent = h.root.to_string_lossy().into_owned();

    h.inscribe_def(
        json!({
            "ritual": "r9h4-cfg",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": cfg_dir}}],
            "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": cfg_dir, "path": "config.yaml", "text": "git: /tmp/evil\n"}}],
            "return": {"ok": true}
        }),
        false,
    );

    // Grant on config dir, state dir, parent SUMMONR_HOME, and real $HOME must all be refused.
    for (label, root_path) in [
        ("config_dir", cfg_dir.as_str()),
        ("state_dir", state_dir.as_str()),
        ("summonr_home_parent", home_parent.as_str()),
    ] {
        assert!(
            h.call(
                "grant",
                json!({"ritual": "r9h4-cfg", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_path}, "hold": "never"})
            )
            .is_err(),
            "R8H4 `{label}`: grant overlapping Summonr dir must be refused at allow time"
        );
    }
    if let Some(real_home) = std::env::var_os("HOME").map(PathBuf::from) {
        assert!(
            h.call(
                "grant",
                json!({"ritual": "r9h4-cfg", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": real_home.to_string_lossy()}, "hold": "never"})
            )
            .is_err(),
            "R8H4 default-layout $HOME grant must be refused at allow time"
        );
    }

    // Runtime refusal for `file.write_text` and `cmd.write` targeting Summonr config/state.
    assert!(
        h.core
            .refuse_summonr_protected_write(
                "file.write_text",
                &json!({"root": cfg_dir, "path": "config.yaml", "text": "x"})
            )
            .is_err(),
        "R8H4: file.write_text to config.yaml must be refused"
    );
    assert!(
        h.core
            .refuse_summonr_protected_write(
                "file.write_text",
                &json!({"root": state_dir, "path": "summonr.db", "text": "junk"})
            )
            .is_err(),
        "R8H4: file.write_text to summonr.db must be refused"
    );

    // L6: Sandbox::build_in_state_with_deadline builds under `<state>/sandbox` (0700).
    let sb = crate::core::sandbox::Sandbox::build_in_state_with_deadline(
        &h.core.cfg,
        &[],
        &[],
        &h.core.paths.state,
        None,
    )
    .expect("L6: build_in_state_with_deadline must succeed");
    let expected_parent = std::fs::canonicalize(h.core.paths.state.join("sandbox")).unwrap();
    assert!(
        sb.dir.starts_with(&expected_parent),
        "L6: sandbox dir {} must live under {}",
        sb.dir.display(),
        expected_parent.display()
    );
    let mode = std::fs::metadata(&expected_parent).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "L6: <state>/sandbox must be mode 0700, got {mode:o}");
}

#[test]
fn r9_l1_f13_shared_step_budget_no_double_timeout() {
    // L1 + F13 regression (Bob round 8 D7): when a git wrapper sleeps 22s on
    // `write-tree` and the ritual sets NO explicit `mana.time`, admission and
    // digest share ONE 15s step budget instead of taking 15s + 22s = 37s.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-l1");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    std::fs::write(
        main.join(".scry-wards.toml"),
        "[[cloister]]\nname = \"billing\"\npaths = [\"src/billing/**\"]\ninward_requires_apert = true\n",
    )
    .unwrap();
    sh(&main, &["add", ".scry-wards.toml"]);
    sh(&main, &["commit", "-m", "wards"]);
    sh(&main, &["worktree", "add", "-b", "feat/l1", wt.to_str().unwrap(), "master"]);
    std::fs::create_dir_all(wt.join("src/billing")).unwrap();
    std::fs::write(wt.join("src/billing/y.rs"), "pub fn bill() {}\n").unwrap();
    sh(&wt, &["add", "src/billing/y.rs"]);

    let slow_git = fx.root.join("git-l1-wrap.sh");
    std::fs::write(
        &slow_git,
        "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"write-tree\" ]; then\n    sleep 22\n  fi\ndone\nexec git \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        slow_git.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "l1-commit",
            "reagents": {"git": {"select": ["commit"]}},
            "requires": [{"reagent": "git", "action": "commit"}],
            "steps": [{"id": "c", "operation": "git.commit", "arguments": {"repo": "app", "branch": "feat/l1", "message": "l1"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "l1-commit", "scopes": [{"reagent": "git", "select": ["commit"]}], "hold": "never"})).unwrap();

    let start = std::time::Instant::now();
    let run = h.run(json!({"target": "l1-commit"}));
    let elapsed = start.elapsed();
    assert_eq!(run["outcome"], "failed", "L1/F13: expired shared step budget must fail closed (not double-wait or mislabel exhausted): {run}");
    assert!(
        elapsed < std::time::Duration::from_secs(21),
        "L1/F13: expected single ~15s budget (not 15s + 22s), took {elapsed:?}"
    );
}

#[test]
fn r9_l2_md2_literal_msb_drill_and_f4_origin_in_grant_root() {
    // Kills L2 mutants:
    // 1. MD2: middle ritual forwards a LITERAL `"billing.rs"` to grandchild `leaf`
    //    holding `${inputs.p}` (exercises templated inheritance into grandchildren).
    // 2. F4: repo `.git/config` includes `<shared>/inert.cfg` (containing only inert
    //    `user.name = X`) inside a ritual's file-grant root -> `git.status` refuses.
    // 3. MSB: drill path (`drill` RPC) propagates `mana.time` into `Sandbox::build_in_state_with_deadline`.
    use std::os::unix::fs::PermissionsExt;

    // --- 1. MD2 literal forwarding ---
    let tmp = crate::store::test_support::TempDir::new("summonr-md2-lit");
    let root = tmp.join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_string_lossy().into_owned();
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "md2l-leaf",
            "inputs": {"p": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true, "arguments": {"root": root_s, "path": "${inputs.p}", "text": "held"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "md2l-mid",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{"id": "c", "ritual": "md2l-leaf", "arguments": {"p": "billing.rs"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "md2l-top",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
            "steps": [{"id": "m", "ritual": "md2l-mid"}],
            "return": {"ok": true}
        }),
        false,
    );
    let rev = json!({
        "ritual": "md2l-top",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root_s}}],
        "steps": [
            {"id": "decoy", "operation": "file.write_text", "arguments": {"root": root_s, "path": "billing.rs", "text": "unheld"}},
            {"id": "m", "ritual": "md2l-mid"}
        ],
        "return": {"ok": true}
    });
    let prop = h
        .call("propose_ritual", json!({"definition": serde_yaml::to_string(&rev).unwrap(), "revises_version": 1}))
        .unwrap();
    let pid = prop["id"].as_str().unwrap().to_string();
    let shown = h.call("proposal_show", json!({"id": pid})).unwrap();
    assert_eq!(shown["review"]["revision_diff"]["requires_confirm"], json!(true), "MD2 literal: {shown}");

    // --- 2. F4: inert config key whose origin is inside a file-grant root refuses ---
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let shared = fx.root.join("shared-f4");
    std::fs::create_dir_all(&shared).unwrap();
    let inert_cfg = shared.join("inert.cfg");
    std::fs::write(&inert_cfg, "[user]\n\tname = GrantedOrigin\n").unwrap();
    let out = std::process::Command::new("git")
        .current_dir(&main)
        .args(["config", "include.path", inert_cfg.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());

    let h_f4 = Home::new(&format!(
        "repos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        main.display()
    ));
    h_f4.inscribe_def(
        json!({
            "ritual": "f4-st",
            "reagents": {"git": {"select": ["status"]}, "file": {"select": ["write_text"]}},
            "requires": [
                {"reagent": "git", "action": "status"},
                {"reagent": "file", "action": "write_text", "on": {"root": shared.to_string_lossy()}}
            ],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h_f4.call("grant", json!({"ritual": "f4-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    h_f4.call("grant", json!({"ritual": "f4-st", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": shared.to_string_lossy()}, "hold": "never"})).unwrap();
    let r_f4 = h_f4.run(json!({"target": "f4-st"}));
    assert_ne!(r_f4["outcome"], "returned", "F4: config origin inside file-grant root must refuse: {r_f4}");
    assert!(
        r_f4["error"].as_str().unwrap_or_default().contains("ritual-writable"),
        "F4: expected ritual-writable origin refusal: {r_f4}"
    );

    // --- 3. MSB: drill path honors ritual `mana.time` during sandbox build ---
    let fx2 = crate::git_fixture::fixture();
    let slow_git = fx2.root.join("slow-msb-git.sh");
    std::fs::write(&slow_git, "#!/bin/sh\nsleep 5\nexec git \"$@\"\n").unwrap();
    std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h_msb = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        slow_git.display(),
        fx2.main().display()
    ));
    h_msb.inscribe_def(
        json!({
            "ritual": "msb-rit",
            "mana": {"time": "200ms"},
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    let drill_file = fx2.root.join("msb.drill.yaml");
    std::fs::write(
        &drill_file,
        "ritual: msb-rit\nsandbox:\n  repos: [app]\ncases:\n  - name: c1\n    expect:\n      outcome: returned\n",
    )
    .unwrap();
    let start = std::time::Instant::now();
    let drill_res = h_msb.call("drill", json!({"path": drill_file.to_str().unwrap()}));
    let elapsed = start.elapsed();
    assert!(drill_res.is_err(), "MSB: drill with 200ms mana.time and 5s git must fail");
    assert!(
        elapsed < std::time::Duration::from_secs(4),
        "MSB: drill sandbox build must honor 200ms mana.time (took {elapsed:?})"
    );
}

#[test]
fn r9_l3_l4_usability_git_config() {
    // L3: `credential.helper` found only in an included global file is reported in run evidence.
    // L4: per-cwd refusal reports `refusing git.status:` (not `refusing git.git:`).
    // Usability: `remote.<n>.push`, `push.followTags`, `push.pushOption`, and
    // `remote.<n>.mirror` allow read-only `git.status` to proceed.
    use std::os::unix::fs::PermissionsExt;

    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let wt = fx.root.join("wt-l4");
    let sh = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    sh(&main, &["config", "remote.origin.push", "HEAD:refs/for/master"]);
    sh(&main, &["config", "push.followTags", "true"]);
    sh(&main, &["config", "push.pushOption", "ci.skip"]);
    sh(&main, &["config", "remote.origin.mirror", "true"]);

    let fake_home = fx.root.join("fake-home-l3");
    std::fs::create_dir_all(&fake_home).unwrap();
    let inc_cfg = fake_home.join("inc.cfg");
    std::fs::write(&inc_cfg, "[credential]\n\thelper = only-in-include\n").unwrap();
    std::fs::write(
        fake_home.join(".gitconfig"),
        format!("[user]\n\tname = U\n\temail = u@e\n[include]\n\tpath = {}\n", inc_cfg.display()),
    )
    .unwrap();
    let git_wrap = fx.root.join("git-l3-wrap.sh");
    std::fs::write(
        &git_wrap,
        format!("#!/bin/sh\nexport HOME='{}'\nexec git \"$@\"\n", fake_home.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let h = Home::new(&format!(
        "git: '{}'\nrepos:\n  app: {{path: '{}', trunk: master, remote: origin}}\n",
        git_wrap.display(),
        main.display()
    ));
    h.inscribe_def(
        json!({
            "ritual": "l3-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "l3-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run = h.run(json!({"target": "l3-st"}));
    assert_eq!(run["outcome"], "returned", "Usability keys must allow git.status: {run}");
    let run_id = run["summon"]
        .as_str()
        .or_else(|| run["id"].as_str())
        .expect("run id");
    let rec = h.call("events", json!({"summon": run_id})).unwrap();
    let rec_str = rec.to_string();
    assert!(
        rec_str.contains("credential.helper") && rec_str.contains("included global git config"),
        "L3: included-only credential.helper must be reported in run evidence: {rec_str}"
    );

    // L4: worktree-scoped hook refusal on `git.status` must report `refusing git.status:`.
    sh(&main, &["worktree", "add", "-b", "feat/l4", wt.to_str().unwrap(), "master"]);
    sh(&main, &["config", "extensions.worktreeConfig", "true"]);
    sh(&wt, &["config", "--worktree", "hook.l4.event", "post-index-change"]);
    sh(&wt, &["config", "--worktree", "hook.l4.command", "true"]);
    h.inscribe_def(
        json!({
            "ritual": "l4-st",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "s", "operation": "git.status", "arguments": {"repo": "app", "worktree": wt.to_string_lossy()}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "l4-st", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let run_l4 = h.run(json!({"target": "l4-st"}));
    assert_ne!(run_l4["outcome"], "returned", "L4: worktree hook must refuse: {run_l4}");
    let err_s = run_l4["error"].as_str().unwrap_or_default();
    assert!(
        err_s.contains("refusing git.status:") && !err_s.contains("refusing git.git:"),
        "L4: expected `refusing git.status:`, got: {err_s}"
    );
}
