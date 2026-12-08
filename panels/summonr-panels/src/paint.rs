use gpui::{prelude::*, *};
use panels_model::{CircleScene, Font, HitTarget, Ink, Item};
use std::f32::consts::TAU;

pub struct PanelFonts {
    pub display: SharedString,
    pub small_caps: SharedString,
    pub mono: SharedString,
}

impl Global for PanelFonts {}

impl PanelFonts {
    pub fn font_for(&self, font: Font) -> SharedString {
        match font {
            Font::Display => self.display.clone(),
            Font::SmallCaps => self.small_caps.clone(),
            Font::Mono => self.mono.clone(),
        }
    }
}

pub fn hit_test(scene: &CircleScene, pos: Point<Pixels>, origin: Point<Pixels>) -> Option<HitTarget> {
    let x = f32::from(pos.x - origin.x);
    let y = f32::from(pos.y - origin.y);
    for item in scene.items.iter().rev() {
        if let Item::Hit {
            rect: (x0, y0, x1, y1),
            target,
        } = *item
        {
            if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                return Some(target);
            }
        }
    }
    None
}

fn paint_line(
    win: &mut Window,
    origin: Point<Pixels>,
    from: (f32, f32),
    to: (f32, f32),
    width: f32,
    ink: Ink,
    dashed: bool,
) {
    let color = rgb(ink.hex());
    if !dashed {
        let mut pen = PathBuilder::stroke(px(width));
        pen.move_to(origin + point(px(from.0), px(from.1)));
        pen.line_to(origin + point(px(to.0), px(to.1)));
        if let Ok(path) = pen.build() {
            win.paint_path(path, color);
        }
        return;
    }

    // Style guide: unlit spokes are dashed 2/5.
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let len = dx.hypot(dy);
    if len <= 0.5 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let dash = 2.0_f32;
    let step = 7.0_f32;
    let mut dist = 0.0_f32;
    let mut pen = PathBuilder::stroke(px(width));
    while dist < len {
        let end = (dist + dash).min(len);
        pen.move_to(origin + point(px(from.0 + ux * dist), px(from.1 + uy * dist)));
        pen.line_to(origin + point(px(from.0 + ux * end), px(from.1 + uy * end)));
        dist += step;
    }
    if let Ok(path) = pen.build() {
        win.paint_path(path, color);
    }
}

fn paint_ring(win: &mut Window, origin: Point<Pixels>, c: (f32, f32), r: f32, ink: Ink) {
    if r <= 1.0 {
        return;
    }
    let segments = ((TAU * r / 4.0).clamp(32.0, 240.0)).ceil() as usize;
    let mut pen = PathBuilder::stroke(px(1.0));
    for i in 0..=segments {
        let ang = (i as f32 / segments as f32) * TAU;
        let p = origin + point(px(c.0 + r * ang.cos()), px(c.1 + r * ang.sin()));
        if i == 0 {
            pen.move_to(p);
        } else {
            pen.line_to(p);
        }
    }
    if let Ok(path) = pen.build() {
        win.paint_path(path, rgb(ink.hex()));
    }
}

fn paint_focus_rect(win: &mut Window, origin: Point<Pixels>, rect: (f32, f32, f32, f32)) {
    // Style guide: focus is a 2px VIOLET outline, offset 2px.
    let (x0, y0, x1, y1) = (rect.0 - 2.0, rect.1 - 2.0, rect.2 + 2.0, rect.3 + 2.0);
    let w = (x1 - x0).max(2.0);
    let h = (y1 - y0).max(2.0);
    let color = rgb(Ink::Violet.hex());
    let stroke = 2.0;
    for b in [
        Bounds::new(origin + point(px(x0), px(y0)), size(px(w), px(stroke))),
        Bounds::new(
            origin + point(px(x0), px(y1 - stroke)),
            size(px(w), px(stroke)),
        ),
        Bounds::new(origin + point(px(x0), px(y0)), size(px(stroke), px(h))),
        Bounds::new(
            origin + point(px(x1 - stroke), px(y0)),
            size(px(stroke), px(h)),
        ),
    ] {
        win.paint_quad(fill(b, color));
    }
}

/// Paint vector geometry (`Line`, `Ring`, selection focus ring) in a GPUI canvas
/// and overlay character-cell and display `Text` items at their scene positions.
pub fn render_scene(
    scene: CircleScene,
    selected: Option<HitTarget>,
    status_line: Option<String>,
    fonts: &PanelFonts,
    bounds_out: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
) -> Div {
    let vector_scene = scene.clone();
    let vector_layer = canvas(
        |_, _, _| (),
        move |bounds, _, win, _| {
            bounds_out.set(Some(bounds));
            win.paint_quad(fill(bounds, rgb(Ink::Paper.hex())));
            let origin = bounds.origin;
            for item in &vector_scene.items {
                match *item {
                    Item::Ring { c, r, ink } => paint_ring(win, origin, c, r, ink),
                    Item::Line {
                        from,
                        to,
                        ink,
                        width,
                        dashed,
                    } => paint_line(win, origin, from, to, width, ink, dashed),
                    Item::Quad {
                        rect: (x0, y0, x1, y1),
                        ink,
                    } => {
                        win.paint_quad(fill(
                            Bounds::new(
                                origin + point(px(x0), px(y0)),
                                size(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
                            ),
                            rgb(ink.hex()),
                        ));
                    }
                    Item::Hit { rect, target } if selected == Some(target) => {
                        paint_focus_rect(win, origin, rect);
                    }
                    _ => {}
                }
            }
        },
    )
    .absolute()
    .size_full();

    let mut root = div()
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(rgb(Ink::Paper.hex()))
        .child(vector_layer);

    for item in scene.items {
        if let Item::Text {
            x,
            y,
            text,
            ink,
            font,
            size,
        } = item
        {
            let line_h = if font == Font::Mono && size <= 12.0 {
                size
            } else {
                size * 1.2
            };
            root = root.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .font_family(fonts.font_for(font))
                    .text_size(px(size))
                    .line_height(px(line_h))
                    .text_color(rgb(ink.hex()))
                    .whitespace_nowrap()
                    .child(text),
            );
        }
    }

    if let Some(status) = status_line {
        root = root.child(
            div()
                .absolute()
                .right(px(32.0))
                .bottom(px(12.0))
                .font_family(fonts.mono.clone())
                .text_size(px(11.5))
                .text_color(rgb(Ink::Apricot.hex()))
                .whitespace_nowrap()
                .child(status),
        );
    }

    root
}
