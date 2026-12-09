//! Perspective camera and 3D projection shared by the nucleus home and
//! future 3D views (such as the run explorer).
//!
//! Uses a right-handed world space (+X right, +Y up, +Z away from viewer at
//! yaw=0, pitch=0) with yaw around Y, pitch around X, and perspective scale
//! `s = F / (D + depth)` where `F = 1300` and `D = 1500` by default.

pub const DEFAULT_FOCAL: f32 = 1300.0;
pub const DEFAULT_DIST: f32 = 1500.0;
pub const DEFAULT_YAW: f32 = -0.6;
pub const DEFAULT_PITCH: f32 = 0.38;

pub const MIN_PITCH: f32 = -0.2;
pub const MAX_PITCH: f32 = 1.35;
pub const MIN_DIST: f32 = 700.0;
pub const MAX_DIST: f32 = 3200.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }

    pub fn rot_y(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x * c + self.z * s, self.y, -self.x * s + self.z * c)
    }

    pub fn rot_x(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x, self.y * c - self.z * s, self.y * s + self.z * c)
    }

    #[allow(dead_code)]
    pub fn rot_z(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x * c - self.y * s, self.x * s + self.y * c, self.z)
    }

    #[allow(dead_code)]
    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projected {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub depth: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub focal: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: DEFAULT_YAW,
            pitch: DEFAULT_PITCH,
            dist: DEFAULT_DIST,
            focal: DEFAULT_FOCAL,
        }
    }
}

impl Camera {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn orbit_drag(&mut self, dx: f32, dy: f32, tilt_only: bool) {
        if !tilt_only {
            self.yaw += dx * 0.006;
        }
        self.pitch = (self.pitch + dy * 0.004).clamp(MIN_PITCH, MAX_PITCH);
    }

    pub fn turn(&mut self, delta_yaw: f32) {
        self.yaw += delta_yaw;
    }

    pub fn tilt(&mut self, delta_pitch: f32) {
        self.pitch = (self.pitch + delta_pitch).clamp(MIN_PITCH, MAX_PITCH);
    }

    pub fn zoom(&mut self, delta_dist: f32) {
        self.dist = (self.dist + delta_dist).clamp(MIN_DIST, MAX_DIST);
    }

    /// Transform a world point into camera space (yaw around Y, then pitch around X).
    pub fn view_space(&self, p: Vec3) -> Vec3 {
        p.rot_y(self.yaw).rot_x(self.pitch)
    }

    /// Project a world point onto a viewport of `(width, height)` centered at `(cx, cy)`.
    pub fn project(&self, p: Vec3, center_x: f32, center_y: f32) -> Projected {
        let q = self.view_space(p);
        let denom = (self.dist + q.z).max(1.0);
        let scale = self.focal / denom;
        Projected {
            x: center_x + q.x * scale,
            y: center_y - q.y * scale,
            scale,
            depth: q.z,
        }
    }
}

/// Depth fade from the style guide: `clamp(0.7 - depth / 900, 0.38, 1.0)`.
pub fn depth_fade(depth: f32) -> f32 {
    (0.7 - depth / 900.0).clamp(0.38, 1.0)
}

/// An inclined circular or elliptical orbit around the origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orbit {
    pub rx: f32,
    pub rz: f32,
    pub inclination: f32,
    pub node: f32,
}

impl Orbit {
    #[allow(dead_code)]
    pub const fn circle(radius: f32, inclination: f32, node: f32) -> Self {
        Self {
            rx: radius,
            rz: radius,
            inclination,
            node,
        }
    }

    pub const fn ellipse(rx: f32, rz: f32, inclination: f32, node: f32) -> Self {
        Self {
            rx,
            rz,
            inclination,
            node,
        }
    }

    pub fn point_at(&self, angle: f32) -> Vec3 {
        let (s, c) = angle.sin_cos();
        Vec3::new(self.rx * c, 0.0, self.rz * s)
            .rot_x(self.inclination)
            .rot_y(self.node)
    }
}

/// Sort indices back-to-front (largest depth first) for painter's algorithm.
/// NaN depths are pushed to the back.
pub fn sort_back_to_front<T>(items: &mut [T], depth_of: impl Fn(&T) -> f32) {
    items.sort_by(|a, b| depth_of(b).total_cmp(&depth_of(a)));
}

/// Pick the closest (smallest depth) hit target within its screen radius.
pub fn pick_frontmost<T>(
    cursor_x: f32,
    cursor_y: f32,
    targets: impl IntoIterator<Item = (T, f32, f32, f32, f32)>,
) -> Option<T> {
    let mut best: Option<(f32, T)> = None;
    for (item, x, y, radius, depth) in targets {
        let dist = (x - cursor_x).hypot(y - cursor_y);
        if dist <= radius && best.as_ref().is_none_or(|(best_z, _)| depth < *best_z) {
            best = Some((depth, item));
        }
    }
    best.map(|(_, item)| item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn origin_projects_to_viewport_center_with_focal_over_dist() {
        let cam = Camera::default();
        let p = cam.project(Vec3::ZERO, 600.0, 400.0);
        assert!((p.x - 600.0).abs() < 1e-4);
        assert!((p.y - 400.0).abs() < 1e-4);
        assert!((p.scale - DEFAULT_FOCAL / DEFAULT_DIST).abs() < 1e-5);
        assert!(p.depth.abs() < 1e-5);
    }

    #[test]
    fn closer_points_are_larger_and_brighter_than_farther_points() {
        let cam = Camera {
            yaw: 0.0,
            pitch: 0.0,
            dist: DEFAULT_DIST,
            focal: DEFAULT_FOCAL,
        };
        let near = cam.project(Vec3::new(0.0, 0.0, -300.0), 500.0, 500.0);
        let far = cam.project(Vec3::new(0.0, 0.0, 300.0), 500.0, 500.0);
        assert!(near.depth < far.depth);
        assert!(near.scale > far.scale);
        assert!(depth_fade(near.depth) > depth_fade(far.depth));
    }

    #[test]
    fn depth_fade_matches_guide_bounds() {
        assert!((depth_fade(0.0) - 0.7).abs() < 1e-5);
        assert!((depth_fade(-900.0) - 1.0).abs() < 1e-5);
        assert!((depth_fade(900.0) - 0.38).abs() < 1e-5);
        assert!((depth_fade(300.0) - (0.7_f32 - 300.0 / 900.0).clamp(0.38, 1.0)).abs() < 1e-5);
    }

    #[test]
    fn rotations_and_circular_orbits_preserve_radius() {
        let orbit = Orbit::circle(430.0, 0.75, 1.9);
        for step in 0..16 {
            let angle = step as f32 / 16.0 * TAU;
            let p = orbit.point_at(angle);
            assert!((p.length() - 430.0).abs() < 1e-3);
            let cam = Camera::default();
            assert!((cam.view_space(p).length() - 430.0).abs() < 1e-3);
        }
    }

    #[test]
    fn painter_sort_draws_farthest_first_and_pick_selects_frontmost() {
        let mut items = [("near", -200.0_f32), ("far", 400.0), ("mid", 50.0)];
        sort_back_to_front(&mut items, |item| item.1);
        let order: Vec<&str> = items.iter().map(|i| i.0).collect();
        assert_eq!(order, ["far", "mid", "near"]);

        let hit = pick_frontmost(
            100.0,
            100.0,
            [
                ("far", 102.0, 100.0, 40.0, 300.0),
                ("near", 105.0, 100.0, 40.0, -150.0),
                ("miss", 200.0, 200.0, 10.0, -500.0),
            ],
        );
        assert_eq!(hit, Some("near"));
    }

    #[test]
    fn camera_clamps_pitch_and_zoom_and_resets() {
        let mut cam = Camera::default();
        cam.tilt(10.0);
        assert_eq!(cam.pitch, MAX_PITCH);
        cam.tilt(-10.0);
        assert_eq!(cam.pitch, MIN_PITCH);
        cam.zoom(-10_000.0);
        assert_eq!(cam.dist, MIN_DIST);
        cam.zoom(10_000.0);
        assert_eq!(cam.dist, MAX_DIST);
        cam.turn(1.0);
        cam.reset();
        assert_eq!(cam, Camera::default());
    }
}
