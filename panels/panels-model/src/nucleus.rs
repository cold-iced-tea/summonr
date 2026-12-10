use crate::art::seal_with_initial;
use crate::snapshot::{ActiveRun, Realm};
use crate::souls::{Souls, FALL_S};
use crate::space::{project, rotate_x, rotate_y, Camera, Projected, PLAIN_Y};
use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Paper,
    Panel,
    Rule,
    Ink,
    Ink2,
    Dim,
    Mute,
    Faint,
    Violet,
    VioletDeep,
    Apricot,
    ApricotBright,
    Rubric,
}

impl Ink {
    /// Exact hex RGB values from the style guide token table.
    pub const fn hex(self) -> u32 {
        match self {
            Self::Paper => 0x090b09,
            Self::Panel => 0x0f130e,
            Self::Rule => 0x333b2a,
            Self::Ink => 0xd6dfbc,
            Self::Ink2 => 0xc3cba9,
            Self::Dim => 0xa0ac8b,
            Self::Mute => 0x7d876b,
            Self::Faint => 0x5d6650,
            Self::Violet => 0xb39cc5,
            Self::VioletDeep => 0x3a3346,
            Self::Apricot => 0xd8a478,
            Self::ApricotBright => 0xffb885,
            Self::Rubric => 0xf49686,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Font {
    Display,
    SmallCaps,
    Mono,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Nucleus,
    Familiar(usize),
    Run(String),
    Ember(String),
    Witness,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Drawing {
    Text {
        at: [f32; 2],
        text: String,
        ink: Ink,
        font: Font,
        size: f32,
        centered: bool,
    },
    Path {
        points: Vec<[f32; 2]>,
        ink: Ink,
        alpha: f32,
        width: f32,
        dash: Option<[f32; 2]>,
    },
    HexPath {
        points: Vec<[f32; 2]>,
        hex: u32,
        alpha: f32,
        width: f32,
        dash: Option<[f32; 2]>,
    },
    Keycap {
        at: [f32; 2],
        size: [f32; 2],
        plate_hex: u32,
        border_hex: u32,
        fg_hex: u32,
        glyph: String,
        font_size: f32,
    },
    Dot {
        at: [f32; 2],
        radius: f32,
        ink: Ink,
    },
    Quad {
        origin: [f32; 2],
        size: [f32; 2],
        ink: Ink,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub depth: f32,
    pub alpha: f32,
    pub body: Option<Body>,
    pub centre: [f32; 2],
    pub radius: f32,
    pub drawings: Vec<Drawing>,
    pub demo: bool,
}

impl Item {
    fn new(p: Projected) -> Self {
        Self {
            depth: p.depth,
            alpha: fade(p.depth),
            body: None,
            centre: xy(p),
            radius: 0.0,
            drawings: Vec::new(),
            demo: false,
        }
    }

    fn text(
        &mut self,
        at: [f32; 2],
        text: impl Into<String>,
        ink: Ink,
        font: Font,
        size: f32,
        centered: bool,
    ) {
        self.drawings.push(Drawing::Text {
            at,
            text: text.into(),
            ink,
            font,
            size,
            centered,
        });
    }

    fn path(
        &mut self,
        points: Vec<[f32; 2]>,
        ink: Ink,
        alpha: f32,
        width: f32,
        dash: Option<[f32; 2]>,
    ) {
        self.drawings.push(Drawing::Path {
            points,
            ink,
            alpha,
            width,
            dash,
        });
    }

    fn body(&mut self, body: Body, radius: f32) {
        self.body = Some(body);
        self.radius = radius;
    }
}

/// One frame's viewport and clocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub w: f32,
    pub h: f32,
    /// Seconds since the panel opened.
    pub t: f32,
    /// Wall-clock milliseconds, for the age of ended runs.
    pub now_ms: i64,
    pub reduced_motion: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NucleusScene {
    pub items: Vec<Item>,
}

fn xy(p: Projected) -> [f32; 2] {
    [p.x, p.y]
}

fn fade(z: f32) -> f32 {
    (0.75 - z / 1400.0).clamp(0.3, 1.0)
}

fn between(a: Projected, b: Projected, amount: f32) -> [f32; 2] {
    [a.x + (b.x - a.x) * amount, a.y + (b.y - a.y) * amount]
}

fn orbit(index: usize, angle: f32) -> [f32; 3] {
    let i = index as f32;
    let (sin, cos) = angle.sin_cos();
    let radius = 560.0 + 150.0 * i;
    rotate_y(
        rotate_x([radius * cos, 0.0, radius * sin], 0.35 + 0.5 * i),
        1.9 * i,
    )
}

/// Two stable numbers in [0, 1) from a run id, so an ember keeps its place.
fn seed(id: &str) -> (f32, f32) {
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    (
        (h & 0xffff) as f32 / 65536.0,
        ((h >> 16) & 0xffff) as f32 / 65536.0,
    )
}

/// Where a run's ember rests: on the plain, further from the nucleus the longer
/// ago it ended. The scale is logarithmic so any age fits and recent history stays near.
pub fn ember_position(id: &str, hours: f32) -> [f32; 3] {
    let (angle, jitter) = seed(id);
    let r = 200.0 + 60.0 * jitter + 170.0 * (1.0 + hours.max(0.0)).log2();
    let (sin, cos) = (angle * TAU).sin_cos();
    [r * cos, PLAIN_Y + 6.0, r * sin]
}

struct EmberView<'a> {
    id: &'a str,
    ritual: &'a str,
    outcome: &'a str,
    hours: f32,
    demo: bool,
}

fn push_ember(
    items: &mut Vec<Item>,
    project: &impl Fn([f32; 3]) -> Projected,
    host: Projected,
    e: EmberView,
    t: f32,
) {
    let p = project(ember_position(e.id, e.hours));
    if p.scale == 0.0 {
        return;
    }
    // Threads let go over a day; the ember dims but never vanishes.
    let aged = (e.hours / 24.0).min(1.0);
    let revivable = matches!(e.outcome, "exhausted" | "cancelled" | "interrupted");
    let pulse = if revivable {
        0.25 + 0.2 * (t * 2.2 + seed(e.id).1 * 6.0).sin()
    } else {
        0.0
    };
    let mut ember = Item::new(p);
    let base = ember.alpha;
    ember.alpha = base * (1.0 - 0.75 * aged + pulse).clamp(0.18, 1.0);
    ember.demo = e.demo;
    ember.body(Body::Ember(e.id.into()), 30.0 * p.scale);
    if aged < 1.0 && host.scale > 0.0 {
        ember.path(
            vec![xy(p), xy(host)],
            Ink::Rule,
            0.6 * (1.0 - aged),
            1.0,
            Some([1.0, 4.0]),
        );
    }
    let ink = match e.outcome {
        "returned" => Ink::Ink,
        "failed" => Ink::Rubric,
        _ => Ink::Mute,
    };
    let glyph = if aged > 0.85 { "·" } else { "✦" };
    ember.text(
        xy(p),
        glyph,
        ink,
        Font::Mono,
        (14.0 - 5.0 * aged) * p.scale,
        true,
    );
    items.push(ember);
    let label_alpha = base * (1.0 - 1.3 * aged);
    if label_alpha > 0.02 {
        let mut label = Item::new(p);
        label.alpha = label_alpha;
        label.demo = e.demo;
        label.text(
            [p.x, p.y + 14.0 * p.scale],
            e.ritual,
            Ink::Faint,
            Font::Mono,
            10.0 * p.scale,
            true,
        );
        items.push(label);
    }
}

fn soul_at(from: [f32; 3], to: [f32; 3], u: f32, t: f32, wobble: f32) -> [f32; 3] {
    let e = u * u * (3.0 - 2.0 * u);
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    [
        lerp(from[0], to[0]) + (t * 2.3 + wobble).sin() * 28.0 * (1.0 - u),
        lerp(from[1], to[1]) + (t * 4.1 + wobble).sin() * 10.0,
        lerp(from[2], to[2]) + (t * 1.9 + wobble).cos() * 28.0 * (1.0 - u),
    ]
}

/// A falling soul: a glowing mote with a fading trail, clickable as its run.
fn push_soul(
    items: &mut Vec<Item>,
    project: &impl Fn([f32; 3]) -> Projected,
    from: [f32; 3],
    to: [f32; 3],
    soul: &crate::souls::Soul,
    t: f32,
) {
    let wobble = seed(&soul.id).0 * 6.0;
    let at = |time: f32| {
        let u = ((time - soul.released) / FALL_S).clamp(0.0, 1.0);
        soul_at(from, to, u, time, wobble)
    };
    let ink = match soul.outcome.as_str() {
        "returned" => Ink::ApricotBright,
        "failed" => Ink::Rubric,
        _ => Ink::Dim,
    };
    for k in 1..=18 {
        let time = t - k as f32 * 0.07;
        if time < soul.released {
            break;
        }
        let p = project(at(time));
        if p.scale == 0.0 {
            continue;
        }
        let mut trail = Item::new(p);
        trail.alpha = (18 - k) as f32 / 18.0 * 0.35;
        trail.demo = soul.demo;
        trail.drawings.push(Drawing::Dot {
            at: xy(p),
            radius: (1.0 + (18 - k) as f32 / 6.0) * p.scale,
            ink,
        });
        items.push(trail);
    }
    let p = project(at(t));
    if p.scale == 0.0 {
        return;
    }
    for (radius, alpha, core) in [(14.0, 0.12, false), (8.0, 0.3, false), (3.5, 0.95, true)] {
        let mut glow = Item::new(p);
        glow.alpha = alpha;
        glow.demo = soul.demo;
        glow.depth -= radius * 0.01;
        if core {
            glow.body(Body::Ember(soul.id.clone()), 24.0 * p.scale);
        }
        glow.drawings.push(Drawing::Dot {
            at: xy(p),
            radius: radius * p.scale,
            ink,
        });
        items.push(glow);
    }
}

fn add([x, y, z]: [f32; 3], [dx, dy, dz]: [f32; 3]) -> [f32; 3] {
    [x + dx, y + dy, z + dz]
}

fn run_orbit(host: [f32; 3], angle: f32) -> [f32; 3] {
    add(
        host,
        [
            110.0 * angle.cos(),
            40.0 * (angle * 1.3).sin(),
            110.0 * angle.sin(),
        ],
    )
}

fn moon(parent: [f32; 3], angle: f32) -> [f32; 3] {
    add(parent, [34.0 * angle.cos(), 20.0, 34.0 * angle.sin()])
}

fn push_run(
    items: &mut Vec<Item>,
    project: impl Fn([f32; 3]) -> Projected,
    pos: [f32; 3],
    parent: Option<[f32; 3]>,
    id: &str,
    demo: bool,
) {
    let p = project(pos);
    if p.scale == 0.0 {
        return;
    }
    let child = parent.is_some();
    let mut item = Item::new(p);
    item.body(Body::Run(id.into()), p.scale * 18.0);
    item.demo = demo;
    if let Some(parent) = parent.map(project).filter(|parent| parent.scale > 0.0) {
        item.path(vec![xy(parent), xy(p)], Ink::VioletDeep, 1.0, 1.0, None);
    }
    item.drawings.push(Drawing::Dot {
        at: xy(p),
        radius: p.scale * if child { 3.0 } else { 5.0 },
        ink: Ink::Violet,
    });
    items.push(item);
}

fn run_positions(
    runs: &[ActiveRun],
    hosts: &HashMap<&str, [f32; 3]>,
    t: f32,
) -> Vec<([f32; 3], Option<[f32; 3]>)> {
    let indices: HashMap<_, _> = runs
        .iter()
        .enumerate()
        .map(|(i, run)| (run.id.as_str(), i))
        .collect();
    let mut positions = vec![None; runs.len()];
    for index in 0..runs.len() {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = Some(index);
        while let Some(i) = cursor {
            if positions[i].is_some() || !seen.insert(i) {
                break;
            }
            chain.push(i);
            cursor = runs[i]
                .parent
                .as_deref()
                .and_then(|id| indices.get(id).copied());
        }
        for i in chain.into_iter().rev() {
            let run = &runs[i];
            let parent = run
                .parent
                .as_deref()
                .and_then(|id| indices.get(id))
                .and_then(|&p| positions[p])
                .map(|(pos, _)| pos);
            let pos = if let Some(parent) = parent {
                moon(parent, t * 3.0 + i as f32 * 2.1)
            } else {
                let host = run
                    .familiar
                    .as_deref()
                    .and_then(|id| hosts.get(id))
                    .copied()
                    .unwrap_or_default();
                run_orbit(host, t * 0.9 + i as f32 * 2.1)
            };
            positions[i] = Some((pos, parent));
        }
    }
    positions.into_iter().flatten().collect()
}

pub fn layout_nucleus(realm: &Realm, souls: &Souls, cam: &Camera, frame: &Frame) -> NucleusScene {
    use self::Ink::*;
    use Font::{Display, Mono, SmallCaps};
    let (w, h) = (frame.w, frame.h);
    let reduced_motion = frame.reduced_motion;
    let t = if reduced_motion { 0.0 } else { frame.t };
    let project = |p| project(cam, p, w, h);
    let origin = project([0.0; 3]);
    let mut items = Vec::new();
    let mut hosts = HashMap::new();

    let spin = if realm.demo || !realm.active_runs.is_empty() {
        t * 0.25
    } else {
        0.0
    };
    let shade: Vec<char> = " .·:-=+*#%@".chars().collect();
    for i in 0..46 {
        let (su, cu) = (i as f32 / 46.0 * TAU + spin).sin_cos();
        for j in 0..14 {
            let (sv, cv) = (j as f32 / 14.0 * TAU).sin_cos();
            let r = 120.0 + 48.0 * cv;
            let p = project(rotate_x([r * cu, 48.0 * sv, r * su], 0.5));
            let [_, ny, nz] = rotate_x([cv * cu, sv, cv * su], 0.5);
            let lum = (ny * 0.6 - nz * 0.4 + 0.35).max(0.0);
            let ch = shade[((lum * 10.0) as usize).min(shade.len() - 1)];
            if ch == ' ' {
                continue;
            }
            let mut item = Item::new(p);
            item.alpha *= (0.25 + lum).min(1.0);
            item.text(
                xy(p),
                ch.to_string(),
                Violet,
                Mono,
                (12.0 * p.scale).round(),
                false,
            );
            items.push(item);
        }
    }
    let mut nucleus = Item::new(origin);
    nucleus.alpha = 1.0;
    nucleus.body(Body::Nucleus, 150.0 * origin.scale);
    let label = if realm.plain { "You" } else { "The Magus" };
    nucleus.text(
        [origin.x, origin.y - 95.0 * origin.scale],
        label,
        Ink,
        SmallCaps,
        17.0,
        true,
    );
    let waiting = realm.magus.petitions_total;
    let message = match (waiting, realm.demo) {
        (0, false) => "Nothing awaits you".into(),
        (0, true) => "◇ 1 demo petition".into(),
        (count, false) => format!("◇ {count} waiting on you"),
        (count, true) => format!("◇ {count} waiting on you · 1 demo petition"),
    };
    nucleus.text(
        [origin.x, origin.y + 100.0 * origin.scale],
        message,
        if waiting > 0 || realm.demo {
            Apricot
        } else {
            Mute
        },
        Mono,
        12.0,
        true,
    );
    if waiting > 0 || realm.demo {
        nucleus.text(
            [origin.x, origin.y + 8.0],
            "?",
            ApricotBright,
            Mono,
            22.0,
            true,
        );
    }
    items.push(nucleus);

    // Revoked familiars keep their history but leave the realm: no orbit.
    // Their past runs thread to a faded marker at the graveyard's rim.
    let mut revoked = 0usize;
    let mut ring = 0usize;
    for (i, slot) in realm.slots.iter().enumerate() {
        if slot.revoked {
            let a = 0.6 + revoked as f32 * 2.1;
            let position = [430.0 * a.cos(), PLAIN_Y + 10.0, 430.0 * a.sin()];
            revoked += 1;
            hosts.insert(slot.familiar.as_str(), position);
            let p = project(position);
            if p.scale == 0.0 {
                continue;
            }
            let mut marker = Item::new(p);
            marker.body(Body::Familiar(i), 40.0 * p.scale);
            marker.alpha *= 0.45;
            marker.text(xy(p), "◌", Faint, Mono, 16.0 * p.scale, true);
            marker.text(
                [p.x, p.y + 18.0 * p.scale],
                format!("{} · revoked", slot.name),
                Faint,
                Mono,
                10.0 * p.scale,
                true,
            );
            items.push(marker);
            continue;
        }
        let i_ring = ring;
        ring += 1;
        let position = orbit(i_ring, i_ring as f32 * 2.4 + t * 0.05);
        hosts.insert(slot.familiar.as_str(), position);
        let p = project(position);
        let mut orbit_item = Item::new(p);
        orbit_item.depth = f32::INFINITY;
        orbit_item.alpha = if slot.revoked { 0.35 } else { 0.8 };
        let points: Vec<_> = (0..=96)
            .map(|k| project(orbit(i_ring, k as f32 / 96.0 * TAU)))
            .collect();
        for visible in points
            .split(|p| p.scale == 0.0)
            .filter(|points| points.len() >= 2)
        {
            orbit_item.path(
                visible.iter().copied().map(xy).collect(),
                Rule,
                1.0,
                1.0,
                None,
            );
        }
        items.push(orbit_item);
        if p.scale == 0.0 {
            continue;
        }

        let mut spoke = Item::new(p);
        spoke.depth += 1.0;
        spoke.alpha = 1.0;
        let lit = slot.petitions > 0 || (realm.demo && i == 0);
        spoke.path(
            vec![between(p, origin, 0.18), between(p, origin, 0.8)],
            if lit { Apricot } else { Rule },
            1.0,
            if lit { 1.5 } else { 1.0 },
            (!lit).then_some([2.0, 5.0]),
        );
        if lit {
            let [x, y] = between(p, origin, 0.18 + 0.62 * (t * 0.25).rem_euclid(1.0));
            spoke.path(
                vec![
                    [x, y - 7.0],
                    [x + 6.0, y],
                    [x, y + 7.0],
                    [x - 6.0, y],
                    [x, y - 7.0],
                ],
                ApricotBright,
                1.0,
                2.0,
                None,
            );
        }
        items.push(spoke);

        let mut familiar = Item::new(p);
        familiar.body(Body::Familiar(i), 90.0 * p.scale);
        if slot.revoked {
            familiar.alpha *= 0.45;
        }
        let size = 17.0 * p.scale;
        familiar.drawings.push(Drawing::Quad {
            origin: [p.x - 4.32 * size, p.y - 3.68 * size],
            size: [8.64 * size, 7.13 * size],
            ink: Paper,
        });
        let lines = seal_with_initial(slot.motif.as_ref(), slot.name.chars().next().unwrap_or('?'));
        for (line, text) in lines.into_iter().enumerate() {
            for (column, ch) in text.chars().enumerate().filter(|(_, ch)| *ch != ' ') {
                let ink = if (1..=3).contains(&line) && (3..10).contains(&column) {
                    Ink
                } else {
                    Dim
                };
                familiar.text(
                    [
                        p.x + (column as f32 - 6.5) * size * 0.6,
                        p.y + (line as f32 - 2.0) * size * 1.15,
                    ],
                    ch.to_string(),
                    ink,
                    Mono,
                    size,
                    false,
                );
            }
        }
        let x = p.x - 2.7 * size;
        let y = p.y + 4.14 * size;
        let mut chars = slot.name.chars();
        if let Some(initial) = chars.next() {
            familiar.text(
                [x, y],
                initial.to_string(),
                if slot.revoked { Mute } else { Apricot },
                Display,
                28.0 * p.scale,
                false,
            );
            familiar.text(
                [x + 15.0 * p.scale, y],
                chars.as_str(),
                if slot.revoked { Mute } else { Ink },
                Display,
                21.0 * p.scale,
                false,
            );
        }
        let grants = if slot.granted.is_empty() {
            "nothing granted".to_string()
        } else {
            format!("{} rituals granted", slot.granted.len())
        };
        let description = slot
            .twin
            .as_ref()
            .map_or_else(|| grants.clone(), |twin| format!("{twin} · {grants}"));
        familiar.text(
            [x, y + 15.0 * p.scale],
            description,
            Mute,
            Mono,
            11.0 * p.scale,
            false,
        );
        let ended = realm
            .graveyard_runs
            .iter()
            .filter(|run| run.familiar.as_deref() == Some(slot.familiar.as_str()))
            .count();
        let at_work = slot.active_runs;
        let (status, color) = if slot.revoked {
            let history = if realm.plain {
                "ended runs"
            } else {
                "runs in the graveyard"
            };
            (format!("revoked · {ended} {history}"), Faint)
        } else if at_work > 0 {
            (format!("{at_work} at work"), Violet)
        } else {
            ("at rest".into(), Dim)
        };
        familiar.text(
            [x, y + 29.0 * p.scale],
            status,
            color,
            Mono,
            11.0 * p.scale,
            false,
        );
        items.push(familiar);
    }

    for (run, (pos, parent)) in
        realm
            .active_runs
            .iter()
            .zip(run_positions(&realm.active_runs, &hosts, t))
    {
        push_run(&mut items, project, pos, parent, &run.id, false);
    }

    if realm.demo {
        if let Some(host) = realm
            .slots
            .first()
            .and_then(|slot| hosts.get(slot.familiar.as_str()))
        {
            for k in 0..3 {
                let pos = run_orbit(*host, t * 0.9 + k as f32 * 2.1);
                push_run(
                    &mut items,
                    project,
                    pos,
                    None,
                    &format!("demo-run-{k}"),
                    true,
                );
                if k == 1 {
                    push_run(
                        &mut items,
                        project,
                        moon(pos, t * 3.0),
                        Some(pos),
                        "demo-moon",
                        true,
                    );
                }
            }
        }
        let mut banner = Item::new(origin);
        banner.demo = true;
        banner.depth = f32::NEG_INFINITY;
        banner.alpha = 1.0;
        banner.text([28.0, 108.0], "— DEMO —", Apricot, SmallCaps, 26.0, false);
        items.push(banner);
    }

    let grave = project([0.0, PLAIN_Y, 0.0]);
    let mut label = Item::new(grave);
    label.depth = f32::INFINITY;
    let ended = realm.chain.graveyard;
    let text = if realm.plain {
        format!("{ended} ended runs")
    } else {
        format!("the graveyard · {ended} ended summons")
    };
    label.text(
        [grave.x, grave.y + 150.0 * grave.scale],
        text,
        Faint,
        Mono,
        11.0,
        true,
    );
    items.push(label);
    // The plain: still, endless, fading into fog toward the horizon.
    for k in 1..=24 {
        let r = 110.0 * (k as f32).powf(1.45);
        let n = (14.0 + r * 0.03).round().min(150.0) as usize;
        let fog = (-r / 1700.0).exp();
        let glyph = if fog > 0.7 {
            ":"
        } else if fog > 0.4 {
            "·"
        } else {
            "."
        };
        let mut ring = Item::new(grave);
        ring.depth = f32::INFINITY;
        ring.alpha = 0.6 * fog;
        for j in 0..n {
            let a = (j as f32 + (k % 2) as f32 * 0.5) / n as f32 * TAU;
            let p = project([r * a.cos(), PLAIN_Y, r * a.sin()]);
            if p.scale == 0.0 || p.scale > 1.4 {
                continue;
            }
            ring.text(
                xy(p),
                glyph,
                Faint,
                Mono,
                (13.0 * p.scale).round().max(6.0),
                true,
            );
        }
        if !ring.drawings.is_empty() {
            items.push(ring);
        }
    }

    let host_of = |familiar: Option<&str>| {
        familiar
            .and_then(|id| hosts.get(id))
            .copied()
            .map(&project)
            .unwrap_or(origin)
    };
    let falling: HashSet<&str> = if reduced_motion {
        HashSet::new()
    } else {
        souls.falling.iter().map(|s| s.id.as_str()).collect()
    };
    let age_of = |ended: i64| (frame.now_ms - ended).max(0) as f32 / 3.6e6;
    for run in &realm.graveyard_runs {
        if falling.contains(run.id.as_str()) {
            continue;
        }
        let host = host_of(run.familiar.as_deref());
        let view = EmberView {
            id: &run.id,
            ritual: &run.ritual,
            outcome: &run.outcome,
            hours: age_of(run.ended),
            demo: false,
        };
        push_ember(&mut items, &project, host, view, t);
    }
    if realm.demo {
        for e in &souls.demo_embers {
            if falling.contains(e.id.as_str()) {
                continue;
            }
            let host = host_of(e.familiar.as_deref());
            // Demo embers age in seconds so the fade can be watched.
            let view = EmberView {
                id: &e.id,
                ritual: &e.ritual,
                outcome: &e.outcome,
                hours: (frame.t - e.landed).max(0.0) * 0.6,
                demo: true,
            };
            push_ember(&mut items, &project, host, view, t);
        }
    }
    if !reduced_motion {
        for soul in &souls.falling {
            if soul.demo && !realm.demo {
                continue;
            }
            let host = soul
                .familiar
                .as_deref()
                .and_then(|id| hosts.get(id))
                .copied()
                .unwrap_or_default();
            let from = run_orbit(host, soul.released * 0.9);
            let hours = realm
                .graveyard_runs
                .iter()
                .find(|r| r.id == soul.id)
                .map_or(0.0, |r| age_of(r.ended));
            let to = ember_position(&soul.id, hours);
            push_soul(&mut items, &project, from, to, soul, frame.t);
        }
    }

    let p = project([1150.0, 420.0, -950.0]);
    if p.scale > 0.0 {
        let mut witness = Item::new(p);
        witness.body(Body::Witness, 80.0 * p.scale);
        witness.path(vec![xy(origin), xy(p)], VioletDeep, 1.0, 1.0, None);
        witness.text(xy(p), "◎", Dim, Mono, 18.0 * p.scale, true);
        witness.text(
            [p.x, p.y + 24.0 * p.scale],
            if realm.plain {
                "Witness"
            } else {
                "the Oratory"
            },
            Ink2,
            Display,
            16.0 * p.scale,
            true,
        );
        witness.text(
            [p.x, p.y + 38.0 * p.scale],
            format!("chain #{}", realm.chain.count),
            Mute,
            Mono,
            10.0 * p.scale,
            true,
        );
        items.push(witness);
    }
    items.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    NucleusScene { items }
}

pub fn hit(scene: &NucleusScene, x: f32, y: f32) -> Option<Body> {
    scene.items.iter().rev().find_map(|item| {
        let [cx, cy] = item.centre;
        item.body
            .as_ref()
            .filter(|_| (x - cx).hypot(y - cy) < item.radius)
            .cloned()
    })
}
