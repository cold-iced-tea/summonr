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
            pitch: 0.38,
            dist: 1500.0,
        }
    }
}

impl Camera {
    pub fn turn(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-0.2, 1.35);
    }

    pub fn zoom(&mut self, d: f32) {
        self.dist = (self.dist + d).clamp(700.0, 3200.0);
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

pub fn project(cam: &Camera, p: [f32; 3], w: f32, h: f32) -> Projected {
    let [x, y, depth] = rotate_x(rotate_y(p, cam.yaw), cam.pitch);
    // Clip bodies and orbit segments at the near plane before handing them to the painter.
    let distance = cam.dist + depth;
    let scale = if distance > 50.0 {
        1300.0 / distance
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
