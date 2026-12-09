//! Home: the 3D nucleus view.
//!
//! Renders the Magus' character-cell torus (`board_art::core`) at the centre,
//! each daemon on its own inclined 3D orbit with its 13×5 character-cell seal,
//! active runs as orbiting imps, pending petitions as lit apricot spokes with
//! inward-travelling hollow diamonds, recent ended runs as graveyard embers,
//! witnesses, and configured adversaries on outer irregular paths.

use super::{
    Console, RunWindow, board_art,
    camera::{self, Camera, Orbit, Projected, Vec3},
    client::{self, CoreStatus, FamiliarRecord, NucleusPetition, NucleusRun, NucleusSnapshot},
    display_font, laboratory, options, orrery,
    realm::{AdversaryEntry, Realm, RealmLoad, RealmWatcher},
    review, sanitize, tools,
};
use chrono::{Local, TimeZone, Timelike};
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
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
/// Dedicated colour for daemon/adversary twin text, kept distinct from every
/// status-line colour so untrusted twins cannot imitate live status.
pub const TWIN_COLOR: u32 = VIOLET_DEEP;

/// Target `board_art::awakening` frames for a raised daemon's seal across its
/// three wake states: asleep (quiet), possessed (awake at a middle level), and
/// at work (fully lit).
pub const WAKE_ASLEEP: u8 = 18;
pub const WAKE_POSSESSED: u8 = 30;
pub const WAKE_AT_WORK: u8 = board_art::AWAKE;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonPossession {
    pub program: String,
    pub started_ms: i64,
}

pub fn realm_title(realm: Option<&Realm>) -> &str {
    realm
        .filter(|r| !r.name.is_empty())
        .map(|r| r.name.as_str())
        .unwrap_or("Summonr")
}

/// Depth layer offsets guaranteeing that the core (the Magus) always draws
/// strictly behind every daemon plate and its name/status lines.
pub const LAYER_ORBITS: f32 = 100_000.0;
pub const LAYER_SPOKES: f32 = 50_000.0;
pub const LAYER_CORE: f32 = 10_000.0;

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
        .find(|c| !c.is_control() && !sanitize::has_controls_single_line(&c.to_string()))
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

/// Compute balanced orbit and starting phase for daemon `index` of `count`.
///
/// Daemons are distributed across 1 ring (1–6), 2 rings (7–16), or 3 rings
/// (17–24+). Every member of a ring shares the ring's `Orbit` (same radius,
/// inclination, and node) so each ring turns as a rigid body and plates never
/// drift into each other or overlap at the default camera.
pub fn daemon_orbit_and_phase(index: usize, count: usize) -> (Orbit, f32) {
    let inclination = 0.28;
    let node = 0.0;
    let base_phase = 0.25;
    if count <= 6 {
        let n = count.max(1) as f32;
        let phase = base_phase + (index as f32) * (TAU / n);
        (Orbit::ellipse(460.0, 460.0 * 0.90, inclination, node), phase)
    } else if count <= 16 {
        let inner_len = count.div_ceil(2);
        let outer_len = count - inner_len;
        if index < inner_len {
            let phase = base_phase + (index as f32) * (TAU / inner_len as f32);
            (Orbit::ellipse(360.0, 360.0 * 0.90, inclination, node), phase)
        } else {
            let k = index - inner_len;
            let step = TAU / outer_len.max(1) as f32;
            let phase = base_phase + (k as f32 + 0.5) * step;
            (Orbit::ellipse(620.0, 620.0 * 0.90, inclination, node), phase)
        }
    } else {
        let r0 = count.div_ceil(3);
        let r1 = (count - r0).div_ceil(2);
        let r2 = count - r0 - r1;
        if index < r0 {
            let phase = base_phase + (index as f32) * (TAU / r0 as f32);
            (Orbit::ellipse(350.0, 350.0 * 0.90, inclination, node), phase)
        } else if index < r0 + r1 {
            let k = index - r0;
            let step = TAU / r1.max(1) as f32;
            let phase = base_phase + (k as f32 + 0.33) * step;
            (Orbit::ellipse(600.0, 600.0 * 0.90, inclination, node), phase)
        } else {
            let k = index - r0 - r1;
            let step = TAU / r2.max(1) as f32;
            let phase = base_phase + (k as f32 + 0.67) * step;
            (Orbit::ellipse(860.0, 860.0 * 0.90, inclination, node), phase)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DaemonNode {
    pub key: Option<u8>,
    pub slug: String,
    pub label: String,
    pub role: String,
    pub motif: [String; 3],
    pub accent: Option<u32>,
    pub raised: bool,
    pub revoked: bool,
    pub allowed: Vec<String>,
    pub active_runs: Vec<NucleusRun>,
    pub ended_count: usize,
    pub pending_petitions: usize,
    pub possession: Option<DaemonPossession>,
    pub orbit: Orbit,
    pub phase: f32,
}

impl DaemonNode {
    pub fn position(&self, t: f32, reduced_motion: bool) -> Vec3 {
        let speed = if reduced_motion { 0.0 } else { 0.035 };
        self.orbit.point_at(self.phase + t * speed)
    }

    pub fn target_wake_frame(&self) -> u8 {
        if !self.raised || self.revoked {
            WAKE_ASLEEP
        } else if !self.active_runs.is_empty() {
            WAKE_AT_WORK
        } else if self.possession.is_some() {
            WAKE_POSSESSED
        } else {
            WAKE_ASLEEP
        }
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
            return ("not yet raised".to_owned(), MUTE);
        }
        if self.revoked {
            return (
                format!("revoked · {} in graveyard", self.ended_count),
                RUBRIC,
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
        if let Some(possession) = &self.possession {
            return (format!("◐ possessed · {}", possession.program), DIM);
        }
        ("at rest".to_owned(), INK)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdversaryNode {
    pub index: usize,
    pub count: usize,
    pub name: String,
    pub twin: String,
    pub familiar: Option<String>,
    pub raised: bool,
    pub revoked: bool,
    pub allowed: Vec<String>,
    pub active_runs: Vec<NucleusRun>,
    pub ended_count: usize,
    pub pending_petitions: usize,
}

impl AdversaryNode {
    pub fn position(&self, t: f32, reduced_motion: bool) -> Vec3 {
        adversary_pos(self.index, self.count, t, reduced_motion)
    }

    pub fn status_line(&self) -> Option<(String, u32)> {
        self.familiar.as_ref()?;
        if !self.raised {
            return Some(("not yet raised".to_owned(), MUTE));
        }
        if self.revoked {
            return Some((
                format!("revoked · {} in graveyard", self.ended_count),
                RUBRIC,
            ));
        }
        if self.pending_petitions > 0 {
            let n = self.pending_petitions;
            return Some((
                format!(
                    "◇ {n} {} waiting",
                    if n == 1 { "petition" } else { "petitions" }
                ),
                APRICOT,
            ));
        }
        if !self.active_runs.is_empty() {
            return Some((format!("● {} at work", self.active_runs.len()), VIOLET));
        }
        Some(("at rest".to_owned(), INK))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NucleusRoster {
    pub daemons: Vec<DaemonNode>,
    pub adversaries: Vec<AdversaryNode>,
}

fn collect_familiar_activity(
    snapshot: &NucleusSnapshot,
    slug: &str,
) -> (Vec<NucleusRun>, usize, usize) {
    let active_runs: Vec<NucleusRun> = snapshot
        .active
        .iter()
        .filter(|r| {
            strip_familiar_prefix(r.familiar.as_deref())
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .cloned()
        .collect();
    let ended_count = snapshot
        .ended
        .iter()
        .filter(|r| {
            strip_familiar_prefix(r.familiar.as_deref())
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .count();
    let pending_petitions = snapshot
        .petitions
        .iter()
        .filter(|p| {
            strip_familiar_prefix(p.familiar.as_deref())
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .count();
    (active_runs, ended_count, pending_petitions)
}

fn collect_familiar_possession(
    snapshot: &NucleusSnapshot,
    slug: &str,
) -> Option<DaemonPossession> {
    snapshot
        .possessions
        .iter()
        .filter(|p| {
            strip_familiar_prefix(Some(p.familiar.as_str()))
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .max_by_key(|p| p.started_ms)
        .map(|p| DaemonPossession {
            program: p.program.clone(),
            started_ms: p.started_ms,
        })
}

fn step_wake_frame(current: u8, target: u8, reduced_motion: bool) -> u8 {
    if reduced_motion || current == target {
        target
    } else if current < target {
        current + 1
    } else {
        current - 1
    }
}

fn build_adversary_node(
    index: usize,
    count: usize,
    entry: &AdversaryEntry,
    snapshot: &NucleusSnapshot,
) -> AdversaryNode {
    if let Some(slug) = entry.familiar.as_deref() {
        let fam = snapshot
            .familiars
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(slug));
        let (active_runs, ended_count, pending_petitions) =
            collect_familiar_activity(snapshot, slug);
        AdversaryNode {
            index,
            count,
            name: entry.name.clone(),
            twin: entry.twin.clone(),
            familiar: Some(slug.to_owned()),
            raised: fam.is_some(),
            revoked: fam.is_some_and(|f| f.revoked.is_some()),
            allowed: fam.map(|f| f.allowed.clone()).unwrap_or_default(),
            active_runs,
            ended_count,
            pending_petitions,
        }
    } else {
        AdversaryNode {
            index,
            count,
            name: entry.name.clone(),
            twin: entry.twin.clone(),
            familiar: None,
            raised: false,
            revoked: false,
            allowed: Vec::new(),
            active_runs: Vec::new(),
            ended_count: 0,
            pending_petitions: 0,
        }
    }
}

/// Build the daemon and adversary lists from a real snapshot and optional realm
/// roster. Roster daemons come first (marked `raised: false` when absent from
/// `snapshot.familiars`), followed by any additional registered familiars in
/// creation order. With no realm file, all registered familiars are drawn
/// plainly in creation order.
pub fn build_roster(
    snapshot: &NucleusSnapshot,
    realm: Option<&Realm>,
    demo: bool,
) -> NucleusRoster {
    let mut daemons = Vec::new();
    let mut adversaries = Vec::new();

    let find_familiar = |slug: &str| -> Option<&FamiliarRecord> {
        snapshot
            .familiars
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(slug))
    };

    if let Some(realm) = realm {
        for entry in &realm.daemons {
            let fam = find_familiar(&entry.familiar);
            let (active_runs, ended_count, pending_petitions) =
                collect_familiar_activity(snapshot, &entry.familiar);
            let possession = collect_familiar_possession(snapshot, &entry.familiar);
            daemons.push(DaemonNode {
                key: None,
                slug: entry.familiar.clone(),
                label: entry.name.clone(),
                role: entry.twin.clone(),
                motif: entry.motif.clone(),
                accent: entry.accent,
                raised: fam.is_some(),
                revoked: fam.is_some_and(|f| f.revoked.is_some()),
                allowed: fam.map(|f| f.allowed.clone()).unwrap_or_default(),
                active_runs,
                ended_count,
                pending_petitions,
                possession,
                orbit: Orbit::ellipse(390.0, 343.2, 0.34, 0.35),
                phase: 0.32,
            });
        }

        let adv_count = realm.adversaries.len();
        for (idx, entry) in realm.adversaries.iter().enumerate() {
            adversaries.push(build_adversary_node(idx, adv_count, entry, snapshot));
        }

        let mut extras: Vec<&FamiliarRecord> = snapshot
            .familiars
            .iter()
            .filter(|fam| {
                !realm
                    .daemons
                    .iter()
                    .any(|d| d.familiar.eq_ignore_ascii_case(&fam.name))
                    && !realm.adversaries.iter().any(|a| {
                        a.familiar
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&fam.name))
                    })
            })
            .collect();
        extras.sort_by_key(|f| f.created);
        for fam in extras {
            let (active_runs, ended_count, pending_petitions) =
                collect_familiar_activity(snapshot, &fam.name);
            let possession = collect_familiar_possession(snapshot, &fam.name);
            daemons.push(DaemonNode {
                key: None,
                slug: fam.name.clone(),
                label: sanitize::escape_single_line(&fam.name),
                role: String::new(),
                motif: initial_motif(&fam.name),
                accent: None,
                raised: true,
                revoked: fam.revoked.is_some(),
                allowed: fam.allowed.clone(),
                active_runs,
                ended_count,
                pending_petitions,
                possession,
                orbit: Orbit::ellipse(390.0, 343.2, 0.34, 0.35),
                phase: 0.32,
            });
        }
    } else {
        let mut fams: Vec<&FamiliarRecord> = snapshot.familiars.iter().collect();
        fams.sort_by_key(|f| f.created);
        for fam in fams {
            let (active_runs, ended_count, pending_petitions) =
                collect_familiar_activity(snapshot, &fam.name);
            let possession = collect_familiar_possession(snapshot, &fam.name);
            daemons.push(DaemonNode {
                key: None,
                slug: fam.name.clone(),
                label: sanitize::escape_single_line(&fam.name),
                role: String::new(),
                motif: initial_motif(&fam.name),
                accent: None,
                raised: true,
                revoked: fam.revoked.is_some(),
                allowed: fam.allowed.clone(),
                active_runs,
                ended_count,
                pending_petitions,
                possession,
                orbit: Orbit::ellipse(390.0, 343.2, 0.34, 0.35),
                phase: 0.32,
            });
        }
    }

    let total = daemons.len();
    for (idx, node) in daemons.iter_mut().enumerate() {
        node.key = (idx < 9).then_some((idx + 1) as u8);
        let (orbit, phase) = daemon_orbit_and_phase(idx, total);
        node.orbit = orbit;
        node.phase = phase;
    }

    if demo && let Some(first) = daemons.first_mut() {
        first.pending_petitions = first.pending_petitions.max(1);
        if first.active_runs.is_empty() {
            let fam_slug = format!("familiar:{}", first.slug);
            for k in 0..3 {
                first.active_runs.push(NucleusRun {
                    id: format!("demo-imp-{k}"),
                    ritual: "DEMO · sample-run".into(),
                    familiar: Some(fam_slug.clone()),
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

    NucleusRoster {
        daemons,
        adversaries,
    }
}

/// Outermost irregular path for adversary `index` of `count` (~3.6 deg/s).
/// Angular offsets and a tight radius step keep all 8 adversaries distinct
/// and inside the default view.
pub fn adversary_pos(index: usize, count: usize, t: f32, reduced_motion: bool) -> Vec3 {
    let base_angle = 0.9 + (index as f32) * (TAU / count.max(1) as f32);
    let angle = if reduced_motion {
        base_angle
    } else {
        base_angle + t * (3.6_f32.to_radians())
    };
    let phase_off = index as f32 * 1.3;
    let r_base = 570.0 + index as f32 * 8.0;
    let r = r_base + 20.0 * (angle * 3.0 + phase_off).sin();
    let tilt = if index.is_multiple_of(2) { 0.06 } else { -0.06 };
    Vec3::new(
        r * angle.cos(),
        45.0 * (angle * 2.0 + 0.6 + phase_off).sin(),
        r * angle.sin(),
    )
    .rot_x(tilt)
}

#[derive(Clone, Debug, PartialEq)]
pub enum HitTarget {
    Nucleus,
    Daemon(String),
    Adversary(usize),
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
        wake_frame: u8,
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
    Adversary {
        node: AdversaryNode,
        trail: [Vec3; 7],
        selected: bool,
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
    wake_frames: &'a BTreeMap<String, u8>,
}

/// Build the full depth-sorted draw list for one frame. Pure and testable.
fn build_scene_items(
    snapshot: &NucleusSnapshot,
    roster: &NucleusRoster,
    frame: SceneFrame<'_>,
) -> (Vec<SceneItem>, Vec<HitCircle>) {
    let daemons = &roster.daemons;
    let adversaries = &roster.adversaries;
    let SceneFrame {
        camera,
        center_x,
        center_y,
        t,
        reduced_motion,
        demo,
        selected,
        torus_frame,
        wake_frames,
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
        let wake_frame = if reduced_motion {
            d.target_wake_frame()
        } else {
            wake_frames
                .get(&d.slug)
                .copied()
                .unwrap_or_else(|| d.target_wake_frame())
        };
        items.push(SceneItem {
            sort_depth: proj.depth,
            kind: SceneKind::Daemon {
                node: d.clone(),
                pos,
                selected: is_selected,
                wake_frame,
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

    // Adversaries on outermost irregular paths, each with a six-dot fading trail.
    let imp_speed = if reduced_motion {
        0.0
    } else {
        12.0_f32.to_radians()
    };
    let travel = if reduced_motion {
        0.5
    } else {
        (t * 0.25) % 1.0
    };
    for adv in adversaries {
        let mut trail = [Vec3::ZERO; 7];
        for (i, slot) in trail.iter_mut().enumerate() {
            let dt = i as f32 * 1.4;
            *slot = adv.position(if reduced_motion { 0.0 } else { t - dt }, reduced_motion);
        }
        let pos = trail[0];
        if let Some(slug) = &adv.familiar {
            daemon_positions.push((slug.clone(), pos));
        }
        if adv.pending_petitions > 0 {
            items.push(SceneItem {
                sort_depth: LAYER_SPOKES,
                kind: SceneKind::Spoke {
                    from: pos,
                    lit: true,
                    travel,
                },
            });
        }
        let adv_proj = camera.project(pos, center_x, center_y);
        let is_selected = selected == Some(&HitTarget::Adversary(adv.index));
        items.push(SceneItem {
            sort_depth: adv_proj.depth,
            kind: SceneKind::Adversary {
                node: adv.clone(),
                trail,
                selected: is_selected,
            },
        });
        hits.push(HitCircle {
            target: HitTarget::Adversary(adv.index),
            x: adv_proj.x,
            y: adv_proj.y,
            radius: (56.0 * adv_proj.scale).clamp(24.0, 82.0),
            depth: adv_proj.depth,
        });
        // Orbiting imps around adversaries backed by a familiar.
        let mut parent_positions: Vec<(String, Vec3)> = Vec::new();
        for (k, imp) in adv.active_runs.iter().enumerate() {
            if imp.parent.is_some() {
                continue;
            }
            let ang = k as f32 * 2.1 + t * imp_speed;
            let local = Vec3::new(72.0 * ang.cos(), 26.0 * (ang * 1.3).sin(), 72.0 * ang.sin());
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
        for (k, imp) in adv.active_runs.iter().enumerate() {
            let Some(parent_id) = imp.parent.as_deref() else {
                continue;
            };
            let host = parent_positions
                .iter()
                .find(|(id, _)| id == parent_id)
                .map(|(_, p)| *p)
                .unwrap_or(pos);
            let ang = k as f32 * 1.7 + t * imp_speed * 2.5;
            let child_pos = host.add(Vec3::new(30.0 * ang.cos(), 14.0, 30.0 * ang.sin()));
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
                wake_frame,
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
                let (plate_light, _) = board_art::awakening(*wake_frame);
                let frame_color = if *selected {
                    VIOLET
                } else if !node.raised {
                    FAINT
                } else if node.revoked {
                    DIM
                } else {
                    board_art::lit_ink(DIM, plate_light)
                };
                let motif_color = if !node.raised || node.revoked {
                    MUTE
                } else {
                    board_art::lit_ink(INK, plate_light)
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
                    node.accent.unwrap_or(APRICOT)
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
                    color_with_alpha(TWIN_COLOR, base_alpha),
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
                let ritual_label = sanitize::escape_single_line(&run.ritual);
                paint_text_centered(
                    win,
                    cx,
                    &ritual_label,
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
                let witness_label = sanitize::escape_single_line(name);
                paint_text_centered(
                    win,
                    cx,
                    &witness_label,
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
            SceneKind::Adversary {
                node,
                trail,
                selected,
            } => {
                let dim_factor = if node.familiar.is_some() && (!node.raised || node.revoked) {
                    0.55
                } else {
                    1.0
                };
                for (i, pos) in trail.iter().enumerate().skip(1).rev() {
                    let q = proj(*pos);
                    let fade =
                        (1.0 - i as f32 / 7.0) * 0.7 * camera::depth_fade(q.depth) * dim_factor;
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
                let alpha = camera::depth_fade(q.depth) * dim_factor;
                paint_text_centered(
                    win,
                    cx,
                    "⸸",
                    q.x,
                    q.y - 8.0 * q.scale,
                    (16.0 * q.scale).clamp(11.0, 22.0),
                    mono.clone(),
                    color_with_alpha(if *selected { APRICOT_BRIGHT } else { RUBRIC }, alpha),
                );
                paint_text_centered(
                    win,
                    cx,
                    &node.name,
                    q.x,
                    q.y + 12.0 * q.scale,
                    (14.0 * q.scale).clamp(10.0, 18.0),
                    serif.clone(),
                    color_with_alpha(if *selected { INK } else { RUBRIC }, alpha),
                );
                if let Some((status_text, status_color)) = node.status_line() {
                    paint_text_centered(
                        win,
                        cx,
                        &status_text,
                        q.x,
                        q.y + 28.0 * q.scale,
                        (10.0 * q.scale).clamp(8.5, 13.0),
                        mono.clone(),
                        color_with_alpha(status_color, alpha),
                    );
                } else if !node.twin.is_empty() {
                    paint_text_centered(
                        win,
                        cx,
                        &node.twin,
                        q.x,
                        q.y + 28.0 * q.scale,
                        (10.0 * q.scale).clamp(8.5, 13.0),
                        mono.clone(),
                        color_with_alpha(TWIN_COLOR, alpha),
                    );
                }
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
    realm_load: RealmLoad,
    connection: String,
    connected: bool,
    camera: Camera,
    demo: bool,
    reduced_motion: bool,
    started_at: Instant,
    torus_frame: u32,
    wake_frames: BTreeMap<String, u8>,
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

        // Background poller reading real data from the core's existing RPCs
        // and checking realm.yaml mtime at most once per snapshot poll.
        cx.spawn(async move |this, cx| {
            let mut status: Option<CoreStatus> = None;
            let mut watcher = RealmWatcher::default();
            loop {
                if this.upgrade().is_none() {
                    break;
                }
                let current = status.clone();
                let (next_status, next_watcher, realm_load, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let resolved = match current {
                            Some(cs) => Ok(cs),
                            None => client::core_status(),
                        };
                        let realm_file = resolved
                            .as_ref()
                            .ok()
                            .and_then(|cs| cs.config_dir.as_deref())
                            .map(client::realm_path);
                        match resolved {
                            Ok(cs) => {
                                let (realm_load, snap) = client::poll_nucleus(
                                    &cs.socket,
                                    &mut watcher,
                                    realm_file.as_deref(),
                                );
                                match snap {
                                    Ok(snap) => (Some(cs), watcher, realm_load, Ok(snap)),
                                    Err(err) => (None, watcher, realm_load, Err(err)),
                                }
                            }
                            Err(err) => {
                                let realm_load = watcher.poll(realm_file.as_deref()).clone();
                                (None, watcher, realm_load, Err(err))
                            }
                        }
                    })
                    .await;
                status = next_status.clone();
                watcher = next_watcher;
                let has_active = result
                    .as_ref()
                    .is_ok_and(|snap| snap.active_count > 0 || !snap.active.is_empty());
                if this
                    .update(cx, |v, cx| {
                        v.socket = next_status.map(|cs| cs.socket);
                        v.realm_load = realm_load;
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
                            let roster =
                                build_roster(&v.snapshot, v.realm_load.realm.as_ref(), v.demo);
                            for d in &roster.daemons {
                                let target = d.target_wake_frame();
                                let current =
                                    *v.wake_frames.entry(d.slug.clone()).or_insert(target);
                                v.wake_frames.insert(
                                    d.slug.clone(),
                                    step_wake_frame(current, target, false),
                                );
                            }
                            v.wake_frames
                                .retain(|slug, _| roster.daemons.iter().any(|d| d.slug == *slug));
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
            realm_load: RealmLoad::default(),
            connection: "Connecting to local core…".into(),
            connected: false,
            camera: Camera::default(),
            demo: false,
            reduced_motion,
            started_at: Instant::now(),
            torus_frame: 0,
            wake_frames: BTreeMap::new(),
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
        let roster = build_roster(&self.snapshot, self.realm_load.realm.as_ref(), self.demo);
        if let Some(daemon) = roster.daemons.iter().find(|d| d.key == Some(digit)) {
            self.selected = Some(HitTarget::Daemon(daemon.slug.clone()));
            self.stub = Some(PanelStub::Domain(daemon.slug.clone()));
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
            "8" => self.select_daemon_by_key(8, cx),
            "9" => self.select_daemon_by_key(9, cx),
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

    fn render_selection_card(&self, roster: &NucleusRoster, cx: &mut Context<Self>) -> Div {
        let daemons = &roster.daemons;
        let adversaries = &roster.adversaries;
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
            Some(HitTarget::Adversary(idx)) => {
                if let Some(a) = adversaries.get(*idx) {
                    let mut el = card(RUBRIC).child(div().text_color(rgb(INK)).child(format!(
                        "⸸ {} · {}",
                        a.name,
                        if a.twin.is_empty() {
                            "adversary"
                        } else {
                            &a.twin
                        }
                    )));
                    if let Some((status, status_col)) = a.status_line() {
                        el = el
                            .child(div().text_color(rgb(status_col)).child(status))
                            .child(div().text_color(rgb(DIM)).child(format!(
                                "granted: {}",
                                if a.allowed.is_empty() {
                                    "nothing".to_owned()
                                } else {
                                    a.allowed.join(", ")
                                }
                            )))
                            .child(
                                div()
                                    .text_color(rgb(MUTE))
                                    .child(format!("graveyard runs: {}", a.ended_count)),
                            );
                    }
                    el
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
                    .child("Click a body or press 1–9 (daemons), 0/Space (Petitions), P/H/L/K, or B (legacy board)."),
            ),
        }
    }
}

impl Render for Nucleus {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = realm_title(self.realm_load.realm.as_ref());
        let window_title = if title == "Summonr" {
            "Summonr".to_owned()
        } else {
            format!("{title} · Summonr")
        };
        window.set_window_title(&window_title);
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
        let roster = build_roster(&self.snapshot, self.realm_load.realm.as_ref(), self.demo);
        let (hour_name, hour_color) = canonical_hour(Local::now().hour());

        let snapshot_for_paint = self.snapshot.clone();
        let roster_for_paint = roster.clone();
        let cam_for_paint = self.camera;
        let selected_for_paint = self.selected.clone();
        let reduced_for_paint = self.reduced_motion;
        let demo_for_paint = self.demo;
        let torus_frame = self.torus_frame;
        let wake_frames_for_paint = self.wake_frames.clone();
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
                        Some(HitTarget::Adversary(idx)) => {
                            v.selected = Some(HitTarget::Adversary(idx));
                            v.stub = None;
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
                            &roster_for_paint,
                            SceneFrame {
                                camera: cam_for_paint,
                                center_x: cx_pt,
                                center_y: cy_pt,
                                t,
                                reduced_motion: reduced_for_paint,
                                demo: demo_for_paint,
                                selected: selected_for_paint.as_ref(),
                                torus_frame,
                                wake_frames: &wake_frames_for_paint,
                            },
                        );
                        *hits_cell.borrow_mut() = hits;
                        paint_scene(bounds, &items, &cam_for_paint, win, cx);
                    },
                )
                .absolute()
                .size_full(),
            )
            // Header overlay (top-left): realm name + canonical hour dot + connection/realm status.
            .child(
                div()
                    .absolute()
                    .left(px(32.0))
                    .top(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(rubric_heading(title, 34.0, 52.0, APRICOT, cx))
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
                    .when_some(self.realm_load.error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(RUBRIC))
                                .child(err),
                        )
                    })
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
                        "drag turn · shift-drag/↑↓ tilt · wheel zoom · R reset · 1–9 daemon · 0/Space/P petitions · H hall · L lineage · K chain · B board · D demo",
                    )),
            );

        // Right rail: Waiting on you, Moving now, Adversaries, Selected.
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

        let first_daemon_name = roster
            .daemons
            .first()
            .map(|d| d.label.as_str())
            .unwrap_or("daemon");
        let mut feed = div().flex().flex_col().gap(px(3.0));
        if self.demo {
            feed = feed.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(APRICOT))
                    .child(format!(
                        "DEMO  {first_daemon_name}  3 invented imps at work · 1 invented petition"
                    )),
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

        let mut adversaries_body = div().flex().flex_col().gap(px(4.0));
        if roster.adversaries.is_empty() {
            if self.demo {
                adversaries_body = adversaries_body.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(RUBRIC))
                        .child(format!(
                            "DEMO · ‼ sample adversarial probe aimed at {first_daemon_name}"
                        )),
                );
            } else {
                adversaries_body = adversaries_body.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(FAINT))
                        .child("No adversaries in the realm."),
                );
            }
        } else {
            for adv in &roster.adversaries {
                let mut row = div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .text_size(px(12.0))
                    .child(div().text_color(rgb(RUBRIC)).child(format!("⸸ {}", adv.name)));
                if !adv.twin.is_empty() {
                    row = row.child(
                        div()
                            .text_color(rgb(TWIN_COLOR))
                            .child(format!("· {}", adv.twin)),
                    );
                }
                if let Some((status, status_col)) = adv.status_line() {
                    row = row.child(
                        div()
                            .text_color(rgb(status_col))
                            .child(format!("· {status}")),
                    );
                }
                adversaries_body = adversaries_body.child(row);
            }
        }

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
                    .child(rubric_heading("Adversaries", 24.0, 30.0, RUBRIC, cx))
                    .child(adversaries_body),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(rubric_heading("Selected", 24.0, 30.0, APRICOT, cx))
                    .child(self.render_selection_card(&roster, cx)),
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
    use crate::realm::{AdversaryEntry, DaemonEntry};

    fn fixture_realm(daemon_count: usize, adversary_count: usize) -> Realm {
        let names = [
            "Bram", "Cinder", "Dusk", "Flint", "Gale", "Hollow", "Moth", "Thorn", "Wisp",
            "Kestrel", "Umber", "Vesper",
        ];
        let adv_names = [
            "Wraith", "Frost", "Blight", "Rime", "Soot", "Shard", "Haze", "Gloom",
        ];
        let daemons = (0..daemon_count)
            .map(|i| {
                let name = names
                    .get(i)
                    .copied()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Daemon{i}"));
                let slug = name.to_ascii_lowercase();
                let ch = name.chars().next().unwrap_or('D');
                DaemonEntry {
                    name,
                    twin: format!("tends slot {i}"),
                    familiar: slug,
                    motif: [
                        " ╭───╮ ".to_owned(),
                        format!(" │ {ch} │ "),
                        " ╰───╯ ".to_owned(),
                    ],
                    accent: (i == 0).then_some(0xd8a478),
                }
            })
            .collect();
        let adversaries = (0..adversary_count)
            .map(|i| {
                let name = adv_names
                    .get(i)
                    .copied()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Adv{i}"));
                let familiar = (i == 0).then(|| name.to_ascii_lowercase());
                AdversaryEntry {
                    name,
                    twin: format!("prowls rim {i}"),
                    familiar,
                }
            })
            .collect();
        Realm {
            name: "Hearth".to_owned(),
            daemons,
            adversaries,
        }
    }

    #[::core::prelude::v1::test]
    fn canonical_hours_cover_the_full_day() {
        assert_eq!(canonical_hour(0), ("Matins", 0x6f6499));
        assert_eq!(canonical_hour(7), ("Prime", 0xe6d9a8));
        assert_eq!(canonical_hour(15), ("None", 0xd8a478));
        assert_eq!(canonical_hour(22), ("Compline", 0x4b4466));
    }

    #[::core::prelude::v1::test]
    fn unraised_and_revoked_familiars_cannot_be_spoofed_by_roster() {
        let realm = fixture_realm(3, 1); // Bram, Cinder, Dusk + adversary Wraith (familiar: wraith)
        let snap = NucleusSnapshot {
            familiars: vec![
                FamiliarRecord {
                    name: "bram".into(),
                    kind: "local".into(),
                    created: 10,
                    revoked: None,
                    allowed: vec!["kiln-check".into()],
                },
                FamiliarRecord {
                    name: "cinder".into(),
                    kind: "local".into(),
                    created: 20,
                    revoked: Some(99),
                    allowed: vec!["sweep".into()],
                },
                FamiliarRecord {
                    name: "scout".into(),
                    kind: "local".into(),
                    created: 30,
                    revoked: Some(105),
                    allowed: vec![],
                },
            ],
            petitions: vec![NucleusPetition {
                id: "p-1".into(),
                summon: "s-1".into(),
                step: "save".into(),
                operation: "file.write_text".into(),
                target: "notes.md".into(),
                familiar: Some("familiar:bram".into()),
                created: 100,
            }],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);
        assert_eq!(roster.daemons.len(), 4); // 3 roster + 1 extra ("scout")

        // Raised familiar with pending petition
        let bram = roster.daemons.iter().find(|d| d.slug == "bram").unwrap();
        assert!(bram.raised && !bram.revoked);
        assert_eq!(bram.status_line().1, APRICOT);

        // Revoked familiar in roster still shows revoked, never live
        let cinder = roster.daemons.iter().find(|d| d.slug == "cinder").unwrap();
        assert!(cinder.raised && cinder.revoked);
        assert!(cinder.status_line().0.starts_with("revoked"));
        assert_eq!(cinder.status_line().1, RUBRIC);

        // Unregistered familiar in roster shows "not yet raised"
        let dusk = roster.daemons.iter().find(|d| d.slug == "dusk").unwrap();
        assert!(!dusk.raised);
        assert_eq!(dusk.status_line(), ("not yet raised".to_owned(), MUTE));

        // Registered familiar missing from roster appears plainly after roster
        let scout = &roster.daemons[3];
        assert_eq!(scout.slug, "scout");
        assert!(scout.raised && scout.revoked);

        // Unregistered adversary familiar also shows "not yet raised"
        assert_eq!(roster.adversaries.len(), 1);
        assert!(!roster.adversaries[0].raised);
        assert_eq!(
            roster.adversaries[0].status_line(),
            Some(("not yet raised".to_owned(), MUTE))
        );
    }

    #[::core::prelude::v1::test]
    fn no_realm_file_draws_all_familiars_plainly_in_creation_order() {
        let snap = NucleusSnapshot {
            familiars: vec![
                FamiliarRecord {
                    name: "late".into(),
                    kind: "local".into(),
                    created: 300,
                    revoked: None,
                    allowed: vec![],
                },
                FamiliarRecord {
                    name: "first".into(),
                    kind: "local".into(),
                    created: 100,
                    revoked: None,
                    allowed: vec![],
                },
                FamiliarRecord {
                    name: "middle".into(),
                    kind: "local".into(),
                    created: 200,
                    revoked: None,
                    allowed: vec![],
                },
            ],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, None, false);
        let slugs: Vec<&str> = roster.daemons.iter().map(|d| d.slug.as_str()).collect();
        assert_eq!(slugs, ["first", "middle", "late"]);
        assert!(roster.adversaries.is_empty());
        assert_eq!(roster.daemons[0].key, Some(1));
        assert_eq!(roster.daemons[1].key, Some(2));
        assert_eq!(roster.daemons[2].key, Some(3));
    }

    #[::core::prelude::v1::test]
    fn layout_for_zero_to_twenty_four_daemons_has_no_overlapping_plates() {
        let cam = Camera::default();
        let center_x = 440.0;
        let center_y = 450.0;
        let sample_times = [0.0_f32, 3.0, 10.0, 30.0, 90.0, 150.0];
        for count in 0..=24 {
            let realm = fixture_realm(count, 0);
            // Interleave raised, unraised, and revoked daemons on the same rings
            // so a regression that freezes unraised/revoked daemons collides over time.
            let snap = NucleusSnapshot {
                familiars: realm
                    .daemons
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 3 != 1)
                    .map(|(i, d)| FamiliarRecord {
                        name: d.familiar.clone(),
                        kind: "local".into(),
                        created: i as i64,
                        revoked: (i % 3 == 2).then_some(50),
                        allowed: vec![],
                    })
                    .collect(),
                ..NucleusSnapshot::default()
            };
            let roster = build_roster(&snap, Some(&realm), false);
            assert_eq!(roster.daemons.len(), count);
            for reduced in [true, false] {
                let times: &[f32] = if reduced { &[0.0] } else { &sample_times };
                for &t in times {
                    let rects: Vec<(f32, f32, f32, f32)> = roster
                        .daemons
                        .iter()
                        .map(|d| {
                            let q = cam.project(d.position(t, reduced), center_x, center_y);
                            let cell_fs = (12.0 * q.scale).clamp(8.0, 17.0);
                            let line_h = cell_fs * 1.18;
                            let plate_w = cell_fs * 8.6;
                            let plate_h = line_h * 5.2;
                            (
                                q.x - plate_w * 0.5,
                                q.y - plate_h * 0.5,
                                q.x + plate_w * 0.5,
                                q.y + plate_h * 0.5,
                            )
                        })
                        .collect();
                    for i in 0..rects.len() {
                        for j in (i + 1)..rects.len() {
                            let a = rects[i];
                            let b = rects[j];
                            let overlap_x = a.0 < b.2 && a.2 > b.0;
                            let overlap_y = a.1 < b.3 && a.3 > b.1;
                            assert!(
                                !(overlap_x && overlap_y),
                                "count={count} t={t} reduced={reduced}: daemon {i} {a:?} overlaps daemon {j} {b:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn all_eight_adversaries_stay_inside_default_view() {
        let cam = Camera::default();
        let center_x = 720.0;
        let center_y = 450.0;
        let count = 8;
        for step in 0..36 {
            let t = step as f32 * 3.0;
            for i in 0..count {
                let pos = adversary_pos(i, count, t, false);
                let q = cam.project(pos, center_x, center_y);
                assert!(
                    (0.0..=1440.0).contains(&q.x) && (0.0..=900.0).contains(&q.y),
                    "adversary {i} left default 1440x900 view at t={t}: ({}, {})",
                    q.x,
                    q.y
                );
            }
        }
    }

    fn relative_luminance(hex: u32) -> f64 {
        let lin = |c: u32| -> f64 {
            let s = (c & 0xff) as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(hex >> 16) + 0.7152 * lin(hex >> 8) + 0.0722 * lin(hex)
    }

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[::core::prelude::v1::test]
    fn status_line_colours_are_distinct_from_twin_colour() {
        let base = DaemonNode {
            key: Some(1),
            slug: "bram".into(),
            label: "Bram".into(),
            role: "at rest".into(),
            motif: initial_motif("bram"),
            accent: None,
            raised: false,
            revoked: false,
            allowed: vec![],
            active_runs: vec![],
            ended_count: 0,
            pending_petitions: 0,
            possession: None,
            orbit: Orbit::ellipse(440.0, 387.2, 0.28, 0.0),
            phase: 0.25,
        };
        let states = [
            base.clone(),
            DaemonNode { raised: true, ..base.clone() },
            DaemonNode { raised: true, revoked: true, ..base.clone() },
            DaemonNode { raised: true, pending_petitions: 2, ..base.clone() },
            DaemonNode {
                raised: true,
                active_runs: vec![NucleusRun::default()],
                ..base.clone()
            },
            DaemonNode {
                raised: true,
                possession: Some(DaemonPossession {
                    program: "agy".into(),
                    started_ms: 1_700_000_000_000,
                }),
                ..base.clone()
            },
        ];
        for node in &states {
            let (text, col) = node.status_line();
            let cr_paper = contrast_ratio(col, PAPER);
            let cr_twin = contrast_ratio(col, TWIN_COLOR);
            assert!(
                cr_paper >= 4.5,
                "daemon status `{text}` ({col:#08x}) contrast vs PAPER must be >= 4.5 (got {cr_paper:.2})"
            );
            assert!(
                cr_twin >= 2.5,
                "daemon status `{text}` ({col:#08x}) contrast vs TWIN_COLOR must be >= 2.5 (got {cr_twin:.2})"
            );
        }

        let adv_base = AdversaryNode {
            index: 0,
            count: 1,
            name: "Wraith".into(),
            twin: "at rest".into(),
            familiar: Some("wraith".into()),
            raised: false,
            revoked: false,
            allowed: vec![],
            active_runs: vec![],
            ended_count: 0,
            pending_petitions: 0,
        };
        let adv_states = [
            adv_base.clone(),
            AdversaryNode { raised: true, ..adv_base.clone() },
            AdversaryNode { raised: true, revoked: true, ..adv_base.clone() },
            AdversaryNode { raised: true, pending_petitions: 1, ..adv_base.clone() },
            AdversaryNode {
                raised: true,
                active_runs: vec![NucleusRun::default()],
                ..adv_base
            },
        ];
        for adv in &adv_states {
            let (text, col) = adv.status_line().unwrap();
            let cr_paper = contrast_ratio(col, PAPER);
            let cr_twin = contrast_ratio(col, TWIN_COLOR);
            assert!(
                cr_paper >= 4.5,
                "adversary status `{text}` ({col:#08x}) contrast vs PAPER must be >= 4.5 (got {cr_paper:.2})"
            );
            assert!(
                cr_twin >= 2.5,
                "adversary status `{text}` ({col:#08x}) contrast vs TWIN_COLOR must be >= 2.5 (got {cr_twin:.2})"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn fallback_title_is_summonr_when_realm_has_no_name() {
        assert_eq!(realm_title(None), "Summonr");
        let unnamed = Realm {
            name: String::new(),
            daemons: vec![],
            adversaries: vec![],
        };
        assert_eq!(realm_title(Some(&unnamed)), "Summonr");
        let named = fixture_realm(1, 0);
        assert_eq!(realm_title(Some(&named)), "Hearth");
    }

    #[::core::prelude::v1::test]
    fn multiple_adversaries_never_coincide_and_freeze_under_reduced_motion() {
        let count = 6;
        for step in 0..20 {
            let t = step as f32 * 5.0;
            let positions: Vec<Vec3> = (0..count)
                .map(|i| adversary_pos(i, count, t, false))
                .collect();
            for i in 0..count {
                for j in (i + 1)..count {
                    let dx = positions[i].x - positions[j].x;
                    let dy = positions[i].y - positions[j].y;
                    let dz = positions[i].z - positions[j].z;
                    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                    assert!(
                        dist > 100.0,
                        "adversaries {i} and {j} too close ({dist}) at t={t}"
                    );
                }
            }
        }
        assert_eq!(adversary_pos(0, 3, 0.0, true), adversary_pos(0, 3, 100.0, true));
        assert_eq!(adversary_pos(2, 3, 0.0, true), adversary_pos(2, 3, 100.0, true));
    }

    #[::core::prelude::v1::test]
    fn demo_mode_attaches_to_first_roster_daemon() {
        let realm = fixture_realm(2, 0);
        let roster = build_roster(&NucleusSnapshot::default(), Some(&realm), true);
        assert_eq!(roster.daemons[0].slug, "bram");
        assert!(
            !roster.daemons[0].raised,
            "demo mode must not mark an unraised familiar as raised"
        );
        assert_eq!(roster.daemons[0].pending_petitions, 1);
        assert_eq!(roster.daemons[0].active_runs.len(), 3);
        assert!(roster.daemons[0].active_runs[0].ritual.starts_with("DEMO"));
        assert!(!roster.daemons[1].raised);
    }

    #[::core::prelude::v1::test]
    fn core_always_draws_before_every_daemon_label_at_every_camera_angle() {
        let snap = NucleusSnapshot::default();
        let realm = fixture_realm(7, 2);
        let roster = build_roster(&snap, Some(&realm), false);
        for yaw_step in 0..8 {
            for pitch_step in 0..4 {
                let cam = Camera {
                    yaw: yaw_step as f32 * 0.8,
                    pitch: -0.2 + pitch_step as f32 * 0.45,
                    ..Camera::default()
                };
                let (items, _) = build_scene_items(
                    &snap,
                    &roster,
                    SceneFrame {
                        camera: cam,
                        center_x: 640.0,
                        center_y: 420.0,
                        t: 12.0,
                        reduced_motion: false,
                        demo: false,
                        selected: None,
                        torus_frame: 0,
                        wake_frames: &BTreeMap::new(),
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
        let realm = fixture_realm(5, 0);
        for d in &realm.daemons {
            let refs = [d.motif[0].as_str(), d.motif[1].as_str(), d.motif[2].as_str()];
            let lines = seal_lines(refs);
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
        let plain = initial_motif("bram");
        let lines = seal_lines([plain[0].as_str(), plain[1].as_str(), plain[2].as_str()]);
        assert_eq!(lines.len(), 5);
        for line in lines {
            assert_eq!(line.chars().count(), 13);
        }
    }

    #[::core::prelude::v1::test]
    fn reduced_motion_freezes_positions_and_holds_lit_petition_at_midpoint() {
        let realm = fixture_realm(2, 2);
        let snap = NucleusSnapshot {
            petitions: vec![NucleusPetition {
                id: "p-1".into(),
                summon: "s-1".into(),
                step: "save".into(),
                operation: "file.write_text".into(),
                target: "a.md".into(),
                familiar: Some("familiar:bram".into()),
                created: 10,
            }],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);
        assert_eq!(
            roster.daemons[0].position(0.0, true),
            roster.daemons[0].position(100.0, true)
        );
        assert_eq!(
            roster.adversaries[0].position(0.0, true),
            roster.adversaries[0].position(100.0, true)
        );
        let (items, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: Camera::default(),
                center_x: 500.0,
                center_y: 400.0,
                t: 7.5,
                reduced_motion: true,
                demo: false,
                selected: None,
                torus_frame: 0,
                wake_frames: &BTreeMap::new(),
            },
        );
        let lit_spoke = items.iter().find_map(|it| match it.kind {
            SceneKind::Spoke {
                lit: true, travel, ..
            } => Some(travel),
            _ => None,
        });
        assert_eq!(lit_spoke, Some(0.5));
    }

    #[::core::prelude::v1::test]
    fn headless_nucleus_mounts_and_selects_keys_one_through_nine() {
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
                    v.realm_load = RealmLoad {
                        realm: Some(fixture_realm(10, 1)),
                        error: None,
                    };
                    v.camera.turn(0.5);
                    assert_ne!(v.camera.yaw, camera::DEFAULT_YAW);
                    v.camera.reset();
                    assert_eq!(v.camera, Camera::default());

                    v.select_daemon_by_key(1, cx);
                    assert_eq!(v.selected, Some(HitTarget::Daemon("bram".into())));
                    assert_eq!(v.stub, Some(PanelStub::Domain("bram".into())));

                    v.select_daemon_by_key(9, cx);
                    assert_eq!(v.selected, Some(HitTarget::Daemon("wisp".into())));
                    assert_eq!(v.stub, Some(PanelStub::Domain("wisp".into())));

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

    #[::core::prelude::v1::test]
    fn possessed_daemon_status_line_and_precedence() {
        let realm = fixture_realm(2, 0);
        let snap = NucleusSnapshot {
            familiars: vec![
                FamiliarRecord {
                    name: "bram".into(),
                    kind: "local".into(),
                    created: 10,
                    revoked: None,
                    allowed: vec![],
                },
                FamiliarRecord {
                    name: "cinder".into(),
                    kind: "local".into(),
                    created: 20,
                    revoked: None,
                    allowed: vec![],
                },
            ],
            active: vec![NucleusRun {
                id: "s-run".into(),
                ritual: "hunt".into(),
                familiar: Some("familiar:cinder".into()),
                ..NucleusRun::default()
            }],
            possessions: vec![
                client::NucleusPossession {
                    familiar: "bram".into(),
                    program: "agy".into(),
                    started_ms: 1_700_000_000_000,
                },
                client::NucleusPossession {
                    familiar: "cinder".into(),
                    program: "claude".into(),
                    started_ms: 1_700_000_000_100,
                },
            ],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);
        let bram = roster.daemons.iter().find(|d| d.slug == "bram").unwrap();
        let cinder = roster.daemons.iter().find(|d| d.slug == "cinder").unwrap();

        // Live possession with no active runs -> "◐ possessed · agy".
        assert_eq!(bram.status_line(), ("◐ possessed · agy".to_owned(), DIM));
        assert_eq!(bram.target_wake_frame(), WAKE_POSSESSED);

        // At work wins over possessed when both are true.
        assert_eq!(cinder.status_line(), ("● 1 at work".to_owned(), VIOLET));
        assert_eq!(cinder.target_wake_frame(), WAKE_AT_WORK);

        // Seal light is strictly ordered: asleep < possessed < at work.
        let asleep_light = board_art::awakening(WAKE_ASLEEP).0;
        let possessed_light = board_art::awakening(WAKE_POSSESSED).0;
        let at_work_light = board_art::awakening(WAKE_AT_WORK).0;
        assert!(asleep_light < possessed_light);
        assert!(possessed_light < at_work_light);
    }

    #[::core::prelude::v1::test]
    fn ended_or_unknown_possession_changes_nothing_and_returns_to_asleep() {
        let realm = fixture_realm(1, 0);
        let poll_with = |possessions_json: serde_json::Value| -> DaemonNode {
            let snap = client::nucleus_with(|method, _| match method {
                "ping" => Ok(serde_json::json!({"active": 0, "ended": 0, "petitions": 0})),
                "familiar_list" => Ok(serde_json::json!([
                    {"name": "bram", "kind": "local", "created": 10, "revoked": null, "allowed": []}
                ])),
                "chain_head" => Ok(serde_json::json!({"seq": 0, "count": 0, "hash": ""})),
                "possession_list" => Ok(possessions_json.clone()),
                _ => Ok(serde_json::json!([])),
            })
            .unwrap();
            let roster = build_roster(&snap, Some(&realm), false);
            roster
                .daemons
                .into_iter()
                .find(|d| d.slug == "bram")
                .unwrap()
        };

        // Live possession with full path + flags: only basename reaches the node.
        let live = poll_with(serde_json::json!([
            {
                "id": "po-1",
                "familiar": "bram",
                "argv": ["/usr/bin/agy --continue"],
                "pid": 9999,
                "started_ms": 1_700_000_000_000i64,
                "ended_ms": null
            },
            {
                "id": "po-unknown",
                "familiar": "nonexistent-familiar",
                "argv": ["/usr/bin/claude", "-c"],
                "pid": 8888,
                "started_ms": 1_700_000_000_050i64,
                "ended_ms": null
            }
        ]));
        assert_eq!(
            live.possession,
            Some(DaemonPossession {
                program: "agy".into(),
                started_ms: 1_700_000_000_000,
            })
        );
        assert_eq!(live.status_line(), ("◐ possessed · agy".to_owned(), DIM));

        // Next poll: possession ended -> daemon returns to asleep with no stale state.
        let ended = poll_with(serde_json::json!([
            {
                "id": "po-1",
                "familiar": "bram",
                "argv": ["/usr/bin/agy", "--continue"],
                "pid": 9999,
                "started_ms": 1_700_000_000_000i64,
                "ended_ms": 1_700_000_005_000i64
            },
            {
                "id": "po-unknown",
                "familiar": "nonexistent-familiar",
                "argv": ["/usr/bin/claude", "-c"],
                "pid": 8888,
                "started_ms": 1_700_000_000_050i64,
                "ended_ms": null
            }
        ]));
        assert_eq!(ended.possession, None);
        assert_eq!(ended.status_line(), ("at rest".to_owned(), INK));
        assert_eq!(ended.target_wake_frame(), WAKE_ASLEEP);

        // Reduced motion jumps straight to target wake frame; normal motion steps one frame.
        assert_eq!(step_wake_frame(WAKE_ASLEEP, WAKE_POSSESSED, true), WAKE_POSSESSED);
        assert_eq!(
            step_wake_frame(WAKE_ASLEEP, WAKE_POSSESSED, false),
            WAKE_ASLEEP + 1
        );
        assert_eq!(
            step_wake_frame(WAKE_POSSESSED, WAKE_ASLEEP, false),
            WAKE_POSSESSED - 1
        );
    }
}
