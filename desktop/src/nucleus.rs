//! Home: the 3D nucleus view of Pandæmonium.
//!
//! Renders the Magus' character-cell torus (`board_art::core`) at the centre,
//! each daemon on its own inclined 3D orbit with its 13×5 character-cell seal,
//! active runs as orbiting imps, pending petitions as lit apricot spokes with
//! inward-travelling hollow diamonds, recent ended runs as graveyard embers,
//! witnesses, and Shaitan on an outermost irregular path.

use super::{
    Console, RunWindow, board_art,
    camera::{self, Camera, Orbit, Projected, Vec3},
    client::{self, FamiliarRecord, NucleusPetition, NucleusRun, NucleusSnapshot},
    display_font, laboratory, options, orrery, review, tools,
};
use chrono::{Local, TimeZone, Timelike};
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::{
    cell::{Cell, RefCell},
    f32::consts::TAU,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

// Design tokens from the Pandæmonium style guide.
pub const PAPER: u32 = 0x090b09;
pub const PANEL_2: u32 = 0x0f130e;
pub const PANEL_HOVER: u32 = 0x161c13;
pub const RULE: u32 = 0x333b2a;
pub const INK: u32 = 0xd6dfbc;
pub const INK_2: u32 = 0xc3cba9;
pub const DIM: u32 = 0xa0ac8b;
pub const MUTE: u32 = 0x7d876b;
pub const FAINT: u32 = 0x5d6650;
pub const VIOLET: u32 = 0xb39cc5;
pub const VIOLET_DEEP: u32 = 0x3a3346;
pub const APRICOT: u32 = 0xd8a478;
pub const APRICOT_BRIGHT: u32 = 0xffb885;
pub const RUBRIC: u32 = 0xf49686;

/// Depth layer offsets guaranteeing that the core (the Magus) always draws
/// strictly behind every daemon plate and its name/status lines.
pub const LAYER_ORBITS: f32 = 100_000.0;
pub const LAYER_SPOKES: f32 = 50_000.0;
pub const LAYER_CORE: f32 = 10_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanonicalDaemon {
    pub key: u8,
    pub slug: &'static str,
    pub name: &'static str,
    pub role: &'static str,
    pub motif: [&'static str; 3],
    pub orbit: Orbit,
    pub phase: f32,
}

pub const CANONICAL_DAEMONS: [CanonicalDaemon; 7] = [
    CanonicalDaemon {
        key: 1,
        slug: "lilith",
        name: "Lilith",
        role: "draws sigils",
        motif: [" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "],
        orbit: Orbit::ellipse(360.0, 320.0, 0.36, 0.35),
        phase: 0.45,
    },
    CanonicalDaemon {
        key: 2,
        slug: "seere",
        name: "Seere",
        role: "routes",
        motif: ["   ┃   ", " ◂━╋━▸ ", "   ▾   "],
        orbit: Orbit::ellipse(410.0, 370.0, 0.62, 1.30),
        phase: 1.35,
    },
    CanonicalDaemon {
        key: 3,
        slug: "haagenti",
        name: "Haagenti",
        role: "runs the forge",
        motif: ["  ╱^╲  ", " ▄███▄ ", "  ▀█▀  "],
        orbit: Orbit::ellipse(460.0, 410.0, -0.44, 2.20),
        phase: 2.25,
    },
    CanonicalDaemon {
        key: 4,
        slug: "foras",
        name: "Foras",
        role: "reviews",
        motif: ["   ┬   ", " ┌─┴─┐ ", " ▽   ▽ "],
        orbit: Orbit::ellipse(510.0, 450.0, 0.52, 3.15),
        phase: 3.15,
    },
    CanonicalDaemon {
        key: 5,
        slug: "andromalius",
        name: "Andromalius",
        role: "lands approved work",
        motif: [" ┌─◯─┐ ", " │ ↓ │ ", " ╘═══╛ "],
        orbit: Orbit::ellipse(560.0, 495.0, -0.38, 4.10),
        phase: 4.05,
    },
    CanonicalDaemon {
        key: 6,
        slug: "murmur",
        name: "Murmur",
        role: "keeps records",
        motif: [" ═════ ", " ≡≡≡≡≡ ", " ═════ "],
        orbit: Orbit::ellipse(610.0, 540.0, 0.46, 5.05),
        phase: 4.95,
    },
    CanonicalDaemon {
        key: 7,
        slug: "vassago",
        name: "Vassago",
        role: "watches",
        motif: [" ╲ │ ╱ ", " ─(◎)─ ", " ╱ │ ╲ "],
        orbit: Orbit::ellipse(660.0, 585.0, -0.50, 5.95),
        phase: 5.85,
    },
];

pub fn canonical_hour(hour_24: u32) -> (&'static str, u32) {
    match hour_24 % 24 {
        0..=2 => ("Matins", 0x6f6499),
        3..=5 => ("Lauds", 0xd99a8a),
        6..=8 => ("Prime", 0xe6d9a8),
        9..=11 => ("Terce", 0xb9d799),
        12..=14 => ("Sext", 0xffb885),
        15..=17 => ("None", 0xd8a478),
        18..=20 => ("Vespers", 0xb39cc5),
        _ => ("Compline", 0x4b4466),
    }
}

pub fn seal_lines(motif: [&str; 3]) -> [String; 5] {
    [
        "  ╭───────╮  ".to_owned(),
        format!(" ╱ {} ╲ ", motif[0]),
        format!("│  {}  │", motif[1]),
        format!(" ╲ {} ╱ ", motif[2]),
        "  ╰───────╯  ".to_owned(),
    ]
}

fn initial_motif(name: &str) -> [String; 3] {
    let ch = name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .next()
        .unwrap_or('?');
    [
        "       ".to_owned(),
        format!("   {ch}   "),
        "       ".to_owned(),
    ]
}

fn strip_familiar_prefix(raw: Option<&str>) -> Option<&str> {
    raw.map(|s| s.strip_prefix("familiar:").unwrap_or(s))
}

#[derive(Clone, Debug, PartialEq)]
pub struct DaemonNode {
    pub key: Option<u8>,
    pub slug: String,
    pub label: String,
    pub role: String,
    pub motif: [String; 3],
    pub raised: bool,
    pub revoked: bool,
    pub allowed: Vec<String>,
    pub active_runs: Vec<NucleusRun>,
    pub ended_count: usize,
    pub pending_petitions: usize,
    pub orbit: Orbit,
    pub phase: f32,
}

impl DaemonNode {
    pub fn position(&self, t: f32, reduced_motion: bool) -> Vec3 {
        let speed = if reduced_motion || !self.raised || self.revoked {
            0.0
        } else {
            0.035
        };
        self.orbit.point_at(self.phase + t * speed)
    }

    pub fn role_summary(&self) -> String {
        if !self.raised {
            return self.role.clone();
        }
        let grants = if self.allowed.is_empty() {
            "nothing granted".to_owned()
        } else if self.allowed.len() == 1 {
            "1 ritual granted".to_owned()
        } else {
            format!("{} rituals granted", self.allowed.len())
        };
        if self.role.is_empty() {
            grants
        } else {
            format!("{} · {grants}", self.role)
        }
    }

    pub fn status_line(&self) -> (String, u32) {
        if !self.raised {
            return ("not yet raised".to_owned(), FAINT);
        }
        if self.revoked {
            return (
                format!("revoked · {} in graveyard", self.ended_count),
                FAINT,
            );
        }
        if self.pending_petitions > 0 {
            let n = self.pending_petitions;
            return (
                format!(
                    "◇ {n} {} waiting",
                    if n == 1 { "petition" } else { "petitions" }
                ),
                APRICOT,
            );
        }
        if !self.active_runs.is_empty() {
            return (format!("● {} at work", self.active_runs.len()), VIOLET);
        }
        ("at rest".to_owned(), DIM)
    }
}

/// Build the daemon list from a real snapshot: the 7 canonical daemons (marked
/// `raised: false` if not present in `snapshot.familiars`) plus any additional
/// familiars registered on the core.
pub fn build_daemons(snapshot: &NucleusSnapshot, demo: bool) -> Vec<DaemonNode> {
    let mut nodes = Vec::new();
    let find_familiar = |slug: &str| -> Option<&FamiliarRecord> {
        snapshot
            .familiars
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(slug))
    };

    for canon in CANONICAL_DAEMONS {
        let fam = find_familiar(canon.slug);
        let mut active_runs: Vec<NucleusRun> = snapshot
            .active
            .iter()
            .filter(|r| {
                strip_familiar_prefix(r.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(canon.slug))
            })
            .cloned()
            .collect();
        let ended_count = snapshot
            .ended
            .iter()
            .filter(|r| {
                strip_familiar_prefix(r.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(canon.slug))
            })
            .count();
        let mut pending_petitions = snapshot
            .petitions
            .iter()
            .filter(|p| {
                strip_familiar_prefix(p.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(canon.slug))
            })
            .count();
        let mut raised = fam.is_some();
        if demo && canon.slug == "lilith" {
            raised = true;
            pending_petitions = pending_petitions.max(1);
            if active_runs.is_empty() {
                for k in 0..3 {
                    active_runs.push(NucleusRun {
                        id: format!("demo-imp-{k}"),
                        ritual: "DEMO · sigil-draft".into(),
                        familiar: Some("familiar:lilith".into()),
                        parent: (k == 1).then(|| "demo-imp-0".into()),
                        outcome: None,
                        status: "running".into(),
                        started: 0,
                        ended: None,
                        tokens: 0,
                    });
                }
            }
        }
        nodes.push(DaemonNode {
            key: Some(canon.key),
            slug: canon.slug.to_owned(),
            label: canon.name.to_owned(),
            role: canon.role.to_owned(),
            motif: canon.motif.map(str::to_owned),
            raised,
            revoked: fam.is_some_and(|f| f.revoked.is_some()),
            allowed: fam.map(|f| f.allowed.clone()).unwrap_or_default(),
            active_runs,
            ended_count,
            pending_petitions,
            orbit: canon.orbit,
            phase: canon.phase,
        });
    }

    // Any extra real familiars not in the 7 canonical slots.
    let mut extra_idx = 0usize;
    for fam in &snapshot.familiars {
        if CANONICAL_DAEMONS
            .iter()
            .any(|c| c.slug.eq_ignore_ascii_case(&fam.name))
        {
            continue;
        }
        let active_runs: Vec<NucleusRun> = snapshot
            .active
            .iter()
            .filter(|r| {
                strip_familiar_prefix(r.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&fam.name))
            })
            .cloned()
            .collect();
        let ended_count = snapshot
            .ended
            .iter()
            .filter(|r| {
                strip_familiar_prefix(r.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&fam.name))
            })
            .count();
        let pending_petitions = snapshot
            .petitions
            .iter()
            .filter(|p| {
                strip_familiar_prefix(p.familiar.as_deref())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&fam.name))
            })
            .count();
        let r = 700.0 + extra_idx as f32 * 55.0;
        nodes.push(DaemonNode {
            key: None,
            slug: fam.name.clone(),
            label: fam.name.clone(),
            role: String::new(),
            motif: initial_motif(&fam.name),
            raised: true,
            revoked: fam.revoked.is_some(),
            allowed: fam.allowed.clone(),
            active_runs,
            ended_count,
            pending_petitions,
            orbit: Orbit::ellipse(
                r,
                r * 0.88,
                0.35 + extra_idx as f32 * 0.42,
                extra_idx as f32 * 1.9 + 0.8,
            ),
            phase: extra_idx as f32 * 2.1 + 0.5,
        });
        extra_idx += 1;
    }

    nodes
}

/// Outermost irregular path for Shaitan (~3.6 deg/s).
pub fn shaitan_pos(t: f32, reduced_motion: bool) -> Vec3 {
    let angle = if reduced_motion {
        0.9
    } else {
        0.9 + t * (3.6_f32.to_radians())
    };
    let r = 740.0 + 75.0 * (angle * 3.0).sin();
    Vec3::new(
        r * angle.cos(),
        140.0 * (angle * 2.0 + 0.6).sin(),
        r * angle.sin(),
    )
    .rot_x(0.32)
}

#[derive(Clone, Debug, PartialEq)]
pub enum HitTarget {
    Nucleus,
    Daemon(String),
    Ember(String),
    Witness(String),
}

#[derive(Clone, Debug)]
struct HitCircle {
    target: HitTarget,
    x: f32,
    y: f32,
    radius: f32,
    depth: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PanelStub {
    Domain(String),
    Hall,
    Lineage,
    Chain,
}

#[derive(Clone, Debug, PartialEq)]
enum SceneKind {
    Orbit {
        orbit: Orbit,
        dimmed: bool,
    },
    EquatorialBand {
        radius: f32,
        color: u32,
    },
    Spoke {
        from: Vec3,
        lit: bool,
        travel: f32,
    },
    Core {
        frame: u32,
        waiting: u64,
    },
    Daemon {
        node: DaemonNode,
        pos: Vec3,
        selected: bool,
    },
    Imp {
        pos: Vec3,
        parent_pos: Option<Vec3>,
    },
    Ember {
        run: NucleusRun,
        pos: Vec3,
        owner_pos: Vec3,
        selected: bool,
    },
    Witness {
        name: String,
        seq: i64,
        pos: Vec3,
        selected: bool,
    },
    Shaitan {
        trail: [Vec3; 7],
    },
}

#[derive(Clone, Debug)]
struct SceneItem {
    sort_depth: f32,
    kind: SceneKind,
}

#[derive(Clone, Copy)]
struct SceneFrame<'a> {
    camera: Camera,
    center_x: f32,
    center_y: f32,
    t: f32,
    reduced_motion: bool,
    demo: bool,
    selected: Option<&'a HitTarget>,
    torus_frame: u32,
}

/// Build the full depth-sorted draw list for one frame. Pure and testable.
fn build_scene_items(
    snapshot: &NucleusSnapshot,
    daemons: &[DaemonNode],
    frame: SceneFrame<'_>,
) -> (Vec<SceneItem>, Vec<HitCircle>) {
    let SceneFrame {
        camera,
        center_x,
        center_y,
        t,
        reduced_motion,
        demo,
        selected,
        torus_frame,
    } = frame;
    let camera = &camera;
    let mut items = Vec::new();
    let mut hits = Vec::new();

    // Equatorial reference bands (Hall + Chain rings around the core).
    items.push(SceneItem {
        sort_depth: LAYER_ORBITS + 20.0,
        kind: SceneKind::EquatorialBand {
            radius: 245.0,
            color: VIOLET_DEEP,
        },
    });
    items.push(SceneItem {
        sort_depth: LAYER_ORBITS + 10.0,
        kind: SceneKind::EquatorialBand {
            radius: 285.0,
            color: RULE,
        },
    });

    // Core (the Magus) always sorts behind every daemon plate and label.
    let waiting = snapshot.petition_count + u64::from(demo);
    let core_proj = camera.project(Vec3::ZERO, center_x, center_y);
    items.push(SceneItem {
        sort_depth: LAYER_CORE,
        kind: SceneKind::Core {
            frame: torus_frame,
            waiting,
        },
    });
    hits.push(HitCircle {
        target: HitTarget::Nucleus,
        x: core_proj.x,
        y: core_proj.y,
        radius: (120.0 * core_proj.scale).clamp(48.0, 160.0),
        depth: core_proj.depth + 50.0,
    });

    // Daemons, their orbits, spokes, and orbiting imps.
    let mut daemon_positions: Vec<(String, Vec3)> = Vec::with_capacity(daemons.len());
    for d in daemons {
        let pos = d.position(t, reduced_motion);
        daemon_positions.push((d.slug.clone(), pos));
        let proj = camera.project(pos, center_x, center_y);

        items.push(SceneItem {
            sort_depth: LAYER_ORBITS,
            kind: SceneKind::Orbit {
                orbit: d.orbit,
                dimmed: !d.raised || d.revoked,
            },
        });

        let lit = d.pending_petitions > 0;
        let travel = if reduced_motion {
            0.5
        } else {
            (t * 0.25) % 1.0
        };
        items.push(SceneItem {
            sort_depth: LAYER_SPOKES,
            kind: SceneKind::Spoke {
                from: pos,
                lit,
                travel,
            },
        });

        let is_selected = selected == Some(&HitTarget::Daemon(d.slug.clone()));
        items.push(SceneItem {
            sort_depth: proj.depth,
            kind: SceneKind::Daemon {
                node: d.clone(),
                pos,
                selected: is_selected,
            },
        });
        hits.push(HitCircle {
            target: HitTarget::Daemon(d.slug.clone()),
            x: proj.x,
            y: proj.y,
            radius: (78.0 * proj.scale).clamp(32.0, 110.0),
            depth: proj.depth,
        });

        // Orbiting imps (~12 deg/s) around this daemon, passing in front of and behind its seal.
        let imp_speed = if reduced_motion {
            0.0
        } else {
            12.0_f32.to_radians()
        };
        let mut parent_positions: Vec<(String, Vec3)> = Vec::new();
        for (k, imp) in d.active_runs.iter().enumerate() {
            if imp.parent.is_some() {
                continue;
            }
            let ang = k as f32 * 2.1 + t * imp_speed;
            let local = Vec3::new(105.0 * ang.cos(), 34.0 * (ang * 1.3).sin(), 105.0 * ang.sin());
            let imp_pos = pos.add(local);
            parent_positions.push((imp.id.clone(), imp_pos));
            let imp_proj = camera.project(imp_pos, center_x, center_y);
            items.push(SceneItem {
                sort_depth: imp_proj.depth,
                kind: SceneKind::Imp {
                    pos: imp_pos,
                    parent_pos: None,
                },
            });
        }
        // Child runs orbit their parent imp.
        for (k, imp) in d.active_runs.iter().enumerate() {
            let Some(parent_id) = imp.parent.as_deref() else {
                continue;
            };
            let host = parent_positions
                .iter()
                .find(|(id, _)| id == parent_id)
                .map(|(_, p)| *p)
                .unwrap_or(pos);
            let ang = k as f32 * 1.7 + t * imp_speed * 2.5;
            let child_pos = host.add(Vec3::new(36.0 * ang.cos(), 18.0, 36.0 * ang.sin()));
            let child_proj = camera.project(child_pos, center_x, center_y);
            items.push(SceneItem {
                sort_depth: child_proj.depth,
                kind: SceneKind::Imp {
                    pos: child_pos,
                    parent_pos: Some(host),
                },
            });
        }
    }

    // Graveyard embers (recent ended runs below the plane).
    for (i, run) in snapshot.ended.iter().take(16).enumerate() {
        let a = i as f32 * 2.39996;
        let rr = 120.0 + ((i + 1) as f32).sqrt() * 68.0;
        let pos = Vec3::new(rr * a.cos(), -320.0 - i as f32 * 10.0, rr * a.sin());
        let owner_pos = strip_familiar_prefix(run.familiar.as_deref())
            .and_then(|name| {
                daemon_positions
                    .iter()
                    .find(|(slug, _)| slug.eq_ignore_ascii_case(name))
                    .map(|(_, p)| *p)
            })
            .unwrap_or(Vec3::ZERO);
        let proj = camera.project(pos, center_x, center_y);
        let is_selected = selected == Some(&HitTarget::Ember(run.id.clone()));
        items.push(SceneItem {
            sort_depth: proj.depth,
            kind: SceneKind::Ember {
                run: run.clone(),
                pos,
                owner_pos,
                selected: is_selected,
            },
        });
        hits.push(HitCircle {
            target: HitTarget::Ember(run.id.clone()),
            x: proj.x,
            y: proj.y,
            radius: (26.0 * proj.scale).clamp(14.0, 42.0),
            depth: proj.depth,
        });
    }

    // Real witnesses from `witness_list` (if any).
    for (i, w) in snapshot.witnesses.iter().enumerate() {
        let ang = 0.65 + i as f32 * 0.45;
        let pos = Vec3::new(720.0 * ang.cos(), 260.0 + i as f32 * 40.0, -560.0 * ang.sin());
        let proj = camera.project(pos, center_x, center_y);
        let is_selected = selected == Some(&HitTarget::Witness(w.name.clone()));
        items.push(SceneItem {
            sort_depth: proj.depth,
            kind: SceneKind::Witness {
                name: w.name.clone(),
                seq: w.seq,
                pos,
                selected: is_selected,
            },
        });
        hits.push(HitCircle {
            target: HitTarget::Witness(w.name.clone()),
            x: proj.x,
            y: proj.y,
            radius: (56.0 * proj.scale).clamp(24.0, 80.0),
            depth: proj.depth,
        });
    }

    // Shaitan on outermost irregular path with a six-dot fading trail.
    let mut trail = [Vec3::ZERO; 7];
    for (i, slot) in trail.iter_mut().enumerate() {
        let dt = i as f32 * 1.4;
        *slot = shaitan_pos(if reduced_motion { 0.0 } else { t - dt }, reduced_motion);
    }
    let shaitan_proj = camera.project(trail[0], center_x, center_y);
    items.push(SceneItem {
        sort_depth: shaitan_proj.depth,
        kind: SceneKind::Shaitan { trail },
    });

    camera::sort_back_to_front(&mut items, |item| item.sort_depth);
    (items, hits)
}

fn color_with_alpha(hex: u32, alpha: f32) -> Hsla {
    let mut c: Hsla = rgb(hex).into();
    c.a = alpha.clamp(0.0, 1.0);
    c
}

fn paint_line(
    win: &mut Window,
    points: impl IntoIterator<Item = Point<Pixels>>,
    width: f32,
    color: Hsla,
) {
    let mut iter = points.into_iter();
    let Some(first) = iter.next() else {
        return;
    };
    let mut pen = PathBuilder::stroke(px(width));
    pen.move_to(first);
    for p in iter {
        pen.line_to(p);
    }
    if let Ok(path) = pen.build() {
        win.paint_path(path, color);
    }
}

fn paint_dashed_line(
    win: &mut Window,
    a: Point<Pixels>,
    b: Point<Pixels>,
    dash: f32,
    gap: f32,
    width: f32,
    color: Hsla,
) {
    let dx = f32::from(b.x - a.x);
    let dy = f32::from(b.y - a.y);
    let len = dx.hypot(dy);
    if len < 1.0 {
        return;
    }
    let step = dash + gap;
    let mut d = 0.0;
    let mut pen = PathBuilder::stroke(px(width));
    while d < len {
        let u0 = d / len;
        let u1 = (d + dash).min(len) / len;
        pen.move_to(point(a.x + px(dx * u0), a.y + px(dy * u0)));
        pen.line_to(point(a.x + px(dx * u1), a.y + px(dy * u1)));
        d += step;
    }
    if let Ok(path) = pen.build() {
        win.paint_path(path, color);
    }
}

fn paint_diamond(
    win: &mut Window,
    center: Point<Pixels>,
    rx: f32,
    ry: f32,
    width: f32,
    color: Hsla,
) {
    let mut pen = PathBuilder::stroke(px(width));
    pen.move_to(center + point(px(0.0), px(-ry)));
    pen.line_to(center + point(px(rx), px(0.0)));
    pen.line_to(center + point(px(0.0), px(ry)));
    pen.line_to(center + point(px(-rx), px(0.0)));
    pen.line_to(center + point(px(0.0), px(-ry)));
    if let Ok(path) = pen.build() {
        win.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_centered(
    win: &mut Window,
    cx: &mut App,
    text: &str,
    center_x: f32,
    y: f32,
    size: f32,
    font_family: SharedString,
    color: Hsla,
) {
    if text.is_empty() || size < 4.0 {
        return;
    }
    let shaped = win.text_system().shape_line(
        text.to_owned().into(),
        px(size),
        &[TextRun {
            len: text.len(),
            font: font(font_family),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    );
    let _ = shaped.paint(
        point(px(center_x) - shaped.width * 0.5, px(y)),
        px(size * 1.25),
        TextAlign::Left,
        None,
        win,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_text_left(
    win: &mut Window,
    cx: &mut App,
    text: &str,
    x: f32,
    y: f32,
    size: f32,
    font_family: SharedString,
    color: Hsla,
) -> f32 {
    if text.is_empty() || size < 4.0 {
        return 0.0;
    }
    let shaped = win.text_system().shape_line(
        text.to_owned().into(),
        px(size),
        &[TextRun {
            len: text.len(),
            font: font(font_family),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    );
    let width = f32::from(shaped.width);
    let _ = shaped.paint(
        point(px(x), px(y)),
        px(size * 1.25),
        TextAlign::Left,
        None,
        win,
        cx,
    );
    width
}

fn paint_scene(
    bounds: Bounds<Pixels>,
    items: &[SceneItem],
    camera: &Camera,
    win: &mut Window,
    cx: &mut App,
) {
    let origin_x = f32::from(bounds.origin.x);
    let origin_y = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let center_x = origin_x + w * 0.5;
    let center_y = origin_y + h * 0.5;
    let mono = super::board_font(cx);
    let serif = display_font(cx);

    let proj = |p: Vec3| -> Projected { camera.project(p, center_x, center_y) };

    for item in items {
        match &item.kind {
            SceneKind::EquatorialBand { radius, color } => {
                let pts = (0..=80).map(|k| {
                    let a = k as f32 / 80.0 * TAU;
                    let q = proj(Vec3::new(radius * a.cos(), 0.0, radius * a.sin()));
                    point(px(q.x), px(q.y))
                });
                paint_line(win, pts, 1.0, color_with_alpha(*color, 0.55));
            }
            SceneKind::Orbit { orbit, dimmed } => {
                let pts = (0..=96).map(|k| {
                    let a = k as f32 / 96.0 * TAU;
                    let q = proj(orbit.point_at(a));
                    point(px(q.x), px(q.y))
                });
                paint_line(
                    win,
                    pts,
                    1.0,
                    color_with_alpha(RULE, if *dimmed { 0.32 } else { 0.75 }),
                );
            }
            SceneKind::Spoke { from, lit, travel } => {
                let a = proj(*from);
                let b = proj(Vec3::ZERO);
                let k1 = 0.18;
                let k2 = 0.80;
                let p1 = point(px(a.x + (b.x - a.x) * k1), px(a.y + (b.y - a.y) * k1));
                let p2 = point(px(a.x + (b.x - a.x) * k2), px(a.y + (b.y - a.y) * k2));
                if *lit {
                    paint_line(win, [p1, p2], 6.0, color_with_alpha(APRICOT, 0.35));
                    paint_line(win, [p1, p2], 1.5, color_with_alpha(APRICOT, 0.95));
                    let u = k1 + (k2 - k1) * travel;
                    let dx = a.x + (b.x - a.x) * u;
                    let dy = a.y + (b.y - a.y) * u;
                    paint_diamond(
                        win,
                        point(px(dx), px(dy)),
                        5.5,
                        6.5,
                        1.8,
                        color_with_alpha(APRICOT_BRIGHT, 1.0),
                    );
                } else {
                    paint_dashed_line(win, p1, p2, 2.0, 5.0, 1.0, color_with_alpha(RULE, 0.85));
                }
            }
            SceneKind::Core { frame, waiting } => {
                let q = proj(Vec3::ZERO);
                let mark = if *waiting > 0 { '?' } else { ' ' };
                let grid = board_art::core(*frame, mark);
                let cell_size = (11.0 * q.scale).clamp(6.0, 16.0);
                let line_h = cell_size;
                let total_h = 11.0 * line_h;
                let top_y = q.y - total_h * 0.5;
                paint_text_centered(
                    win,
                    cx,
                    "THE MAGUS",
                    q.x,
                    top_y - cell_size * 2.1,
                    (16.0 * q.scale).clamp(11.0, 20.0),
                    serif.clone(),
                    color_with_alpha(INK, 0.92),
                );
                for (row_idx, line) in grid.lines().enumerate() {
                    let y = top_y + row_idx as f32 * line_h;
                    if row_idx == 5 && *waiting > 0 {
                        // Draw left half, APRICOT_BRIGHT `?`, right half.
                        let chars: Vec<char> = line.chars().collect();
                        let left: String = chars[..15].iter().collect();
                        let right: String = chars[16..].iter().collect();
                        let full = format!("{left} {right}");
                        paint_text_centered(
                            win,
                            cx,
                            &full,
                            q.x,
                            y,
                            cell_size,
                            mono.clone(),
                            color_with_alpha(VIOLET, 0.92),
                        );
                        paint_text_centered(
                            win,
                            cx,
                            "?",
                            q.x,
                            y - cell_size * 0.1,
                            cell_size * 1.25,
                            mono.clone(),
                            color_with_alpha(APRICOT_BRIGHT, 1.0),
                        );
                    } else {
                        paint_text_centered(
                            win,
                            cx,
                            line,
                            q.x,
                            y,
                            cell_size,
                            mono.clone(),
                            color_with_alpha(VIOLET, 0.9),
                        );
                    }
                }
                let sub = if *waiting > 0 {
                    format!(
                        "◇ {} {} waiting on you",
                        waiting,
                        if *waiting == 1 { "petition" } else { "petitions" }
                    )
                } else {
                    "nothing waits on you".to_owned()
                };
                paint_text_centered(
                    win,
                    cx,
                    &sub,
                    q.x,
                    top_y + total_h + cell_size * 0.8,
                    (11.5 * q.scale).clamp(9.0, 14.0),
                    mono.clone(),
                    color_with_alpha(if *waiting > 0 { APRICOT } else { MUTE }, 0.95),
                );
            }
            SceneKind::Daemon {
                node,
                pos,
                selected,
            } => {
                let q = proj(*pos);
                let base_alpha = camera::depth_fade(q.depth)
                    * if !node.raised || node.revoked {
                        0.55
                    } else {
                        1.0
                    };
                let cell_fs = (12.0 * q.scale).clamp(8.0, 17.0);
                let line_h = cell_fs * 1.18;
                let plate_w = cell_fs * 8.6;
                let plate_h = line_h * 5.2;
                let plate_x = q.x - plate_w * 0.5;
                let plate_y = q.y - plate_h * 0.5;

                // Opaque PAPER backing behind the seal so orbits/spokes/core never bleed through.
                win.paint_quad(fill(
                    Bounds::new(
                        point(px(plate_x), px(plate_y)),
                        size(px(plate_w), px(plate_h)),
                    ),
                    rgb(PAPER),
                ));

                if *selected {
                    let mut pen = PathBuilder::stroke(px(1.5));
                    pen.move_to(point(px(plate_x - 3.0), px(plate_y - 3.0)));
                    pen.line_to(point(px(plate_x + plate_w + 3.0), px(plate_y - 3.0)));
                    pen.line_to(point(
                        px(plate_x + plate_w + 3.0),
                        px(plate_y + plate_h + 3.0),
                    ));
                    pen.line_to(point(px(plate_x - 3.0), px(plate_y + plate_h + 3.0)));
                    pen.line_to(point(px(plate_x - 3.0), px(plate_y - 3.0)));
                    if let Ok(path) = pen.build() {
                        win.paint_path(path, color_with_alpha(VIOLET, 0.9));
                    }
                }

                let motif_refs = [
                    node.motif[0].as_str(),
                    node.motif[1].as_str(),
                    node.motif[2].as_str(),
                ];
                let lines = seal_lines(motif_refs);
                let frame_color = if *selected {
                    VIOLET
                } else if !node.raised {
                    FAINT
                } else {
                    DIM
                };
                let motif_color = if !node.raised || node.revoked {
                    MUTE
                } else {
                    INK
                };

                for (i, line) in lines.iter().enumerate() {
                    let y = plate_y + i as f32 * line_h;
                    // Draw frame in frame_color, then overlay 7-char motif in motif_color.
                    paint_text_centered(
                        win,
                        cx,
                        line,
                        q.x,
                        y,
                        cell_fs,
                        mono.clone(),
                        color_with_alpha(frame_color, base_alpha),
                    );
                    if (1..=3).contains(&i) {
                        paint_text_centered(
                            win,
                            cx,
                            motif_refs[i - 1],
                            q.x,
                            y,
                            cell_fs,
                            mono.clone(),
                            color_with_alpha(motif_color, base_alpha),
                        );
                    }
                }

                // Name beneath seal with rubricated APRICOT initial.
                let name_y = plate_y + plate_h + 3.0 * q.scale;
                let name_fs = (20.0 * q.scale).clamp(11.0, 26.0);
                let init_fs = (26.0 * q.scale).clamp(14.0, 34.0);
                let label_left = q.x - plate_w * 0.48;
                let mut chars = node.label.chars();
                let first = chars.next().map(|c| c.to_string()).unwrap_or_default();
                let rest: String = chars.collect();
                let init_color = if !node.raised || node.revoked {
                    MUTE
                } else {
                    APRICOT
                };
                let rest_color = if !node.raised || node.revoked {
                    MUTE
                } else {
                    INK
                };
                let init_w = paint_text_left(
                    win,
                    cx,
                    &first,
                    label_left,
                    name_y - (init_fs - name_fs) * 0.45,
                    init_fs,
                    serif.clone(),
                    color_with_alpha(init_color, base_alpha),
                );
                paint_text_left(
                    win,
                    cx,
                    &rest,
                    label_left + init_w,
                    name_y,
                    name_fs,
                    serif.clone(),
                    color_with_alpha(rest_color, base_alpha),
                );

                // Key badge, role/legion line, and status line.
                let meta_fs = (10.5 * q.scale).clamp(8.5, 13.0);
                let role_y = name_y + name_fs * 1.18;
                let role_text = match node.key {
                    Some(k) => format!("[{k}] {}", node.role_summary()),
                    None => node.role_summary(),
                };
                paint_text_left(
                    win,
                    cx,
                    &role_text,
                    label_left,
                    role_y,
                    meta_fs,
                    mono.clone(),
                    color_with_alpha(MUTE, base_alpha),
                );
                let (status_text, status_color) = node.status_line();
                paint_text_left(
                    win,
                    cx,
                    &status_text,
                    label_left,
                    role_y + meta_fs * 1.35,
                    meta_fs,
                    mono.clone(),
                    color_with_alpha(status_color, base_alpha),
                );
            }
            SceneKind::Imp { pos, parent_pos } => {
                let q = proj(*pos);
                let alpha = camera::depth_fade(q.depth);
                if let Some(ppos) = parent_pos {
                    let pq = proj(*ppos);
                    paint_line(
                        win,
                        [point(px(pq.x), px(pq.y)), point(px(q.x), px(q.y))],
                        1.0,
                        color_with_alpha(VIOLET_DEEP, 0.8),
                    );
                }
                let r = (if parent_pos.is_some() { 3.0 } else { 4.5 } * q.scale).clamp(2.5, 7.0);
                win.paint_quad(fill(
                    Bounds::new(
                        point(px(q.x - r), px(q.y - r)),
                        size(px(r * 2.0), px(r * 2.0)),
                    ),
                    color_with_alpha(VIOLET, alpha),
                ));
            }
            SceneKind::Ember {
                run,
                pos,
                owner_pos,
                selected,
            } => {
                let q = proj(*pos);
                let oq = proj(*owner_pos);
                let alpha = camera::depth_fade(q.depth);
                paint_dashed_line(
                    win,
                    point(px(q.x), px(q.y)),
                    point(px(oq.x), px(oq.y)),
                    1.5,
                    4.5,
                    1.0,
                    color_with_alpha(
                        if *selected { VIOLET } else { RULE },
                        if *selected { 0.85 } else { 0.35 },
                    ),
                );
                let col = match run.outcome.as_deref() {
                    Some("returned") => INK,
                    Some("failed" | "exhausted" | "interrupted") => RUBRIC,
                    _ => MUTE,
                };
                paint_text_centered(
                    win,
                    cx,
                    "✦",
                    q.x,
                    q.y - 6.0 * q.scale,
                    (13.0 * q.scale).clamp(9.0, 17.0),
                    mono.clone(),
                    color_with_alpha(col, alpha),
                );
                paint_text_centered(
                    win,
                    cx,
                    &run.ritual,
                    q.x,
                    q.y + 8.0 * q.scale,
                    (9.5 * q.scale).clamp(8.0, 12.0),
                    mono.clone(),
                    color_with_alpha(if *selected { INK } else { FAINT }, alpha),
                );
            }
            SceneKind::Witness {
                name,
                seq,
                pos,
                selected,
            } => {
                let q = proj(*pos);
                let oq = proj(Vec3::ZERO);
                let alpha = camera::depth_fade(q.depth);
                paint_line(
                    win,
                    [point(px(oq.x), px(oq.y)), point(px(q.x), px(q.y))],
                    1.0,
                    color_with_alpha(if *selected { VIOLET } else { VIOLET_DEEP }, 0.8),
                );
                paint_text_centered(
                    win,
                    cx,
                    "◎",
                    q.x,
                    q.y - 9.0 * q.scale,
                    (17.0 * q.scale).clamp(11.0, 22.0),
                    mono.clone(),
                    color_with_alpha(if *selected { VIOLET } else { DIM }, alpha),
                );
                paint_text_centered(
                    win,
                    cx,
                    name,
                    q.x,
                    q.y + 12.0 * q.scale,
                    (15.0 * q.scale).clamp(10.0, 19.0),
                    serif.clone(),
                    color_with_alpha(INK_2, alpha),
                );
                paint_text_centered(
                    win,
                    cx,
                    &format!("witness · chain #{seq}"),
                    q.x,
                    q.y + 29.0 * q.scale,
                    (10.0 * q.scale).clamp(8.5, 13.0),
                    mono.clone(),
                    color_with_alpha(MUTE, alpha),
                );
            }
            SceneKind::Shaitan { trail } => {
                for (i, pos) in trail.iter().enumerate().skip(1).rev() {
                    let q = proj(*pos);
                    let fade = (1.0 - i as f32 / 7.0) * 0.7 * camera::depth_fade(q.depth);
                    let r = (2.5 * q.scale).clamp(1.5, 4.0);
                    win.paint_quad(fill(
                        Bounds::new(
                            point(px(q.x - r), px(q.y - r)),
                            size(px(r * 2.0), px(r * 2.0)),
                        ),
                        color_with_alpha(RUBRIC, fade),
                    ));
                }
                let q = proj(trail[0]);
                paint_text_centered(
                    win,
                    cx,
                    "⸸",
                    q.x,
                    q.y - 8.0 * q.scale,
                    (16.0 * q.scale).clamp(11.0, 22.0),
                    mono.clone(),
                    color_with_alpha(RUBRIC, camera::depth_fade(q.depth)),
                );
            }
        }
    }
}

fn format_clock(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".into())
}

fn rubric_heading(title: &str, size: f32, init_size: f32, init_color: u32, cx: &App) -> Div {
    let mut chars = title.chars();
    let first = chars.next().map(|c| c.to_string()).unwrap_or_default();
    let rest: String = chars.collect();
    div()
        .flex()
        .items_baseline()
        .font_family(display_font(cx))
        .child(
            div()
                .text_size(px(init_size))
                .line_height(px(init_size))
                .text_color(rgb(init_color))
                .child(first),
        )
        .child(
            div()
                .text_size(px(size))
                .line_height(px(size * 1.1))
                .text_color(rgb(INK))
                .child(rest),
        )
}

fn rail_button(id: &'static str, label: impl Into<SharedString>, apricot: bool) -> Stateful<Div> {
    let border = if apricot { APRICOT } else { DIM };
    let text = if apricot { APRICOT } else { INK_2 };
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py(px(3.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(border))
        .text_size(px(11.5))
        .text_color(rgb(text))
        .hover(|el| el.border_color(rgb(VIOLET)).text_color(rgb(VIOLET)))
        .child(label.into())
}

pub struct Nucleus {
    socket: Option<PathBuf>,
    snapshot: NucleusSnapshot,
    connection: String,
    connected: bool,
    camera: Camera,
    demo: bool,
    reduced_motion: bool,
    started_at: Instant,
    torus_frame: u32,
    selected: Option<HitTarget>,
    stub: Option<PanelStub>,
    message: String,
    focus: FocusHandle,
    drag_last: Option<Point<Pixels>>,
    drag_moved: f32,
    canvas_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hits: Rc<RefCell<Vec<HitCircle>>>,
    board_window: Option<WindowHandle<Root>>,
    orrery_window: Option<WindowHandle<Root>>,
}

impl Nucleus {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let reduced_motion = super::reduced_motion();
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // Background poller reading real data from the core's existing RPCs.
        cx.spawn(async move |this, cx| {
            let mut socket = None;
            loop {
                if this.upgrade().is_none() {
                    break;
                }
                let current = socket.clone();
                let (next_socket, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let resolved = match current {
                            Some(path) => Ok(path),
                            None => client::socket(),
                        };
                        match resolved {
                            Ok(path) => match client::nucleus(&path) {
                                Ok(snap) => (Some(path), Ok(snap)),
                                Err(err) => (None, Err(err)),
                            },
                            Err(err) => (None, Err(err)),
                        }
                    })
                    .await;
                socket = next_socket.clone();
                let has_active = result
                    .as_ref()
                    .is_ok_and(|snap| snap.active_count > 0 || !snap.active.is_empty());
                if this
                    .update(cx, |v, cx| {
                        v.socket = next_socket;
                        match result {
                            Ok(snap) => {
                                v.snapshot = snap;
                                v.connected = true;
                                v.connection.clear();
                            }
                            Err(err) => {
                                v.connected = false;
                                v.connection = err;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                let delay = if has_active {
                    Duration::from_millis(500)
                } else {
                    Duration::from_millis(1200)
                };
                cx.background_executor().timer(delay).await;
            }
        })
        .detach();

        // Motion ticker (skipped when reduced_motion is set).
        if !reduced_motion {
            cx.spawn(async move |this, cx| {
                let mut tick: u32 = 0;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    tick = tick.wrapping_add(1);
                    if this
                        .update(cx, |v, cx| {
                            if tick.is_multiple_of(4)
                                && (v.snapshot.active_count > 0
                                    || !v.snapshot.active.is_empty()
                                    || v.demo)
                            {
                                v.torus_frame = v.torus_frame.wrapping_add(1) % 32;
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        Self {
            socket: None,
            snapshot: NucleusSnapshot::default(),
            connection: "Connecting to local core…".into(),
            connected: false,
            camera: Camera::default(),
            demo: false,
            reduced_motion,
            started_at: Instant::now(),
            torus_frame: 0,
            selected: None,
            stub: None,
            message: String::new(),
            focus,
            drag_last: None,
            drag_moved: 0.0,
            canvas_bounds: Rc::new(Cell::new(None)),
            hits: Rc::new(RefCell::new(Vec::new())),
            board_window: None,
            orrery_window: None,
        }
    }

    fn open_petitions(&mut self, cx: &mut Context<Self>) {
        let Some(socket) = self.socket.clone() else {
            self.message = "Core offline — cannot open Petitions.".into();
            cx.notify();
            return;
        };
        if let Err(err) = review::open(socket, None, cx) {
            self.message = err;
            cx.notify();
        }
    }

    fn open_run(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(socket) = self.socket.clone() else {
            self.message = "Core offline — cannot open run.".into();
            cx.notify();
            return;
        };
        let opts = options(860.0, 620.0, cx);
        if let Err(err) = cx.open_window(opts, |_, cx| {
            cx.new(|cx| RunWindow::new(socket, id, false, cx))
        }) {
            self.message = format!("Cannot open run window: {err}");
            cx.notify();
        }
    }

    fn open_board(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.board_window
            && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
        {
            return;
        }
        let opts = options(940.0, 640.0, cx);
        match cx.open_window(opts, |w, cx| {
            let console = cx.new(|cx| Console::new(w, cx));
            cx.new(|cx| Root::new(console, w, cx))
        }) {
            Ok(handle) => self.board_window = Some(handle),
            Err(err) => {
                self.message = format!("Cannot open legacy board: {err}");
                cx.notify();
            }
        }
    }

    fn open_orrery(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.orrery_window
            && handle.update(cx, |_, w, _| w.activate_window()).is_ok()
        {
            return;
        }
        let host = self
            .socket
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "summonr".into());
        let path = self.socket.clone();
        let opts = options(980.0, 680.0, cx);
        match cx.open_window(opts, |w, cx| {
            let view = cx.new(|cx| orrery::Orrery::new(host, path, cx));
            cx.new(|cx| Root::new(view, w, cx))
        }) {
            Ok(handle) => self.orrery_window = Some(handle),
            Err(err) => {
                self.message = format!("Cannot open Orrery: {err}");
                cx.notify();
            }
        }
    }

    fn select_daemon_by_key(&mut self, digit: u8, cx: &mut Context<Self>) {
        if let Some(canon) = CANONICAL_DAEMONS.iter().find(|d| d.key == digit) {
            self.selected = Some(HitTarget::Daemon(canon.slug.to_owned()));
            self.stub = Some(PanelStub::Domain(canon.slug.to_owned()));
            cx.notify();
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return;
        }
        let k = key.key.as_str();
        match k {
            "left" => self.camera.turn(-0.08),
            "right" => self.camera.turn(0.08),
            "up" => self.camera.tilt(0.06),
            "down" => self.camera.tilt(-0.06),
            "r" | "R" => self.camera.reset(),
            "d" | "D" => self.demo = !self.demo,
            "0" | "space" | "p" | "P" => {
                self.selected = Some(HitTarget::Nucleus);
                self.open_petitions(cx);
            }
            "1" => self.select_daemon_by_key(1, cx),
            "2" => self.select_daemon_by_key(2, cx),
            "3" => self.select_daemon_by_key(3, cx),
            "4" => self.select_daemon_by_key(4, cx),
            "5" => self.select_daemon_by_key(5, cx),
            "6" => self.select_daemon_by_key(6, cx),
            "7" => self.select_daemon_by_key(7, cx),
            "h" | "H" => self.stub = Some(PanelStub::Hall),
            "l" | "L" => self.stub = Some(PanelStub::Lineage),
            "k" | "K" => self.stub = Some(PanelStub::Chain),
            "b" | "B" => self.open_board(cx),
            "o" | "O" => self.open_orrery(cx),
            "t" | "T" => {
                if let Err(err) = tools::open(window, cx) {
                    self.message = err;
                }
            }
            "enter" => match self.selected.clone() {
                Some(HitTarget::Nucleus) => self.open_petitions(cx),
                Some(HitTarget::Ember(id)) => self.open_run(id, cx),
                _ => {}
            },
            "escape" => {
                self.stub = None;
                self.selected = None;
                self.message.clear();
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_selection_card(&self, daemons: &[DaemonNode], cx: &mut Context<Self>) -> Div {
        let card = |accent: u32| {
            div()
                .bg(rgb(PANEL_2))
                .border_l_2()
                .border_color(rgb(accent))
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(12.0))
                .text_color(rgb(INK_2))
        };

        if let Some(stub) = &self.stub {
            match stub {
                PanelStub::Hall => {
                    return card(VIOLET)
                        .child(
                            div()
                                .text_color(rgb(INK))
                                .child("The Hall (stub — panel not built yet)"),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTE))
                                .child("the hall advises · the ruling is yours"),
                        )
                        .child(div().text_color(rgb(DIM)).child(
                            "No hall/motion RPC exists in the core yet. Motions and daemon votes will appear here once added.",
                        ));
                }
                PanelStub::Lineage => {
                    return card(VIOLET)
                        .child(
                            div()
                                .text_color(rgb(INK))
                                .child("The Qliphoth · sigil lineage (stub — panel not built yet)"),
                        )
                        .child(div().text_color(rgb(DIM)).child(
                            "Lineage view is not built yet. Use Laboratory to compare ritual runs and assays.",
                        ))
                        .child(
                            div().pt_1().child(
                                rail_button("open-lab-from-stub", "Open Laboratory ↗", false)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Err(e) =
                                            laboratory::open(v.socket.clone(), None, cx)
                                        {
                                            v.message = e;
                                            cx.notify();
                                        }
                                    })),
                            ),
                        );
                }
                PanelStub::Chain => {
                    let head = &self.snapshot.chain;
                    let hash_short: String = head.hash.chars().take(12).collect();
                    let mut el = card(VIOLET)
                        .child(
                            div()
                                .text_color(rgb(INK))
                                .child("The Chain & Witness (stub — dedicated panel not built yet)"),
                        )
                        .child(div().text_color(rgb(INK_2)).child(format!(
                            "chain #{} ({}) · graveyard {}",
                            head.count,
                            if hash_short.is_empty() {
                                "empty"
                            } else {
                                &hash_short
                            },
                            self.snapshot.graveyard_count
                        )));
                    if self.snapshot.witnesses.is_empty() {
                        el = el.child(
                            div()
                                .text_color(rgb(MUTE))
                                .child("No wards in witness_list."),
                        );
                    } else {
                        for w in &self.snapshot.witnesses {
                            el = el.child(div().text_color(rgb(DIM)).child(format!(
                                "◎ {} · witnessed #{} · {} forks",
                                w.name, w.seq, w.forks
                            )));
                        }
                    }
                    return el;
                }
                PanelStub::Domain(slug) => {
                    if let Some(d) = daemons.iter().find(|n| n.slug == *slug) {
                        let (status, status_col) = d.status_line();
                        let grants = if d.allowed.is_empty() {
                            "nothing granted".to_owned()
                        } else {
                            d.allowed.join(", ")
                        };
                        return card(if d.pending_petitions > 0 {
                            APRICOT
                        } else {
                            VIOLET
                        })
                        .child(
                            div().text_color(rgb(INK)).child(format!(
                                "{} · {} (domain panel not built yet)",
                                d.label,
                                if d.raised {
                                    "familiar"
                                } else {
                                    "not yet raised"
                                }
                            )),
                        )
                        .child(div().text_color(rgb(status_col)).child(status))
                        .child(
                            div()
                                .text_color(rgb(DIM))
                                .child(format!("granted: {grants}")),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTE))
                                .child(format!("graveyard runs: {}", d.ended_count)),
                        );
                    }
                }
            }
        }

        match &self.selected {
            Some(HitTarget::Nucleus) => card(APRICOT)
                .child(div().text_color(rgb(INK)).child("The Magus · you, the core"))
                .child(div().text_color(rgb(DIM)).child(format!(
                    "{} running · {} petitions · graveyard {} · chain #{}",
                    self.snapshot.active_count,
                    self.snapshot.petition_count,
                    self.snapshot.graveyard_count,
                    self.snapshot.chain.count
                )))
                .child(
                    div().pt_1().child(
                        rail_button(
                            "sel-open-petitions",
                            "Open Petitions (P / Space)",
                            self.snapshot.petition_count > 0,
                        )
                        .on_click(cx.listener(|v, _, _, cx| v.open_petitions(cx))),
                    ),
                ),
            Some(HitTarget::Daemon(slug)) => {
                if let Some(d) = daemons.iter().find(|n| n.slug == *slug) {
                    let (status, status_col) = d.status_line();
                    card(if d.pending_petitions > 0 {
                        APRICOT
                    } else {
                        VIOLET
                    })
                    .child(div().text_color(rgb(INK)).child(format!(
                        "{} · {}",
                        d.label,
                        if d.role.is_empty() {
                            "familiar"
                        } else {
                            &d.role
                        }
                    )))
                    .child(div().text_color(rgb(status_col)).child(status))
                    .child(div().text_color(rgb(DIM)).child(format!(
                        "granted: {}",
                        if d.allowed.is_empty() {
                            "nothing".to_owned()
                        } else {
                            d.allowed.join(", ")
                        }
                    )))
                } else {
                    card(VIOLET).child("Select a body in the nucleus.")
                }
            }
            Some(HitTarget::Ember(id)) => {
                if let Some(r) = self.snapshot.ended.iter().find(|e| e.id == *id) {
                    let run_id = r.id.clone();
                    let who = strip_familiar_prefix(r.familiar.as_deref()).unwrap_or("you");
                    let outcome = r.outcome.as_deref().unwrap_or(&r.status);
                    let dur = r
                        .ended
                        .map(|e| format!("{} ms", e.saturating_sub(r.started).max(0)))
                        .unwrap_or_else(|| "—".into());
                    card(VIOLET)
                        .child(
                            div()
                                .text_color(rgb(INK))
                                .child(format!("{} · {outcome}", r.ritual)),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTE))
                                .child(format!("summon {} · by {who}", r.id)),
                        )
                        .child(
                            div()
                                .text_color(rgb(DIM))
                                .child(format!("{} · {dur} · {} tokens", format_clock(r.started), r.tokens)),
                        )
                        .child(
                            div().pt_1().child(
                                rail_button("open-selected-run", "Open run (Enter)", false)
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.open_run(run_id.clone(), cx);
                                    })),
                            ),
                        )
                } else {
                    card(VIOLET).child("Run record no longer in recent list.")
                }
            }
            Some(HitTarget::Witness(name)) => {
                if let Some(w) = self.snapshot.witnesses.iter().find(|x| x.name == *name) {
                    card(VIOLET)
                        .child(div().text_color(rgb(INK)).child(format!("◎ {} · witness", w.name)))
                        .child(
                            div()
                                .text_color(rgb(DIM))
                                .child(format!("witnessed chain #{} · {} forks", w.seq, w.forks)),
                        )
                } else {
                    card(VIOLET).child("Witness not found.")
                }
            }
            None => card(VIOLET).child(
                div()
                    .text_color(rgb(MUTE))
                    .child("Click a body or press 1–7 (daemons), 0/Space (Petitions), P/H/L/K, or B (legacy board)."),
            ),
        }
    }
}

impl Render for Nucleus {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_window_title("Pandæmonium · Summonr");
        let vp = window.viewport_size();
        let vw = f32::from(vp.width);
        let stacked = vw < 820.0;
        let rail_w = if vw >= 1440.0 {
            560.0
        } else if vw >= 1120.0 {
            420.0
        } else {
            340.0
        };

        let t = if self.reduced_motion {
            0.0
        } else {
            self.started_at.elapsed().as_secs_f32()
        };
        let daemons = build_daemons(&self.snapshot, self.demo);
        let (hour_name, hour_color) = canonical_hour(Local::now().hour());

        let snapshot_for_paint = self.snapshot.clone();
        let daemons_for_paint = daemons.clone();
        let cam_for_paint = self.camera;
        let selected_for_paint = self.selected.clone();
        let reduced_for_paint = self.reduced_motion;
        let demo_for_paint = self.demo;
        let torus_frame = self.torus_frame;
        let bounds_cell = self.canvas_bounds.clone();
        let hits_cell = self.hits.clone();

        // Chain & witness summary line at bottom-left.
        let hash_short: String = self.snapshot.chain.hash.chars().take(12).collect();
        let witness_summary = if self.snapshot.witnesses.is_empty() {
            "witness: none configured".to_owned()
        } else {
            let names: Vec<String> = self
                .snapshot
                .witnesses
                .iter()
                .map(|w| format!("{} #{}", w.name, w.seq))
                .collect();
            format!("witness: {}", names.join(", "))
        };
        let chain_line = if hash_short.is_empty() {
            format!(
                "chain {} · graveyard {} · {witness_summary}",
                self.snapshot.chain.count, self.snapshot.graveyard_count
            )
        } else {
            format!(
                "chain {} ({hash_short}) · graveyard {} · {witness_summary}",
                self.snapshot.chain.count, self.snapshot.graveyard_count
            )
        };

        // 3D nucleus stage.
        let stage = div()
            .id("nucleus-stage")
            .flex_1()
            .min_w_0()
            .min_h(px(300.0))
            .relative()
            .overflow_hidden()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, window, cx| {
                    v.focus.focus(window, cx);
                    v.drag_last = Some(e.position);
                    v.drag_moved = 0.0;
                }),
            )
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    v.drag_last = None;
                    return;
                }
                if let Some(prev) = v.drag_last {
                    let dx = f32::from(e.position.x - prev.x);
                    let dy = f32::from(e.position.y - prev.y);
                    v.drag_moved += dx.abs() + dy.abs();
                    v.drag_last = Some(e.position);
                    v.camera.orbit_drag(dx, dy, e.modifiers.shift);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, e: &MouseUpEvent, _, cx| {
                    let was_click = v.drag_last.is_some() && v.drag_moved < 4.0;
                    v.drag_last = None;
                    if !was_click {
                        return;
                    }
                    let hits = v.hits.borrow();
                    let picked = camera::pick_frontmost(
                        f32::from(e.position.x),
                        f32::from(e.position.y),
                        hits.iter()
                            .map(|h| (h.target.clone(), h.x, h.y, h.radius, h.depth)),
                    );
                    drop(hits);
                    match picked {
                        Some(HitTarget::Nucleus) => {
                            v.selected = Some(HitTarget::Nucleus);
                            v.stub = None;
                            v.open_petitions(cx);
                        }
                        Some(HitTarget::Daemon(slug)) => {
                            v.selected = Some(HitTarget::Daemon(slug.clone()));
                            v.stub = Some(PanelStub::Domain(slug));
                        }
                        Some(HitTarget::Ember(id)) => {
                            v.selected = Some(HitTarget::Ember(id));
                            v.stub = None;
                        }
                        Some(HitTarget::Witness(name)) => {
                            v.selected = Some(HitTarget::Witness(name));
                            v.stub = None;
                        }
                        None => {
                            v.selected = None;
                            v.stub = None;
                        }
                    }
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                let delta_y = match e.delta {
                    ScrollDelta::Lines(p) => p.y * 45.0,
                    ScrollDelta::Pixels(p) => f32::from(p.y) * 1.2,
                };
                v.camera.zoom(-delta_y);
                cx.notify();
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, win, cx| {
                        bounds_cell.set(Some(bounds));
                        let cx_pt =
                            f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
                        let cy_pt =
                            f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                        let (items, hits) = build_scene_items(
                            &snapshot_for_paint,
                            &daemons_for_paint,
                            SceneFrame {
                                camera: cam_for_paint,
                                center_x: cx_pt,
                                center_y: cy_pt,
                                t,
                                reduced_motion: reduced_for_paint,
                                demo: demo_for_paint,
                                selected: selected_for_paint.as_ref(),
                                torus_frame,
                            },
                        );
                        *hits_cell.borrow_mut() = hits;
                        paint_scene(bounds, &items, &cam_for_paint, win, cx);
                    },
                )
                .absolute()
                .size_full(),
            )
            // Header overlay (top-left): Pandæmonium + canonical hour dot + connection status.
            .child(
                div()
                    .absolute()
                    .left(px(32.0))
                    .top(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(rubric_heading("Pandæmonium", 34.0, 52.0, APRICOT, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(11.5))
                            .text_color(rgb(MUTE))
                            .child(div().text_color(rgb(hour_color)).child("●"))
                            .child(format!("{hour_name} · the realm"))
                            .when(!self.connected, |el| {
                                el.child(
                                    div()
                                        .text_color(rgb(RUBRIC))
                                        .child(format!("· {}", self.connection)),
                                )
                            }),
                    )
                    .when(self.demo, |el| {
                        el.child(
                            div()
                                .pt_1()
                                .font_family(display_font(cx))
                                .text_size(px(20.0))
                                .text_color(rgb(APRICOT))
                                .child("— DEMO (invented sample activity) —"),
                        )
                    }),
            )
            // Bottom-left chain/witness + key hints.
            .child(
                div()
                    .absolute()
                    .left(px(32.0))
                    .bottom(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(div().text_size(px(11.5)).text_color(rgb(DIM)).child(chain_line))
                    .child(div().text_size(px(11.0)).text_color(rgb(FAINT)).child(
                        "drag turn · shift-drag/↑↓ tilt · wheel zoom · R reset · 1–7 daemon · 0/Space/P petitions · H hall · L lineage · K chain · B board · D demo",
                    )),
            );

        // Right rail: Waiting on you, Moving now, Shaitan's night, Selected.
        let mut waiting_list = div().flex().flex_col().gap_2();
        if self.snapshot.petitions.is_empty() && !self.demo {
            waiting_list = waiting_list.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(MUTE))
                    .child("Nothing awaits you."),
            );
        } else {
            if self.demo {
                waiting_list = waiting_list.child(
                    div()
                        .bg(rgb(PANEL_2))
                        .border_l_2()
                        .border_color(rgb(APRICOT))
                        .px_3()
                        .py_2()
                        .text_size(px(12.0))
                        .text_color(rgb(APRICOT))
                        .child("DEMO · ◇ file.write_text sigil.yaml · awaits you to bind"),
                );
            }
            for p in &self.snapshot.petitions {
                waiting_list = waiting_list.child(render_petition_card(p, cx));
            }
        }

        let mut feed = div().flex().flex_col().gap(px(3.0));
        if self.demo {
            feed = feed.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(APRICOT))
                    .child("DEMO  lilith  3 invented imps at work · 1 invented petition"),
            );
        }
        for r in &self.snapshot.active {
            let run_id = r.id.clone();
            let who = strip_familiar_prefix(r.familiar.as_deref()).unwrap_or("you");
            feed = feed.child(
                div()
                    .id(SharedString::from(format!("active-{}", r.id)))
                    .cursor_pointer()
                    .px_1()
                    .py(px(2.0))
                    .hover(|el| el.bg(rgb(PANEL_HOVER)))
                    .flex()
                    .gap_2()
                    .text_size(px(12.0))
                    .child(div().text_color(rgb(VIOLET)).child("●"))
                    .child(div().text_color(rgb(FAINT)).child(format_clock(r.started)))
                    .child(div().text_color(rgb(DIM)).child(who.to_owned()))
                    .child(
                        div()
                            .text_color(rgb(INK_2))
                            .child(format!("{} running", r.ritual)),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| v.open_run(run_id.clone(), cx))),
            );
        }
        if self.snapshot.active.is_empty() && self.snapshot.ended.is_empty() && !self.demo {
            feed = feed.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(MUTE))
                    .child("No summons recorded yet."),
            );
        } else {
            for r in self.snapshot.ended.iter().take(12) {
                let run_id = r.id.clone();
                let who = strip_familiar_prefix(r.familiar.as_deref()).unwrap_or("you");
                let outcome = r.outcome.as_deref().unwrap_or(&r.status);
                let out_col = match outcome {
                    "failed" | "exhausted" | "interrupted" => RUBRIC,
                    "returned" => INK_2,
                    _ => MUTE,
                };
                feed = feed.child(
                    div()
                        .id(SharedString::from(format!("ended-{}", r.id)))
                        .cursor_pointer()
                        .px_1()
                        .py(px(2.0))
                        .hover(|el| el.bg(rgb(PANEL_HOVER)))
                        .flex()
                        .gap_2()
                        .text_size(px(12.0))
                        .child(
                            div()
                                .text_color(rgb(FAINT))
                                .child(format_clock(r.ended.unwrap_or(r.started))),
                        )
                        .child(div().text_color(rgb(DIM)).child(who.to_owned()))
                        .child(div().text_color(rgb(INK_2)).child(r.ritual.clone()))
                        .child(div().text_color(rgb(out_col)).child(outcome.to_owned()))
                        .on_click(cx.listener(move |v, _, _, cx| v.open_run(run_id.clone(), cx))),
                );
            }
        }

        let shaitan_body = if self.demo {
            div()
                .text_size(px(12.0))
                .text_color(rgb(RUBRIC))
                .child("DEMO · ‼ prompt injection aimed at Lilith · reported")
        } else {
            div()
                .text_size(px(12.0))
                .text_color(rgb(FAINT))
                .child("No whispers recorded.")
        };

        let rail = div()
            .id("nucleus-rail")
            .when(!stacked, |el| {
                el.w(px(rail_w)).h_full().border_l_1().border_color(rgb(RULE))
            })
            .when(stacked, |el| {
                el.w_full().h(px(320.0)).border_t_1().border_color(rgb(RULE))
            })
            .flex_shrink_0()
            .overflow_y_scroll()
            .px(px(24.0))
            .py(px(20.0))
            .flex()
            .flex_col()
            .gap(px(20.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        rail_button(
                            "btn-petitions",
                            if self.snapshot.petition_count > 0 {
                                format!("P · Petitions ({})", self.snapshot.petition_count)
                            } else {
                                "P · Petitions".into()
                            },
                            self.snapshot.petition_count > 0,
                        )
                        .on_click(cx.listener(|v, _, _, cx| v.open_petitions(cx))),
                    )
                    .child(
                        rail_button("btn-board", "B · Board", false)
                            .on_click(cx.listener(|v, _, _, cx| v.open_board(cx))),
                    )
                    .child(
                        rail_button("btn-orrery", "O · Orrery", false)
                            .on_click(cx.listener(|v, _, _, cx| v.open_orrery(cx))),
                    )
                    .child(
                        rail_button("btn-reset", "R · Reset", false).on_click(cx.listener(
                            |v, _, _, cx| {
                                v.camera.reset();
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        rail_button(
                            "btn-demo",
                            if self.demo { "D · Exit demo" } else { "D · Demo" },
                            self.demo,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.demo = !v.demo;
                            cx.notify();
                        })),
                    ),
            )
            .when(!self.message.is_empty(), |el| {
                el.child(
                    div()
                        .bg(rgb(PANEL_2))
                        .border_l_2()
                        .border_color(rgb(RUBRIC))
                        .px_2()
                        .py_1()
                        .text_size(px(11.5))
                        .text_color(rgb(RUBRIC))
                        .child(self.message.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(rubric_heading("Waiting on you", 24.0, 30.0, APRICOT, cx))
                    .child(waiting_list),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(rubric_heading("Moving now", 24.0, 30.0, APRICOT, cx))
                    .child(feed),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(rubric_heading("Shaitan's night", 24.0, 30.0, RUBRIC, cx))
                    .child(shaitan_body),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(rubric_heading("Selected", 24.0, 30.0, APRICOT, cx))
                    .child(self.render_selection_card(&daemons, cx)),
            );

        div()
            .id("nucleus-root")
            .track_focus(&self.focus)
            .key_context("Nucleus")
            .on_key_down(cx.listener(Self::handle_key))
            .size_full()
            .bg(rgb(PAPER))
            .text_color(rgb(INK))
            .font_family(super::board_font(cx))
            .flex()
            .when(stacked, |el| el.flex_col())
            .child(stage)
            .child(rail)
    }
}

fn render_petition_card(p: &NucleusPetition, cx: &mut Context<Nucleus>) -> Stateful<Div> {
    let who = strip_familiar_prefix(p.familiar.as_deref()).unwrap_or("you");
    let detail = if p.target.is_empty() {
        p.operation.clone()
    } else {
        format!("{} {}", p.operation, p.target)
    };
    div()
        .id(SharedString::from(format!("pet-{}", p.id)))
        .cursor_pointer()
        .bg(rgb(PANEL_2))
        .hover(|el| el.bg(rgb(PANEL_HOVER)))
        .border_l_2()
        .border_color(rgb(APRICOT))
        .px_3()
        .py_2()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(APRICOT))
                .child(format!("◇ {detail}")),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(MUTE))
                .child(format!("{who} · {} · awaits you to bind", format_clock(p.created))),
        )
        .on_click(cx.listener(|v, _, _, cx| v.open_petitions(cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn canonical_hours_cover_the_full_day() {
        assert_eq!(canonical_hour(0), ("Matins", 0x6f6499));
        assert_eq!(canonical_hour(7), ("Prime", 0xe6d9a8));
        assert_eq!(canonical_hour(15), ("None", 0xd8a478));
        assert_eq!(canonical_hour(22), ("Compline", 0x4b4466));
    }

    #[::core::prelude::v1::test]
    fn unraised_daemons_report_not_yet_raised_and_raised_show_real_state() {
        let snap = NucleusSnapshot {
            familiars: vec![
                FamiliarRecord {
                    name: "lilith".into(),
                    kind: "local".into(),
                    created: 1,
                    revoked: None,
                    allowed: vec!["draft-sigil".into()],
                },
                FamiliarRecord {
                    name: "scout".into(),
                    kind: "local".into(),
                    created: 2,
                    revoked: Some(99),
                    allowed: vec![],
                },
            ],
            petitions: vec![NucleusPetition {
                id: "p-1".into(),
                summon: "s-1".into(),
                step: "save".into(),
                operation: "file.write_text".into(),
                target: "notes.md".into(),
                familiar: Some("familiar:lilith".into()),
                created: 100,
            }],
            ..NucleusSnapshot::default()
        };
        let daemons = build_daemons(&snap, false);
        assert_eq!(daemons.len(), 8); // 7 canonical + 1 extra ("scout")
        let lilith = daemons.iter().find(|d| d.slug == "lilith").unwrap();
        assert!(lilith.raised);
        assert_eq!(lilith.status_line().1, APRICOT);

        let seere = daemons.iter().find(|d| d.slug == "seere").unwrap();
        assert!(!seere.raised);
        assert_eq!(seere.status_line(), ("not yet raised".to_owned(), FAINT));

        let scout = daemons.iter().find(|d| d.slug == "scout").unwrap();
        assert!(scout.raised && scout.revoked);
    }

    #[::core::prelude::v1::test]
    fn core_always_draws_before_every_daemon_label_at_every_camera_angle() {
        let snap = NucleusSnapshot::default();
        let daemons = build_daemons(&snap, false);
        for yaw_step in 0..8 {
            for pitch_step in 0..4 {
                let cam = Camera {
                    yaw: yaw_step as f32 * 0.8,
                    pitch: -0.2 + pitch_step as f32 * 0.45,
                    ..Camera::default()
                };
                let (items, _) = build_scene_items(
                    &snap,
                    &daemons,
                    SceneFrame {
                        camera: cam,
                        center_x: 640.0,
                        center_y: 420.0,
                        t: 12.0,
                        reduced_motion: false,
                        demo: false,
                        selected: None,
                        torus_frame: 0,
                    },
                );
                let core_idx = items
                    .iter()
                    .position(|it| matches!(it.kind, SceneKind::Core { .. }))
                    .expect("core must be in scene");
                for (idx, it) in items.iter().enumerate() {
                    if matches!(it.kind, SceneKind::Daemon { .. }) {
                        assert!(
                            core_idx < idx,
                            "core at {core_idx} must draw before daemon at {idx} (yaw={}, pitch={})",
                            cam.yaw,
                            cam.pitch
                        );
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn seal_lines_keep_fixed_13x5_geometry() {
        for d in CANONICAL_DAEMONS {
            let lines = seal_lines(d.motif);
            assert_eq!(lines.len(), 5);
            for line in lines {
                assert_eq!(
                    line.chars().count(),
                    13,
                    "seal line `{line}` for {} must be 13 cells wide",
                    d.name
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn reduced_motion_freezes_positions_and_holds_lit_petition_at_midpoint() {
        let snap = NucleusSnapshot {
            petitions: vec![NucleusPetition {
                id: "p-1".into(),
                summon: "s-1".into(),
                step: "save".into(),
                operation: "file.write_text".into(),
                target: "a.md".into(),
                familiar: Some("familiar:lilith".into()),
                created: 10,
            }],
            ..NucleusSnapshot::default()
        };
        let daemons = build_daemons(&snap, false);
        assert_eq!(
            daemons[0].position(0.0, true),
            daemons[0].position(100.0, true)
        );
        assert_eq!(shaitan_pos(0.0, true), shaitan_pos(100.0, true));
        let (items, _) = build_scene_items(
            &snap,
            &daemons,
            SceneFrame {
                camera: Camera::default(),
                center_x: 500.0,
                center_y: 400.0,
                t: 7.5,
                reduced_motion: true,
                demo: false,
                selected: None,
                torus_frame: 0,
            },
        );
        let lit_spoke = items.iter().find_map(|it| match it.kind {
            SceneKind::Spoke { lit: true, travel, .. } => Some(travel),
            _ => None,
        });
        assert_eq!(lit_spoke, Some(0.5));
    }

    #[::core::prelude::v1::test]
    fn headless_nucleus_mounts_and_opens_legacy_board_on_demand() {
        gpui_platform::headless().run(|cx| {
            gpui_component::init(cx);
            let opts = options(1440.0, 900.0, cx);
            let home = cx
                .open_window(opts, |w, cx| {
                    let view = cx.new(|cx| Nucleus::new(w, cx));
                    cx.new(|cx| Root::new(view, w, cx))
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 1);
            home.update(cx, |root, _, cx| {
                let view = root.view().clone().downcast::<Nucleus>().unwrap();
                view.update(cx, |v, cx| {
                    v.camera.turn(0.5);
                    assert_ne!(v.camera.yaw, camera::DEFAULT_YAW);
                    v.camera.reset();
                    assert_eq!(v.camera, Camera::default());

                    v.select_daemon_by_key(1, cx);
                    assert_eq!(v.selected, Some(HitTarget::Daemon("lilith".into())));
                    assert_eq!(v.stub, Some(PanelStub::Domain("lilith".into())));

                    v.open_board(cx);
                    assert!(v.board_window.is_some());
                });
            })
            .unwrap();
            assert_eq!(cx.windows().len(), 2);
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
    }
}
