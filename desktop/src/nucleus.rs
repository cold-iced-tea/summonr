//! Home: the 3D nucleus view (turn 3 fidelity).
//!
//! Renders a bounded, tilted floor disc seen at an angle: the Magus'
//! character-cell torus (`board_art::core`) rises from the centre, realm-named
//! daemons sit at fixed seats evenly spaced on one ring with their 13×5
//! character-cell seals, live runs (imps) orbit close around their daemon's
//! seal, pending petitions light the daemon's spoke with an inward-travelling
//! hollow diamond, the outer rim carries the chain as inscribed text, and ended
//! summons drift down into the graveyard bowl below the floor.

use super::{
    Console, RunWindow, board_art,
    camera::{self, Camera, Projected, Vec3},
    client::{self, CoreStatus, FamiliarRecord, NucleusPetition, NucleusRun, NucleusSnapshot},
    display_font, laboratory, options, orrery, outcome_ink,
    realm::{AdversaryEntry, Realm, RealmLoad, RealmWatcher},
    review, sanitize, tools,
};
use chrono::{Local, TimeZone, Timelike};
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    f32::consts::{FRAC_PI_2, TAU},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

// Design tokens from the Pandæmonium style guide.
pub const PAPER: u32 = 0x090b09;
pub const FLOOR_FILL: u32 = 0x0c100b;
pub const SHADOW_FILL: u32 = 0x050605;
pub const PANEL_2: u32 = 0x0f130e;
pub const PANEL_HOVER: u32 = 0x161c13;
pub const ROW_LINE: u32 = 0x242e1d;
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

// Bounded tilted floor geometry (world units).
pub const FLOOR_RADIUS: f32 = 500.0;
pub const CHAIN_RING_RADIUS: f32 = 456.0;
pub const ADVERSARY_RING_RADIUS: f32 = 486.0;
pub const ADVERSARY_CHAIN_GAP_RAD: f32 = 0.24;
pub const DAEMON_RING_RADIUS: f32 = 312.0;
/// Slow revolution of the seat ring around the Magus (~1 revolution every 3.5 minutes).
pub const SEAT_REVOLUTION_SPEED: f32 = TAU / 210.0;
/// Steady 3D spin of each hexagonal prism medallion around its vertical axis.
pub const MEDALLION_SPIN_SPEED: f32 = 0.45;
pub const MAGUS_INNER_RADIUS: f32 = 132.0;
pub const MAGUS_OUTER_RADIUS: f32 = 138.0;
pub const DAEMON_HEIGHT: f32 = 115.0;
pub const MAGUS_HEIGHT: f32 = 40.0;
pub const LEGION_RADIUS: f32 = 76.0;
pub const SEAL_LABEL_GAP: f32 = 8.0;

// Deep graveyard field far below the floor (>= 3x floor radius deep, wider than floor).
pub const GRAVEYARD_DEPTH: f32 = -1850.0;
pub const GRAVEYARD_FIELD_RADIUS: f32 = 680.0;
pub const GRAVEYARD_CAP: usize = 96;
pub const GRAVE_MARKS: &[char] = &['|', '+', '†', '┼'];
pub const GRAVE_WHITE: u32 = 0xe8eed8;

// Character-cell Magus torus & 3D hexagonal medallion ramp and fixed screen grids.
pub const TORUS_RAMP: &[char] = &[' ', '.', ':', '-', '=', '+', '*', '#', '%', '@'];
pub const TORUS_GRID_COLS: usize = 35;
pub const TORUS_GRID_ROWS: usize = 17;
pub const SEAL_GRID_COLS: usize = 19;
pub const SEAL_GRID_ROWS: usize = 11;
pub const MONO_ADVANCE: f32 = 0.62;

pub fn realm_title(realm: Option<&Realm>) -> &str {
    realm
        .filter(|r| !r.name.is_empty())
        .map(|r| r.name.as_str())
        .unwrap_or("Summonr")
}

/// Depth layer offsets guaranteeing that the deep graveyard field sits behind
/// the floor, and floor + spokes sit behind 3D bodies (which sort by real depth).
pub const LAYER_GRAVEYARD: f32 = 200_000.0;
pub const LAYER_FLOOR: f32 = 120_000.0;
pub const LAYER_SPOKES: f32 = 50_000.0;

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

fn strip_familiar_prefix(raw: Option<&str>) -> Option<&str> {
    raw.map(|s| s.strip_prefix("familiar:").unwrap_or(s))
}

/// Axis-aligned screen rectangle used for collision-free plate and label layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl ScreenRect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn intersects(&self, other: &Self) -> bool {
        self.x0 < other.x1 && self.x1 > other.x0 && self.y0 < other.y1 && self.y1 > other.y0
    }

    pub fn inside(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> bool {
        self.x0 >= min_x && self.y0 >= min_y && self.x1 <= max_x && self.y1 <= max_y
    }
}

/// World-space bounding envelope of the tilted floor, daemon plates, and
/// legions so `fitted_camera` keeps the realm on-screen at every turn, tilt,
/// and zoom while the deep graveyard field stretches into the dark below.
pub fn scene_envelope() -> Vec<Vec3> {
    let mut pts = Vec::with_capacity(36);
    for k in 0..24 {
        let a = k as f32 / 24.0 * TAU;
        pts.push(Vec3::new(FLOOR_RADIUS * a.cos(), 0.0, FLOOR_RADIUS * a.sin()));
    }
    let upper_r = DAEMON_RING_RADIUS + LEGION_RADIUS;
    for k in 0..12 {
        let a = k as f32 / 12.0 * TAU;
        pts.push(Vec3::new(
            upper_r * a.cos(),
            DAEMON_HEIGHT + 70.0,
            upper_r * a.sin(),
        ));
    }
    pts
}

/// Deterministic grave-mark glyph (`|`, `+`, `†`, `┼`) for an ended summon.
pub fn grave_mark_glyph(id: &str) -> char {
    let mut h: u32 = 2166136261;
    for b in id.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    GRAVE_MARKS[(h as usize) % GRAVE_MARKS.len()]
}

/// Shortest angular distance between two angles in radians (in `[0, PI]`).
pub fn angular_distance(a: f32, b: f32) -> f32 {
    let mut d = (a - b).rem_euclid(TAU);
    if d > std::f32::consts::PI {
        d = TAU - d;
    }
    d
}

/// Whether a chain inscription character at `char_angle` falls inside the
/// clear gap reserved around any adversary standing outside the rim text.
pub fn chain_char_hidden_by_adversary(char_angle: f32, adversary_angles: &[f32]) -> bool {
    adversary_angles
        .iter()
        .any(|&adv_a| angular_distance(char_angle, adv_a) < ADVERSARY_CHAIN_GAP_RAD)
}

/// Shorten a descriptor or status line to fit within `max_chars` characters,
/// appending an ellipsis when truncated so it stays inside its per-seat box.
pub fn fit_label_line(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let prefix: String = text.chars().take(max_chars - 1).collect();
    let trimmed = prefix.trim_end_matches([' ', '·', '-', ',']);
    if trimmed.is_empty() {
        format!("{prefix}…")
    } else {
        format!("{trimmed}…")
    }
}

/// World-space resting position of grave-mark `index` of `count` in the deep
/// graveyard field at `y = GRAVEYARD_DEPTH`, sparse near the edges.
pub fn graveyard_mark_pos(index: usize, count: usize) -> Vec3 {
    let a = index as f32 * 2.3999632;
    let u = (index as f32 + 0.5) / count.max(1) as f32;
    let r = 90.0 + (GRAVEYARD_FIELD_RADIUS - 90.0) * u.powf(0.72);
    Vec3::new(r * a.cos(), GRAVEYARD_DEPTH, r * a.sin())
}

/// Perspective screen size for a grave-mark given its projection scale.
/// Shrinks monotonically with depth (smaller scale => smaller mark).
pub fn graveyard_mark_size(scale: f32) -> f32 {
    (15.0 * scale).clamp(4.5, 13.0)
}

/// One cell of a fixed screen grid rendered by the shared character-cell renderer
/// (used for both the Magus torus and each daemon's hexagonal prism medallion).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharCell {
    pub glyph: char,
    pub shade: u8,
    pub is_motif: bool,
    pub violet_tint: bool,
}

impl Default for CharCell {
    fn default() -> Self {
        Self {
            glyph: ' ',
            shade: 0,
            is_motif: false,
            violet_tint: false,
        }
    }
}

/// Shared projection helper mapping a view-space 3D point onto a fixed
/// character-cell grid `(col, row)`. Used by the torus, medallion faces/rims,
/// and front-face motif.
pub fn project_cell(
    p: Vec3,
    cols: usize,
    rows: usize,
    scale_x: f32,
    scale_y: f32,
) -> Option<(usize, usize)> {
    let half_cols = (cols as f32 - 1.0) * 0.5;
    let half_rows = (rows as f32 - 1.0) * 0.5;
    let persp = 2.6 / (2.6 + p.z * 0.45);
    let col_i = (half_cols + p.x * persp * scale_x).round() as isize;
    let row_i = (half_rows - p.y * persp * scale_y).round() as isize;
    if col_i < 0 || row_i < 0 || col_i >= cols as isize || row_i >= rows as isize {
        return None;
    }
    Some((col_i as usize, row_i as usize))
}

fn normalize_vec3(v: Vec3) -> Vec3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if len < 1e-6 {
        Vec3::new(0.0, 0.0, -1.0)
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

/// Emissive / self-lit shading for the Magus torus (the Magus IS the light).
fn shade_torus_point(normal: Vec3, depth: f32) -> (char, u8) {
    let n = normalize_vec3(normal);
    let lum = (n.y * 0.60 - n.z * 0.42 + 0.38).clamp(0.0, 1.0);
    let max_ramp = (TORUS_RAMP.len() - 1) as f32;
    let ri = ((lum * max_ramp).round() as usize).clamp(1, TORUS_RAMP.len() - 1);
    let depth_fade = (0.78 - depth * 0.24).clamp(0.32, 1.0);
    let alpha = ((0.28 + lum * 0.72) * depth_fade).clamp(0.22, 1.0);
    let shade = ((alpha * 3.99).floor() as u8).min(3);
    (TORUS_RAMP[ri], shade)
}

/// Lighting and brightness-ramp mapper for 3D hexagonal seal medallions,
/// shaded by the light at the Magus centre plus generous ambient so a face
/// turned toward the viewer reads clearly and reaches the top of the ramp.
fn shade_surface_point(normal: Vec3, light_dir: Vec3, depth: f32, rim_boost: f32) -> (char, u8) {
    let n = normalize_vec3(normal);
    let l = normalize_vec3(light_dir);
    let magus_diffuse = (n.x * l.x + n.y * l.y + n.z * l.z).max(0.0);
    let face_catch = (-n.z).max(0.0);
    let ambient = 0.38_f32;
    let lum = (ambient + 0.44 * magus_diffuse + 0.28 * face_catch + rim_boost).clamp(0.0, 1.0);
    let max_ramp = (TORUS_RAMP.len() - 1) as f32;
    let ri = ((lum * max_ramp).round() as usize).clamp(1, TORUS_RAMP.len() - 1);
    let depth_fade = (0.84 - depth * 0.22).clamp(0.38, 1.0);
    let alpha = ((0.36 + lum * 0.64) * depth_fade).clamp(0.28, 1.0);
    let shade = ((alpha * 3.99).floor() as u8).min(3);
    (TORUS_RAMP[ri], shade)
}

/// Derive the medallion cell font size, line height, and drawn screen rect
/// strictly from `plate_rect`. Returns `None` below a legible minimum so the
/// caller falls back to the compact hexagonal badge.
pub fn medallion_cell_metrics(plate_rect: ScreenRect) -> Option<(f32, f32, ScreenRect)> {
    let plate_w = (plate_rect.x1 - plate_rect.x0).max(0.0);
    let plate_h = (plate_rect.y1 - plate_rect.y0).max(0.0);
    let line_h = plate_h / SEAL_GRID_ROWS as f32;
    let cell_fs = (plate_w / (SEAL_GRID_COLS as f32 * MONO_ADVANCE)).min(line_h);
    if cell_fs < 3.5 {
        return None;
    }
    let drawn_w = SEAL_GRID_COLS as f32 * cell_fs * MONO_ADVANCE;
    let drawn_h = SEAL_GRID_ROWS as f32 * line_h;
    let cx = (plate_rect.x0 + plate_rect.x1) * 0.5;
    let cy = (plate_rect.y0 + plate_rect.y1) * 0.5;
    let drawn_rect = ScreenRect::new(
        cx - drawn_w * 0.5,
        cy - drawn_h * 0.5,
        cx + drawn_w * 0.5,
        cy + drawn_h * 0.5,
    );
    Some((cell_fs, line_h, drawn_rect))
}

/// Reusable rasterization buffer shared between the Magus torus (`35×17`) and
/// daemon hexagonal medallions (`13×5`). Caches the grid dimensions and reuses
/// its depth, cell, and row-shaping buffers across frames.
#[derive(Clone, Debug)]
pub struct CharCellBuffer {
    cols: usize,
    rows: usize,
    depth: Vec<f32>,
    cells: Vec<CharCell>,
}

impl CharCellBuffer {
    pub fn new(cols: usize, rows: usize) -> Self {
        let len = cols * rows;
        Self {
            cols,
            rows,
            depth: vec![f32::INFINITY; len],
            cells: vec![CharCell::default(); len],
        }
    }

    pub fn for_torus() -> Self {
        Self::new(TORUS_GRID_COLS, TORUS_GRID_ROWS)
    }

    pub fn for_medallion() -> Self {
        Self::new(SEAL_GRID_COLS, SEAL_GRID_ROWS)
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cell(&self, col: usize, row: usize) -> CharCell {
        self.cells[row * self.cols + col]
    }

    #[cfg(test)]
    pub fn cells(&self) -> &[CharCell] {
        &self.cells
    }

    fn clear_buffers(&mut self) {
        let len = self.cols * self.rows;
        if self.depth.len() != len {
            self.depth.resize(len, f32::INFINITY);
            self.cells.resize(len, CharCell::default());
        } else {
            self.depth.fill(f32::INFINITY);
            self.cells.fill(CharCell::default());
        }
    }

    /// Pure rasterization of the Magus torus at `(spin, cam_yaw, cam_pitch)`
    /// into the cached grid buffers.
    pub fn rasterize_torus(&mut self, spin: f32, cam_yaw: f32, cam_pitch: f32) {
        self.clear_buffers();
        let major = 1.0_f32;
        let minor = 0.40_f32;
        let tilt = 0.55_f32;
        let scale_x = self.cols as f32 * 0.34;
        let scale_y = self.rows as f32 * 0.35;

        const U_STEPS: usize = 72;
        const V_STEPS: usize = 24;
        for iu in 0..U_STEPS {
            let u = iu as f32 / U_STEPS as f32 * TAU + spin;
            let (su, cu) = u.sin_cos();
            for iv in 0..V_STEPS {
                let v = iv as f32 / V_STEPS as f32 * TAU;
                let (sv, cv) = v.sin_cos();
                let ring = major + minor * cv;
                let p = Vec3::new(ring * cu, minor * sv, ring * su)
                    .rot_x(tilt)
                    .rot_y(cam_yaw)
                    .rot_x(-cam_pitch);
                let n = Vec3::new(cv * cu, sv, cv * su)
                    .rot_x(tilt)
                    .rot_y(cam_yaw)
                    .rot_x(-cam_pitch);

                let Some((col, row)) = project_cell(p, self.cols, self.rows, scale_x, scale_y)
                else {
                    continue;
                };
                let idx = row * self.cols + col;
                if p.z < self.depth[idx] {
                    self.depth[idx] = p.z;
                    let (glyph, shade) = shade_torus_point(n, p.z);
                    self.cells[idx] = CharCell {
                        glyph,
                        shade,
                        is_motif: false,
                        violet_tint: false,
                    };
                }
            }
        }
    }

    /// Pure 3D rasterization of a short hexagonal prism medallion using the
    /// exact same surface-point projection (`project_cell`) + depth-buffer +
    /// lighting-ramp pipeline as the Magus torus.
    ///
    /// Cells outside the medallion's projected 3D hexagonal outline stay empty.
    /// The `realm.yaml` motif sits on the front face at exact 1-cell spacing
    /// (`lx = (mc - 3) / scale_x`, `ly = (1 - mr) / scale_y`), drawn complete
    /// and unaltered only while `facing > 0.72` (never squeezed or interspersed
    /// with ramp glyphs).
    pub fn rasterize_medallion(
        &mut self,
        motif: [&str; 3],
        orbit_angle: f32,
        medallion_spin: f32,
        cam_yaw: f32,
        cam_pitch: f32,
    ) {
        self.clear_buffers();
        let scale_x = self.cols as f32 * 0.40;
        let scale_y = self.rows as f32 * 0.42;

        // Directional light from the Magus at the centre toward this medallion, in view space.
        let to_magus = normalize_vec3(
            Vec3::new(-orbit_angle.cos(), -0.22, -orbit_angle.sin())
                .rot_y(cam_yaw)
                .rot_x(-cam_pitch),
        );
        let rot_y = orbit_angle + medallion_spin + cam_yaw;

        // 6 hexagon vertices in the XY plane.
        let hex_r = 1.0_f32;
        let half_thick = 0.24_f32;
        let mut verts = [(0.0_f32, 0.0_f32); 6];
        for (k, v) in verts.iter_mut().enumerate() {
            let a = k as f32 * (TAU / 6.0);
            *v = (hex_r * a.cos(), hex_r * a.sin());
        }

        let mut plot_surface = |p_local: Vec3, n_local: Vec3, rim_boost: f32| {
            let p = p_local.rot_y(rot_y).rot_x(-cam_pitch);
            let n = normalize_vec3(n_local.rot_y(rot_y).rot_x(-cam_pitch));
            let Some((col, row)) = project_cell(p, self.cols, self.rows, scale_x, scale_y) else {
                return;
            };
            let idx = row * self.cols + col;
            if p.z < self.depth[idx] {
                self.depth[idx] = p.z;
                let magus_dot = (n.x * to_magus.x + n.y * to_magus.y + n.z * to_magus.z).max(0.0);
                let violet_tint = magus_dot > 0.22;
                let (glyph, shade) = shade_surface_point(n, to_magus, p.z, rim_boost);
                self.cells[idx] = CharCell {
                    glyph,
                    shade,
                    is_motif: false,
                    violet_tint,
                };
            }
        };

        // 1. Front & back hexagonal faces (sampled across the 6 radial triangles).
        for &(z_face, nz) in &[(-half_thick, -1.0_f32), (half_thick, 1.0_f32)] {
            for k in 0..6 {
                let (x0, y0) = verts[k];
                let (x1, y1) = verts[(k + 1) % 6];
                for ri in 0..=8 {
                    let rf = ri as f32 / 8.0;
                    let steps = (ri * 2).max(1);
                    for si in 0..=steps {
                        let sf = si as f32 / steps as f32;
                        let px = (x0 + (x1 - x0) * sf) * rf;
                        let py = (y0 + (y1 - y0) * sf) * rf;
                        let is_outer_rim = rf >= 0.875;
                        let bevel = if is_outer_rim { 0.42 } else { 0.0 };
                        let n_local = Vec3::new(px * bevel, py * bevel, nz);
                        let boost = if is_outer_rim { 0.18 } else { 0.0 };
                        plot_surface(Vec3::new(px, py, z_face), n_local, boost);
                    }
                }
            }
        }

        // 2. Six cylindrical prism side walls (visible thickness edge as it turns).
        for k in 0..6 {
            let (x0, y0) = verts[k];
            let (x1, y1) = verts[(k + 1) % 6];
            let mid_a = (k as f32 + 0.5) * (TAU / 6.0);
            let n_side = Vec3::new(mid_a.cos(), mid_a.sin(), 0.0);
            for ei in 0..=8 {
                let ef = ei as f32 / 8.0;
                let px = x0 + (x1 - x0) * ef;
                let py = y0 + (y1 - y0) * ef;
                for ti in 0..=6 {
                    let tf = ti as f32 / 6.0;
                    let pz = -half_thick + tf * (2.0 * half_thick);
                    plot_surface(Vec3::new(px, py, pz), n_side, 0.14);
                }
            }
        }

        // 3. Front-face motif glyphs: stepped by exactly 1 cell on the front face
        // (`lx = (mc - 3) / scale_x`, `ly = (1 - mr) / scale_y`), drawn complete
        // and unaltered ONLY while `facing > 0.72` and all 7×3 cells fit cleanly
        // without collision or clipping.
        let front_n = normalize_vec3(Vec3::new(0.0, 0.0, -1.0).rot_y(rot_y).rot_x(-cam_pitch));
        let facing = (-front_n.z).max(0.0);
        if facing > 0.72 {
            let center_p = Vec3::new(0.0, 0.0, -half_thick - 0.02)
                .rot_y(rot_y)
                .rot_x(-cam_pitch);
            if let Some((cc, cr)) = project_cell(center_p, self.cols, self.rows, scale_x, scale_y)
                && cc >= 3
                && cc + 3 < self.cols
                && cr >= 1
                && cr + 1 < self.rows
            {
                // Verify all 7×3 motif cells lie on the projected medallion face.
                let mut all_fit = true;
                'check: for mr in 0..3usize {
                    for mc in 0..7usize {
                        let col = cc - 3 + mc;
                        let row = cr - 1 + mr;
                        if !self.depth[row * self.cols + col].is_finite() {
                            all_fit = false;
                            break 'check;
                        }
                    }
                }
                if all_fit {
                    let magus_dot = (front_n.x * to_magus.x
                        + front_n.y * to_magus.y
                        + front_n.z * to_magus.z)
                        .max(0.0);
                    let lum = (0.35 + 0.65 * magus_dot) * ((facing - 0.72) / 0.28).clamp(0.35, 1.0);
                    let motif_shade = ((lum * 3.99).floor() as u8).min(3);
                    for (mr, row_str) in motif.iter().enumerate() {
                        let mut chars = row_str.chars();
                        for mc in 0..7usize {
                            let ch = chars.next().unwrap_or(' ');
                            let col = cc - 3 + mc;
                            let row = cr - 1 + mr;
                            let idx = row * self.cols + col;
                            self.cells[idx] = CharCell {
                                glyph: ch,
                                shade: motif_shade,
                                is_motif: true,
                                violet_tint: false,
                            };
                        }
                    }
                }
            }
        }
    }
}

/// Fit `camera` into a stage viewport `(width, height)` so the floor, all
/// orbits, and daemon plates stay inside the viewport while leaving a generous
/// lower drop for the deep graveyard field beneath the floating floor.
pub fn fitted_camera(camera: Camera, width: f32, height: f32) -> (Camera, f32, f32) {
    let env = scene_envelope();
    let pad_bottom = (height * 0.17).clamp(110.0, 175.0);
    camera.fitted_to_viewport(width, height, 28.0, 90.0, pad_bottom, &env)
}

/// Inscribed chain text carried on the outer rim of the floor, built strictly
/// from real core values (entry count, head, last countersigned witness).
pub fn chain_ring_text(snapshot: &NucleusSnapshot) -> String {
    let head = if snapshot.chain.hash.is_empty() {
        "empty".to_owned()
    } else {
        snapshot.chain.hash.chars().take(12).collect()
    };
    let witness_part = if snapshot.witnesses.is_empty() {
        "witness none".to_owned()
    } else {
        let parts: Vec<String> = snapshot
            .witnesses
            .iter()
            .map(|w| {
                let name = sanitize::escape_single_line(&w.name);
                if !w.valid || w.forks > 0 {
                    format!("{name} #{} !", w.seq)
                } else {
                    format!("{name} #{}", w.seq)
                }
            })
            .collect();
        format!("witness {}", parts.join(", "))
    };
    format!(
        "THE CHAIN · entry {} · head {head} · {witness_part} · ",
        snapshot.chain.count
    )
}

/// Ended summons eligible to enter the graveyard bowl. Never includes active runs.
pub fn ended_souls(snapshot: &NucleusSnapshot) -> Vec<&NucleusRun> {
    snapshot
        .ended
        .iter()
        .filter(|r| {
            (r.ended.is_some() || r.outcome.is_some())
                && !matches!(r.status.as_str(), "running" | "pending_owner" | "held")
        })
        .collect()
}

/// Whether a pending petition lights the spoke for daemon `slug`.
///
/// The core only puts hold reasons (`"floor"`, `"step"`, `"pact_caller"`) in
/// `held_by`, never a daemon name; spokes are lit from the petition's real
/// `familiar`. Any unknown value in `held_by` lights nothing.
pub fn petition_matches_daemon(p: &NucleusPetition, slug: &str) -> bool {
    let valid_held_by = p
        .held_by
        .iter()
        .all(|h| matches!(h.as_str(), "floor" | "step" | "pact_caller"));
    if !valid_held_by {
        return false;
    }
    strip_familiar_prefix(p.familiar.as_deref())
        .is_some_and(|n| n.eq_ignore_ascii_case(slug))
}

/// Fixed seat angle on the single daemon ring around the Magus.
pub fn daemon_seat_angle(index: usize, count: usize) -> f32 {
    -FRAC_PI_2 + (index as f32) * (TAU / count.max(1) as f32)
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
    pub pending_petition_ids: Vec<String>,
    pub possession: Option<DaemonPossession>,
    pub seat_angle: f32,
}

impl DaemonNode {
    pub fn angle_at(&self, t: f32, reduced_motion: bool) -> f32 {
        if reduced_motion {
            self.seat_angle
        } else {
            self.seat_angle + t * SEAT_REVOLUTION_SPEED
        }
    }

    #[cfg(test)]
    pub fn floor_pos(&self) -> Vec3 {
        Vec3::new(
            DAEMON_RING_RADIUS * self.seat_angle.cos(),
            0.0,
            DAEMON_RING_RADIUS * self.seat_angle.sin(),
        )
    }

    pub fn position(&self, t: f32, reduced_motion: bool) -> Vec3 {
        let a = self.angle_at(t, reduced_motion);
        Vec3::new(
            DAEMON_RING_RADIUS * a.cos(),
            DAEMON_HEIGHT,
            DAEMON_RING_RADIUS * a.sin(),
        )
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
            if let Some(first_id) = self.pending_petition_ids.first() {
                if self.pending_petitions == 1 {
                    return (format!("◇ {first_id}"), APRICOT);
                }
                return (
                    format!("◇ {first_id} +{}", self.pending_petitions - 1),
                    APRICOT,
                );
            }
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
pub struct UnseatedFamiliar {
    pub slug: String,
    pub label: String,
    pub revoked: bool,
    pub in_realm: bool,
    pub allowed: Vec<String>,
    pub active_count: usize,
    pub ended_count: usize,
    pub pending_petitions: usize,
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
    pub unseated: Vec<UnseatedFamiliar>,
    pub adversaries: Vec<AdversaryNode>,
}

fn collect_familiar_activity(
    snapshot: &NucleusSnapshot,
    slug: &str,
) -> (Vec<NucleusRun>, usize, Vec<String>) {
    let active_runs: Vec<NucleusRun> = snapshot
        .active
        .iter()
        .filter(|r| {
            strip_familiar_prefix(r.familiar.as_deref())
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .cloned()
        .collect();
    let ended_count = ended_souls(snapshot)
        .into_iter()
        .filter(|r| {
            strip_familiar_prefix(r.familiar.as_deref())
                .is_some_and(|n| n.eq_ignore_ascii_case(slug))
        })
        .count();
    let pending_petition_ids: Vec<String> = snapshot
        .petitions
        .iter()
        .filter(|p| petition_matches_daemon(p, slug))
        .map(|p| p.id.clone())
        .collect();
    (active_runs, ended_count, pending_petition_ids)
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
        let (active_runs, ended_count, pending_ids) = collect_familiar_activity(snapshot, slug);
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
            pending_petitions: pending_ids.len(),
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

/// Build the seated daemon ring, unseated/revoked familiar list, and adversary
/// list from a real snapshot and optional realm roster.
///
/// Only non-revoked daemons named in `realm.yaml` receive fixed seats on the
/// ring. Familiars not named in the realm file and revoked familiars are never
/// seated; they appear in `unseated` for listing in the side panel or Selected.
pub fn build_roster(
    snapshot: &NucleusSnapshot,
    realm: Option<&Realm>,
    demo: bool,
) -> NucleusRoster {
    let mut daemons = Vec::new();
    let mut unseated = Vec::new();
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
            let (active_runs, ended_count, pending_petition_ids) =
                collect_familiar_activity(snapshot, &entry.familiar);
            let revoked = fam.is_some_and(|f| f.revoked.is_some());
            if revoked {
                unseated.push(UnseatedFamiliar {
                    slug: entry.familiar.clone(),
                    label: entry.name.clone(),
                    revoked: true,
                    in_realm: true,
                    allowed: fam.map(|f| f.allowed.clone()).unwrap_or_default(),
                    active_count: active_runs.len(),
                    ended_count,
                    pending_petitions: pending_petition_ids.len(),
                });
                continue;
            }
            let possession = collect_familiar_possession(snapshot, &entry.familiar);
            daemons.push(DaemonNode {
                key: None,
                slug: entry.familiar.clone(),
                label: entry.name.clone(),
                role: entry.twin.clone(),
                motif: entry.motif.clone(),
                accent: entry.accent,
                raised: fam.is_some(),
                revoked: false,
                allowed: fam.map(|f| f.allowed.clone()).unwrap_or_default(),
                active_runs,
                ended_count,
                pending_petitions: pending_petition_ids.len(),
                pending_petition_ids,
                possession,
                seat_angle: 0.0,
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
            let (active_runs, ended_count, pending_petition_ids) =
                collect_familiar_activity(snapshot, &fam.name);
            unseated.push(UnseatedFamiliar {
                slug: fam.name.clone(),
                label: sanitize::escape_single_line(&fam.name),
                revoked: fam.revoked.is_some(),
                in_realm: false,
                allowed: fam.allowed.clone(),
                active_count: active_runs.len(),
                ended_count,
                pending_petitions: pending_petition_ids.len(),
            });
        }
    } else {
        let mut fams: Vec<&FamiliarRecord> = snapshot.familiars.iter().collect();
        fams.sort_by_key(|f| f.created);
        for fam in fams {
            let (active_runs, ended_count, pending_petition_ids) =
                collect_familiar_activity(snapshot, &fam.name);
            unseated.push(UnseatedFamiliar {
                slug: fam.name.clone(),
                label: sanitize::escape_single_line(&fam.name),
                revoked: fam.revoked.is_some(),
                in_realm: false,
                allowed: fam.allowed.clone(),
                active_count: active_runs.len(),
                ended_count,
                pending_petitions: pending_petition_ids.len(),
            });
        }
    }

    let total = daemons.len();
    for (idx, node) in daemons.iter_mut().enumerate() {
        node.key = (idx < 9).then_some((idx + 1) as u8);
        node.seat_angle = daemon_seat_angle(idx, total);
    }

    if demo && let Some(first) = daemons.first_mut() {
        first.pending_petitions = first.pending_petitions.max(1);
        if first.pending_petition_ids.is_empty() {
            first.pending_petition_ids.push("p-demo".into());
        }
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
        unseated,
        adversaries,
    }
}

/// Outer prowl path for adversary `index` of `count` (~3.6 deg/s) outside the
/// chain inscription radius (`CHAIN_RING_RADIUS = 456`) and inside `FLOOR_RADIUS = 500`.
pub fn adversary_pos(index: usize, count: usize, t: f32, reduced_motion: bool) -> Vec3 {
    let base_angle = -FRAC_PI_2 + 0.7 + (index as f32) * (TAU / count.max(1) as f32);
    let angle = if reduced_motion {
        base_angle
    } else {
        base_angle + t * (3.6_f32.to_radians())
    };
    let phase_off = index as f32 * 1.3;
    let r = (ADVERSARY_RING_RADIUS + 4.0 * (angle * 3.0 + phase_off).sin())
        .clamp(CHAIN_RING_RADIUS + 20.0, FLOOR_RADIUS - 8.0);
    let y = 18.0 + 6.0 * (angle * 2.0 + 0.6 + phase_off).sin();
    Vec3::new(r * angle.cos(), y, r * angle.sin())
}

#[derive(Clone, Debug, PartialEq)]
pub enum HitTarget {
    Nucleus,
    Daemon(String),
    Adversary(usize),
    Ember(String),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelMode {
    Full,
    NameOnly,
    Hidden,
}

#[derive(Clone, Copy, Debug)]
struct LabelTrack {
    mode: LabelMode,
    clear_frames: u8,
}

/// Per-daemon label state tracker adding upgrade hysteresis so revolving labels
/// prefer compact `NameOnly` over `Hidden` and never flicker at boundaries.
#[derive(Clone, Debug, Default)]
pub struct LabelHysteresis {
    tracks: HashMap<String, LabelTrack>,
}

impl LabelHysteresis {
    fn decide(&mut self, slug: &str, can_full: bool, can_name: bool) -> LabelMode {
        let candidate = if can_full {
            LabelMode::Full
        } else if can_name {
            LabelMode::NameOnly
        } else {
            LabelMode::Hidden
        };
        let entry = self.tracks.entry(slug.to_owned()).or_insert(LabelTrack {
            mode: candidate,
            clear_frames: 0,
        });
        let rank = |m: LabelMode| match m {
            LabelMode::Hidden => 0u8,
            LabelMode::NameOnly => 1u8,
            LabelMode::Full => 2u8,
        };
        if rank(candidate) < rank(entry.mode) {
            // Immediate downgrade on collision so labels never overlap.
            entry.mode = candidate;
            entry.clear_frames = 0;
        } else if rank(candidate) > rank(entry.mode) {
            // Require several consecutive clear frames before upgrading to prevent flicker.
            let needed = if entry.mode == LabelMode::Hidden { 4 } else { 10 };
            entry.clear_frames = entry.clear_frames.saturating_add(1);
            if entry.clear_frames >= needed {
                entry.mode = candidate;
                entry.clear_frames = 0;
            }
        } else {
            entry.clear_frames = 0;
        }
        entry.mode
    }
}

/// Small cache of shaped monospace glyphs keyed by `(size_tenths, glyph, color_rgba)`
/// so character-cell grids paint on a fixed advance with minimal per-frame shaping.
#[derive(Default)]
pub struct ShapedGlyphCache {
    entries: HashMap<(u16, char, u32), ShapedLine>,
}

impl ShapedGlyphCache {
    fn get_or_shape(
        &mut self,
        ch: char,
        cell_size: f32,
        mono: &SharedString,
        color: Hsla,
        win: &mut Window,
    ) -> &ShapedLine {
        if self.entries.len() > 2048 {
            self.entries.clear();
        }
        // Quantize size to 0.5 px and alpha to 16 steps so revolving bodies hit the cache.
        let q_size = ((cell_size * 2.0).round() * 0.5).clamp(3.0, 48.0);
        let size_key = (q_size * 2.0) as u16;
        let rgba: Rgba = color.into();
        let a_step = (rgba.a * 15.0).round().clamp(0.0, 15.0) as u32;
        let color_key = ((rgba.r * 255.0) as u32) << 24
            | ((rgba.g * 255.0) as u32) << 16
            | ((rgba.b * 255.0) as u32) << 8
            | a_step;
        let key = (size_key, ch, color_key);
        self.entries.entry(key).or_insert_with(|| {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            let mut q_color = color;
            q_color.a = a_step as f32 / 15.0;
            win.text_system().shape_line(
                s.to_owned().into(),
                px(q_size),
                &[TextRun {
                    len: s.len(),
                    font: font(mono.clone()),
                    color: q_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            )
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum SceneKind {
    GraveyardLabel {
        count: u64,
        x: f32,
        y: f32,
    },
    Floor {
        chain_text: String,
        adversary_angles: Vec<f32>,
    },
    DaemonBase {
        angle: f32,
        shadow_radius: f32,
    },
    Spoke {
        slug: String,
        angle: f32,
        lit: bool,
        travel: f32,
    },
    LegionRing {
        center: Vec3,
        radius: f32,
        back: bool,
    },
    Core {
        spin: f32,
        waiting: u64,
    },
    Daemon {
        node: DaemonNode,
        pos: Vec3,
        orbit_angle: f32,
        medallion_spin: f32,
        behind_torus: bool,
        plate_scale: f32,
        label_mode: LabelMode,
        display_role: String,
        display_status: String,
        plate_rect: ScreenRect,
        name_rect: Option<ScreenRect>,
        descriptor_rect: Option<ScreenRect>,
        status_rect: Option<ScreenRect>,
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
        glyph: char,
        edge_fade: f32,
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
    width: f32,
    height: f32,
    center_x: f32,
    center_y: f32,
    t: f32,
    now_ms: i64,
    reduced_motion: bool,
    demo: bool,
    selected: Option<&'a HitTarget>,
    wake_frames: &'a BTreeMap<String, u8>,
}

fn floor_point(radius: f32, angle: f32) -> Vec3 {
    Vec3::new(radius * angle.cos(), 0.0, radius * angle.sin())
}

fn soul_graveyard_pos(
    index: usize,
    count: usize,
    run: &NucleusRun,
    owner_pos: Vec3,
    now_ms: i64,
    reduced_motion: bool,
) -> (Vec3, f32) {
    let rest = graveyard_mark_pos(index, count);
    let r = rest.x.hypot(rest.z);
    let edge_fade = (1.0 - (r / GRAVEYARD_FIELD_RADIUS).powi(2) * 0.65).clamp(0.25, 1.0);
    if reduced_motion {
        return (rest, edge_fade);
    }
    let age_ms = run
        .ended
        .map(|end| now_ms.saturating_sub(end).max(0))
        .unwrap_or(10_000);
    let drift = (age_ms as f32 / 6000.0).clamp(0.0, 1.0);
    if drift < 1.0 {
        let ease = 1.0 - (1.0 - drift).powi(3);
        let pos = Vec3::new(
            owner_pos.x + (rest.x - owner_pos.x) * ease,
            owner_pos.y + (rest.y - owner_pos.y) * ease,
            owner_pos.z + (rest.z - owner_pos.z) * ease,
        );
        (pos, edge_fade)
    } else {
        (rest, edge_fade)
    }
}

/// Build the full depth-sorted draw list for one frame in stage-local coordinates
/// `(0..width, 0..height)`. Pure and testable.
fn build_scene_items(
    snapshot: &NucleusSnapshot,
    roster: &NucleusRoster,
    frame: SceneFrame<'_>,
    hysteresis: &mut LabelHysteresis,
) -> (Vec<SceneItem>, Vec<HitCircle>) {
    let daemons = &roster.daemons;
    let adversaries = &roster.adversaries;
    let SceneFrame {
        camera,
        width,
        height,
        center_x,
        center_y,
        t,
        now_ms,
        reduced_motion,
        demo,
        selected,
        wake_frames,
    } = frame;
    let camera = &camera;
    let mut items = Vec::new();
    let mut hits = Vec::new();

    // Compute adversary trails first so the chain inscription leaves a gap where each stands.
    let adversary_trails: Vec<[Vec3; 7]> = adversaries
        .iter()
        .map(|adv| {
            let mut trail = [Vec3::ZERO; 7];
            for (i, slot) in trail.iter_mut().enumerate() {
                let dt = i as f32 * 1.4;
                *slot = adv.position(if reduced_motion { 0.0 } else { t - dt }, reduced_motion);
            }
            trail
        })
        .collect();
    let adversary_angles: Vec<f32> = adversary_trails
        .iter()
        .map(|trail| trail[0].z.atan2(trail[0].x))
        .collect();

    // Bounded, tilted floor disc with inscribed chain text on the outer rim.
    // No hall ring (motions and voting do not exist on the core).
    items.push(SceneItem {
        sort_depth: LAYER_FLOOR,
        kind: SceneKind::Floor {
            chain_text: chain_ring_text(snapshot),
            adversary_angles,
        },
    });

    // Core (the Magus) rising from the centre, always behind daemon plates.
    let waiting = snapshot.petition_count + u64::from(demo);
    let has_activity = snapshot.active_count > 0 || !snapshot.active.is_empty() || demo;
    let torus_spin = if reduced_motion {
        0.0
    } else if has_activity {
        t * 0.35
    } else {
        t * 0.12
    };
    let core_pos = Vec3::new(0.0, MAGUS_HEIGHT, 0.0);
    let core_proj = camera.project(core_pos, center_x, center_y);
    items.push(SceneItem {
        sort_depth: core_proj.depth,
        kind: SceneKind::Core {
            spin: torus_spin,
            waiting,
        },
    });
    hits.push(HitCircle {
        target: HitTarget::Nucleus,
        x: core_proj.x,
        y: core_proj.y,
        radius: (100.0 * core_proj.scale).clamp(40.0, 140.0),
        depth: core_proj.depth + 50.0,
    });

    // Pre-project seated daemons to compute a uniform non-overlapping plate scale.
    let projected_daemons: Vec<(Vec3, Projected, f32, f32)> = daemons
        .iter()
        .map(|d| {
            let pos = d.position(t, reduced_motion);
            let q = camera.project(pos, center_x, center_y);
            let cell_fs = (11.5 * q.scale).clamp(7.0, 15.0);
            let line_h = cell_fs * 1.18;
            let hw = cell_fs * 8.6 * 0.5;
            let hh = line_h * 5.2 * 0.5;
            (pos, q, hw, hh)
        })
        .collect();

    let mut plate_scale = 1.0_f32;
    for i in 0..projected_daemons.len() {
        for j in (i + 1)..projected_daemons.len() {
            let (_, qi, hwi, hhi) = projected_daemons[i];
            let (_, qj, hwj, hhj) = projected_daemons[j];
            let dx = (qi.x - qj.x).abs();
            let dy = (qi.y - qj.y).abs();
            let sum_hw = (hwi + hwj).max(1.0);
            let sum_hh = (hhi + hhj).max(1.0);
            if dx < sum_hw + 2.0 && dy < sum_hh + 2.0 {
                let sx = (dx - 2.0).max(0.0) / sum_hw;
                let sy = (dy - 2.0).max(0.0) / sum_hh;
                plate_scale = plate_scale.min(sx.max(sy));
            }
        }
    }
    plate_scale = plate_scale.clamp(0.04, 1.0);

    // Seed occupied rectangles with all daemon plate rects PLUS the Magus torus
    // and its captions so no daemon label overlaps plates or the Magus.
    let plate_rects: Vec<ScreenRect> = projected_daemons
        .iter()
        .map(|(_, q, hw, hh)| {
            let w = hw * plate_scale;
            let h = hh * plate_scale;
            ScreenRect::new(q.x - w, q.y - h, q.x + w, q.y + h)
        })
        .collect();
    let mut occupied: Vec<ScreenRect> = plate_rects
        .iter()
        .map(|r| ScreenRect::new(r.x0 - 2.0, r.y0 - 2.0, r.x1 + 2.0, r.y1 + 2.0))
        .collect();
    // Reserve Magus torus body and its upper/lower captions as label obstacles.
    let torus_cell_sz = (10.0 * core_proj.scale).clamp(6.0, 14.0);
    let torus_half_w = (TORUS_GRID_COLS as f32 * torus_cell_sz * MONO_ADVANCE * 0.44).max(54.0);
    let torus_half_h = TORUS_GRID_ROWS as f32 * torus_cell_sz * 1.05 * 0.44;
    occupied.push(ScreenRect::new(
        core_proj.x - torus_half_w,
        core_proj.y - torus_half_h - torus_cell_sz * 1.9,
        core_proj.x + torus_half_w,
        core_proj.y + torus_half_h + torus_cell_sz * 1.8,
    ));

    // Place daemon labels in two passes (selected first, then nearest depth):
    // Pass 1 reserves compact `NameOnly` labels for as many seats as fit so no
    // daemon's descriptor/status lines can starve a neighbor's name.
    // Pass 2 upgrades seats to `Full` where descriptor + status fit cleanly.
    let mut order: Vec<usize> = (0..daemons.len()).collect();
    order.sort_by(|&a, &b| {
        let sel_a = selected == Some(&HitTarget::Daemon(daemons[a].slug.clone()));
        let sel_b = selected == Some(&HitTarget::Daemon(daemons[b].slug.clone()));
        sel_b
            .cmp(&sel_a)
            .then_with(|| projected_daemons[a].1.depth.total_cmp(&projected_daemons[b].1.depth))
    });
    let mut label_modes = vec![LabelMode::Hidden; daemons.len()];
    let mut display_roles = vec![String::new(); daemons.len()];
    let mut display_statuses = vec![String::new(); daemons.len()];
    let mut name_rects: Vec<Option<ScreenRect>> = vec![None; daemons.len()];
    let mut descriptor_rects: Vec<Option<ScreenRect>> = vec![None; daemons.len()];
    let mut status_rects: Vec<Option<ScreenRect>> = vec![None; daemons.len()];
    let at_max_tilt = camera.pitch >= 1.04; // >= ~60 deg: always keep daemon names legible.

    struct CandidateLabel {
        can_name: bool,
        n_rect: ScreenRect,
        d_rect: ScreenRect,
        s_rect: ScreenRect,
        short_role: String,
        short_status: String,
    }
    let mut candidates: Vec<Option<CandidateLabel>> = (0..daemons.len()).map(|_| None).collect();

    for &idx in &order {
        let d = &daemons[idx];
        let (_, q, _, _) = projected_daemons[idx];
        let pr = plate_rects[idx];
        let plate_w = pr.x1 - pr.x0;
        let s = q.scale * plate_scale;
        let name_fs = (17.5 * s).clamp(7.0, 22.0);
        let init_fs = (22.0 * s).clamp(8.5, 28.0);
        let meta_fs = (10.0 * s).clamp(7.5, 12.0);

        let mut nearest_dist = 180.0_f32 * s.max(0.6);
        for (j, (_, qj, _, _)) in projected_daemons.iter().enumerate() {
            if j != idx {
                let dist = (q.x - qj.x).hypot(q.y - qj.y);
                nearest_dist = nearest_dist.min(dist);
            }
        }
        let seat_box_w = (nearest_dist * 0.84).clamp(plate_w, (176.0 * s).max(plate_w));
        let char_w = (meta_fs * 0.64).max(4.5);
        let max_meta_chars = (seat_box_w / char_w).floor().max(6.0) as usize;

        let raw_role = match d.key {
            Some(k) => format!("[{k}] {}", d.role_summary()),
            None => d.role_summary(),
        };
        let short_role = fit_label_line(&raw_role, max_meta_chars);
        let (raw_status, _) = d.status_line();
        let short_status = fit_label_line(&raw_status, max_meta_chars);

        let gap = (SEAL_LABEL_GAP * s).max(6.0);
        let name_top = pr.y1 + gap;
        let name_h = init_fs * 1.12;
        let name_w = (d.label.chars().count().max(3) as f32 * name_fs * 0.56
            + (init_fs - name_fs) * 0.35)
            .max(plate_w * 0.50)
            .min(seat_box_w);
        let centered_n_rect = ScreenRect::new(
            q.x - name_w * 0.5,
            name_top,
            q.x + name_w * 0.5,
            name_top + name_h,
        );
        let mut n_rect = centered_n_rect;
        let mut can_name = (plate_scale >= 0.16 || at_max_tilt)
            && n_rect.inside(4.0, 4.0, width - 4.0, height - 4.0)
            && !occupied.iter().any(|o| o.intersects(&n_rect));

        // On crowded side edges of the tilted ring, nudge the name radially outward
        // (keeping the exact same fixed gap below the seal) rather than hiding it.
        if !can_name && (plate_scale >= 0.16 || at_max_tilt) {
            let outward = if q.x >= center_x { 1.0_f32 } else { -1.0_f32 };
            for &mult in &[0.45_f32, 0.85, 1.25, 1.75, 2.25, -0.65, -1.25] {
                let shifted_x = q.x + outward * (plate_w * 0.55 + name_w * 0.30) * mult;
                let alt = ScreenRect::new(
                    shifted_x - name_w * 0.5,
                    name_top,
                    shifted_x + name_w * 0.5,
                    name_top + name_h,
                );
                if alt.inside(4.0, 4.0, width - 4.0, height - 4.0)
                    && !occupied.iter().any(|o| o.intersects(&alt))
                {
                    n_rect = alt;
                    can_name = true;
                    break;
                }
            }
        }

        let label_cx = (n_rect.x0 + n_rect.x1) * 0.5;
        let role_top = n_rect.y1 + 4.0;
        let line_h = meta_fs * 1.34;
        let role_w = (short_role.chars().count() as f32 * char_w).min(seat_box_w);
        let d_rect = ScreenRect::new(
            label_cx - role_w * 0.5,
            role_top,
            label_cx + role_w * 0.5,
            role_top + line_h,
        );

        let status_top = d_rect.y1 + 3.0;
        let status_w = (short_status.chars().count() as f32 * char_w).min(seat_box_w);
        let s_rect = ScreenRect::new(
            label_cx - status_w * 0.5,
            status_top,
            label_cx + status_w * 0.5,
            status_top + line_h,
        );

        if can_name {
            occupied.push(n_rect);
        }
        candidates[idx] = Some(CandidateLabel {
            can_name,
            n_rect,
            d_rect,
            s_rect,
            short_role,
            short_status,
        });
    }

    // Pass 2: upgrade seats to `Full` where descriptor + status fit without overlapping any
    // plate, Magus obstacle, or already-reserved name label; apply hysteresis.
    // On crowded rings (> 8 seats), keep unselected seats in compact `NameOnly` so
    // labels stay rock-steady instead of cycling Full <-> NameOnly around the ellipse.
    let roomy_ring = daemons.len() <= 8;
    for &idx in &order {
        let d = &daemons[idx];
        let Some(cand) = candidates[idx].take() else {
            continue;
        };
        let is_sel = selected == Some(&HitTarget::Daemon(d.slug.clone()));
        let can_full = (roomy_ring || is_sel)
            && cand.can_name
            && plate_scale >= 0.56
            && cand.d_rect.inside(4.0, 4.0, width - 4.0, height - 4.0)
            && cand.s_rect.inside(4.0, 4.0, width - 4.0, height - 4.0)
            && !occupied
                .iter()
                .any(|o| o.intersects(&cand.d_rect) || o.intersects(&cand.s_rect));

        let chosen = hysteresis.decide(&d.slug, can_full, cand.can_name);
        match chosen {
            LabelMode::Full => {
                occupied.push(cand.d_rect);
                occupied.push(cand.s_rect);
                label_modes[idx] = LabelMode::Full;
                display_roles[idx] = cand.short_role;
                display_statuses[idx] = cand.short_status;
                name_rects[idx] = Some(cand.n_rect);
                descriptor_rects[idx] = Some(cand.d_rect);
                status_rects[idx] = Some(cand.s_rect);
            }
            LabelMode::NameOnly => {
                label_modes[idx] = LabelMode::NameOnly;
                name_rects[idx] = Some(cand.n_rect);
            }
            LabelMode::Hidden => {}
        }
    }

    // Daemons, floor bases, spokes, close legion orbits, and orbiting imps.
    let mut daemon_positions: Vec<(String, Vec3)> = Vec::with_capacity(daemons.len());
    let imp_speed = if reduced_motion {
        0.0
    } else {
        18.0_f32.to_radians()
    };
    let shadow_radius = (40.0 * plate_scale).clamp(14.0, 44.0);
    for (i, d) in daemons.iter().enumerate() {
        let (pos, proj, _, _) = projected_daemons[i];
        let orbit_angle = d.angle_at(t, reduced_motion);
        daemon_positions.push((d.slug.clone(), pos));

        items.push(SceneItem {
            sort_depth: LAYER_FLOOR - 10.0,
            kind: SceneKind::DaemonBase {
                angle: orbit_angle,
                shadow_radius,
            },
        });

        let lit = d.pending_petitions > 0;
        let travel = if reduced_motion {
            0.5
        } else {
            ((t * 0.28) + i as f32 * 0.17) % 1.0
        };
        items.push(SceneItem {
            sort_depth: LAYER_SPOKES,
            kind: SceneKind::Spoke {
                slug: d.slug.clone(),
                angle: orbit_angle,
                lit,
                travel,
            },
        });

        let legion_r = (LEGION_RADIUS * plate_scale.max(0.45)).min(LEGION_RADIUS);
        if d.raised || !d.active_runs.is_empty() {
            items.push(SceneItem {
                sort_depth: proj.depth + 1.0,
                kind: SceneKind::LegionRing {
                    center: pos,
                    radius: legion_r,
                    back: true,
                },
            });
            items.push(SceneItem {
                sort_depth: proj.depth - 1.0,
                kind: SceneKind::LegionRing {
                    center: pos,
                    radius: legion_r,
                    back: false,
                },
            });
        }

        let is_selected = selected == Some(&HitTarget::Daemon(d.slug.clone()));
        let wake_frame = if reduced_motion {
            d.target_wake_frame()
        } else {
            wake_frames
                .get(&d.slug)
                .copied()
                .unwrap_or_else(|| d.target_wake_frame())
        };
        let behind_torus = proj.depth > core_proj.depth;
        let medallion_spin = if reduced_motion {
            0.0
        } else {
            t * MEDALLION_SPIN_SPEED + i as f32 * 0.65
        };
        items.push(SceneItem {
            sort_depth: proj.depth,
            kind: SceneKind::Daemon {
                node: d.clone(),
                pos,
                orbit_angle,
                medallion_spin,
                behind_torus,
                plate_scale,
                label_mode: label_modes[i],
                display_role: display_roles[i].clone(),
                display_status: display_statuses[i].clone(),
                plate_rect: plate_rects[i],
                name_rect: name_rects[i],
                descriptor_rect: descriptor_rects[i],
                status_rect: status_rects[i],
                selected: is_selected,
                wake_frame,
            },
        });
        hits.push(HitCircle {
            target: HitTarget::Daemon(d.slug.clone()),
            x: proj.x,
            y: proj.y,
            radius: ((plate_rects[i].x1 - plate_rects[i].x0) * 0.65).clamp(16.0, 96.0),
            depth: proj.depth,
        });

        // Live runs (imps) orbit close around their daemon's seal, passing in front and behind.
        let mut parent_positions: Vec<(String, Vec3)> = Vec::new();
        let top_count = d.active_runs.iter().filter(|r| r.parent.is_none()).count().max(1);
        let mut top_idx = 0usize;
        for imp in &d.active_runs {
            if imp.parent.is_some() {
                continue;
            }
            let ang = (top_idx as f32 / top_count as f32) * TAU + i as f32 * 0.7 + t * imp_speed;
            top_idx += 1;
            let local = Vec3::new(
                legion_r * ang.cos(),
                14.0 * (ang + 0.6).sin(),
                legion_r * ang.sin(),
            );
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
        // Child runs orbit close around their parent imp.
        for (k, imp) in d.active_runs.iter().enumerate() {
            let Some(parent_id) = imp.parent.as_deref() else {
                continue;
            };
            let host = parent_positions
                .iter()
                .find(|(id, _)| id == parent_id)
                .map(|(_, p)| *p)
                .unwrap_or(pos);
            let ang = k as f32 * 1.7 + t * imp_speed * 2.2;
            let child_pos = host.add(Vec3::new(22.0 * ang.cos(), 10.0, 22.0 * ang.sin()));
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

    // Deep graveyard field far below the floor (one mark per ended summons, up to GRAVEYARD_CAP).
    let souls: Vec<&NucleusRun> = ended_souls(snapshot).into_iter().take(GRAVEYARD_CAP).collect();
    let soul_count = souls.len();
    for (i, run) in souls.into_iter().enumerate() {
        let owner_pos = strip_familiar_prefix(run.familiar.as_deref())
            .and_then(|name| {
                daemon_positions
                    .iter()
                    .find(|(slug, _)| slug.eq_ignore_ascii_case(name))
                    .map(|(_, p)| *p)
            })
            .unwrap_or(Vec3::new(0.0, 20.0, 0.0));
        let (pos, edge_fade) =
            soul_graveyard_pos(i, soul_count, run, owner_pos, now_ms, reduced_motion);
        let proj = camera.project(pos, center_x, center_y);
        let is_selected = selected == Some(&HitTarget::Ember(run.id.clone()));
        items.push(SceneItem {
            sort_depth: LAYER_GRAVEYARD + proj.depth,
            kind: SceneKind::Ember {
                run: run.clone(),
                pos,
                owner_pos,
                glyph: grave_mark_glyph(&run.id),
                edge_fade,
                selected: is_selected,
            },
        });
        if (0.0..=width).contains(&proj.x) && (0.0..=height).contains(&proj.y) {
            hits.push(HitCircle {
                target: HitTarget::Ember(run.id.clone()),
                x: proj.x,
                y: proj.y,
                radius: (16.0 * proj.scale).clamp(8.0, 24.0),
                depth: LAYER_GRAVEYARD + proj.depth,
            });
        }
    }

    // Single faint graveyard count label near the field, never overlapping any floor label or plate.
    let g_label_x = (width - 110.0).max(120.0);
    let g_label_y = (height - 40.0).max(60.0);
    let g_rect = ScreenRect::new(g_label_x - 58.0, g_label_y, g_label_x + 58.0, g_label_y + 16.0);
    if !occupied.iter().any(|o| o.intersects(&g_rect)) {
        items.push(SceneItem {
            sort_depth: LAYER_GRAVEYARD - 1.0,
            kind: SceneKind::GraveyardLabel {
                count: snapshot.graveyard_count,
                x: g_label_x,
                y: g_label_y,
            },
        });
    }

    // Adversaries prowling on the outer floor ring (staying strictly inside FLOOR_RADIUS).
    let travel = if reduced_motion {
        0.5
    } else {
        (t * 0.25) % 1.0
    };
    for (adv, trail) in adversaries.iter().zip(adversary_trails) {
        let pos = trail[0];
        if adv.pending_petitions > 0 {
            let angle = pos.z.atan2(pos.x);
            items.push(SceneItem {
                sort_depth: LAYER_SPOKES,
                kind: SceneKind::Spoke {
                    slug: adv.familiar.clone().unwrap_or_else(|| adv.name.clone()),
                    angle,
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
            radius: (48.0 * adv_proj.scale).clamp(20.0, 72.0),
            depth: adv_proj.depth,
        });
        // Orbiting imps around adversaries backed by a familiar (kept within floor bounds).
        let mut parent_positions: Vec<(String, Vec3)> = Vec::new();
        for (k, imp) in adv.active_runs.iter().enumerate() {
            if imp.parent.is_some() {
                continue;
            }
            let ang = k as f32 * 2.1 + t * imp_speed;
            let local = Vec3::new(32.0 * ang.cos(), 14.0 * (ang * 1.3).sin(), 32.0 * ang.sin());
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
            let ang = k as f32 * 1.7 + t * imp_speed * 2.2;
            let child_pos = host.add(Vec3::new(16.0 * ang.cos(), 8.0, 16.0 * ang.sin()));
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

fn paint_filled_polygon(
    win: &mut Window,
    points: impl IntoIterator<Item = Point<Pixels>>,
    color: Hsla,
) {
    let mut iter = points.into_iter();
    let Some(first) = iter.next() else {
        return;
    };
    let mut pen = PathBuilder::fill();
    pen.move_to(first);
    for p in iter {
        pen.line_to(p);
    }
    pen.close();
    if let Ok(path) = pen.build() {
        win.paint_path(path, color);
    }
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

/// Shared fixed-grid character-cell painter used by both the Magus torus and
/// daemon 3D hexagonal medallions. Paints every non-space cell on a fixed
/// monospace advance from `ShapedGlyphCache` so columns never shift when glyphs
/// change. When `occlude_bg` is true, contiguous non-space spans paint
/// `FLOOR_FILL` so objects behind are occluded without dark patches over the floor.
#[allow(clippy::too_many_arguments)]
fn paint_char_cell_grid(
    buf: &CharCellBuffer,
    center_x: f32,
    top_y: f32,
    cell_size: f32,
    line_h: f32,
    mono: &SharedString,
    frame_tiers: [Hsla; 4],
    violet_tiers: [Hsla; 4],
    motif_tiers: [Hsla; 4],
    occlude_bg: bool,
    glyph_cache: &mut ShapedGlyphCache,
    win: &mut Window,
    cx: &mut App,
) {
    let cols = buf.cols();
    let rows = buf.rows();
    if cols == 0 || rows == 0 || cell_size < 3.0 {
        return;
    }
    let advance = cell_size * MONO_ADVANCE;
    let row_left = center_x - (cols as f32 * advance) * 0.5;
    for r in 0..rows {
        let y = top_y + r as f32 * line_h;
        if occlude_bg {
            let mut c = 0;
            while c < cols {
                if buf.cell(c, r).glyph == ' ' {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < cols && buf.cell(c, r).glyph != ' ' {
                    c += 1;
                }
                win.paint_quad(fill(
                    Bounds::new(
                        point(px(row_left + start as f32 * advance), px(y)),
                        size(px((c - start) as f32 * advance), px(line_h)),
                    ),
                    rgb(FLOOR_FILL),
                ));
            }
        }
        for c in 0..cols {
            let cell = buf.cell(c, r);
            if cell.glyph == ' ' {
                continue;
            }
            let color = if cell.is_motif {
                motif_tiers[cell.shade as usize]
            } else if cell.violet_tint {
                violet_tiers[cell.shade as usize]
            } else {
                frame_tiers[cell.shade as usize]
            };
            let shaped = glyph_cache.get_or_shape(cell.glyph, cell_size, mono, color, win);
            let cell_x = row_left + c as f32 * advance + (advance - f32::from(shaped.width)) * 0.5;
            let _ = shaped.paint(
                point(px(cell_x), px(y)),
                px(line_h),
                TextAlign::Left,
                None,
                win,
                cx,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_scene(
    bounds: Bounds<Pixels>,
    local_center_x: f32,
    local_center_y: f32,
    items: &[SceneItem],
    camera: &Camera,
    torus_buf: &mut CharCellBuffer,
    seal_buf: &mut CharCellBuffer,
    glyph_cache: &mut ShapedGlyphCache,
    win: &mut Window,
    cx: &mut App,
) {
    let min_x = f32::from(bounds.origin.x);
    let min_y = f32::from(bounds.origin.y);
    let max_x = min_x + f32::from(bounds.size.width);
    let max_y = min_y + f32::from(bounds.size.height);
    let center_x = min_x + local_center_x;
    let center_y = min_y + local_center_y;
    let mono = super::board_font(cx);
    let serif = display_font(cx);

    let proj = |p: Vec3| -> Projected { camera.project(p, center_x, center_y) };
    let ring_pts = |radius: f32, y: f32, steps: usize| -> Vec<Point<Pixels>> {
        (0..=steps)
            .map(|k| {
                let a = k as f32 / steps as f32 * TAU;
                let q = proj(Vec3::new(radius * a.cos(), y, radius * a.sin()));
                point(px(q.x), px(q.y))
            })
            .collect()
    };

    for item in items {
        match &item.kind {
            SceneKind::GraveyardLabel { count, x, y } => {
                paint_text_centered(
                    win,
                    cx,
                    &format!("graveyard {count}"),
                    min_x + *x,
                    min_y + *y,
                    10.5,
                    mono.clone(),
                    color_with_alpha(MUTE, 0.78),
                );
            }
            SceneKind::Floor {
                chain_text,
                adversary_angles,
            } => {
                // Bounded, tilted floor disc.
                let disc = ring_pts(FLOOR_RADIUS, 0.0, 120);
                paint_filled_polygon(win, disc.iter().copied(), color_with_alpha(FLOOR_FILL, 0.96));
                paint_line(win, disc, 1.0, color_with_alpha(ROW_LINE, 0.9));

                // Inscribed chain ring text on the outer rim (real core values),
                // leaving a clear gap wherever an adversary stands outside it.
                let chars: Vec<char> = chain_text.chars().collect();
                if !chars.is_empty() {
                    let slots = 168usize;
                    for k in 0..slots {
                        let ch = chars[k % chars.len()];
                        if ch == ' ' {
                            continue;
                        }
                        let a = k as f32 / slots as f32 * TAU;
                        if chain_char_hidden_by_adversary(a, adversary_angles) {
                            continue;
                        }
                        let q = proj(floor_point(CHAIN_RING_RADIUS, a));
                        let fs = (10.5 * q.scale).clamp(6.0, 14.0);
                        let col = color_with_alpha(MUTE, camera::depth_fade(q.depth));
                        let shaped = glyph_cache.get_or_shape(ch, fs, &mono, col, win);
                        let _ = shaped.paint(
                            point(px(q.x) - shaped.width * 0.5, px(q.y - fs * 0.55)),
                            px(fs * 1.25),
                            TextAlign::Left,
                            None,
                            win,
                            cx,
                        );
                    }
                }

                // Adversary prowl ring outside the chain inscription (only if configured).
                if !adversary_angles.is_empty() {
                    for k in 0..72 {
                        let a0 = k as f32 / 72.0 * TAU;
                        let a1 = (k as f32 + 0.35) / 72.0 * TAU;
                        let p0 = proj(floor_point(ADVERSARY_RING_RADIUS, a0));
                        let p1 = proj(floor_point(ADVERSARY_RING_RADIUS, a1));
                        paint_line(
                            win,
                            [point(px(p0.x), px(p0.y)), point(px(p1.x), px(p1.y))],
                            1.0,
                            color_with_alpha(ROW_LINE, 0.8),
                        );
                    }
                }

                // Single seated daemon ring on the floor.
                let daemon_ring = ring_pts(DAEMON_RING_RADIUS, 0.0, 108);
                paint_line(win, daemon_ring, 1.0, color_with_alpha(ROW_LINE, 0.95));

                // Magus inner base rings (no hall ring).
                let m1 = ring_pts(MAGUS_INNER_RADIUS, 0.0, 72);
                paint_line(win, m1, 1.0, color_with_alpha(VIOLET_DEEP, 0.9));
                let m2 = ring_pts(MAGUS_OUTER_RADIUS, 0.0, 72);
                paint_line(win, m2, 1.0, color_with_alpha(ROW_LINE, 0.9));
            }
            SceneKind::DaemonBase {
                angle,
                shadow_radius,
            } => {
                // Subtle contact shadow at the foot of the stem (no heavy oval overlapping labels).
                let gx = DAEMON_RING_RADIUS * angle.cos();
                let gz = DAEMON_RING_RADIUS * angle.sin();
                let sr = shadow_radius * 0.55;
                let sh: Vec<Point<Pixels>> = (0..=24)
                    .map(|k| {
                        let b = k as f32 / 24.0 * TAU;
                        let q = proj(Vec3::new(gx + sr * b.cos(), 0.0, gz + sr * b.sin()));
                        point(px(q.x), px(q.y))
                    })
                    .collect();
                paint_filled_polygon(win, sh.iter().copied(), color_with_alpha(SHADOW_FILL, 0.42));

                let base = proj(Vec3::new(gx, 0.0, gz));
                let top = proj(Vec3::new(gx, 38.0, gz));
                paint_line(
                    win,
                    [point(px(base.x), px(base.y)), point(px(top.x), px(top.y))],
                    (1.3 * base.scale).clamp(1.0, 2.0),
                    color_with_alpha(RULE, 0.75),
                );
            }
            SceneKind::Spoke {
                angle, lit, travel, ..
            } => {
                let r_outer = DAEMON_RING_RADIUS - 44.0;
                let r_inner = MAGUS_OUTER_RADIUS + 2.0;
                let a = proj(floor_point(r_outer, *angle));
                let b = proj(floor_point(r_inner, *angle));
                let p1 = point(px(a.x), px(a.y));
                let p2 = point(px(b.x), px(b.y));
                if *lit {
                    paint_line(win, [p1, p2], 6.0, color_with_alpha(APRICOT, 0.35));
                    paint_line(win, [p1, p2], 1.5, color_with_alpha(APRICOT, 0.95));
                    let r = r_outer - travel * (r_outer - (r_inner + 10.0));
                    let da = 10.0 / r.max(1.0);
                    let q = [
                        proj(floor_point(r + 10.0, *angle)),
                        proj(floor_point(r, *angle + da)),
                        proj(floor_point(r - 10.0, *angle)),
                        proj(floor_point(r, *angle - da)),
                    ];
                    let pts: Vec<Point<Pixels>> =
                        q.iter().map(|p| point(px(p.x), px(p.y))).collect();
                    paint_filled_polygon(win, pts.iter().copied(), color_with_alpha(PAPER, 1.0));
                    let mut closed = pts;
                    closed.push(closed[0]);
                    paint_line(win, closed, 1.5, color_with_alpha(APRICOT_BRIGHT, 1.0));
                } else {
                    paint_dashed_line(win, p1, p2, 2.0, 5.0, 1.0, color_with_alpha(RULE, 0.85));
                }
            }
            SceneKind::LegionRing {
                center,
                radius,
                back,
            } => {
                let c_depth = proj(*center).depth;
                let color = if *back {
                    color_with_alpha(ROW_LINE, 0.75)
                } else {
                    color_with_alpha(RULE, 0.85)
                };
                let mut seg: Vec<Point<Pixels>> = Vec::new();
                for k in 0..=48 {
                    let b = k as f32 / 48.0 * TAU;
                    let p = proj(Vec3::new(
                        center.x + radius * b.cos(),
                        center.y + 14.0 * (b + 0.6).sin(),
                        center.z + radius * b.sin(),
                    ));
                    let is_back = p.depth > c_depth;
                    if is_back == *back {
                        seg.push(point(px(p.x), px(p.y)));
                    } else if seg.len() >= 2 {
                        paint_line(win, seg.drain(..), 1.0, color);
                    } else {
                        seg.clear();
                    }
                }
                if seg.len() >= 2 {
                    paint_line(win, seg, 1.0, color);
                }
            }
            SceneKind::Core { spin, waiting } => {
                let q = proj(Vec3::new(0.0, MAGUS_HEIGHT, 0.0));
                torus_buf.rasterize_torus(*spin, camera.yaw, camera.pitch);
                let rows = torus_buf.rows();
                let cell_size = (10.0 * q.scale).clamp(6.0, 14.0);
                let line_h = cell_size * 1.05;
                let total_h = rows as f32 * line_h;
                let top_y = q.y - total_h * 0.5;
                let violet_tiers = [
                    color_with_alpha(VIOLET_DEEP, 0.62),
                    color_with_alpha(VIOLET, 0.48),
                    color_with_alpha(VIOLET, 0.76),
                    color_with_alpha(VIOLET, 0.98),
                ];

                paint_text_centered(
                    win,
                    cx,
                    "THE MAGUS",
                    q.x,
                    top_y - cell_size * 1.9,
                    (14.5 * q.scale).clamp(10.0, 18.0),
                    serif.clone(),
                    color_with_alpha(INK, 0.92),
                );

                paint_char_cell_grid(
                    torus_buf,
                    q.x,
                    top_y,
                    cell_size,
                    line_h,
                    &mono,
                    violet_tiers,
                    violet_tiers,
                    violet_tiers,
                    true,
                    glyph_cache,
                    win,
                    cx,
                );

                if *waiting > 0 {
                    paint_text_centered(
                        win,
                        cx,
                        "?",
                        q.x,
                        q.y - cell_size * 0.65,
                        (18.0 * q.scale).clamp(12.0, 24.0),
                        mono.clone(),
                        color_with_alpha(APRICOT_BRIGHT, 1.0),
                    );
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
                    top_y + total_h + cell_size * 0.7,
                    (11.0 * q.scale).clamp(8.5, 13.5),
                    mono.clone(),
                    color_with_alpha(if *waiting > 0 { APRICOT } else { MUTE }, 0.95),
                );
            }
            SceneKind::Daemon {
                node,
                pos,
                orbit_angle,
                medallion_spin,
                behind_torus,
                plate_scale,
                label_mode,
                display_role,
                display_status,
                plate_rect,
                name_rect,
                descriptor_rect,
                status_rect,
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
                let plate_y = min_y + plate_rect.y0;
                let plate_w = plate_rect.x1 - plate_rect.x0;
                let plate_h = plate_rect.y1 - plate_rect.y0;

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
                let (violet_deep_color, violet_color) =
                    if *selected || !node.raised || node.revoked {
                        (VIOLET_DEEP, VIOLET)
                    } else {
                        (
                            board_art::lit_ink(VIOLET_DEEP, plate_light),
                            board_art::lit_ink(VIOLET, plate_light),
                        )
                    };
                let motif_color = if !node.raised || node.revoked {
                    MUTE
                } else {
                    board_art::lit_ink(INK, plate_light)
                };

                if let Some((cell_fs, line_h, drawn_rect)) = medallion_cell_metrics(*plate_rect) {
                    let motif_refs = [
                        node.motif[0].as_str(),
                        node.motif[1].as_str(),
                        node.motif[2].as_str(),
                    ];
                    seal_buf.rasterize_medallion(
                        motif_refs,
                        *orbit_angle,
                        *medallion_spin,
                        camera.yaw,
                        camera.pitch,
                    );
                    let frame_tiers = [
                        color_with_alpha(frame_color, base_alpha * 0.38),
                        color_with_alpha(frame_color, base_alpha * 0.54),
                        color_with_alpha(frame_color, base_alpha * 0.70),
                        color_with_alpha(frame_color, base_alpha * 0.84),
                    ];
                    let magus_violet_tiers = [
                        color_with_alpha(violet_deep_color, base_alpha * 0.52),
                        color_with_alpha(violet_color, base_alpha * 0.60),
                        color_with_alpha(violet_color, base_alpha * 0.74),
                        color_with_alpha(violet_color, base_alpha * 0.88),
                    ];
                    let motif_tiers = [
                        color_with_alpha(motif_color, base_alpha * 0.36),
                        color_with_alpha(motif_color, base_alpha * 0.58),
                        color_with_alpha(motif_color, base_alpha * 0.80),
                        color_with_alpha(motif_color, base_alpha * 0.96),
                    ];
                    paint_char_cell_grid(
                        seal_buf,
                        min_x + (drawn_rect.x0 + drawn_rect.x1) * 0.5,
                        min_y + drawn_rect.y0,
                        cell_fs,
                        line_h,
                        &mono,
                        frame_tiers,
                        magus_violet_tiers,
                        motif_tiers,
                        true,
                        glyph_cache,
                        win,
                        cx,
                    );
                } else {
                    // Compact hexagonal badge strictly inside plate_rect for high-density rings.
                    let rx = plate_w * 0.48;
                    let ry = plate_h * 0.48;
                    let hex: Vec<Point<Pixels>> = (0..=6)
                        .map(|k| {
                            let a = k as f32 * (TAU / 6.0);
                            point(px(q.x + rx * a.cos()), px(q.y + ry * a.sin()))
                        })
                        .collect();
                    paint_filled_polygon(win, hex.iter().copied(), color_with_alpha(FLOOR_FILL, 0.95));
                    paint_line(win, hex, 1.0, color_with_alpha(frame_color, base_alpha));
                    let init = node.label.chars().next().unwrap_or('?').to_string();
                    let badge_fs = (plate_h * 0.65).clamp(5.0, 10.0);
                    paint_text_centered(
                        win,
                        cx,
                        &init,
                        q.x,
                        plate_y + (plate_h - badge_fs) * 0.35,
                        badge_fs,
                        serif.clone(),
                        color_with_alpha(node.accent.unwrap_or(APRICOT), base_alpha),
                    );
                }

                if *selected {
                    let rx = plate_w * 0.54;
                    let ry = plate_h * 0.54;
                    let ring: Vec<Point<Pixels>> = (0..=6)
                        .map(|k| {
                            let a = k as f32 * (TAU / 6.0);
                            point(px(q.x + rx * a.cos()), px(q.y + ry * a.sin()))
                        })
                        .collect();
                    paint_line(win, ring, 1.4, color_with_alpha(VIOLET, 0.9));
                }

                if *label_mode == LabelMode::Hidden {
                    continue;
                }

                // Name strictly below the seal with a fixed gap (initial top at name_rect.y0).
                // Labels fade to ~60% when their seal is behind the torus; selected stays at full strength.
                let label_alpha = if *selected {
                    1.0
                } else if *behind_torus {
                    base_alpha * 0.60
                } else {
                    base_alpha
                };
                let s = q.scale * *plate_scale;
                let name_fs = (19.0 * s).clamp(7.5, 24.0);
                let init_fs = (25.0 * s).clamp(9.5, 32.0);
                let init_top = name_rect
                    .map(|r| min_y + r.y0)
                    .unwrap_or_else(|| plate_y + plate_h + (SEAL_LABEL_GAP * s).max(6.0));
                let rest_top = init_top + (init_fs - name_fs) * 0.65;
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
                } else if *selected {
                    VIOLET
                } else {
                    INK
                };
                let label_center_x = name_rect
                    .map(|r| min_x + (r.x0 + r.x1) * 0.5)
                    .unwrap_or(q.x);
                let approx_name_w = node.label.chars().count().max(3) as f32 * name_fs * 0.54;
                let label_left = label_center_x - approx_name_w * 0.5;
                let init_w = paint_text_left(
                    win,
                    cx,
                    &first,
                    label_left,
                    init_top,
                    init_fs,
                    serif.clone(),
                    color_with_alpha(init_color, label_alpha),
                );
                paint_text_left(
                    win,
                    cx,
                    &rest,
                    label_left + init_w,
                    rest_top,
                    name_fs,
                    serif.clone(),
                    color_with_alpha(rest_color, label_alpha),
                );

                if *label_mode == LabelMode::Full {
                    let meta_fs = (10.0 * s).clamp(7.5, 12.0);
                    let role_y = descriptor_rect
                        .map(|r| min_y + r.y0)
                        .unwrap_or_else(|| init_top + init_fs * 1.24 + 4.0);
                    paint_text_centered(
                        win,
                        cx,
                        display_role,
                        label_center_x,
                        role_y,
                        meta_fs,
                        mono.clone(),
                        color_with_alpha(TWIN_COLOR, label_alpha),
                    );
                    let (_, status_color) = node.status_line();
                    let status_y = status_rect
                        .map(|r| min_y + r.y0)
                        .unwrap_or_else(|| role_y + meta_fs * 1.34 + 3.0);
                    paint_text_centered(
                        win,
                        cx,
                        display_status,
                        label_center_x,
                        status_y,
                        meta_fs,
                        mono.clone(),
                        color_with_alpha(status_color, label_alpha),
                    );
                }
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
                let r = (if parent_pos.is_some() { 2.6 } else { 3.8 } * q.scale).clamp(2.2, 6.0);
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
                glyph,
                edge_fade,
                selected,
            } => {
                let q = proj(*pos);
                if q.x < min_x - 12.0
                    || q.x > max_x + 12.0
                    || q.y < min_y - 12.0
                    || q.y > max_y + 12.0
                {
                    continue;
                }
                if *selected {
                    let oq = proj(*owner_pos);
                    paint_dashed_line(
                        win,
                        point(px(q.x), px(q.y)),
                        point(px(oq.x), px(oq.y)),
                        1.5,
                        4.5,
                        1.0,
                        color_with_alpha(VIOLET, 0.75),
                    );
                }
                let outcome = run.outcome.as_deref().unwrap_or(&run.status);
                let is_failure = matches!(
                    outcome,
                    "failed" | "invalid" | "interrupted" | "exhausted"
                );
                let col = if *selected {
                    INK
                } else if is_failure {
                    outcome_ink(outcome)
                } else {
                    GRAVE_WHITE
                };
                let depth_a = (0.82 - q.depth / 4600.0).clamp(0.32, 0.85);
                let alpha = if *selected {
                    0.95
                } else if is_failure {
                    (depth_a * edge_fade * 0.82).clamp(0.32, 0.72)
                } else {
                    (depth_a * edge_fade * 0.68).clamp(0.24, 0.56)
                };
                let fs = graveyard_mark_size(q.scale);
                let mut buf = [0u8; 4];
                let mark = glyph.encode_utf8(&mut buf);
                paint_text_centered(
                    win,
                    cx,
                    mark,
                    q.x,
                    q.y - fs * 0.55,
                    fs,
                    mono.clone(),
                    color_with_alpha(col, alpha),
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
                    let r = (2.2 * q.scale).clamp(1.4, 3.6);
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
                    (13.5 * q.scale).clamp(9.5, 17.0),
                    serif.clone(),
                    color_with_alpha(if *selected { INK } else { RUBRIC }, alpha),
                );
                if let Some((status_text, status_color)) = node.status_line() {
                    paint_text_centered(
                        win,
                        cx,
                        &status_text,
                        q.x,
                        q.y + 27.0 * q.scale,
                        (9.5 * q.scale).clamp(8.0, 12.5),
                        mono.clone(),
                        color_with_alpha(status_color, alpha),
                    );
                } else if !node.twin.is_empty() {
                    paint_text_centered(
                        win,
                        cx,
                        &node.twin,
                        q.x,
                        q.y + 27.0 * q.scale,
                        (9.5 * q.scale).clamp(8.0, 12.5),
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
    window_active: bool,
    wake_frames: BTreeMap<String, u8>,
    torus_buf: Rc<RefCell<CharCellBuffer>>,
    seal_buf: Rc<RefCell<CharCellBuffer>>,
    glyph_cache: Rc<RefCell<ShapedGlyphCache>>,
    hysteresis: Rc<RefCell<LabelHysteresis>>,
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

        // Motion ticker (skipped when reduced_motion is set):
        // ~25 Hz (40 ms) while something is active and focused; ~10 Hz (100 ms) when idle or unfocused.
        if !reduced_motion {
            cx.spawn(async move |this, cx| {
                loop {
                    let mut active_fast = false;
                    if this
                        .update(cx, |v, cx| {
                            let roster =
                                build_roster(&v.snapshot, v.realm_load.realm.as_ref(), v.demo);
                            let mut wake_transitioning = false;
                            for d in &roster.daemons {
                                let target = d.target_wake_frame();
                                let current =
                                    *v.wake_frames.entry(d.slug.clone()).or_insert(target);
                                let next = step_wake_frame(current, target, false);
                                if next != target {
                                    wake_transitioning = true;
                                }
                                v.wake_frames.insert(d.slug.clone(), next);
                            }
                            v.wake_frames
                                .retain(|slug, _| roster.daemons.iter().any(|d| d.slug == *slug));
                            active_fast = v.window_active
                                && (v.snapshot.active_count > 0
                                    || !v.snapshot.active.is_empty()
                                    || wake_transitioning
                                    || v.demo);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    let delay = if active_fast {
                        Duration::from_millis(40)
                    } else {
                        Duration::from_millis(100)
                    };
                    cx.background_executor().timer(delay).await;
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
            window_active: true,
            wake_frames: BTreeMap::new(),
            torus_buf: Rc::new(RefCell::new(CharCellBuffer::for_torus())),
            seal_buf: Rc::new(RefCell::new(CharCellBuffer::for_medallion())),
            glyph_cache: Rc::new(RefCell::new(ShapedGlyphCache::default())),
            hysteresis: Rc::new(RefCell::new(LabelHysteresis::default())),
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
                                .child("No witnesses have countersigned this chain yet."),
                        );
                    } else {
                        for w in &self.snapshot.witnesses {
                            let status = if !w.valid {
                                "invalid signature"
                            } else if w.forks > 0 {
                                "conflict"
                            } else {
                                "verified"
                            };
                            el = el.child(div().text_color(rgb(DIM)).child(format!(
                                "◎ {} · countersigned #{} · {status}",
                                w.name, w.seq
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
        self.window_active = window.is_window_active();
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
        let wake_frames_for_paint = self.wake_frames.clone();
        let torus_buf_cell = self.torus_buf.clone();
        let seal_buf_cell = self.seal_buf.clone();
        let glyph_cache_cell = self.glyph_cache.clone();
        let hysteresis_cell = self.hysteresis.clone();
        let bounds_cell = self.canvas_bounds.clone();
        let hits_cell = self.hits.clone();

        let now_ms = Local::now().timestamp_millis();
        let yaw_deg = (self.camera.yaw.to_degrees().rem_euclid(360.0)).round() as i32;
        let pitch_deg = self.camera.pitch.to_degrees().round() as i32;
        let view_line = format!("turned {yaw_deg}° · tilted {pitch_deg}°");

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
                    let (local_x, local_y) = match v.canvas_bounds.get() {
                        Some(b) => (
                            f32::from(e.position.x - b.origin.x),
                            f32::from(e.position.y - b.origin.y),
                        ),
                        None => (f32::from(e.position.x), f32::from(e.position.y)),
                    };
                    let hits = v.hits.borrow();
                    let picked = camera::pick_frontmost(
                        local_x,
                        local_y,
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
                        let bw = f32::from(bounds.size.width);
                        let bh = f32::from(bounds.size.height);
                        let (fit_cam, local_cx, local_cy) = fitted_camera(cam_for_paint, bw, bh);
                        let mut hyst = hysteresis_cell.borrow_mut();
                        let (items, hits) = build_scene_items(
                            &snapshot_for_paint,
                            &roster_for_paint,
                            SceneFrame {
                                camera: fit_cam,
                                width: bw,
                                height: bh,
                                center_x: local_cx,
                                center_y: local_cy,
                                t,
                                now_ms,
                                reduced_motion: reduced_for_paint,
                                demo: demo_for_paint,
                                selected: selected_for_paint.as_ref(),
                                wake_frames: &wake_frames_for_paint,
                            },
                            &mut hyst,
                        );
                        drop(hyst);
                        *hits_cell.borrow_mut() = hits;
                        let mut torus_buf = torus_buf_cell.borrow_mut();
                        let mut seal_buf = seal_buf_cell.borrow_mut();
                        let mut glyph_cache = glyph_cache_cell.borrow_mut();
                        paint_scene(
                            bounds,
                            local_cx,
                            local_cy,
                            &items,
                            &fit_cam,
                            &mut torus_buf,
                            &mut seal_buf,
                            &mut glyph_cache,
                            win,
                            cx,
                        );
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
                            .child(format!("{hour_name} · the realm · {view_line}"))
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
            // Bottom-left legend + key hints (chain & witness moved onto the outer rim).
            .child(
                div()
                    .absolute()
                    .left(px(32.0))
                    .bottom(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTE))
                            .child("● imp at work · ━ ◇ lit spoke: work crossing to you · outermost, the chain"),
                    )
                    .child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(
                        "drag/←→ turn · shift-drag/↑↓ tilt · wheel zoom · R reset · 1–9 daemon · 0/Space/P petitions · H hall · L lineage · K chain · B board · D demo",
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
            )
            .when(!roster.unseated.is_empty(), |el| {
                let mut rows = div().flex().flex_col().gap(px(3.0));
                for u in &roster.unseated {
                    let badge = if u.revoked { "revoked" } else { "unseated" };
                    let col = if u.revoked { RUBRIC } else { MUTE };
                    rows = rows.child(
                        div()
                            .flex()
                            .gap_2()
                            .text_size(px(11.5))
                            .child(div().text_color(rgb(INK_2)).child(u.label.clone()))
                            .child(div().text_color(rgb(col)).child(format!("· {badge}")))
                            .child(
                                div()
                                    .text_color(rgb(FAINT))
                                    .child(format!("· {} in graveyard", u.ended_count)),
                            ),
                    );
                }
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(MUTE))
                                .child("Unseated & revoked familiars"),
                        )
                        .child(rows),
                )
            });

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
    let held_note = if p.held_by.is_empty() {
        "awaits you to bind".to_owned()
    } else {
        format!("held by {}", p.held_by.join(", "))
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
                .child(format!("◇ {} · {detail}", p.id)),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(MUTE))
                .child(format!("{who} · {} · {held_note}", format_clock(p.created))),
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
    fn only_realm_named_non_revoked_daemons_are_seated() {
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
                    revoked: None,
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
                held_by: vec!["floor".into()],
                created: 100,
            }],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);

        // Only Bram (raised) and Dusk (unraised) are seated; revoked Cinder and non-realm Scout are never seated.
        let seated_slugs: Vec<&str> = roster.daemons.iter().map(|d| d.slug.as_str()).collect();
        assert_eq!(seated_slugs, ["bram", "dusk"]);

        // Revoked Cinder and non-realm Scout appear in `unseated` for the side panel / Selected.
        let unseated_slugs: Vec<&str> = roster.unseated.iter().map(|u| u.slug.as_str()).collect();
        assert_eq!(unseated_slugs, ["cinder", "scout"]);
        assert!(roster.unseated[0].revoked && roster.unseated[0].in_realm);
        assert!(!roster.unseated[1].revoked && !roster.unseated[1].in_realm);

        // Raised familiar with pending petition
        let bram = roster.daemons.iter().find(|d| d.slug == "bram").unwrap();
        assert!(bram.raised && !bram.revoked);
        assert_eq!(bram.status_line().1, APRICOT);

        // Unregistered familiar in roster shows "not yet raised"
        let dusk = roster.daemons.iter().find(|d| d.slug == "dusk").unwrap();
        assert!(!dusk.raised);
        assert_eq!(dusk.status_line(), ("not yet raised".to_owned(), MUTE));

        // Unregistered adversary familiar also shows "not yet raised"
        assert_eq!(roster.adversaries.len(), 1);
        assert!(!roster.adversaries[0].raised);
        assert_eq!(
            roster.adversaries[0].status_line(),
            Some(("not yet raised".to_owned(), MUTE))
        );
    }

    #[::core::prelude::v1::test]
    fn no_realm_file_seats_zero_daemons_and_lists_familiars_unseated_in_creation_order() {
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
        assert!(roster.daemons.is_empty());
        assert!(roster.adversaries.is_empty());
        let unseated: Vec<&str> = roster.unseated.iter().map(|u| u.slug.as_str()).collect();
        assert_eq!(unseated, ["first", "middle", "late"]);
    }

    #[::core::prelude::v1::test]
    fn layout_zero_to_twenty_four_daemons_across_times_turns_tilts_has_no_overlaps_and_stays_in_bounds() {
        let width = 880.0_f32;
        let height = 820.0_f32;
        let sample_times = [0.0_f32, 35.0, 105.0];
        let sample_yaws = [0.0_f32, 1.1, 2.6, 4.2, 5.5];
        let sample_pitches = [
            camera::MIN_PITCH,
            camera::DEFAULT_PITCH,
            camera::MAX_PITCH,
        ];
        let sample_dists = [camera::MIN_DIST, camera::DEFAULT_DIST, camera::MAX_DIST];

        for count in 0..=24 {
            let realm = fixture_realm(count, 2);
            let snap = NucleusSnapshot {
                familiars: realm
                    .daemons
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 4 != 3)
                    .map(|(i, d)| FamiliarRecord {
                        name: d.familiar.clone(),
                        kind: "local".into(),
                        created: i as i64,
                        revoked: None,
                        allowed: vec!["check".into()],
                    })
                    .collect(),
                ended: (0..8)
                    .map(|i| NucleusRun {
                        id: format!("s-end-{i}"),
                        ritual: format!("ritual-{i}"),
                        familiar: realm.daemons.first().map(|d| d.familiar.clone()),
                        outcome: Some(if i % 2 == 0 { "returned" } else { "failed" }.into()),
                        status: "ended".into(),
                        started: 1000,
                        ended: Some(2000),
                        ..NucleusRun::default()
                    })
                    .collect(),
                graveyard_count: 8,
                ..NucleusSnapshot::default()
            };
            let roster = build_roster(&snap, Some(&realm), false);
            assert_eq!(roster.daemons.len(), count);

            // World-space check: every daemon seat and adversary stays inside FLOOR_RADIUS.
            for d in &roster.daemons {
                let fp = d.floor_pos();
                assert!(fp.x.hypot(fp.z) <= FLOOR_RADIUS + 1e-3);
            }

            for &yaw in &sample_yaws {
                for &pitch in &sample_pitches {
                    for &dist in &sample_dists {
                        let raw_cam = Camera {
                            yaw,
                            pitch,
                            dist,
                            ..Camera::default()
                        };
                        let (cam, cx_pt, cy_pt) = fitted_camera(raw_cam, width, height);

                        // Floor rim stays inside stage viewport at every turn, tilt, and zoom.
                        for k in 0..24 {
                            let a = k as f32 / 24.0 * TAU;
                            let q = cam.project(floor_point(FLOOR_RADIUS, a), cx_pt, cy_pt);
                            assert!(
                                (-1.0..=width + 1.0).contains(&q.x)
                                    && (-1.0..=height + 1.0).contains(&q.y),
                                "floor point left viewport at count={count} yaw={yaw} pitch={pitch} dist={dist}: ({}, {})",
                                q.x,
                                q.y
                            );
                        }

                        for &t in &sample_times {
                            let mut hyst = LabelHysteresis::default();
                            let (items, _) = build_scene_items(
                                &snap,
                                &roster,
                                SceneFrame {
                                    camera: cam,
                                    width,
                                    height,
                                    center_x: cx_pt,
                                    center_y: cy_pt,
                                    t,
                                    now_ms: 20_000,
                                    reduced_motion: false,
                                    demo: false,
                                    selected: None,
                                    wake_frames: &BTreeMap::new(),
                                },
                                &mut hyst,
                            );

                            let mut plate_rects = Vec::new();
                            let mut label_rects = Vec::new();
                            for it in &items {
                                match &it.kind {
                                    SceneKind::Daemon {
                                        plate_rect,
                                        name_rect,
                                        descriptor_rect,
                                        status_rect,
                                        ..
                                    } => {
                                        assert!(
                                            plate_rect.inside(0.0, 0.0, width, height),
                                            "plate left viewport at count={count} yaw={yaw} pitch={pitch} dist={dist}: {plate_rect:?}"
                                        );
                                        plate_rects.push(*plate_rect);
                                        if let Some(nr) = name_rect {
                                            assert!(
                                                nr.y0 >= plate_rect.y1 + 5.9,
                                                "name rect {nr:?} must sit below plate {plate_rect:?} with a fixed gap"
                                            );
                                            assert!(
                                                nr.inside(0.0, 0.0, width, height),
                                                "name label left viewport: {nr:?}"
                                            );
                                            label_rects.push(*nr);
                                        }
                                        if let Some(dr) = descriptor_rect {
                                            assert!(
                                                dr.inside(0.0, 0.0, width, height),
                                                "descriptor label left viewport: {dr:?}"
                                            );
                                            label_rects.push(*dr);
                                        }
                                        if let Some(sr) = status_rect {
                                            assert!(
                                                sr.inside(0.0, 0.0, width, height),
                                                "status label left viewport: {sr:?}"
                                            );
                                            label_rects.push(*sr);
                                        }
                                    }
                                    SceneKind::Imp { pos, .. } => {
                                        assert!(
                                            pos.x.hypot(pos.z) <= FLOOR_RADIUS,
                                            "imp left floor bounds: {pos:?}"
                                        );
                                    }
                                    _ => {}
                                }
                            }

                            // No overlapping plates.
                            for i in 0..plate_rects.len() {
                                for j in (i + 1)..plate_rects.len() {
                                    assert!(
                                        !plate_rects[i].intersects(&plate_rects[j]),
                                        "count={count} yaw={yaw} pitch={pitch} t={t}: plate {i} {:?} overlaps plate {j} {:?}",
                                        plate_rects[i],
                                        plate_rects[j]
                                    );
                                }
                            }
                            // No overlapping labels (among daemon labels and bowl labels) and no label overlapping any plate.
                            for i in 0..label_rects.len() {
                                for p in &plate_rects {
                                    assert!(
                                        !label_rects[i].intersects(p),
                                        "count={count} yaw={yaw} pitch={pitch}: label {i} {:?} overlaps plate {p:?}",
                                        label_rects[i]
                                    );
                                }
                                for j in (i + 1)..label_rects.len() {
                                    assert!(
                                        !label_rects[i].intersects(&label_rects[j]),
                                        "count={count} yaw={yaw} pitch={pitch}: label {i} {:?} overlaps label {j} {:?}",
                                        label_rects[i],
                                        label_rects[j]
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn lit_spoke_appears_only_for_real_familiar_and_known_core_held_by() {
        let realm = fixture_realm(4, 0); // bram, cinder, dusk, flint
        let snap = NucleusSnapshot {
            familiars: realm
                .daemons
                .iter()
                .map(|d| FamiliarRecord {
                    name: d.familiar.clone(),
                    kind: "local".into(),
                    created: 1,
                    revoked: None,
                    allowed: vec![],
                })
                .collect(),
            petitions: vec![
                // Real core petition with familiar "bram" and real core hold reasons ["floor", "step"]
                NucleusPetition {
                    id: "p-0194".into(),
                    summon: "s-2".into(),
                    step: "net".into(),
                    operation: "authority.grant".into(),
                    target: "crates.io".into(),
                    familiar: Some("familiar:bram".into()),
                    held_by: vec!["floor".into(), "step".into()],
                    created: 200,
                },
                // Unknown hold reason must light nothing, even if familiar is set
                NucleusPetition {
                    id: "p-0196".into(),
                    summon: "s-4".into(),
                    step: "write".into(),
                    operation: "file.write_text".into(),
                    target: "x.rs".into(),
                    familiar: Some("familiar:cinder".into()),
                    held_by: vec!["unknown_reason".into()],
                    created: 250,
                },
                // Owner-only petition (no daemon) must not light any daemon's spoke
                NucleusPetition {
                    id: "p-0195".into(),
                    summon: "s-3".into(),
                    step: "write".into(),
                    operation: "file.write_text".into(),
                    target: "README.md".into(),
                    familiar: None,
                    held_by: vec!["floor".into()],
                    created: 300,
                },
            ],
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 900.0, 800.0);
        let mut hyst = LabelHysteresis::default();
        let (items, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 900.0,
                height: 800.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 5.0,
                now_ms: 10_000,
                reduced_motion: false,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst,
        );
        let spokes: Vec<(String, bool)> = items
            .iter()
            .filter_map(|it| match &it.kind {
                SceneKind::Spoke { slug, lit, .. } => Some((slug.clone(), *lit)),
                _ => None,
            })
            .collect();
        assert_eq!(spokes.len(), 4);
        assert!(spokes.contains(&("bram".into(), true)));
        assert!(spokes.contains(&("cinder".into(), false)));
        assert!(spokes.contains(&("dusk".into(), false)));
        assert!(spokes.contains(&("flint".into(), false)));
    }

    #[::core::prelude::v1::test]
    fn chain_ring_text_equals_core_values() {
        let snap = NucleusSnapshot {
            chain: client::ChainHead {
                seq: 466,
                count: 466,
                hash: "abcdef1234567890fedcba".into(),
            },
            witnesses: vec![client::WitnessRecord {
                name: "circle".into(),
                seq: 466,
                hash: Some("abcdef1234567890fedcba".into()),
                valid: true,
                forks: 0,
            }],
            ..NucleusSnapshot::default()
        };
        assert_eq!(
            chain_ring_text(&snap),
            "THE CHAIN · entry 466 · head abcdef123456 · witness circle #466 · "
        );

        let roster = build_roster(&snap, None, false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 900.0, 800.0);
        let mut hyst = LabelHysteresis::default();
        let (items, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 900.0,
                height: 800.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 0.0,
                now_ms: 10_000,
                reduced_motion: true,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst,
        );
        let floor_chain = items.iter().find_map(|it| match &it.kind {
            SceneKind::Floor { chain_text, .. } => Some(chain_text.clone()),
            _ => None,
        });
        assert_eq!(floor_chain, Some(chain_ring_text(&snap)));

        let empty = NucleusSnapshot::default();
        assert_eq!(
            chain_ring_text(&empty),
            "THE CHAIN · entry 0 · head empty · witness none · "
        );
    }

    #[::core::prelude::v1::test]
    fn souls_enter_bowl_only_for_ended_summons_and_freeze_under_reduced_motion() {
        let realm = fixture_realm(2, 0);
        let snap = NucleusSnapshot {
            active: vec![NucleusRun {
                id: "s-live".into(),
                ritual: "live-work".into(),
                familiar: Some("bram".into()),
                outcome: None,
                status: "running".into(),
                started: 1000,
                ended: None,
                ..NucleusRun::default()
            }],
            ended: vec![
                NucleusRun {
                    id: "s-done".into(),
                    ritual: "done-work".into(),
                    familiar: Some("bram".into()),
                    outcome: Some("returned".into()),
                    status: "ended".into(),
                    started: 1000,
                    ended: Some(5000),
                    ..NucleusRun::default()
                },
                NucleusRun {
                    id: "s-fail".into(),
                    ritual: "bad-work".into(),
                    familiar: Some("cinder".into()),
                    outcome: Some("invalid".into()),
                    status: "ended".into(),
                    started: 1000,
                    ended: Some(5500),
                    ..NucleusRun::default()
                },
                // Even if an active run appeared in `ended`, it must not enter the bowl.
                NucleusRun {
                    id: "s-bogus-running".into(),
                    ritual: "still-going".into(),
                    familiar: Some("bram".into()),
                    outcome: None,
                    status: "running".into(),
                    started: 1000,
                    ended: None,
                    ..NucleusRun::default()
                },
            ],
            graveyard_count: 2,
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, Some(&realm), false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 900.0, 800.0);

        let run_frame = |t: f32, reduced: bool| {
            let mut hyst = LabelHysteresis::default();
            let (items, _) = build_scene_items(
                &snap,
                &roster,
                SceneFrame {
                    camera: cam,
                    width: 900.0,
                    height: 800.0,
                    center_x: cx_pt,
                    center_y: cy_pt,
                    t,
                    now_ms: 6500,
                    reduced_motion: reduced,
                    demo: false,
                    selected: None,
                    wake_frames: &BTreeMap::new(),
                },
                &mut hyst,
            );
            items
                .into_iter()
                .filter_map(|it| match it.kind {
                    SceneKind::Ember { run, pos, glyph, .. } => {
                        assert!(GRAVE_MARKS.contains(&glyph));
                        Some((run.id, pos))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let souls_t0 = run_frame(0.0, true);
        let souls_t1 = run_frame(50.0, true);
        assert_eq!(souls_t0.len(), 2);
        let ids: Vec<&str> = souls_t0.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"s-done"));
        assert!(ids.contains(&"s-fail"));
        assert!(!ids.contains(&"s-live"));
        assert!(!ids.contains(&"s-bogus-running"));
        // Reduced motion freezes drift completely.
        assert_eq!(souls_t0, souls_t1);
        // Every settled mark sits at GRAVEYARD_DEPTH deep below the floor.
        for (_, pos) in &souls_t0 {
            assert_eq!(pos.y, GRAVEYARD_DEPTH);
        }
    }

    #[::core::prelude::v1::test]
    fn graveyard_field_sits_at_depth_caps_count_and_shrinks_with_depth() {
        let total_ended = GRAVEYARD_CAP + 40;
        let snap = NucleusSnapshot {
            ended: (0..total_ended)
                .map(|i| NucleusRun {
                    id: format!("s-end-{i:04}"),
                    ritual: format!("ritual-{i}"),
                    familiar: None,
                    outcome: Some(if i % 5 == 0 { "failed" } else { "returned" }.into()),
                    status: "ended".into(),
                    started: 1000,
                    ended: Some(2000),
                    ..NucleusRun::default()
                })
                .collect(),
            graveyard_count: total_ended as u64,
            ..NucleusSnapshot::default()
        };
        let roster = build_roster(&snap, None, false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 900.0, 800.0);
        let mut hyst = LabelHysteresis::default();
        let (items, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 900.0,
                height: 800.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 0.0,
                now_ms: 50_000,
                reduced_motion: true,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst,
        );
        let floor_idx = items
            .iter()
            .position(|it| matches!(it.kind, SceneKind::Floor { .. }))
            .expect("floor must be present");
        let mut marks = Vec::new();
        for (idx, it) in items.iter().enumerate() {
            if let SceneKind::Ember { pos, glyph, .. } = &it.kind {
                assert!(
                    idx < floor_idx,
                    "graveyard mark must draw strictly behind the floor"
                );
                assert_eq!(pos.y, GRAVEYARD_DEPTH);
                assert!(GRAVE_MARKS.contains(glyph));
                marks.push(*pos);
            }
        }
        assert_eq!(marks.len(), total_ended.min(GRAVEYARD_CAP));

        // Marks' screen size shrinks strictly with depth across the field.
        let mut projected: Vec<Projected> = marks
            .iter()
            .map(|&p| cam.project(p, cx_pt, cy_pt))
            .collect();
        projected.sort_by(|a, b| a.depth.total_cmp(&b.depth));
        let nearest = projected.first().unwrap();
        let farthest = projected.last().unwrap();
        assert!(nearest.depth < farthest.depth);
        assert!(
            graveyard_mark_size(nearest.scale) > graveyard_mark_size(farthest.scale),
            "nearest size {} (depth {}) must exceed farthest size {} (depth {})",
            graveyard_mark_size(nearest.scale),
            nearest.depth,
            graveyard_mark_size(farthest.scale),
            farthest.depth
        );

        // Every grave-mark's screen y at the default camera is strictly below the floor rim's lowest screen y.
        const {
            assert!(GRAVEYARD_DEPTH.abs() >= 3.0 * FLOOR_RADIUS);
            assert!(GRAVEYARD_FIELD_RADIUS > FLOOR_RADIUS);
        }
        let (cam_1080, cx_1080, cy_1080) = fitted_camera(Camera::default(), 1360.0, 1040.0);
        let floor_rim_lowest_y = (0..72)
            .map(|k| {
                let a = k as f32 / 72.0 * TAU;
                cam_1080
                    .project(floor_point(FLOOR_RADIUS, a), cx_1080, cy_1080)
                    .y
            })
            .fold(f32::NEG_INFINITY, f32::max);
        let mut lower_visible = 0usize;
        for &p in &marks {
            let q = cam_1080.project(p, cx_1080, cy_1080);
            assert!(
                q.y > floor_rim_lowest_y,
                "grave-mark at {p:?} projected to y={} which is not below floor rim lowest y={floor_rim_lowest_y}",
                q.y
            );
            if (0.0..=1360.0).contains(&q.x) && (floor_rim_lowest_y..=1040.0).contains(&q.y) {
                lower_visible += 1;
            }
        }
        assert!(
            lower_visible >= 10,
            "expected visible grave-marks below the floor rim at 1080p, got {lower_visible}"
        );
    }

    #[::core::prelude::v1::test]
    fn adversaries_stand_outside_chain_rim_and_carve_inscription_gap() {
        let count = 3;
        for step in 0..12 {
            let t = step as f32 * 4.0;
            for i in 0..count {
                let pos = adversary_pos(i, count, t, false);
                let r = pos.x.hypot(pos.z);
                assert!(
                    r > CHAIN_RING_RADIUS && r <= FLOOR_RADIUS,
                    "adversary radius {r} must be outside CHAIN_RING_RADIUS ({CHAIN_RING_RADIUS}) and inside FLOOR_RADIUS ({FLOOR_RADIUS})"
                );
                let angle = pos.z.atan2(pos.x);
                assert!(chain_char_hidden_by_adversary(angle, &[angle]));
                assert!(chain_char_hidden_by_adversary(angle + 0.1, &[angle]));
                assert!(!chain_char_hidden_by_adversary(angle + 1.0, &[angle]));
            }
        }
        assert_eq!(fit_label_line("[2] routes work · 1 ritual granted", 16), "[2] routes work…");
        assert_eq!(fit_label_line("short", 16), "short");
    }

    #[::core::prelude::v1::test]
    fn magus_torus_renders_only_ramp_glyphs_as_pure_function_of_cell_and_angle() {
        let mut buf = CharCellBuffer::for_torus();
        buf.rasterize_torus(0.42, camera::DEFAULT_YAW, camera::DEFAULT_PITCH);
        let first_picture: Vec<CharCell> = buf.cells().to_vec();

        // Every cell uses only glyphs from TORUS_RAMP (no solid block glyphs), and the torus is non-empty.
        let mut non_space = 0usize;
        for cell in &first_picture {
            assert!(
                TORUS_RAMP.contains(&cell.glyph),
                "unexpected torus glyph `{}` not in ramp",
                cell.glyph
            );
            if cell.glyph != ' ' {
                non_space += 1;
            }
        }
        assert!(non_space > 40, "torus must render visible ramp glyphs");
        // Self-lit torus top half reaches the top of the brightness ramp.
        let top_peak = (0..TORUS_GRID_ROWS / 2).any(|r| {
            (0..TORUS_GRID_COLS).any(|c| matches!(buf.cell(c, r).glyph, '#' | '%' | '@'))
        });
        assert!(top_peak, "self-lit Magus torus top half must reach top of ramp");

        // Rasterize a different rotation angle into the same reused buffer, then return to 0.42.
        buf.rasterize_torus(1.75, camera::DEFAULT_YAW, camera::DEFAULT_PITCH);
        let rotated_picture: Vec<CharCell> = buf.cells().to_vec();
        assert_ne!(first_picture, rotated_picture);

        buf.rasterize_torus(0.42, camera::DEFAULT_YAW, camera::DEFAULT_PITCH);
        assert_eq!(
            buf.cells(),
            first_picture.as_slice(),
            "same (cell, rotation angle) must produce the exact same picture"
        );
    }

    #[::core::prelude::v1::test]
    fn medallion_motif_exactness_and_independent_silhouette_and_facing() {
        let motif = [" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "];
        let mut buf = CharCellBuffer::for_medallion();

        // 1. Face-on: the drawn 3×7 motif equals realm.yaml's motif character-for-character.
        buf.rasterize_medallion(motif, 0.0, 0.0, 0.0, 0.0);
        let baseline: Vec<CharCell> = buf.cells().to_vec();
        let mut motif_rows_drawn: Vec<String> = Vec::new();
        for r in 0..SEAL_GRID_ROWS {
            let row_str: String = (0..SEAL_GRID_COLS)
                .filter_map(|c| {
                    let cell = buf.cell(c, r);
                    cell.is_motif.then_some(cell.glyph)
                })
                .collect();
            if !row_str.is_empty() {
                motif_rows_drawn.push(row_str);
            }
        }
        assert_eq!(motif_rows_drawn, vec![" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "]);
        // A face-on seal's brightest non-motif cells reach the top of the ramp.
        let seal_peak = baseline
            .iter()
            .any(|c| !c.is_motif && matches!(c.glyph, '#' | '%' | '@'));
        assert!(
            seal_peak,
            "face-on seal brightest cells must reach the top of the ramp"
        );

        // 2. Across tilts and spins:
        //    - Every drawn motif row is either complete & unaltered or completely absent.
        //    - Every non-space cell lies within the independently projected 3D prism outline.
        //    - Front-face visibility matches independent 2D signed area of projected front vertices.
        let scale_x = SEAL_GRID_COLS as f32 * 0.40;
        let scale_y = SEAL_GRID_ROWS as f32 * 0.42;
        let half_cols = (SEAL_GRID_COLS as f32 - 1.0) * 0.5;
        let half_rows = (SEAL_GRID_ROWS as f32 - 1.0) * 0.5;
        let proj_f = |p: Vec3| -> (f32, f32) {
            let persp = 2.6 / (2.6 + p.z * 0.45);
            (half_cols + p.x * persp * scale_x, half_rows - p.y * persp * scale_y)
        };

        for &pitch in &[0.0_f32, camera::DEFAULT_PITCH, camera::MAX_PITCH] {
            for &spin in &[
                0.0_f32,
                0.45,
                0.9,
                std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
                std::f32::consts::PI + 0.6,
            ] {
                buf.rasterize_medallion(motif, 0.0, spin, 0.0, pitch);

                // Independently project all 12 prism vertices to compute exact screen-space bounds.
                let mut pts = Vec::with_capacity(12);
                for &zf in &[-0.24_f32, 0.24_f32] {
                    for k in 0..6 {
                        let a = k as f32 * (TAU / 6.0);
                        let v = Vec3::new(a.cos(), a.sin(), zf).rot_y(spin).rot_x(-pitch);
                        pts.push(proj_f(v));
                    }
                }
                let min_c = pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min) - 0.6;
                let max_c = pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max) + 0.6;
                let min_r = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min) - 0.6;
                let max_r = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max) + 0.6;

                // Verify every cell outside the projected prism bounding hull is empty.
                for r in 0..SEAL_GRID_ROWS {
                    for c in 0..SEAL_GRID_COLS {
                        let cell = buf.cell(c, r);
                        if (c as f32) < min_c
                            || (c as f32) > max_c
                            || (r as f32) < min_r
                            || (r as f32) > max_r
                        {
                            assert_eq!(
                                cell.glyph, ' ',
                                "cell ({c}, {r}) outside projected prism outline must be empty (pitch={pitch}, spin={spin})"
                            );
                        }
                        if !cell.is_motif {
                            assert!(TORUS_RAMP.contains(&cell.glyph));
                        }
                    }
                }

                // Motif rows: either all 3 complete & unaltered, or completely absent.
                let mut drawn_rows: Vec<String> = Vec::new();
                for r in 0..SEAL_GRID_ROWS {
                    let s: String = (0..SEAL_GRID_COLS)
                        .filter_map(|c| {
                            let cell = buf.cell(c, r);
                            cell.is_motif.then_some(cell.glyph)
                        })
                        .collect();
                    if !s.is_empty() {
                        drawn_rows.push(s);
                    }
                }
                assert!(
                    drawn_rows.is_empty() || drawn_rows == vec![" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "],
                    "motif was altered at pitch={pitch}, spin={spin}: {drawn_rows:?}"
                );

                // Independent front-face test via 2D cross product of 3 projected front-face vertices.
                let v0 = pts[0];
                let v1 = pts[1];
                let v2 = pts[2];
                // In screen space (+x right, +y down), counter-clockwise in XY (+y up) projects to negative cross when facing viewer.
                let cross = (v1.0 - v0.0) * (v2.1 - v0.1) - (v1.1 - v0.1) * (v2.0 - v0.0);
                if cross >= 0.0 {
                    assert!(
                        drawn_rows.is_empty(),
                        "back-facing medallion (cross={cross}) must not draw motif at pitch={pitch}, spin={spin}"
                    );
                }
            }
        }

        // Pure function of angle: returning to face-on reproduces the exact baseline picture.
        buf.rasterize_medallion(motif, 0.0, 0.0, 0.0, 0.0);
        assert_eq!(buf.cells(), baseline.as_slice());
    }

    #[::core::prelude::v1::test]
    fn medallion_grid_stays_inside_plate_rect_at_high_seat_counts() {
        for &(w, h) in &[(1360.0_f32, 1040.0_f32), (880.0_f32, 820.0_f32)] {
            for &count in &[7usize, 12, 18, 24] {
                let realm = fixture_realm(count, 0);
                let snap = NucleusSnapshot::default();
                let roster = build_roster(&snap, Some(&realm), false);
                let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), w, h);
                let mut hyst = LabelHysteresis::default();
                let (items, _) = build_scene_items(
                    &snap,
                    &roster,
                    SceneFrame {
                        camera: cam,
                        width: w,
                        height: h,
                        center_x: cx_pt,
                        center_y: cy_pt,
                        t: 15.0,
                        now_ms: 10_000,
                        reduced_motion: false,
                        demo: false,
                        selected: None,
                        wake_frames: &BTreeMap::new(),
                    },
                    &mut hyst,
                );
                for it in &items {
                    if let SceneKind::Daemon { plate_rect, .. } = &it.kind
                        && let Some((_, _, drawn_rect)) = medallion_cell_metrics(*plate_rect)
                    {
                        assert!(
                            drawn_rect.inside(
                                plate_rect.x0 - 0.1,
                                plate_rect.y0 - 0.1,
                                plate_rect.x1 + 0.1,
                                plate_rect.y1 + 0.1
                            ),
                            "medallion grid {drawn_rect:?} escaped plate_rect {plate_rect:?} at count={count} ({w}x{h})"
                        );
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn twelve_seat_revolution_keeps_labels_visible_stable_and_max_tilt_shows_all_names() {
        let realm = fixture_realm(12, 0);
        let snap = NucleusSnapshot::default();
        let roster = build_roster(&snap, Some(&realm), false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 1360.0, 1040.0);
        let mut hyst = LabelHysteresis::default();
        let mut prev_modes: HashMap<String, LabelMode> = HashMap::new();
        let mut transitions: HashMap<String, usize> = HashMap::new();

        let steps = 72usize;
        for step in 0..steps {
            let t = step as f32 * (210.0 / steps as f32);
            let (items, _) = build_scene_items(
                &snap,
                &roster,
                SceneFrame {
                    camera: cam,
                    width: 1360.0,
                    height: 1040.0,
                    center_x: cx_pt,
                    center_y: cy_pt,
                    t,
                    now_ms: 10_000,
                    reduced_motion: false,
                    demo: false,
                    selected: None,
                    wake_frames: &BTreeMap::new(),
                },
                &mut hyst,
            );
            let mut visible = 0usize;
            for it in &items {
                if let SceneKind::Daemon {
                    node, label_mode, ..
                } = &it.kind
                {
                    if *label_mode != LabelMode::Hidden {
                        visible += 1;
                    }
                    if let Some(&prev) = prev_modes.get(&node.slug)
                        && prev != *label_mode
                    {
                        *transitions.entry(node.slug.clone()).or_insert(0) += 1;
                    }
                    prev_modes.insert(node.slug.clone(), *label_mode);
                }
            }
            assert!(
                visible >= 10,
                "at 12 seats step={step} t={t}: expected >= 10 visible labels, got {visible}"
            );
        }
        for (slug, changes) in &transitions {
            assert!(
                *changes <= 2,
                "label `{slug}` flickered {changes} times in one revolution (max 2)"
            );
        }

        // At max tilt (70 deg), every daemon's name label is drawn.
        let max_tilt_cam = Camera {
            pitch: camera::MAX_PITCH,
            ..Camera::default()
        };
        let (cam70, cx70, cy70) = fitted_camera(max_tilt_cam, 1360.0, 1040.0);
        let mut hyst70 = LabelHysteresis::default();
        let (items70, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam70,
                width: 1360.0,
                height: 1040.0,
                center_x: cx70,
                center_y: cy70,
                t: 0.0,
                now_ms: 10_000,
                reduced_motion: false,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst70,
        );
        for it in &items70 {
            if let SceneKind::Daemon {
                node, label_mode, ..
            } = &it.kind
            {
                assert_ne!(
                    *label_mode,
                    LabelMode::Hidden,
                    "daemon `{}` name must be visible at max tilt (70°)",
                    node.slug
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn stage_offset_from_origin_keeps_local_bounds_and_hit_testing_consistent() {
        let realm = fixture_realm(7, 0);
        let snap = NucleusSnapshot::default();
        let roster = build_roster(&snap, Some(&realm), false);
        let origin_x = 140.0_f32;
        let origin_y = 95.0_f32;
        let width = 1000.0_f32;
        let height = 800.0_f32;
        let (cam, local_cx, local_cy) = fitted_camera(Camera::default(), width, height);
        let mut hyst = LabelHysteresis::default();
        let (items, hits) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width,
                height,
                center_x: local_cx,
                center_y: local_cy,
                t: 0.0,
                now_ms: 10_000,
                reduced_motion: true,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst,
        );
        for it in &items {
            if let SceneKind::Daemon {
                plate_rect,
                name_rect,
                ..
            } = &it.kind
            {
                assert!(plate_rect.inside(0.0, 0.0, width, height));
                if let Some(nr) = name_rect {
                    assert!(nr.inside(0.0, 0.0, width, height));
                }
            }
        }
        // Simulate a window click at (origin + local_pos) and subtract stage origin.
        let target = &roster.daemons[0];
        let local_p = cam.project(target.position(0.0, true), local_cx, local_cy);
        let window_click_x = origin_x + local_p.x;
        let window_click_y = origin_y + local_p.y;
        let picked = camera::pick_frontmost(
            window_click_x - origin_x,
            window_click_y - origin_y,
            hits.iter()
                .map(|h| (h.target.clone(), h.x, h.y, h.radius, h.depth)),
        );
        assert_eq!(picked, Some(HitTarget::Daemon(target.slug.clone())));
    }

    #[::core::prelude::v1::test]
    #[ignore = "timing benchmark; run explicitly with --ignored --nocapture"]
    fn bench_24_seat_frame_time_including_paint() {
        struct BenchView {
            snap: NucleusSnapshot,
            realm: Realm,
            measured_ms: Rc<Cell<Option<f64>>>,
        }
        impl Render for BenchView {
            fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let snap = self.snap.clone();
                let realm = self.realm.clone();
                let measured = self.measured_ms.clone();
                canvas(
                    |_, _, _| (),
                    move |bounds, _, win, cx| {
                        if measured.get().is_some() {
                            return;
                        }
                        let mut torus_buf = CharCellBuffer::for_torus();
                        let mut seal_buf = CharCellBuffer::for_medallion();
                        let mut glyph_cache = ShapedGlyphCache::default();
                        let mut hyst = LabelHysteresis::default();
                        let roster = build_roster(&snap, Some(&realm), false);
                        let bw = f32::from(bounds.size.width).max(1360.0);
                        let bh = f32::from(bounds.size.height).max(1040.0);
                        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), bw, bh);
                        // Warm glyph cache on frame 0.
                        let (warm_items, _) = build_scene_items(
                            &snap,
                            &roster,
                            SceneFrame {
                                camera: cam,
                                width: bw,
                                height: bh,
                                center_x: cx_pt,
                                center_y: cy_pt,
                                t: 0.0,
                                now_ms: 50_000,
                                reduced_motion: false,
                                demo: false,
                                selected: None,
                                wake_frames: &BTreeMap::new(),
                            },
                            &mut hyst,
                        );
                        paint_scene(
                            bounds,
                            cx_pt,
                            cy_pt,
                            &warm_items,
                            &cam,
                            &mut torus_buf,
                            &mut seal_buf,
                            &mut glyph_cache,
                            win,
                            cx,
                        );
                        let frames = 30usize;
                        let start = Instant::now();
                        for f in 0..frames {
                            let t = (f + 1) as f32 * 0.04;
                            let (items, _) = build_scene_items(
                                &snap,
                                &roster,
                                SceneFrame {
                                    camera: cam,
                                    width: bw,
                                    height: bh,
                                    center_x: cx_pt,
                                    center_y: cy_pt,
                                    t,
                                    now_ms: 50_000,
                                    reduced_motion: false,
                                    demo: false,
                                    selected: None,
                                    wake_frames: &BTreeMap::new(),
                                },
                                &mut hyst,
                            );
                            paint_scene(
                                bounds,
                                cx_pt,
                                cy_pt,
                                &items,
                                &cam,
                                &mut torus_buf,
                                &mut seal_buf,
                                &mut glyph_cache,
                                win,
                                cx,
                            );
                        }
                        let avg_ms = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
                        measured.set(Some(avg_ms));
                    },
                )
                .size_full()
            }
        }

        let realm = fixture_realm(24, 2);
        let snap = NucleusSnapshot {
            familiars: realm
                .daemons
                .iter()
                .enumerate()
                .map(|(i, d)| FamiliarRecord {
                    name: d.familiar.clone(),
                    kind: "local".into(),
                    created: i as i64,
                    revoked: None,
                    allowed: vec!["check".into()],
                })
                .collect(),
            ..NucleusSnapshot::default()
        };
        let measured_ms = Rc::new(Cell::new(None));
        let measured_out = measured_ms.clone();
        gpui_platform::headless().run(move |cx| {
            gpui_component::init(cx);
            let opts = options(1360.0, 1040.0, cx);
            let win = cx
                .open_window(opts, |_, cx| {
                    cx.new(|_| BenchView {
                        snap,
                        realm,
                        measured_ms,
                    })
                })
                .unwrap();
            let _ = win.update(cx, |_, w, _| w.refresh());
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
        let avg_ms = measured_out.get().expect("paint callback must run");
        println!("BENCH_24_SEATS_INCL_PAINT_MS={avg_ms:.3}");
    }

    #[::core::prelude::v1::test]
    fn all_eight_adversaries_stay_inside_floor_and_default_view() {
        let (cam, center_x, center_y) = fitted_camera(Camera::default(), 1440.0, 900.0);
        let count = 8;
        for step in 0..36 {
            let t = step as f32 * 3.0;
            for i in 0..count {
                let pos = adversary_pos(i, count, t, false);
                assert!(pos.x.hypot(pos.z) <= FLOOR_RADIUS);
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
            motif: ["       ".into(), "   B   ".into(), "       ".into()],
            accent: None,
            raised: false,
            revoked: false,
            allowed: vec![],
            active_runs: vec![],
            ended_count: 0,
            pending_petitions: 0,
            pending_petition_ids: vec![],
            possession: None,
            seat_angle: 0.0,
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
    fn seals_revolve_evenly_occlude_behind_torus_and_hit_testing_follows_motion() {
        let snap = NucleusSnapshot::default();
        let realm = fixture_realm(7, 0);
        let roster = build_roster(&snap, Some(&realm), false);
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 1280.0, 840.0);
        let core_proj = cam.project(Vec3::new(0.0, MAGUS_HEIGHT, 0.0), cx_pt, cy_pt);

        // 1. Even angular spacing at every sampled revolution time, and frozen under reduced motion.
        let expected_step = TAU / roster.daemons.len() as f32;
        for &t in &[0.0_f32, 25.0, 70.0, 130.0, 195.0] {
            for i in 0..roster.daemons.len() {
                let a0 = roster.daemons[i].angle_at(t, false);
                let a1 = roster.daemons[(i + 1) % roster.daemons.len()].angle_at(t, false);
                let diff = (a1 - a0).rem_euclid(TAU);
                assert!(
                    (diff - expected_step).abs() < 1e-4,
                    "uneven seat spacing at t={t}: got {diff}, expected {expected_step}"
                );
            }
            assert_eq!(
                roster.daemons[0].angle_at(0.0, true),
                roster.daemons[0].angle_at(t, true)
            );
        }

        // 2. Real depth occlusion: seals behind the torus draw before the torus; seals in front draw after.
        let mut saw_behind = false;
        let mut saw_front = false;
        for &t in &[0.0_f32, 40.0, 90.0] {
            let mut hyst = LabelHysteresis::default();
            let (items, _) = build_scene_items(
                &snap,
                &roster,
                SceneFrame {
                    camera: cam,
                    width: 1280.0,
                    height: 840.0,
                    center_x: cx_pt,
                    center_y: cy_pt,
                    t,
                    now_ms: 10_000,
                    reduced_motion: false,
                    demo: false,
                    selected: None,
                    wake_frames: &BTreeMap::new(),
                },
                &mut hyst,
            );
            let core_idx = items
                .iter()
                .position(|it| matches!(it.kind, SceneKind::Core { .. }))
                .expect("core must be in scene");
            for (idx, it) in items.iter().enumerate() {
                if let SceneKind::Daemon {
                    pos, behind_torus, ..
                } = &it.kind
                {
                    let d_proj = cam.project(*pos, cx_pt, cy_pt);
                    if d_proj.depth > core_proj.depth + 1.0 {
                        saw_behind = true;
                        assert!(*behind_torus);
                        assert!(
                            idx < core_idx,
                            "seal behind torus (idx={idx}) must draw before torus (core_idx={core_idx})"
                        );
                    } else if d_proj.depth < core_proj.depth - 1.0 {
                        saw_front = true;
                        assert!(!*behind_torus);
                        assert!(
                            idx > core_idx,
                            "seal in front of torus (idx={idx}) must draw after torus (core_idx={core_idx})"
                        );
                    }
                }
            }
        }
        assert!(saw_behind && saw_front);

        // 3. Hit-testing follows the moving seal as the seat ring revolves.
        let target_daemon = &roster.daemons[0];
        let p0 = cam.project(target_daemon.position(0.0, false), cx_pt, cy_pt);
        let p1 = cam.project(target_daemon.position(65.0, false), cx_pt, cy_pt);
        assert!(
            (p1.x - p0.x).hypot(p1.y - p0.y) > 80.0,
            "seal must move substantially over 65s of revolution"
        );
        let mut hyst0 = LabelHysteresis::default();
        let (_, hits_t0) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 1280.0,
                height: 840.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 0.0,
                now_ms: 10_000,
                reduced_motion: false,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst0,
        );
        let mut hyst1 = LabelHysteresis::default();
        let (_, hits_t1) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 1280.0,
                height: 840.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 65.0,
                now_ms: 10_000,
                reduced_motion: false,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst1,
        );
        let pick = |hits: &[HitCircle], x: f32, y: f32| {
            camera::pick_frontmost(
                x,
                y,
                hits.iter()
                    .map(|h| (h.target.clone(), h.x, h.y, h.radius, h.depth)),
            )
        };
        assert_eq!(
            pick(&hits_t0, p0.x, p0.y),
            Some(HitTarget::Daemon(target_daemon.slug.clone()))
        );
        assert_eq!(
            pick(&hits_t1, p1.x, p1.y),
            Some(HitTarget::Daemon(target_daemon.slug.clone()))
        );
        assert_ne!(
            pick(&hits_t1, p0.x, p0.y),
            Some(HitTarget::Daemon(target_daemon.slug.clone()))
        );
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
                held_by: vec!["floor".into()],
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
        let (cam, cx_pt, cy_pt) = fitted_camera(Camera::default(), 1000.0, 800.0);
        let mut hyst = LabelHysteresis::default();
        let (items, _) = build_scene_items(
            &snap,
            &roster,
            SceneFrame {
                camera: cam,
                width: 1000.0,
                height: 800.0,
                center_x: cx_pt,
                center_y: cy_pt,
                t: 7.5,
                now_ms: 10_000,
                reduced_motion: true,
                demo: false,
                selected: None,
                wake_frames: &BTreeMap::new(),
            },
            &mut hyst,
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
