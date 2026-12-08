use std::f32::consts::TAU;

fn pad_seven(row: &str) -> String {
    let mut chars: Vec<char> = row.chars().take(7).collect();
    while chars.len() < 7 {
        chars.push(' ');
    }
    chars.into_iter().collect()
}

/// Render the 13×5 character-cell daemon seal from a 7×3 motif, or a plain
/// 13×5 frame with `initial` centred when `motif` is `None`.
pub fn seal_with_initial(motif: Option<&[String; 3]>, initial: char) -> [String; 5] {
    let rows = match motif {
        Some(m) => [pad_seven(&m[0]), pad_seven(&m[1]), pad_seven(&m[2])],
        None => [
            "       ".to_string(),
            format!("   {initial}   "),
            "       ".to_string(),
        ],
    };
    [
        "  ╭───────╮  ".to_string(),
        format!(" ╱ {} ╲ ", rows[0]),
        format!("│  {}  │", rows[1]),
        format!(" ╲ {} ╱ ", rows[2]),
        "  ╰───────╯  ".to_string(),
    ]
}

/// Render the style guide's 13×5 frame. `None` produces a plain frame.
pub fn seal(motif: Option<&[String; 3]>) -> [String; 5] {
    seal_with_initial(motif, '·')
}

/// Project a tilted torus into 31×11 character cells (port of
/// `desktop/src/board_art.rs::core`).
pub fn core_torus(frame: u32, mark: char) -> String {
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
    cells
        .map(|r| r.iter().collect::<String>())
        .join("\n")
}
