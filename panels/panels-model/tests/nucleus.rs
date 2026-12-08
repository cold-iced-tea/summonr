use panels_model::nucleus::{hit, layout_nucleus, Body, Drawing, Frame, NucleusScene};
use panels_model::souls::Souls;
use panels_model::space::{project, Camera, LOOK_Y};
use panels_model::{build_realm, parse_realm, Envelopes, Realm};
use serde_json::json;

fn realm(plain: bool) -> Realm {
    let empty = json!({"ok": true, "data": []});
    let env = Envelopes {
        familiars: json!({"ok": true, "data": [{"name": "lilith", "created": 1}, {"name": "builder", "revoked": 1, "created": 2}]}),
        active: json!({"ok": true, "data": [
            {"id": "parent", "ritual": "work", "familiar": "familiar:lilith"},
            {"id": "child", "ritual": "part", "parent": "parent"}
        ]}),
        ended: json!({"ok": true, "data": [
            {"id": "ember", "ritual": "older", "familiar": "familiar:lilith"},
            {"id": "owner", "ritual": "older"},
            {"id": "drill", "ritual": "commit-work", "familiar": "familiar:builder"}
        ]}),
        petitions: json!({"ok": true, "data": [{"id": "asked", "familiar": "familiar:lilith"}]}),
        chain: empty.clone(),
        status: empty,
    };
    let file = include_str!("fixtures/realm/pandaemonium.yaml");
    build_realm(&env, (!plain).then(|| parse_realm(file)))
}

fn frame(t: f32, reduced_motion: bool) -> Frame {
    Frame {
        w: 1000.0,
        h: 800.0,
        t,
        now_ms: 0,
        reduced_motion,
    }
}

fn scene_at(realm: &Realm, cam: &Camera, t: f32, reduced_motion: bool) -> NucleusScene {
    layout_nucleus(realm, &Souls::default(), cam, &frame(t, reduced_motion))
}

#[test]
fn look_point_is_screen_centre_and_scale_follows_height() {
    let p = project(&Camera::default(), [0.0, LOOK_Y, 0.0], 1000.0, 800.0);
    let cam = Camera::default();
    assert_eq!((p.x, p.y, p.depth), (500.0, 400.0, 0.0));
    assert!((p.scale - 1.1 * 800.0 / cam.dist).abs() < 1e-5);
}

#[test]
fn nearer_points_scale_larger() {
    let cam = Camera {
        yaw: 0.0,
        pitch: 0.0,
        dist: 1500.0,
    };
    assert!(
        project(&cam, [0.0, 0.0, -100.0], 1000.0, 800.0).scale
            > project(&cam, [0.0, 0.0, 100.0], 1000.0, 800.0).scale
    );
}

#[test]
fn camera_clamps_pitch_and_dist() {
    let mut cam = Camera::default();
    cam.turn(1.0, 10.0);
    cam.zoom(-5000.0);
    assert_eq!((cam.pitch, cam.dist), (1.35, 900.0));
    cam.turn(-1.0, -10.0);
    cam.zoom(9000.0);
    assert_eq!(
        (cam.pitch, cam.dist),
        (0.12, 6000.0),
        "never below the plain"
    );
    cam.reset();
    assert_eq!(cam, Camera::default());
}

#[test]
fn items_sorted_far_to_near() {
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    assert!(scene.items.windows(2).all(|w| w[0].depth >= w[1].depth));
}

#[test]
fn only_existing_familiars_have_bodies() {
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    assert_eq!(
        scene
            .items
            .iter()
            .filter(|i| matches!(i.body, Some(Body::Familiar(_))))
            .count(),
        2,
        "seven offices in the realm file, two familiars that exist"
    );
}

#[test]
fn revoked_familiar_has_no_orbit_only_a_graveyard_marker() {
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    // Lilith keeps her orbit; the revoked builder gets none.
    let orbits = scene
        .items
        .iter()
        .filter(|i| {
            i.body.is_none()
                && i.depth == f32::INFINITY
                && i.drawings.iter().any(|d| matches!(d, Drawing::Path { .. }))
        })
        .count();
    assert_eq!(orbits, 1);
    let marker = scene
        .items
        .iter()
        .find(|i| i.body == Some(Body::Familiar(1)))
        .unwrap();
    assert!(marker.alpha <= 0.45);
    let nucleus = scene
        .items
        .iter()
        .find(|i| i.body == Some(Body::Nucleus))
        .unwrap();
    assert!(
        marker.centre[1] > nucleus.centre[1],
        "the marker sits below, at the graveyard"
    );
    assert!(marker
        .drawings
        .iter()
        .any(|d| matches!(d, Drawing::Text { text, .. } if text.ends_with("· revoked"))));
    // Its past run still threads to it.
    let drill = scene
        .items
        .iter()
        .find(|i| i.body == Some(Body::Ember("drill".into())))
        .unwrap();
    assert!(drill.drawings.iter().any(
        |d| matches!(d, Drawing::Path { points, .. } if points.last() == Some(&marker.centre))
    ));
}

#[test]
fn ember_thread_points_to_its_familiar_or_the_nucleus() {
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    for (id, target) in [("ember", Body::Familiar(0)), ("owner", Body::Nucleus)] {
        let ember = scene
            .items
            .iter()
            .find(|i| i.body == Some(Body::Ember(id.into())))
            .unwrap();
        let target = scene
            .items
            .iter()
            .find(|i| i.body == Some(target.clone()))
            .unwrap();
        assert!(ember.drawings.iter().any(|drawing| matches!(drawing,
            Drawing::Path { points, .. } if points.last() == Some(&target.centre))));
    }
}

#[test]
fn child_run_is_a_moon_of_its_parent() {
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    let parent = scene
        .items
        .iter()
        .find(|i| i.body == Some(Body::Run("parent".into())))
        .unwrap();
    let child = scene
        .items
        .iter()
        .find(|i| i.body == Some(Body::Run("child".into())))
        .unwrap();
    assert!(child.drawings.iter().any(|drawing| matches!(drawing,
        Drawing::Path { points, .. } if points.first() == Some(&parent.centre))));
}

#[test]
fn petition_lights_its_spoke_and_puts_question_mark_in_nucleus() {
    use panels_model::nucleus::Ink;
    let scene = scene_at(&realm(false), &Camera::default(), 0.0, false);
    assert!(scene
        .items
        .iter()
        .flat_map(|i| &i.drawings)
        .any(|d| matches!(
            d,
            Drawing::Path {
                ink: Ink::Apricot,
                ..
            }
        )));
    assert!(scene
        .items
        .iter()
        .flat_map(|i| &i.drawings)
        .any(|d| matches!(d, Drawing::Text { text, .. } if text == "?")));
}

#[test]
fn hit_prefers_nearest_body() {
    use panels_model::nucleus::{Item, NucleusScene};
    let body = |body, depth| Item {
        body: Some(body),
        depth,
        alpha: 1.0,
        centre: [10.0, 10.0],
        radius: 20.0,
        drawings: vec![],
        demo: false,
    };
    let scene = NucleusScene {
        items: vec![body(Body::Nucleus, 0.0), body(Body::Witness, -10.0)],
    };
    assert_eq!(hit(&scene, 10.0, 10.0), Some(Body::Witness));
    assert_eq!(hit(&scene, 100.0, 100.0), None);
}

#[test]
fn reduced_motion_scene_is_stable_across_time() {
    let realm = realm(false);
    let cam = Camera::default();
    assert_eq!(
        scene_at(&realm, &cam, 0.0, true),
        scene_at(&realm, &cam, 60.0, true)
    );
}

#[test]
fn plain_mode_has_no_realm_vocabulary() {
    let scene = scene_at(&realm(true), &Camera::default(), 0.0, false);
    let labels: Vec<_> = scene
        .items
        .iter()
        .flat_map(|i| &i.drawings)
        .filter_map(|d| match d {
            Drawing::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(labels.contains(&"You"));
    assert!(!labels
        .iter()
        .any(|s| s.contains("Magus") || s.contains("Oratory") || s.contains("graveyard")));
}

#[test]
fn demo_items_only_with_demo_flag() {
    let mut realm = realm(false);
    let cam = Camera::default();
    assert!(!scene_at(&realm, &cam, 0.0, false)
        .items
        .iter()
        .any(|i| i.demo));
    realm.demo = true;
    assert!(scene_at(&realm, &cam, 0.0, false)
        .items
        .iter()
        .any(|i| i.demo));
}
