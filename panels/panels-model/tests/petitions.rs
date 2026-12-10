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
