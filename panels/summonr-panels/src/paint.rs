use gpui::{prelude::*, *};
use panels_model::nucleus::{Body, Drawing, Font, Ink, NucleusScene};
use panels_model::strand::{StrandScene, StrandTarget};

#[derive(Clone)]
pub struct PanelFonts {
    pub display: SharedString,
    pub small_caps: SharedString,
    pub mono: SharedString,
}

impl Global for PanelFonts {}

impl PanelFonts {
    fn font_for(&self, font: Font) -> SharedString {
        match font {
            Font::Display => self.display.clone(),
            Font::SmallCaps => self.small_caps.clone(),
            Font::Mono => self.mono.clone(),
        }
    }
}

const MAX_DASH_SEGMENTS: usize = 4096;

fn safe_alpha(alpha: f32) -> f32 {
    if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn color(ink: Ink, alpha: f32) -> Rgba {
    Rgba {
        a: safe_alpha(alpha),
        ..rgb(ink.hex())
    }
}

fn hex_color(hex: u32, alpha: f32) -> Rgba {
    Rgba {
        a: safe_alpha(alpha),
        ..rgb(hex)
    }
}

fn is_bidi_or_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Strip ANSI escape sequences, C0/C1 control characters, BiDi overrides, and
/// invisible formatting codepoints before shaping text for GPUI.
pub(crate) fn sanitize_panel_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI: parameter/intermediate bytes 0x20..=0x3F, final 0x40..=0x7E
                    for ch in chars.by_ref() {
                        if ('\u{0040}'..='\u{007E}').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: terminated by BEL or ST (ESC \)
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if matches!(c, '\n' | '\r' | '\t') {
            out.push(' ');
            continue;
        }
        if c.is_control() || is_bidi_or_invisible(c) {
            continue;
        }
        out.push(c);
    }
    out
}

pub(crate) fn valid_dot(at: [f32; 2], radius: f32) -> bool {
    at[0].is_finite() && at[1].is_finite() && radius.is_finite() && radius > 0.0
}

pub(crate) fn valid_rect(at: [f32; 2], size: [f32; 2]) -> bool {
    at[0].is_finite()
        && at[1].is_finite()
        && size[0].is_finite()
        && size[1].is_finite()
        && size[0] > 0.0
        && size[1] > 0.0
}

pub(crate) fn valid_text_geom(at: [f32; 2], size: f32) -> bool {
    at[0].is_finite() && at[1].is_finite() && size.is_finite() && size > 0.0
}

pub(crate) fn compute_dash_segments(
    points: &[[f32; 2]],
    dash: [f32; 2],
) -> Vec<([f32; 2], [f32; 2])> {
    let [on, off] = dash;
    let period = on + off;
    if !on.is_finite()
        || !off.is_finite()
        || !period.is_finite()
        || on <= 0.0
        || off < 0.0
        || period <= 0.0
    {
        return Vec::new();
    }
    let mut segs = Vec::new();
    for line in points.windows(2) {
        let [x, y] = line[0];
        let [x2, y2] = line[1];
        if !x.is_finite() || !y.is_finite() || !x2.is_finite() || !y2.is_finite() {
            continue;
        }
        let dx = x2 - x;
        let dy = y2 - y;
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 0.0 {
            continue;
        }
        let mut at = 0.0_f32;
        while at < len && segs.len() < MAX_DASH_SEGMENTS {
            let end = (at + on).min(len);
            let t0 = at / len;
            let t1 = end / len;
            let p0 = [x + dx * t0, y + dy * t0];
            let p1 = [x + dx * t1, y + dy * t1];
            if p0[0].is_finite() && p0[1].is_finite() && p1[0].is_finite() && p1[1].is_finite() {
                segs.push((p0, p1));
            }
            let next_at = at + period;
            if !next_at.is_finite() || next_at <= at {
                break;
            }
            at = next_at;
        }
        if segs.len() >= MAX_DASH_SEGMENTS {
            break;
        }
    }
    segs
}

fn paint_path(
    window: &mut Window,
    origin: Point<Pixels>,
    points: &[[f32; 2]],
    width: f32,
    dash: Option<[f32; 2]>,
    color: Rgba,
) {
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || !color.a.is_finite() || color.a <= 0.0 {
        return;
    }
    let mut pen = PathBuilder::stroke(px(width));
    let mut has_segment = false;
    if let Some(dash) = dash {
        let segs = compute_dash_segments(points, dash);
        if segs.is_empty() {
            return;
        }
        for ([x0, y0], [x1, y1]) in segs {
            pen.move_to(origin + point(px(x0), px(y0)));
            pen.line_to(origin + point(px(x1), px(y1)));
            has_segment = true;
        }
    } else {
        let mut pen_down = false;
        for &[x, y] in points {
            if !x.is_finite() || !y.is_finite() {
                pen_down = false;
                continue;
            }
            if !pen_down {
                pen.move_to(origin + point(px(x), px(y)));
                pen_down = true;
            } else {
                pen.line_to(origin + point(px(x), px(y)));
                has_segment = true;
            }
        }
    }
    if has_segment {
        if let Ok(path) = pen.build() {
            window.paint_path(path, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_keycap(
    window: &mut Window,
    cx: &mut App,
    origin: Point<Pixels>,
    fonts: &PanelFonts,
    item_alpha: f32,
    at: [f32; 2],
    dims: [f32; 2],
    plate_hex: u32,
    border_hex: u32,
    fg_hex: u32,
    glyph: &str,
    font_size: f32,
) {
    let alpha = safe_alpha(item_alpha);
    if alpha <= 0.0 || !valid_rect(at, dims) {
        return;
    }
    let [x, y] = at;
    let [w, h] = dims;
    let rect = Bounds::new(
        origin + point(px(x - w * 0.5), px(y - h * 0.5)),
        size(px(w), px(h)),
    );
    window.paint_quad(quad(
        rect,
        Corners::all(px(4.0)),
        hex_color(plate_hex, 0.96 * alpha),
        Edges::all(px(1.2)),
        hex_color(border_hex, alpha),
        BorderStyle::Solid,
    ));
    if font_size.is_finite() && font_size > 0.0 {
        let text = sanitize_panel_text(glyph);
        if !text.is_empty() {
            let run = TextRun {
                len: text.len(),
                font: font(fonts.font_for(Font::Mono)),
                color: hex_color(fg_hex, alpha).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window
                .text_system()
                .shape_line(text.into(), px(font_size), &[run], None);
            let _ = line.paint(
                origin + point(px(x) - line.width / 2.0, px(y - font_size * 0.65)),
                px(font_size),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }
}

fn paint_dot(window: &mut Window, origin: Point<Pixels>, at: [f32; 2], radius: f32, fill_color: Rgba) {
    if !valid_dot(at, radius) || fill_color.a <= 0.0 {
        return;
    }
    let [x, y] = at;
    let diameter = px(radius * 2.0);
    window.paint_quad(
        fill(
            Bounds::new(
                origin + point(px(x - radius), px(y - radius)),
                size(diameter, diameter),
            ),
            fill_color,
        )
        .corner_radii(px(radius)),
    );
}

fn paint_quad_rect(
    window: &mut Window,
    origin: Point<Pixels>,
    at: [f32; 2],
    dims: [f32; 2],
    fill_color: Rgba,
) {
    if !valid_rect(at, dims) || fill_color.a <= 0.0 {
        return;
    }
    let [x, y] = at;
    let [w, h] = dims;
    window.paint_quad(fill(
        Bounds::new(origin + point(px(x), px(y)), size(px(w), px(h))),
        fill_color,
    ));
}

#[allow(clippy::too_many_arguments)]
fn paint_text(
    window: &mut Window,
    cx: &mut App,
    origin: Point<Pixels>,
    fonts: &PanelFonts,
    at: [f32; 2],
    raw_text: &str,
    text_color: Rgba,
    face: Font,
    size: f32,
    centered: bool,
) {
    if !valid_text_geom(at, size) || text_color.a <= 0.0 {
        return;
    }
    let text = sanitize_panel_text(raw_text);
    if text.is_empty() {
        return;
    }
    let [x, y] = at;
    let run = TextRun {
        len: text.len(),
        font: font(fonts.font_for(face)),
        color: text_color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.into(), px(size), &[run], None);
    let dx = if centered { line.width / 2.0 } else { px(0.0) };
    let _ = line.paint(
        origin + point(px(x) - dx, px(y - size)),
        px(size),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

pub fn render_scene(
    scene: std::rc::Rc<NucleusScene>,
    selected: Option<Body>,
    fonts: PanelFonts,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            window.paint_quad(fill(bounds, rgb(Ink::Paper.hex())));
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let origin = bounds.origin;
                for item in &scene.items {
                    let selected = selected.is_some() && selected == item.body;
                    for drawing in &item.drawings {
                        match drawing {
                            Drawing::Path {
                                points,
                                ink,
                                alpha,
                                width,
                                dash,
                            } => {
                                let emphasized =
                                    selected && matches!(item.body, Some(Body::Ember(_)));
                                let color = if emphasized {
                                    color(Ink::Violet, 0.9)
                                } else {
                                    color(*ink, item.alpha * alpha)
                                };
                                paint_path(window, origin, points, *width, *dash, color);
                            }
                            Drawing::HexPath {
                                points,
                                hex,
                                alpha,
                                width,
                                dash,
                            } => {
                                paint_path(
                                    window,
                                    origin,
                                    points,
                                    *width,
                                    *dash,
                                    hex_color(*hex, item.alpha * alpha),
                                );
                            }
                            Drawing::Keycap {
                                at,
                                size: dims,
                                plate_hex,
                                border_hex,
                                fg_hex,
                                glyph,
                                font_size,
                            } => {
                                paint_keycap(
                                    window,
                                    cx,
                                    origin,
                                    &fonts,
                                    item.alpha,
                                    *at,
                                    *dims,
                                    *plate_hex,
                                    *border_hex,
                                    *fg_hex,
                                    glyph,
                                    *font_size,
                                );
                            }
                            Drawing::Dot { at, radius, ink } => {
                                paint_dot(window, origin, *at, *radius, color(*ink, item.alpha));
                            }
                            Drawing::Quad {
                                origin: pos,
                                size: dims,
                                ink,
                            } => {
                                paint_quad_rect(
                                    window,
                                    origin,
                                    *pos,
                                    *dims,
                                    color(*ink, item.alpha),
                                );
                            }
                            Drawing::Text {
                                at,
                                text,
                                ink,
                                font: face,
                                size,
                                centered,
                            } => {
                                let emphasized = selected
                                    && matches!(item.body, Some(Body::Familiar(_)))
                                    && *ink == Ink::Dim;
                                let ink = if emphasized { Ink::Violet } else { *ink };
                                paint_text(
                                    window,
                                    cx,
                                    origin,
                                    &fonts,
                                    *at,
                                    text,
                                    color(ink, item.alpha),
                                    *face,
                                    *size,
                                    *centered,
                                );
                            }
                        }
                    }
                }
            });
        },
    )
    .absolute()
    .size_full()
}

pub fn render_strand_scene(
    scene: std::rc::Rc<StrandScene>,
    selected: Option<StrandTarget>,
    fonts: PanelFonts,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            window.paint_quad(fill(bounds, rgb(Ink::Paper.hex())));
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let origin = bounds.origin;
                for item in &scene.items {
                    let is_sel = selected.is_some() && selected == item.target;
                    if is_sel && item.hit_radius.is_finite() && item.hit_radius >= 0.0 {
                        let r = (item.hit_radius + 4.0).max(16.0);
                        paint_dot(window, origin, item.centre, r, color(Ink::Violet, 0.16));
                    }
                    for drawing in &item.drawings {
                        match drawing {
                            Drawing::Path {
                                points,
                                ink,
                                alpha,
                                width,
                                dash,
                            } => {
                                paint_path(
                                    window,
                                    origin,
                                    points,
                                    *width,
                                    *dash,
                                    color(*ink, item.alpha * alpha),
                                );
                            }
                            Drawing::HexPath {
                                points,
                                hex,
                                alpha,
                                width,
                                dash,
                            } => {
                                paint_path(
                                    window,
                                    origin,
                                    points,
                                    *width,
                                    *dash,
                                    hex_color(*hex, item.alpha * alpha),
                                );
                            }
                            Drawing::Keycap {
                                at,
                                size: dims,
                                plate_hex,
                                border_hex,
                                fg_hex,
                                glyph,
                                font_size,
                            } => {
                                paint_keycap(
                                    window,
                                    cx,
                                    origin,
                                    &fonts,
                                    item.alpha,
                                    *at,
                                    *dims,
                                    *plate_hex,
                                    *border_hex,
                                    *fg_hex,
                                    glyph,
                                    *font_size,
                                );
                            }
                            Drawing::Dot { at, radius, ink } => {
                                paint_dot(window, origin, *at, *radius, color(*ink, item.alpha));
                            }
                            Drawing::Quad {
                                origin: pos,
                                size: dims,
                                ink,
                            } => {
                                paint_quad_rect(
                                    window,
                                    origin,
                                    *pos,
                                    *dims,
                                    color(*ink, item.alpha),
                                );
                            }
                            Drawing::Text {
                                at,
                                text,
                                ink,
                                font: face,
                                size,
                                centered,
                            } => {
                                let ink = if is_sel { Ink::ApricotBright } else { *ink };
                                paint_text(
                                    window,
                                    cx,
                                    origin,
                                    &fonts,
                                    *at,
                                    text,
                                    color(ink, item.alpha),
                                    *face,
                                    *size,
                                    *centered,
                                );
                            }
                        }
                    }
                }
            });
        },
    )
    .absolute()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{
        compute_dash_segments, safe_alpha, sanitize_panel_text, valid_dot, valid_rect,
        valid_text_geom, MAX_DASH_SEGMENTS,
    };

    #[test]
    fn r24_0001_dash_rejects_non_positive_non_finite_and_caps_segments() {
        let line = [[0.0_f32, 0.0], [100.0, 0.0]];
        assert!(compute_dash_segments(&line, [0.0, 0.0]).is_empty());
        assert!(compute_dash_segments(&line, [1.0, -1.0]).is_empty());
        assert!(compute_dash_segments(&line, [-2.0, 4.0]).is_empty());
        assert!(compute_dash_segments(&line, [2.0, -0.5]).is_empty());
        assert!(compute_dash_segments(&line, [f32::NAN, 1.0]).is_empty());
        assert!(compute_dash_segments(&line, [1.0, f32::INFINITY]).is_empty());

        // Zero-length segment must not divide 0.0 / 0.0 -> NaN.
        let zero = [[5.0_f32, 5.0], [5.0, 5.0]];
        assert!(compute_dash_segments(&zero, [2.0, 2.0]).is_empty());

        // Non-finite endpoint skipped cleanly.
        let bad_pts = [[0.0_f32, 0.0], [f32::NAN, 10.0], [10.0, 10.0]];
        assert!(compute_dash_segments(&bad_pts, [2.0, 2.0]).is_empty());

        // Huge line with small dash must terminate and respect MAX_DASH_SEGMENTS.
        let huge = [[0.0_f32, 0.0], [1.0e7, 0.0]];
        let segs = compute_dash_segments(&huge, [0.5, 0.5]);
        assert_eq!(segs.len(), MAX_DASH_SEGMENTS);
        assert!(segs
            .iter()
            .all(|(a, b)| a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()));

        // Underflowing f32 addition (1e30 + 1.0 == 1e30) must terminate cleanly.
        let stall = [[0.0_f32, 0.0], [1.0e30, 0.0]];
        let segs2 = compute_dash_segments(&stall, [1.0, 1.0]);
        assert!(segs2.len() <= MAX_DASH_SEGMENTS);
    }

    #[test]
    fn r24_0001_geometry_and_alpha_reject_nan_inf_and_non_positive() {
        assert_eq!(safe_alpha(f32::NAN), 0.0);
        assert_eq!(safe_alpha(f32::INFINITY), 0.0);
        assert_eq!(safe_alpha(-0.5), 0.0);
        assert_eq!(safe_alpha(2.0), 1.0);
        assert_eq!(safe_alpha(0.5), 0.5);

        assert!(!valid_dot([f32::NAN, 0.0], 5.0));
        assert!(!valid_dot([0.0, f32::INFINITY], 5.0));
        assert!(!valid_dot([0.0, 0.0], 0.0));
        assert!(!valid_dot([0.0, 0.0], -3.0));
        assert!(!valid_dot([0.0, 0.0], f32::NAN));
        assert!(valid_dot([10.0, 20.0], 3.0));

        assert!(!valid_rect([f32::NAN, 0.0], [10.0, 10.0]));
        assert!(!valid_rect([0.0, 0.0], [0.0, 10.0]));
        assert!(!valid_rect([0.0, 0.0], [10.0, -1.0]));
        assert!(!valid_rect([0.0, 0.0], [f32::INFINITY, 10.0]));
        assert!(valid_rect([1.0, 2.0], [10.0, 20.0]));

        assert!(!valid_text_geom([0.0, 0.0], 0.0));
        assert!(!valid_text_geom([0.0, 0.0], -12.0));
        assert!(!valid_text_geom([f32::NAN, 0.0], 12.0));
        assert!(valid_text_geom([0.0, 0.0], 12.0));
    }

    #[test]
    fn r24_0001_sanitize_strips_ansi_bidi_control_and_invisible_chars() {
        let raw = "\x1b[31mhi\x1b[0m\u{202E}spoof\x00\x07\u{0085}\u{200B}\u{FEFF}\nnext\r\tline\x1b]0;title\x07ok";
        assert_eq!(sanitize_panel_text(raw), "hispoof next  lineok");
    }
}
