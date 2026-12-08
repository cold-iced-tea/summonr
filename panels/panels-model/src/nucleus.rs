use crate::art::seal_with_initial;
use crate::snapshot::{ActiveRun, Realm};
use crate::space::{project, rotate_x, rotate_y, Camera, Projected};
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
    let radius = 430.0 + 120.0 * i;
    rotate_y(
        rotate_x([radius * cos, 0.0, radius * sin], 0.35 + 0.5 * i),
        1.9 * i,
    )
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

pub fn layout_nucleus(
    realm: &Realm,
    cam: &Camera,
    w: f32,
    h: f32,
    t_s: f32,
    reduced_motion: bool,
) -> NucleusScene {
    use self::Ink::*;
    use Font::{Display, Mono, SmallCaps};
    let t = if reduced_motion { 0.0 } else { t_s };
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
            let position = [380.0 * a.cos(), -300.0, 380.0 * a.sin()];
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

    let grave = project([0.0, -380.0, 0.0]);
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
    for (i, run) in realm.graveyard_runs.iter().enumerate() {
        let a = i as f32 * 2.39996;
        let r = 120.0 + (i as f32 + 1.0).sqrt() * 70.0;
        let p = project([r * a.cos(), -340.0 - i as f32 * 12.0, r * a.sin()]);
        if p.scale == 0.0 {
            continue;
        }
        let mut ember = Item::new(p);
        ember.body(Body::Ember(run.id.clone()), 30.0 * p.scale);
        let host = run
            .familiar
            .as_deref()
            .and_then(|id| hosts.get(id))
            .copied()
            .map(project)
            .unwrap_or(origin);
        if host.scale > 0.0 {
            ember.path(vec![xy(p), xy(host)], Rule, 0.45, 1.0, Some([1.0, 4.0]));
        }
        let ink = match run.outcome.as_str() {
            "returned" => Ink,
            "failed" => Rubric,
            _ => Mute,
        };
        ember.text(xy(p), "✦", ink, Mono, 14.0 * p.scale, true);
        ember.text(
            [p.x, p.y + 14.0 * p.scale],
            &run.ritual,
            Faint,
            Mono,
            10.0 * p.scale,
            true,
        );
        items.push(ember);
    }

    let p = project([820.0, 300.0, -650.0]);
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
