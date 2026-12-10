//! Isoluminant OKLCH palette and dual-polarity "Lit Keycap" patina shader math
//! calibrated for `#090b09` (OKLCH L=0.147, C=0.006, h=145°).

/// Six strictly isoluminant hues (OKLCH L=0.720, ΔE00 >= 17.2) avoiding
/// chromostereopsis (no 450nm deep blue or 700nm deep red) and small-field tritanopia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteHue {
    /// Core / Execution / Proof Goal (25°, coral-vermilion `#EA8079`)
    Core,
    /// Mutating / IO / UI / Tactic Step (72°, amber-gold `#CF9540`)
    Mutating,
    /// Verified / Pure / Lemma Pass (148°, emerald `#4CB872`)
    Verified,
    /// Async / Network / External (202°, cyan-teal `#1AB5C4`)
    External,
    /// Types / Schema / Invariant / Foundations (242°, cerulean-azure `#5BA4F2`)
    Foundations,
    /// Authority / Macro / AI Agent (312°, bichromatic orchid `#CA85EB`)
    Authority,
    /// Neutral context / docs (145°, subtle green-tinted silver)
    Neutral,
}

impl PaletteHue {
    pub const fn hue_deg(self) -> f32 {
        match self {
            Self::Core => 25.0,
            Self::Mutating => 72.0,
            Self::Verified => 148.0,
            Self::External => 202.0,
            Self::Foundations => 242.0,
            Self::Authority => 312.0,
            Self::Neutral => 145.0,
        }
    }

    pub const fn is_neutral(self) -> bool {
        matches!(self, Self::Neutral)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeycapColors {
    pub plate_hex: u32,
    pub border_hex: u32,
    pub fg_hex: u32,
}

fn linear_to_srgb_channel(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Convert OKLCH `(L, C, h_deg)` to packed 24-bit sRGB `0xRRGGBB` using Björn Ottosson's exact matrix.
pub fn oklch_to_hex(l: f32, c: f32, h_deg: f32) -> u32 {
    let h = h_deg.to_radians();
    let a = c * h.cos();
    let b = c * h.sin();

    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_35 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;

    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;

    let r = 4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3;
    let g = -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3;
    let bl = -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3;

    let rb = linear_to_srgb_channel(r) as u32;
    let gb = linear_to_srgb_channel(g) as u32;
    let bb = linear_to_srgb_channel(bl) as u32;
    (rb << 16) | (gb << 8) | bb
}

/// Exact dual-polarity "Lit Keycap" patina mapping for `#090b09`.
///
/// `patina` in `[0.0, 1.0]`: `0.0` = ancient/stale context, `1.0` = fresh active commit/step.
/// - Fresh bright plates (`L_plate > 0.54`): dark `#090b09` ink stamped into a glowing keycap.
/// - Stale dark plates (`L_plate <= 0.54`): high-L tinted ink preserving hue without fading to gray.
pub fn keycap_patina_colors(hue: PaletteHue, patina: f32) -> KeycapColors {
    let p_curved = patina.clamp(0.0, 1.0).powf(1.65);
    let h = hue.hue_deg();
    let c_scale = if hue.is_neutral() { 0.12 } else { 1.0 };

    let l_plate = 0.24 + (0.74 - 0.24) * p_curved;
    let c_plate = (0.048 + (0.130 - 0.048) * p_curved) * c_scale;

    let l_border = 0.32 + (0.90 - 0.32) * p_curved;
    let c_border = (0.055 + (0.110 - 0.055) * p_curved) * c_scale;

    let (l_fg, c_fg) = if l_plate > 0.54 {
        (0.147, 0.006)
    } else {
        (l_plate + 0.38, 0.075 * c_scale)
    };

    KeycapColors {
        plate_hex: oklch_to_hex(l_plate, c_plate, h),
        border_hex: oklch_to_hex(l_border, c_border, h),
        fg_hex: oklch_to_hex(l_fg, c_fg, h),
    }
}

/// Primary isoluminant stroke color for splines & edges (`OKLCH L=0.720`).
pub fn edge_hex(hue: PaletteHue) -> u32 {
    let c = if hue.is_neutral() { 0.015 } else { 0.125 };
    oklch_to_hex(0.72, c, hue.hue_deg())
}
