//! Character-cell artwork for the board header.
use std::f32::consts::TAU;

/// The plate brightens in two stages. The eccentric ring takes up its slack,
/// pauses at a tooth, then seats at frame zero, its normal resting position.
pub fn awakening(frame: u8) -> (f32, u32) {
    let stops = [
        (0, 0.16, 26.),
        (6, 0.34, 27.),
        (10, 0.34, 27.),
        (15, 0.57, 29.),
        (18, 0.56, 28.),
        (23, 0.56, 28.),
        (36, 0.96, 32.),
        (42, 1., 32.),
    ];
    for pair in stops.windows(2) {
        let [(a, light, angle), (b, next_light, next_angle)] = [pair[0], pair[1]];
        if frame <= b {
            let t = (frame - a) as f32 / (b - a) as f32;
            return (
                light + (next_light - light) * t,
                ((angle + (next_angle - angle) * t).round() as u32) % 32,
            );
        }
    }
    (1., 0)
}

pub fn lit_ink(ink: u32, light: f32) -> u32 {
    if light >= 1. {
        return ink;
    }
    let channel = |shift: u32| (((ink >> shift) & 255) as f32 * light).round() as u32;
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub const AWAKE: u8 = 42;

/// Fine orbital lines engraved around the character-cell ring. Coordinates
/// are local to the masthead so the composition survives window resizing.
pub fn sky(bounds: gpui::Bounds<gpui::Pixels>, window: &mut gpui::Window) {
    use gpui::{Bounds, PathBuilder, fill, point, px, rgb, size};

    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let center = (w - 86., h * 0.5);
    let at = |x, y| bounds.origin + point(px(x), px(y));
    // The two arcs share a focus and diverge toward the edge of the plate.
    for (radius, height, slope, ink) in [(158., 32., -0.23, 0x3a452e), (189., 38., -0.23, 0x26301f)]
    {
        let mut pen = PathBuilder::stroke(px(0.8));
        for i in 0..=112 {
            let phase = i as f32 / 112. * TAU;
            let x = radius * phase.cos();
            let p = at(center.0 + x, center.1 + height * phase.sin() + slope * x);
            if i == 0 {
                pen.move_to(p);
            } else {
                pen.line_to(p);
            }
        }
        if let Ok(path) = pen.build() {
            window.paint_path(path, rgb(ink));
        }
    }
    // Fixed stars stay still while the core turns. Vary their magnitude
    // sparingly so the constellations used for actual records stand apart.
    for (x, y, r) in [
        (0.06, 0.15, 1.),
        (0.18, 0.83, 0.8),
        (0.32, 0.09, 0.8),
        (0.44, 0.89, 1.),
        (0.55, 0.13, 1.),
        (0.63, 0.72, 0.8),
        (0.71, 0.25, 1.4),
        (0.78, 0.84, 1.),
        (0.94, 0.17, 1.3),
        (0.98, 0.71, 0.8),
    ] {
        window.paint_quad(fill(
            Bounds::new(at(w * x, h * y), size(px(r * 1.6), px(r * 1.6))),
            rgb(0x92a676),
        ));
    }
}

/// Project a tilted torus into character cells. Depth picks the visible
/// surface and the surface normal picks the ink density at that cell.
pub fn core(frame: u32, mark: char) -> String {
    const WIDTH: usize = 31;
    const HEIGHT: usize = 11;
    let mut cells = [[' '; WIDTH]; HEIGHT];
    let mut depth = [[f32::NEG_INFINITY; WIDTH]; HEIGHT];
    let phase = (frame % 32) as f32 * TAU / 32.;
    let (tilt_sin, tilt_cos) = (0.68 + 0.32 * phase.sin()).sin_cos();
    let (roll_sin, roll_cos) = (0.35 + 0.55 * phase.cos()).sin_cos();
    let ink = ['·', ':', '░', '▒', '▓', '█'];
    for i in 0..96 {
        let (s, c) = (i as f32 * TAU / 96.).sin_cos();
        for j in 0..20 {
            let (v, u) = (j as f32 * TAU / 20.).sin_cos();
            let radius = 1.0 + 0.24 * u;
            let x = radius * c;
            let y = radius * s * tilt_cos - 0.24 * v * tilt_sin;
            let z = radius * s * tilt_sin + 0.24 * v * tilt_cos;
            let col = (15. + (x * roll_cos - y * roll_sin) * 11.).round() as usize;
            let row = (5. + (x * roll_sin + y * roll_cos) * 4.).round() as usize;
            if row < HEIGHT && col < WIDTH && z > depth[row][col] {
                depth[row][col] = z;
                let light = (0.48 - 0.32 * c * u - 0.19 * s * u + 0.3 * v).clamp(0., 1.);
                cells[row][col] = ink[(light * 5.).round() as usize];
            }
        }
    }
    cells[5][15] = mark;
    cells.map(|r| r.iter().collect::<String>()).join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orbit_loops_on_a_fixed_grid() {
        assert_eq!(core(0, '?'), core(32, '?'));
        assert_ne!(core(0, '◇'), core(8, '◇'));
        assert!(core(0, '?').lines().all(|line| line.chars().count() == 31));
        assert_eq!(
            core(0, '?').lines().nth(5).unwrap().chars().nth(15),
            Some('?')
        );
    }
}
