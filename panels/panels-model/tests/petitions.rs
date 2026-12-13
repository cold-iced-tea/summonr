use panels_model::petitions::{
    build_inbox, demo_inbox, format_age, PetitionsEnvelopes,
};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn builds_petitions_sorted_oldest_first_and_flags_model_hold() {
    let env = PetitionsEnvelopes {
        petitions: json!({
            "ok": true,
            "data": [
                {
                    "id": "p-new",
                    "summon": "s-2",
                    "ritual": "digest",
                    "step": "send",
                    "operation": "mail.send",
                    "effect": "write",
                    "arguments": {"to": "a@b.test"},
                    "because": {"step": {"reason": "always held"}},
                    "status": "pending",
                    "created": 2000,
                    "familiar": "familiar:herald",
                    "held_by": ["step"]
                },
                {
                    "id": "p-old",
                    "summon": "s-1",
                    "ritual": "sort",
                    "step": "write",
                    "operation": "file.write_text",
                    "effect": "write",
                    "arguments": {"path": "x.json"},
                    "because": {"classify": {"reason": "model chose x"}},
                    "status": "pending",
                    "created": 1000,
                    "familiar": "familiar:scribe",
                    "held_by": ["floor", "model_taint"]
                }
            ]
        }),
        proposals: json!({"ok": true, "data": []}),
        proposal_details: HashMap::new(),
    };

    let inbox = build_inbox(&env);
    assert!(inbox.notice.is_none());
    assert_eq!(inbox.petitions.len(), 2);
    assert_eq!(inbox.petitions[0].id, "p-old");
    assert!(inbox.petitions[0].is_model_held);
    assert_eq!(inbox.petitions[0].familiar.as_deref(), Some("scribe"));
    assert_eq!(inbox.petitions[1].id, "p-new");
    assert!(!inbox.petitions[1].is_model_held);
}

#[test]
fn builds_proposals_with_crystallization_proof_and_confirm_flag() {
    let mut details = HashMap::new();
    details.insert(
        "prop-1".to_string(),
        json!({
            "ok": true,
            "data": {
                "id": "prop-1",
                "definition": "ritual: sort\nversion: 2\n",
                "review": {
                    "revision_diff": {
                        "kind": "model_to_code",
                        "removed_model_steps": ["classify"],
                        "added_ops": ["file.write_text"]
                    },
                    "proof_summary": { "passed": 12, "total": 12 }
                }
            }
        }),
    );

    let env = PetitionsEnvelopes {
        petitions: json!({"ok": true, "data": []}),
        proposals: json!({
            "ok": true,
            "data": [
                {
                    "id": "prop-1",
                    "name": "sort",
                    "hash": "sha256:abc",
                    "status": "pending",
                    "submitter": "familiar:scribe",
                    "created": 5000,
                    "revises_version": 1,
                    "revises_hash": "sha256:old",
                    "kind": "model_to_code"
                }
            ]
        }),
        proposal_details: details,
    };

    let inbox = build_inbox(&env);
    assert_eq!(inbox.proposals.len(), 1);
    let p = &inbox.proposals[0];
    assert!(p.crystallized);
    assert!(p.needs_confirm);
    assert_eq!(p.revises_version, Some(1));
    assert!(p.definition.as_deref().unwrap().contains("version: 2"));
    assert!(p.summary_lines.iter().any(|l| l.contains("12/12")));
}

#[test]
fn surfaces_envelope_errors_in_notice_without_panicking() {
    let env = PetitionsEnvelopes {
        petitions: json!({"ok": false, "error": {"message": "core not running"}}),
        proposals: json!({"ok": true, "data": []}),
        proposal_details: HashMap::new(),
    };
    let inbox = build_inbox(&env);
    assert!(inbox.petitions.is_empty());
    assert!(inbox
        .notice
        .as_deref()
        .unwrap()
        .contains("core not running"));
}

#[test]
fn demo_inbox_populates_both_tabs_and_formats_age() {
    let inbox = demo_inbox(1_000_000_000);
    assert!(inbox.demo);
    assert!(!inbox.petitions.is_empty());
    assert!(inbox.petitions.iter().any(|p| p.is_model_held));
    assert!(inbox.proposals.iter().any(|p| p.crystallized));
    assert_eq!(format_age(1_000, 1_000 + 45_000), "45s");
    assert_eq!(format_age(1_000, 1_000 + 300_000), "5m");
    assert_eq!(format_age(1_000, 1_000 + 7_500_000), "2h 5m");
}

#[test]
fn r24_0002_reads_core_schema_revises_removed_sites_and_requires_confirm() {
    let mut details = HashMap::new();
    details.insert(
        "prop-core-1".to_string(),
        json!({
            "ok": true,
            "data": {
                "id": "prop-core-1",
                "definition": "ritual: sort\nversion: 3\n",
                "revises": { "version": 2, "hash": "sha256:base2" },
                "review": {
                    "revision_diff": {
                        "kind": "model_to_code",
                        "requires_confirm": true,
                        "model": {
                            "removed_model_sites": ["classify", "triage"],
                            "added_model_sites": []
                        },
                        "risk_flags": ["widened_mana"]
                    },
                    "grant_impact": {
                        "pinned_grants": 1,
                        "unpinned_grants": 0,
                        "reactivated_grants": 0
                    },
                    "transmutation_proof": {
                        "offline_executed": true,
                        "baseline_passed": 5,
                        "baseline_cases_checked": 5,
                        "exact_output_matches": 10,
                        "historical_runs_checked": 10,
                        "schema_valid": true
                    }
                }
            }
        }),
    );
    details.insert(
        "prop-core-2".to_string(),
        json!({
            "ok": true,
            "data": {
                "id": "prop-core-2",
                "definition": "ritual: sort\nversion: 4\n",
                "review": {
                    "revision_diff": {
                        "kind": "general_revision",
                        "requires_confirm": false
                    },
                    "grant_impact": {
                        "reactivated_grants": 2
                    }
                }
            }
        }),
    );

    let env = PetitionsEnvelopes {
        petitions: json!({"ok": true, "data": []}),
        proposals: json!({
            "ok": true,
            "data": [
                {
                    "id": "prop-core-1",
                    "name": "sort",
                    "hash": "sha256:new3",
                    "status": "pending",
                    "submitter": "familiar:scribe",
                    "created": 6000,
                    "revises": { "version": 2, "hash": "sha256:base2" },
                    "kind": "model_to_code"
                },
                {
                    "id": "prop-core-2",
                    "name": "sort",
                    "hash": "sha256:new4",
                    "status": "pending",
                    "submitter": "familiar:scribe",
                    "created": 5000,
                    "revises": { "version": 3, "hash": "sha256:new3" },
                    "kind": "general_revision"
                }
            ]
        }),
        proposal_details: details,
    };

    let inbox = build_inbox(&env);
    assert_eq!(inbox.proposals.len(), 2);

    let p1 = &inbox.proposals[0];
    assert_eq!(p1.id, "prop-core-1");
    assert_eq!(p1.revises_version, Some(2));
    assert_eq!(p1.revises_hash.as_deref(), Some("sha256:base2"));
    assert!(p1.crystallized);
    assert!(p1.needs_confirm, "revision_diff.requires_confirm=true must set needs_confirm");
    assert!(p1.summary_lines.iter().any(|l| l.contains("classify, triage")));
    assert!(p1.summary_lines.iter().any(|l| l.contains("baseline 5/5")));
    assert!(p1.summary_lines.iter().any(|l| l.contains("widened_mana")));

    let p2 = &inbox.proposals[1];
    assert_eq!(p2.id, "prop-core-2");
    assert!(
        p2.needs_confirm,
        "grant_impact.reactivated_grants > 0 must set needs_confirm"
    );
    assert!(p2.summary_lines.iter().any(|l| l.contains("reactivates 2")));
}

#[test]
fn r24_0002_rejects_flag_and_wildcard_ids_in_decide_helpers() {
    use panels_model::petitions::{decide_petition, decide_proposal, validate_entity_id};
    use std::ffi::OsStr;

    for bad in [
        "",
        "--all",
        "-f",
        "all",
        "ALL",
        "p-1 --confirm",
        "p-1\n--all",
        "../p-1",
    ] {
        assert!(validate_entity_id(bad).is_err(), "expected reject for {bad:?}");
        assert!(decide_petition(OsStr::new("/nonexistent"), bad, true).is_err());
        assert!(decide_proposal(OsStr::new("/nonexistent"), bad, true, false).is_err());
    }
    assert!(validate_entity_id("p-abc123").is_ok());
    assert!(validate_entity_id("prop_2026.01:aa").is_ok());
}

#[cfg(unix)]
#[test]
fn r24_0002_decide_passes_double_dash_separator_before_id() {
    use panels_model::petitions::{decide_petition, decide_proposal};
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "summonr-r24-0002-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let script = dir.join("fake-summonr.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '{\"ok\":true,\"data\":{\"args\":\"%s\"}}\\n' \"$*\"\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    // Verify both helpers succeed and pass `--` before the ID by checking with a
    // script that fails unless `--` directly precedes the final argument.
    let checker = dir.join("check-dd.sh");
    std::fs::write(
        &checker,
        "#!/bin/sh\nprev=''\nfor a in \"$@\"; do prev_prev=\"$prev\"; prev=\"$a\"; done\nif [ \"$prev_prev\" = \"--\" ]; then printf '{\"ok\":true,\"data\":{}}\\n'; else printf '{\"ok\":false,\"error\":{\"message\":\"missing -- before id\"}}\\n'; fi\n",
    )
    .unwrap();
    let mut perms2 = std::fs::metadata(&checker).unwrap().permissions();
    perms2.set_mode(0o755);
    std::fs::set_permissions(&checker, perms2).unwrap();

    assert!(decide_petition(checker.as_os_str(), "p-123", true).is_ok());
    assert!(decide_proposal(checker.as_os_str(), "prop-456", true, true).is_ok());
    assert!(decide_proposal(checker.as_os_str(), "prop-456", false, false).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}
