//! The graveyard plain and the souls of ended runs.
use panels_model::nucleus::{ember_position, layout_nucleus, Body, Drawing, Frame, Item};
use panels_model::souls::{Souls, FALL_S};
use panels_model::space::{project, Camera, PLAIN_Y};
use panels_model::{build_realm, Envelopes, Realm};
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const NOW: i64 = 1_000 * HOUR;

fn realm(active: Value, ended: Value) -> Realm {
    let empty = json!({"ok": true, "data": []});
    build_realm(
        &Envelopes {
            familiars: json!({"ok": true, "data": [{"name": "lilith", "created": 1}]}),
            active: json!({"ok": true, "data": active}),
            ended: json!({"ok": true, "data": ended}),
            petitions: empty.clone(),
            chain: empty.clone(),
            status: empty,
        },
        None,
    )
}

fn frame(t: f32) -> Frame {
    Frame {
        w: 1000.0,
        h: 800.0,
        t,
        now_ms: NOW,
        reduced_motion: false,
    }
}

fn ember<'a>(items: &'a [Item], id: &str) -> Vec<&'a Item> {
    items
        .iter()
        .filter(|i| i.body == Some(Body::Ember(id.into())))
        .collect()
}

fn radius([x, _, z]: [f32; 3]) -> f32 {
    x.hypot(z)
}

#[test]
fn embers_rest_on_the_plain_and_older_ones_lie_further_out() {
    let fresh = ember_position("a", 0.0);
    let day = ember_position("a", 24.0);
    let year = ember_position("a", 24.0 * 365.0);
    assert_eq!(fresh[1], day[1]);
    assert!((fresh[1] - PLAIN_Y).abs() < 10.0);
    assert!(radius(fresh) < radius(day) && radius(day) < radius(year));
    assert!(
        radius(year) < 5000.0,
        "a year still fits on the visible plain"
    );
    // Position is stable per run: an ember does not jump when other runs end.
    assert_eq!(ember_position("a", 3.0), ember_position("a", 3.0));
    assert_ne!(ember_position("a", 3.0), ember_position("b", 3.0));
}

#[test]
fn plain_lies_below_the_nucleus_from_every_allowed_angle() {
    let mut cam = Camera::default();
    for _ in 0..3 {
        let magus = project(&cam, [0.0; 3], 1000.0, 800.0);
        let plain = project(&cam, [0.0, PLAIN_Y, 0.0], 1000.0, 800.0);
        assert!(plain.y > magus.y + 100.0);
        cam.turn(0.0, -10.0);
    }
}

#[test]
fn a_threads_fades_over_a_day_but_the_ember_stays() {
    let r = realm(
        json!([]),
        json!([
            {"id": "recent", "ritual": "r", "familiar": "familiar:lilith", "ended": NOW - HOUR},
            {"id": "old", "ritual": "r", "familiar": "familiar:lilith", "ended": NOW - 48 * HOUR}
        ]),
    );
    let scene = layout_nucleus(&r, &Souls::default(), &Camera::default(), &frame(0.0));
    let has_thread = |id| {
        ember(&scene.items, id)
            .iter()
            .any(|i| i.drawings.iter().any(|d| matches!(d, Drawing::Path { .. })))
    };
    assert!(has_thread("recent"));
    assert!(!has_thread("old"));
    assert_eq!(ember(&scene.items, "old").len(), 1, "never vanishes");
}

#[test]
fn a_run_seen_ending_releases_a_soul_that_lands_as_its_ember() {
    let before = realm(
        json!([{"id": "r", "ritual": "work", "familiar": "familiar:lilith"}]),
        json!([]),
    );
    let after = realm(
        json!([]),
        json!([{"id": "r", "ritual": "work", "familiar": "familiar:lilith", "outcome": "returned", "ended": NOW}]),
    );
    let mut souls = Souls::default();
    souls.observe(&before, &after, 10.0);
    assert_eq!(souls.falling.len(), 1);
    let cam = Camera::default();
    let resting = project(&cam, ember_position("r", 0.0), 1000.0, 800.0);

    let mid = layout_nucleus(&after, &souls, &cam, &frame(10.0 + FALL_S / 2.0));
    let falling = ember(&mid.items, "r");
    assert!(!falling.is_empty(), "the soul is clickable as the run");
    assert!(
        falling.iter().all(|i| i.centre[1] < resting.y - 20.0),
        "still above the plain"
    );

    souls.tick(&after, 10.0 + FALL_S + 0.1);
    assert!(souls.falling.is_empty());
    let landed = layout_nucleus(&after, &souls, &cam, &frame(10.0 + FALL_S + 0.1));
    let rest = ember(&landed.items, "r");
    assert_eq!(rest.len(), 1);
    assert!((rest[0].centre[1] - resting.y).abs() < 1.0);
}

#[test]
fn only_runs_seen_ending_release_souls() {
    let before = realm(json!([]), json!([]));
    let after = realm(
        json!([]),
        json!([{"id": "old", "ritual": "w", "ended": NOW}]),
    );
    let mut souls = Souls::default();
    souls.observe(&before, &after, 1.0);
    assert!(
        souls.falling.is_empty(),
        "first sight of an old run is not a death"
    );
    // A run still active is not dead either.
    let running = realm(json!([{"id": "x", "ritual": "w"}]), json!([]));
    souls.observe(&running, &running, 2.0);
    assert!(souls.falling.is_empty());
}

#[test]
fn demo_souls_fall_only_in_demo_and_are_marked() {
    let mut r = realm(json!([]), json!([]));
    let mut souls = Souls::default();
    for k in 0..40 {
        souls.tick(&r, k as f32 * 0.25);
    }
    assert!(souls.falling.is_empty() && souls.demo_embers.is_empty());

    r.demo = true;
    for k in 0..80 {
        souls.tick(&r, k as f32 * 0.25);
    }
    assert!(!souls.falling.is_empty() || !souls.demo_embers.is_empty());
    let scene = layout_nucleus(&r, &souls, &Camera::default(), &frame(20.0));
    let invented: Vec<_> = scene
        .items
        .iter()
        .filter(|i| matches!(&i.body, Some(Body::Ember(id)) if id.starts_with("demo-")))
        .collect();
    assert!(!invented.is_empty() && invented.iter().all(|i| i.demo));

    r.demo = false;
    souls.tick(&r, 21.0);
    assert!(souls.falling.is_empty() && souls.demo_embers.is_empty());
}

#[test]
fn revivable_runs_keep_a_pulse_at_any_age() {
    let r = realm(
        json!([]),
        json!([
            {"id": "spent", "ritual": "r", "outcome": "exhausted", "ended": NOW - 400 * HOUR},
            {"id": "done", "ritual": "r", "outcome": "returned", "ended": NOW - 400 * HOUR}
        ]),
    );
    let alpha = |id, t| {
        let s = layout_nucleus(&r, &Souls::default(), &Camera::default(), &frame(t));
        ember(&s.items, id)[0].alpha
    };
    let spent: Vec<f32> = (0..8).map(|k| alpha("spent", k as f32 * 0.4)).collect();
    assert!(
        spent.iter().cloned().fold(0.0, f32::max) - spent.iter().cloned().fold(1.0, f32::min)
            > 0.05
    );
    assert!(spent[0] > alpha("done", 0.0));
    assert_eq!(alpha("done", 0.0), alpha("done", 1.3));
}
