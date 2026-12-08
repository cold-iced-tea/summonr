/// The point the camera turns around: between the nucleus and the plain.
pub const LOOK_Y: f32 = -560.0;
/// The graveyard: an endless plain below the nucleus.
pub const PLAIN_Y: f32 = -1250.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: -0.6,
            pitch: 0.42,
            dist: 2600.0,
        }
    }
}

impl Camera {
    pub fn turn(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(0.12, 1.35);
    }

    pub fn zoom(&mut self, d: f32) {
        self.dist = (self.dist + d).clamp(900.0, 6000.0);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projected {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub depth: f32,
}

pub(crate) fn rotate_x([x, y, z]: [f32; 3], angle: f32) -> [f32; 3] {
    let (sin, cos) = angle.sin_cos();
    [x, y * cos - z * sin, y * sin + z * cos]
}

pub(crate) fn rotate_y([x, y, z]: [f32; 3], angle: f32) -> [f32; 3] {
    let (sin, cos) = angle.sin_cos();
    [x * cos + z * sin, y, -x * sin + z * cos]
}

/// Frames by the window's height, so the scene keeps its proportions on any screen.
pub fn project(cam: &Camera, [px, py, pz]: [f32; 3], w: f32, h: f32) -> Projected {
    let [x, y, depth] = rotate_x(rotate_y([px, py - LOOK_Y, pz], cam.yaw), cam.pitch);
    // Clip bodies and orbit segments at the near plane before handing them to the painter.
    let distance = cam.dist + depth;
    let scale = if distance > 50.0 {
        1.1 * h / distance
    } else {
        0.0
    };
    Projected {
        x: w / 2.0 + x * scale,
        y: h / 2.0 - y * scale,
        scale,
        depth,
    }
}
