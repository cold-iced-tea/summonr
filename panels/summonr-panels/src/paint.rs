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

fn color(ink: Ink, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(ink.hex())
    }
}

fn paint_path(
    window: &mut Window,
    origin: Point<Pixels>,
    points: &[[f32; 2]],
    width: f32,
    dash: Option<[f32; 2]>,
    color: Rgba,
) {
    let Some(&[x, y]) = points.first() else {
        return;
    };
    let mut pen = PathBuilder::stroke(px(width));
    if let Some([on, off]) = dash {
        for line in points.windows(2) {
            let [x, y] = line[0];
            let [x2, y2] = line[1];
            let dx = x2 - x;
            let dy = y2 - y;
            let len = dx.hypot(dy);
            let mut at = 0.0;
            while at < len {
                let end = (at + on).min(len);
                pen.move_to(origin + point(px(x + dx * at / len), px(y + dy * at / len)));
                pen.line_to(origin + point(px(x + dx * end / len), px(y + dy * end / len)));
                at += on + off;
            }
        }
    } else {
        pen.move_to(origin + point(px(x), px(y)));
        for &[x, y] in &points[1..] {
            pen.line_to(origin + point(px(x), px(y)));
        }
    }
    if let Ok(path) = pen.build() {
        window.paint_path(path, color);
    }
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
                                    Rgba {
                                        a: item.alpha * alpha,
                                        ..rgb(*hex)
                                    },
                                );
                            }
                            Drawing::Keycap { .. } => {}
                            Drawing::Dot {
                                at: [x, y],
                                radius,
                                ink,
                            } => {
                                let diameter = px(radius * 2.0);
                                window.paint_quad(
                                    fill(
                                        Bounds::new(
                                            origin + point(px(x - radius), px(y - radius)),
                                            size(diameter, diameter),
                                        ),
                                        color(*ink, item.alpha),
                                    )
                                    .corner_radii(px(*radius)),
                                );
                            }
                            Drawing::Quad {
                                origin: [x, y],
                                size: [w, h],
                                ink,
                            } => {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        origin + point(px(*x), px(*y)),
                                        size(px(*w), px(*h)),
                                    ),
                                    color(*ink, item.alpha),
                                ));
                            }
                            Drawing::Text {
                                at: [x, y],
                                text,
                                ink,
                                font: face,
                                size,
                                centered,
                            } => {
                                if text.is_empty() {
                                    continue;
                                }
                                let emphasized = selected
                                    && matches!(item.body, Some(Body::Familiar(_)))
                                    && *ink == Ink::Dim;
                                let ink = if emphasized { Ink::Violet } else { *ink };
                                let text = text.replace(['\n', '\r'], " ");
                                let run = TextRun {
                                    len: text.len(),
                                    font: font(fonts.font_for(*face)),
                                    color: color(ink, item.alpha).into(),
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                };
                                let line = window.text_system().shape_line(
                                    text.into(),
                                    px(*size),
                                    &[run],
                                    None,
                                );
                                let dx = if *centered { line.width / 2.0 } else { px(0.0) };
                                let _ = line.paint(
                                    origin + point(px(*x) - dx, px(y - size)),
                                    px(*size),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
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
                    if is_sel {
                        let r = (item.hit_radius + 4.0).max(16.0);
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    origin + point(px(item.centre[0] - r), px(item.centre[1] - r)),
                                    size(px(r * 2.0), px(r * 2.0)),
                                ),
                                color(Ink::Violet, 0.16),
                            )
                            .corner_radii(px(r)),
                        );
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
                                    Rgba {
                                        a: item.alpha * alpha,
                                        ..rgb(*hex)
                                    },
                                );
                            }
                            Drawing::Keycap {
                                at: [x, y],
                                size: [w, h],
                                plate_hex,
                                border_hex,
                                fg_hex,
                                glyph,
                                font_size,
                            } => {
                                let rect = Bounds::new(
                                    origin + point(px(x - w * 0.5), px(y - h * 0.5)),
                                    size(px(*w), px(*h)),
                                );
                                window.paint_quad(quad(
                                    rect,
                                    Corners::all(px(4.0)),
                                    Rgba {
                                        a: (0.96 * item.alpha).clamp(0.0, 1.0),
                                        ..rgb(*plate_hex)
                                    },
                                    Edges::all(px(1.2)),
                                    Rgba {
                                        a: item.alpha.clamp(0.0, 1.0),
                                        ..rgb(*border_hex)
                                    },
                                    BorderStyle::Solid,
                                ));
                                if !glyph.is_empty() {
                                    let text = glyph.replace(['\n', '\r'], " ");
                                    let run = TextRun {
                                        len: text.len(),
                                        font: font(fonts.font_for(Font::Mono)),
                                        color: Rgba {
                                            a: item.alpha.clamp(0.0, 1.0),
                                            ..rgb(*fg_hex)
                                        }
                                        .into(),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let line = window.text_system().shape_line(
                                        text.into(),
                                        px(*font_size),
                                        &[run],
                                        None,
                                    );
                                    let _ = line.paint(
                                        origin
                                            + point(
                                                px(*x) - line.width / 2.0,
                                                px(*y - font_size * 0.65),
                                            ),
                                        px(*font_size),
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            }
                            Drawing::Dot {
                                at: [x, y],
                                radius,
                                ink,
                            } => {
                                let diameter = px(radius * 2.0);
                                window.paint_quad(
                                    fill(
                                        Bounds::new(
                                            origin + point(px(x - radius), px(y - radius)),
                                            size(diameter, diameter),
                                        ),
                                        color(*ink, item.alpha),
                                    )
                                    .corner_radii(px(*radius)),
                                );
                            }
                            Drawing::Quad {
                                origin: [x, y],
                                size: [w, h],
                                ink,
                            } => {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        origin + point(px(*x), px(*y)),
                                        size(px(*w), px(*h)),
                                    ),
                                    color(*ink, item.alpha),
                                ));
                            }
                            Drawing::Text {
                                at: [x, y],
                                text,
                                ink,
                                font: face,
                                size,
                                centered,
                            } => {
                                if text.is_empty() {
                                    continue;
                                }
                                let ink = if is_sel { Ink::ApricotBright } else { *ink };
                                let text = text.replace(['\n', '\r'], " ");
                                let run = TextRun {
                                    len: text.len(),
                                    font: font(fonts.font_for(*face)),
                                    color: color(ink, item.alpha).into(),
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                };
                                let line = window.text_system().shape_line(
                                    text.into(),
                                    px(*size),
                                    &[run],
                                    None,
                                );
                                let dx = if *centered { line.width / 2.0 } else { px(0.0) };
                                let _ = line.paint(
                                    origin + point(px(*x) - dx, px(y - size)),
                                    px(*size),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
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
