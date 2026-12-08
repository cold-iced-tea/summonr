use panels_model::{
    apply_demo, core_torus, layout_circle, parse_demo, seal, seal_with_initial, Adversary,
    ChainState, FeedItem, Font, ImpDot, Ink, Item, MagusState, Realm, Slot,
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
        twin: if plain {
            None
        } else {
            Some("keeps watch".into())
        },
        familiar: name,
        revoked: !seated,
        motif: if plain {
            None
        } else {
            Some(["   ┃   ".into(), " ◂━╋━▸ ".into(), "   ▾   ".into()])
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
        adversary: if plain {
            None
        } else {
            Some(Adversary {
                name: "Shaitan".into(),
                twin: "the adversary".into(),
                familiar: None,
            })
        },
        magus: MagusState::default(),
        chain: ChainState {
            count: 3,
            head: "abcdef1234567890".into(),
            graveyard: 5,
        },
        feed: vec![FeedItem {
            at_ms: 1000,
            who: if plain {
                "You".into()
            } else {
                "The Magus".into()
            },
            text: "write-note ended returned".into(),
        }],
        plain,
        notice: None,
        demo: false,
        active_runs: Vec::new(),
        graveyard_runs: Vec::new(),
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
            let slot_tails: Vec<String> = slot_names
                .iter()
                .map(|s| s.chars().skip(1).collect())
                .collect();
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
                    if slot_names.contains(text) || slot_tails.contains(text) {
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
    realm.slots[0].revoked = true;
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, ink: Ink::Faint, .. } if text == "revoked"
        )),
        "expected faint 'revoked' status line"
    );
    assert!(
        scene.items.iter().any(|item| matches!(
            item,
            Item::Text { text, ink: Ink::Faint, .. } if text == "slot-00" || text == "lot-00"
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

fn segment_intersects_rect(from: (f32, f32), to: (f32, f32), rect: (f32, f32, f32, f32)) -> bool {
    let (x0, y0) = from;
    let (x1, y1) = to;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;
    for (p, q) in [
        (-dx, x0 - rect.0),
        (dx, rect.2 - x0),
        (-dy, y0 - rect.1),
        (dy, rect.3 - y0),
    ] {
        if p.abs() < 1e-6 {
            if q < 0.0 {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                if t > t1 {
                    return false;
                }
                if t > t0 {
                    t0 = t;
                }
            } else {
                if t < t0 {
                    return false;
                }
                if t < t1 {
                    t1 = t;
                }
            }
        }
    }
    t0 <= t1
}

fn rect_contains(outer: (f32, f32, f32, f32), inner: (f32, f32, f32, f32)) -> bool {
    outer.0 <= inner.0 + 0.5
        && outer.1 <= inner.1 + 0.5
        && outer.2 >= inner.2 - 0.5
        && outer.3 >= inner.3 - 0.5
}

#[test]
fn office_names_have_apricot_initial_except_in_plain_mode() {
    let mut realm = make_realm(2, false);
    realm.slots[0].name = "Lilith".into();
    realm.slots[1].name = "Seere".into();
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    // Window title: P (Apricot, ~52) + andæmonium (Ink, 34).
    assert!(
        scene.items.iter().any(|i| matches!(
            i,
            Item::Text { text, ink: Ink::Apricot, font: Font::Display, size, .. }
                if text == "P" && *size >= 45.0
        )),
        "expected rubricated 'P' for window title"
    );
    assert!(
        scene.items.iter().any(|i| matches!(
            i,
            Item::Text { text, ink: Ink::Ink, font: Font::Display, .. }
                if text == "andæmonium"
        )),
        "expected window title tail 'andæmonium'"
    );

    // Rail section titles: Waiting on you, Moving now (Apricot initial ~30 on 24).
    for (init, tail) in [("W", "aiting on you"), ("M", "oving now")] {
        assert!(
            scene.items.iter().any(|i| matches!(
                i,
                Item::Text { text, ink: Ink::Apricot, font: Font::Display, size, .. }
                    if text == init && *size >= 28.0
            )),
            "expected rubricated '{init}' for section title"
        );
        assert!(
            scene.items.iter().any(|i| matches!(
                i,
                Item::Text { text, ink: Ink::Ink, font: Font::Display, .. }
                    if text == tail
            )),
            "expected section title tail '{tail}'"
        );
    }

    // Office names: L + ilith, S + eere (Apricot initial ~27 on 21).
    for (init, tail) in [("L", "ilith"), ("S", "eere")] {
        assert!(
            scene.items.iter().any(|i| matches!(
                i,
                Item::Text { text, ink: Ink::Apricot, font: Font::Display, size, .. }
                    if text == init && *size >= 25.0
            )),
            "expected rubricated '{init}' for office"
        );
        assert!(
            scene.items.iter().any(|i| matches!(
                i,
                Item::Text { text, font: Font::Display, .. } if text == tail
            )),
            "expected office tail '{tail}'"
        );
    }

    // Adversary section initial is RUBRIC.
    assert!(
        scene.items.iter().any(|i| matches!(
            i,
            Item::Text { text, ink: Ink::Rubric, font: Font::Display, .. } if text == "S"
        )),
        "expected RUBRIC initial for adversary"
    );

    // Plain mode: NO rubricated initials.
    let mut plain = make_realm(2, true);
    plain.slots[0].name = "alpha".into();
    plain.slots[1].name = "beta".into();
    let plain_scene = layout_circle(&plain, 1920.0, 1080.0, 0, true);
    assert!(
        !plain_scene.items.iter().any(|i| matches!(
            i,
            Item::Text {
                ink: Ink::Apricot,
                font: Font::Display,
                ..
            }
        )),
        "plain mode must not have rubricated Display initials"
    );
    assert!(plain_scene.items.iter().any(|i| matches!(
        i,
        Item::Text { text, font: Font::Display, .. } if text == "alpha"
    )));
    assert!(plain_scene.items.iter().any(|i| matches!(
        i,
        Item::Text { text, font: Font::Display, .. } if text == "Waiting on you"
    )));
}

#[test]
fn spokes_never_cross_seals_or_labels() {
    let mut realm = make_realm(7, false);
    for (i, name) in [
        "Lilith",
        "Seere",
        "Marbas",
        "Foras",
        "Andromalius",
        "Murmur",
        "Vassago",
    ]
    .iter()
    .enumerate()
    {
        realm.slots[i].name = (*name).into();
    }

    for (w, h) in [(1920.0_f32, 1080.0_f32), (960.0_f32, 540.0_f32)] {
        let scene = layout_circle(&realm, w, h, 0, true);
        let spokes: Vec<((f32, f32), (f32, f32))> = scene
            .items
            .iter()
            .filter_map(|i| match *i {
                Item::Line { from, to, .. } => Some((from, to)),
                _ => None,
            })
            .collect();
        assert_eq!(spokes.len(), 7, "expected 7 spokes at {w}x{h}");

        // Collect all seal rows and slot label text rects (left of the rail).
        let rail_x = if w >= 1400.0 {
            w - 560.0
        } else {
            w - (w * 0.34).min(560.0)
        };
        let slot_text_rects: Vec<(String, (f32, f32, f32, f32))> = scene
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Text {
                    x,
                    y,
                    text,
                    font,
                    size,
                    ..
                } if *x < rail_x
                    && *y > 60.0
                    && *y < h - 35.0
                    && text != "The Magus"
                    && !text.contains("nothing waits")
                    && !text.starts_with("chain ")
                    && !text.contains('█')
                    && !text.contains('▓')
                    && !text.contains('▒')
                    && !text.contains('░') =>
                {
                    let rect = if *font == Font::Mono && (size - 12.0).abs() < 0.1 {
                        (*x, *y, *x + text.chars().count() as f32 * 7.2, *y + 14.0)
                    } else {
                        approx_text_rect(*x, *y, text, *size)
                    };
                    Some((text.clone(), rect))
                }
                _ => None,
            })
            .collect();
        assert!(!slot_text_rects.is_empty());

        for (from, to) in &spokes {
            for (text, rect) in &slot_text_rects {
                assert!(
                    !segment_intersects_rect(*from, *to, *rect),
                    "spoke {from:?}->{to:?} intersects slot text {text:?} {rect:?} at {w}x{h}"
                );
            }
        }
    }
}

#[test]
fn every_label_has_paper_backdrop_after_outer_ring() {
    let mut realm = make_realm(7, false);
    for (i, name) in [
        "Lilith",
        "Seere",
        "Marbas",
        "Foras",
        "Andromalius",
        "Murmur",
        "Vassago",
    ]
    .iter()
    .enumerate()
    {
        realm.slots[i].name = (*name).into();
    }
    let scene = layout_circle(&realm, 1920.0, 1080.0, 0, true);

    let last_ring_idx = scene
        .items
        .iter()
        .rposition(|i| matches!(i, Item::Ring { .. }))
        .expect("expected rings");

    let backdrops: Vec<(f32, f32, f32, f32)> = scene
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, i)| match *i {
            Item::Quad {
                rect,
                ink: Ink::Paper,
            } if idx > last_ring_idx => Some(rect),
            _ => None,
        })
        .collect();
    assert!(
        backdrops.len() >= 7,
        "expected Paper backdrop quads drawn after rings, got {}",
        backdrops.len()
    );

    let tails: Vec<String> = realm
        .slots
        .iter()
        .map(|s| s.name.chars().skip(1).collect())
        .collect();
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
            if tails.contains(text) {
                let r = approx_text_rect(*x, *y, text, *size);
                assert!(
                    backdrops.iter().any(|b| rect_contains(*b, r)),
                    "label {text:?} {r:?} is not covered by any Paper backdrop quad after rings"
                );
            }
        }
    }
}

#[test]
fn magus_line_shows_active_run_count_when_above_zero() {
    let mut realm = make_realm(2, false);
    let idle = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(idle.items.iter().any(|i| matches!(
        i,
        Item::Text { text, .. } if text == "nothing waits on you"
    )));
    assert!(!idle.items.iter().any(|i| matches!(
        i,
        Item::Text { text, .. } if text.contains("at work")
    )));

    realm.magus.active_runs = 2;
    realm.slots[0].active_runs = 1;
    let active = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(
        active.items.iter().any(|i| matches!(
            i,
            Item::Text { text, .. } if text.contains("nothing waits on you") && text.contains("3 at work")
        )),
        "expected 'nothing waits on you' and '3 at work' on Magus line"
    );

    realm.magus.petitions_total = 1;
    realm.slots[0].petitions = 1;
    let both = layout_circle(&realm, 1920.0, 1080.0, 0, true);
    assert!(
        both.items.iter().any(|i| matches!(
            i,
            Item::Text { text, .. } if text.contains("1 petition") && text.contains("3 at work")
        )),
        "expected petitions and '3 at work' on Magus line"
    );
}
