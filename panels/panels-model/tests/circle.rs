use panels_model::{
    apply_demo, core_torus, layout_circle, parse_demo, seal, seal_with_initial, ChainState,
    FeedItem, Font, ImpDot, Ink, Item, MagusState, Realm, Slot,
};
use std::path::PathBuf;

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn make_slot(idx: usize, seated: bool, petitions: u32, plain: bool) -> Slot {
    let name = format!("slot-{idx:02}");
    Slot {
        name: name.clone(),
        twin: if plain { None } else { Some("keeps watch".into()) },
        familiar: name,
        seated,
        motif: if plain {
            None
        } else {
            Some([
                "   ┃   ".into(),
                " ◂━╋━▸ ".into(),
                "   ▾   ".into(),
            ])
        },
        active_runs: 0,
        petitions,
        granted: Vec::new(),
        demo_imps: Vec::new(),
        demo_spoke_lit: false,
    }
}

fn make_realm(count: usize, plain: bool) -> Realm {
    Realm {
        title: if plain {
            "Summonr".into()
        } else {
            "Pandæmonium".into()
        },
        slots: (0..count).map(|i| make_slot(i, true, 0, plain)).collect(),
        magus: MagusState::default(),
        chain: ChainState {
            count: 3,
            head: "abcdef1234567890".into(),
            graveyard: 5,
        },
        feed: vec![FeedItem {
            at_ms: 1000,
            who: if plain { "You".into() } else { "The Magus".into() },
            text: "write-note ended returned".into(),
        }],
        plain,
        notice: None,
        demo: false,
        demo_feed: Vec::new(),
    }
}

fn approx_text_rect(x: f32, y: f32, text: &str, size: f32) -> (f32, f32, f32, f32) {
    let w = (text.chars().count() as f32 * size * 0.62).max(size);
    let h = size * 1.2;
    (x, y, x + w, y + h)
}

fn rects_overlap(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

#[test]
fn golden_seal_lilith() {
    let motif = [
        " ▲ ▲ ▲ ".to_string(),
        " ╰─☾─╯ ".to_string(),
        "  ╱ ╲  ".to_string(),
    ];
    let rendered = seal(Some(&motif)).join("\n");
    assert_eq!(rendered, golden("seal_lilith.txt"));
}

#[test]
fn golden_seal_plain_initial() {
    let rendered = seal_with_initial(None, 'A').join("\n");
    assert_eq!(rendered, golden("seal_plain_initial.txt"));
    // `seal(None)` also produces a valid 13x5 frame.
    let default_plain = seal(None);
    assert!(default_plain.iter().all(|row| row.chars().count() == 13));
}

#[test]
fn golden_core_torus_frame0_mark_q() {
    assert_eq!(core_torus(0, '?'), golden("core_torus_frame0_mark_q.txt"));
}

#[test]
fn labels_never_overlap_for_0_1_7_12_24_slots() {
    for (w, h) in [(1920.0_f32, 1080.0_f32), (960.0_f32, 540.0_f32)] {
        for count in [0, 1, 7, 12, 24] {
            let realm = make_realm(count, false);
            let scene = layout_circle(&realm, w, h, 0, true);

            let slot_names: Vec<String> = realm.slots.iter().map(|s| s.name.clone()).collect();
            let mut boxes = Vec::new();
            for item in &scene.items {
                if let Item::Text {
                    x,
                    y,
                    text,
                    font: Font::Display,
                    size,
                    ..
                } = item
                {
                    if slot_names.contains(text) {
                        boxes.push((text.clone(), approx_text_rect(*x, *y, text, *size)));
                    }
                }
            }
            assert_eq!(
                boxes.len(),
                count,
                "expected {count} slot labels at {w}x{h}, got {}",
                boxes.len()
            );
            for i in 0..boxes.len() {
                for j in (i + 1)..boxes.len() {
                    assert!(
                        !rects_overlap(boxes[i].1, boxes[j].1),
                        "overlap at {w}x{h} (n={count}): {} {:?} vs {} {:?}",
                        boxes[i].0,
                        boxes[i].1,
                        boxes[j].0,
                        boxes[j].1
                    );
                }
            }
        }
    }
}

#[test]
fn zero_familiars_shows_empty_message() {
    let realm = make_realm(0, true);
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, .. } if text.contains("no familiars yet")
        )),
        "expected 'no familiars yet' in scene"
    );
}

#[test]
fn unseated_slot_is_faint_and_says_not_yet_raised() {
    let mut realm = make_realm(1, false);
    realm.slots[0].seated = false;
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, ink: Ink::Faint, .. } if text == "not yet raised"
        )),
        "expected faint 'not yet raised' status line"
    );
    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, ink: Ink::Faint, .. } if text == "slot-00"
        )),
        "expected unseated slot name in Ink::Faint"
    );
}

#[test]
fn lit_spoke_only_when_petitions_wait() {
    let mut realm = make_realm(3, false);
    realm.slots[1].petitions = 2;
    realm.magus.petitions_total = 2;
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    let spokes: Vec<&Item> = scene
        .items
        .iter()
        .filter(|item| matches!(item, Item::Line { .. }))
        .collect();
    assert_eq!(spokes.len(), 3, "expected 3 spokes, got {}", spokes.len());
    let lit: Vec<_> = spokes
        .iter()
        .filter(|item| {
            matches!(
                item,
                Item::Line {
                    ink: Ink::Apricot,
                    dashed: false,
                    ..
                }
            )
        })
        .collect();
    let unlit: Vec<_> = spokes
        .iter()
        .filter(|item| {
            matches!(
                item,
                Item::Line {
                    ink: Ink::Faint,
                    dashed: true,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(lit.len(), 1);
    assert_eq!(unlit.len(), 2);
}

#[test]
fn demo_mark_present_only_in_demo() {
    let mut realm = make_realm(2, false);
    let live = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(
        !live.items.iter().any(|item| matches!(
            item,
            Item::Text { text, .. } if text == "DEMO"
        )),
        "DEMO mark must not appear outside demo mode"
    );

    let script = parse_demo(
        r#"{"at_ms":0,"familiar":"slot-00","who":"slot-00","kind":{"type":"spoke","lit":true}}"#,
    )
    .unwrap();
    apply_demo(&mut realm, &script, 0);
    let demo_scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(
        demo_scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, ink: Ink::Apricot, .. } if text == "DEMO"
        )),
        "DEMO mark in Ink::Apricot must appear in demo mode"
    );
}

#[test]
fn reduced_motion_scene_is_stable_across_time() {
    let mut realm = make_realm(3, false);
    realm.magus.active_runs = 1;
    realm.demo = true;
    realm.slots[0].demo_imps = vec![ImpDot { cap: 4, at_work: 2 }];

    let a = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    let b = layout_circle(&realm, 1920.0, 1080.0, 10_000, true);
    assert_eq!(a, b);

    // Without reduced motion, active runs / imps do animate across time.
    let moving_a = layout_circle(&realm, 1920.0, 1080.0, 0, false);
    let moving_b = layout_circle(&realm, 1920.0, 1080.0, 10_000, false);
    assert_ne!(moving_a, moving_b);
}

#[test]
fn plain_mode_has_no_realm_vocabulary() {
    let mut realm = make_realm(3, true);
    realm.magus.petitions_total = 1;
    realm.slots[0].petitions = 1;
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    let forbidden = ["sigil", "imp", "legion", "whisper", "magus"];
    for item in &scene.items {
        if let Item::Text { text, .. } = item {
            let lower = text.to_lowercase();
            for word in forbidden {
                assert!(
                    !lower.contains(word),
                    "plain mode must not contain `{word}`: {text:?}"
                );
            }
        }
    }
    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, .. } if text == "You"
        )),
        "plain mode must label the centre 'You'"
    );
}
