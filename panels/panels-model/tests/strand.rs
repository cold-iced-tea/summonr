use panels_model::nucleus::{Drawing, Ink};
use panels_model::space::Camera;
use panels_model::strand::{
    build_strand, demo_baseline_strand, demo_strand, diff_strands, hit_strand, layout_strand,
    layout_strand_compare, BeadKind, FoldMode, StrandFrame, StrandTarget, WeightMode,
};
use serde_json::json;

#[test]
fn builds_strand_from_record_and_logs_with_retries_and_tethers() {
    let record = json!({
        "ok": true,
        "data": {
            "id": "s-42",
            "ritual": "sort-invoices",
            "version": 2,
            "familiar": "familiar:scribe",
            "status": "ended",
            "outcome": "returned",
            "epitaph": { "hash": "sha256:deadbeef" }
        }
    });
    let logs = json!({
        "ok": true,
        "data": [
            { "seq": 1, "ts": 1000, "kind": "summon.start", "text": "started", "data": {} },
            { "seq": 2, "ts": 1200, "kind": "model.attempt", "text": "attempt 1", "data": { "step": "classify", "tokens": 500, "ok": false } },
            { "seq": 3, "ts": 1500, "kind": "model.attempt", "text": "attempt 2", "data": { "step": "classify", "tokens": 600, "ok": true } },
            { "seq": 4, "ts": 1600, "kind": "branch.then", "text": "taken", "data": { "step": "gate" } },
            { "seq": 5, "ts": 1700, "kind": "petition.created", "text": "held", "data": { "step": "write", "operation": "file.write_text", "arguments": { "root": "ledger", "path": "a.json" }, "status": "pending" } },
            { "seq": 6, "ts": 1800, "kind": "summon.end", "text": "done", "data": {} }
        ]
    });

    let strand = build_strand(&record, &logs);
    assert_eq!(strand.run_id, "s-42");
    assert_eq!(strand.familiar.as_deref(), Some("scribe"));
    assert_eq!(strand.total_tokens, 1100);
    // Two consecutive model.attempt events on `classify` collapse into one retried Model bead.
    let model = strand
        .beads
        .iter()
        .find(|b| b.kind == BeadKind::Model)
        .expect("model bead");
    assert_eq!(model.retried, 1);
    assert_eq!(model.tokens, 1100);
    // Branch records not-taken stub.
    let branch = strand
        .beads
        .iter()
        .find(|b| b.kind == BeadKind::Branch)
        .expect("branch bead");
    assert_eq!(branch.branch_not_taken.as_deref(), Some("else"));
    // File write petition creates an outpost and tether.
    assert_eq!(strand.outposts.len(), 1);
    assert_eq!(strand.outposts[0].target, "ledger/a.json");
    assert_eq!(strand.tethers.len(), 1);
}

#[test]
fn demo_strand_layouts_fray_catenary_scan_pulse_and_hit_testing() {
    let strand = demo_strand();
    assert!(strand.demo);
    let cam = Camera::default();
    let frame = StrandFrame {
        w: 1200.0,
        h: 800.0,
        t: 0.0,
        reduced_motion: true,
        weight: WeightMode::Time,
        fold: FoldMode::Auto,
        focus_domain: None,
        scan: None,
    };
    let scene = layout_strand(&strand, &cam, &frame);
    assert!(!scene.items.is_empty());

    // Items are sorted far-to-near.
    for pair in scene.items.windows(2) {
        assert!(pair[0].depth >= pair[1].depth);
    }

    // Failing step draws a 3-fibre Rubric fray.
    let fray_item = scene
        .items
        .iter()
        .find(|it| {
            it.drawings
                .iter()
                .filter(|d| matches!(d, Drawing::Path { ink: Ink::Rubric, .. }))
                .count()
                == 3
        })
        .expect("3-fibre fray on failing step");
    assert!(fray_item.drawings.len() >= 3);

    // Hit-testing finds the root bead at its projected centre.
    let root_item = scene
        .items
        .iter()
        .find(|it| it.target == Some(StrandTarget::Bead(0)))
        .expect("root bead drawn");
    assert_eq!(
        hit_strand(&scene, root_item.centre[0], root_item.centre[1]),
        Some(StrandTarget::Bead(0))
    );

    // Scan pulse dims routine beads while keeping flagged beads bright.
    let scan_scene = layout_strand(
        &strand,
        &cam,
        &StrandFrame {
            scan: Some(1.0),
            ..frame
        },
    );
    let routine = scan_scene
        .items
        .iter()
        .find(|it| it.target == Some(StrandTarget::Bead(1)))
        .expect("routine code bead");
    let frayed = scan_scene
        .items
        .iter()
        .find(|it| it.target == Some(StrandTarget::Bead(8)))
        .expect("failed bead");
    assert!(routine.alpha < 0.25);
    assert!(frayed.alpha > 0.9);
}

#[test]
fn navigation_helpers_find_failures_knots_and_effects() {
    let strand = demo_strand();
    assert_eq!(strand.next_failure_or_tip(None), Some(8));
    assert_eq!(strand.next_knot(None), Some(7));
    assert_eq!(strand.next_effect_bead(None), Some(1));
    assert_eq!(strand.next_effect_bead(Some(1)), Some(7));
}

#[test]
fn parses_nested_logs_events_skips_intents_and_bundles_code_ops() {
    let record = json!({
        "ok": true,
        "data": { "id": "s-99", "ritual": "marbas-prove", "status": "ended", "outcome": "returned" }
    });
    let logs = json!({
        "ok": true,
        "data": {
            "summon": "s-99",
            "events": [
                { "seq": 1, "ts": 1000, "kind": "summon.start", "text": "invoked", "data": {} },
                { "seq": 2, "ts": 1010, "kind": "op.intent", "text": "dispatch", "data": { "step": "a" } },
                { "seq": 3, "ts": 1020, "kind": "op", "text": "a", "data": { "step": "a", "operation": "data.count" } },
                { "seq": 4, "ts": 1030, "kind": "op", "text": "b", "data": { "step": "b", "operation": "data.clamp" } },
                { "seq": 5, "ts": 1040, "kind": "op", "text": "c", "data": { "step": "c", "operation": "data.slice" } },
                { "seq": 6, "ts": 1100, "kind": "summon.end", "text": "done", "data": {} }
            ]
        }
    });
    let strand = build_strand(&record, &logs);
    assert_eq!(strand.beads.len(), 3); // Root + bundled code ops (x3) + Tip
    assert_eq!(strand.beads[1].kind, BeadKind::Bundle);
    assert_eq!(strand.beads[1].bundle_count, Some(3));
}

#[test]
fn large_strand_auto_folds_into_helical_protein_with_hbond_struts() {
    let mut events = vec![json!({ "seq": 1, "ts": 1000, "kind": "summon.start", "text": "start", "data": {} })];
    for i in 0..20 {
        events.push(json!({
            "seq": (i * 2 + 2) as u64,
            "ts": 1000 + (i * 200) as i64,
            "kind": "model",
            "text": format!("step {i}"),
            "data": { "step": format!("judge_{i}"), "tokens": 200 }
        }));
        events.push(json!({
            "seq": (i * 2 + 3) as u64,
            "ts": 1000 + (i * 200 + 50) as i64,
            "kind": "branch.then",
            "text": "ok",
            "data": { "step": format!("gate_{i}") }
        }));
    }
    events.push(json!({ "seq": 100, "ts": 9000, "kind": "summon.end", "text": "done", "data": {} }));
    let record = json!({ "ok": true, "data": { "id": "s-big", "ritual": "big-run", "status": "ended", "outcome": "returned" } });
    let logs = json!({ "ok": true, "data": { "events": events } });

    let strand = build_strand(&record, &logs);
    assert!(strand.beads.len() > 14);
    let scene = layout_strand(
        &strand,
        &Camera::default(),
        &StrandFrame {
            w: 1200.0,
            h: 800.0,
            t: 0.0,
            reduced_motion: true,
            weight: WeightMode::Time,
            fold: FoldMode::Auto,
            focus_domain: None,
            scan: None,
        },
    );
    // Hydrogen-bond struts item is emitted in folded mode.
    assert!(scene.items.iter().any(|it| it.depth == 5000.0 && !it.drawings.is_empty()));

    // Domain unfold dims beads outside the ±4 window and keeps focused beads bright.
    let focused = layout_strand(
        &strand,
        &Camera::default(),
        &StrandFrame {
            w: 1200.0,
            h: 800.0,
            t: 0.0,
            reduced_motion: true,
            weight: WeightMode::Time,
            fold: FoldMode::Auto,
            focus_domain: Some(10),
            scan: None,
        },
    );
    let inside = focused
        .items
        .iter()
        .find(|it| it.target == Some(StrandTarget::Bead(10)))
        .expect("focused bead");
    let outside = focused
        .items
        .iter()
        .find(|it| it.target == Some(StrandTarget::Bead(0)))
        .expect("unfocused bead");
    assert!(inside.alpha > 0.8);
    assert!(outside.alpha < 0.25);
}

#[test]
fn compare_strands_finds_first_divergence_and_draws_bridge() {
    let primary = demo_strand();
    let baseline = demo_baseline_strand();
    let diff = diff_strands(&primary, &baseline);
    assert_eq!(diff.baseline_id, "s-demo-6b02");
    assert_eq!(diff.version_diff.as_deref(), Some("v2 vs baseline v1"));
    assert!(diff.token_delta > 0);
    let (p_id, b_id, ref reason) = diff.first_divergence.as_ref().expect("divergence");
    assert_eq!((*p_id, *b_id), (7, 7));
    assert!(reason.contains("file_invoice"));

    let scene = layout_strand_compare(
        &primary,
        &baseline,
        &diff,
        &Camera::default(),
        &StrandFrame {
            w: 1200.0,
            h: 800.0,
            t: 0.0,
            reduced_motion: true,
            weight: WeightMode::Time,
            fold: FoldMode::Auto,
            focus_domain: None,
            scan: None,
        },
    );
    assert!(scene.items.iter().any(|it| it.depth == -1000.0));
}

#[test]
fn build_strand_does_not_fabricate_receipt_verified_and_saturates_overflows() {
    // 1. Epitaph hash present without explicit `verified: true` must NOT report Some(true).
    let unverified_record = json!({
        "ok": true,
        "data": {
            "id": "s-unverified",
            "ritual": "check-receipt",
            "status": "ended",
            "epitaph": { "hash": "sha256:deadbeef" }
        }
    });
    let logs = json!({
        "ok": true,
        "data": [
            {
                "seq": 1,
                "ts": 1000,
                "kind": "model.attempt",
                "text": "huge tokens",
                "data": {
                    "step": "m",
                    "prompt_tokens": u64::MAX - 10,
                    "completion_tokens": 500
                }
            }
        ]
    });
    let strand = build_strand(&unverified_record, &logs);
    assert_eq!(strand.epitaph_hash.as_deref(), Some("sha256:deadbeef"));
    assert_eq!(
        strand.receipt_verified, None,
        "missing verified flag must stay None, never fabricated Some(true)"
    );
    assert_eq!(strand.total_tokens, u64::MAX);

    // 2. Explicit `verified: false` stays Some(false); explicit `verified: true` stays Some(true).
    let failed_record = json!({
        "ok": true,
        "data": {
            "id": "s-bad",
            "ritual": "check-receipt",
            "status": "ended",
            "verified": false,
            "epitaph": { "hash": "sha256:bad" }
        }
    });
    assert_eq!(
        build_strand(&failed_record, &json!({"ok": true, "data": []})).receipt_verified,
        Some(false)
    );
    let ok_record = json!({
        "ok": true,
        "data": {
            "id": "s-ok",
            "ritual": "check-receipt",
            "status": "ended",
            "verified": true,
            "epitaph": { "hash": "sha256:good" }
        }
    });
    assert_eq!(
        build_strand(&ok_record, &json!({"ok": true, "data": []})).receipt_verified,
        Some(true)
    );

    // 3. diff_strands saturates u64 differences cleanly instead of overflowing/wrapping.
    let mut big = demo_strand();
    let mut small = demo_baseline_strand();
    big.total_tokens = u64::MAX;
    small.total_tokens = 0;
    big.total_duration_ms = 0;
    small.total_duration_ms = u64::MAX;
    let diff = diff_strands(&big, &small);
    assert_eq!(diff.token_delta, i64::MAX);
    assert_eq!(diff.duration_delta_ms, i64::MIN);
}
