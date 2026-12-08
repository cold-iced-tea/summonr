use crate::art::{core_torus, seal_with_initial};
use crate::snapshot::{FeedItem, Realm, Slot};
use std::f32::consts::{FRAC_PI_2, TAU};

#[derive(Debug, Clone, PartialEq)]
pub struct CircleScene {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Paper,
    Panel,
    Ink,
    Ink2,
    Dim,
    Mute,
    Faint,
    Violet,
    VioletDeep,
    Apricot,
    ApricotBright,
    Rubric,
}

impl Ink {
    /// Exact hex RGB values from the style guide token table.
    pub const fn hex(self) -> u32 {
        match self {
            Self::Paper => 0x090b09,
            Self::Panel => 0x0c100b,
            Self::Ink => 0xd6dfbc,
            Self::Ink2 => 0xc3cba9,
            Self::Dim => 0xa0ac8b,
            Self::Mute => 0x7d876b,
            Self::Faint => 0x5d6650,
            Self::Violet => 0xb39cc5,
            Self::VioletDeep => 0x3a3346,
            Self::Apricot => 0xd8a478,
            Self::ApricotBright => 0xffb885,
            Self::Rubric => 0xf49686,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Font {
    Display,
    SmallCaps,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    Slot(usize),
    Magus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Text {
        x: f32,
        y: f32,
        text: String,
        ink: Ink,
        font: Font,
        size: f32,
    },
    Line {
        from: (f32, f32),
        to: (f32, f32),
        ink: Ink,
        width: f32,
        dashed: bool,
    },
    Ring {
        c: (f32, f32),
        r: f32,
        ink: Ink,
    },
    Quad {
        rect: (f32, f32, f32, f32),
        ink: Ink,
    },
    Hit {
        rect: (f32, f32, f32, f32),
        target: HitTarget,
    },
}

fn approx_text_width(text: &str, size: f32) -> f32 {
    (text.chars().count() as f32 * size * 0.62).max(size)
}

fn initial_advance(ch: char, init_size: f32) -> f32 {
    let factor = match ch {
        'W' | 'M' => 0.80,
        'I' | 'J' | 'L' | 'F' | 'P' | 'T' => 0.58,
        _ => 0.64,
    };
    init_size * factor
}

fn rubricated_width(text: &str, body_size: f32, init_size: f32, rubricate: bool) -> f32 {
    if !rubricate {
        return approx_text_width(text, body_size);
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return 0.0;
    };
    let rest = chars.as_str();
    let w_first = initial_advance(first, init_size);
    if rest.is_empty() {
        w_first
    } else {
        w_first + approx_text_width(rest, body_size)
    }
}

#[allow(clippy::too_many_arguments)]
fn push_display_title(
    items: &mut Vec<Item>,
    x: f32,
    y: f32,
    text: &str,
    body_size: f32,
    init_size: f32,
    init_ink: Ink,
    body_ink: Ink,
    rubricate: bool,
) -> (f32, f32, f32, f32) {
    if !rubricate {
        let w = approx_text_width(text, body_size);
        let h = body_size * 1.2;
        items.push(Item::Text {
            x,
            y,
            text: text.to_string(),
            ink: body_ink,
            font: Font::Display,
            size: body_size,
        });
        return (x, y, x + w, y + h);
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return (x, y, x, y);
    };
    let rest = chars.as_str();
    let lift = (init_size - body_size) * 0.72;
    let iy = (y - lift).max(2.0);
    let adv = initial_advance(first, init_size);
    items.push(Item::Text {
        x,
        y: iy,
        text: first.to_string(),
        ink: init_ink,
        font: Font::Display,
        size: init_size,
    });
    let mut x1 = x + adv.max(init_size * 0.62);
    let mut y1 = (iy + init_size * 1.2).max(y + body_size * 1.2);
    if !rest.is_empty() {
        let rx = x + adv;
        let rw = approx_text_width(rest, body_size);
        items.push(Item::Text {
            x: rx,
            y,
            text: rest.to_string(),
            ink: body_ink,
            font: Font::Display,
            size: body_size,
        });
        x1 = x1.max(rx + rw);
        y1 = y1.max(y + body_size * 1.2);
    }
    (x, iy.min(y), x1, y1)
}

fn slot_initial(slot: &Slot) -> char {
    slot.name
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('·')
}

fn slot_status(slot: &Slot, plain: bool) -> (String, Ink) {
    if !slot.seated {
        return ("not yet raised".to_string(), Ink::Faint);
    }
    if slot.petitions > 0 {
        let noun = if slot.petitions == 1 {
            "petition"
        } else {
            "petitions"
        };
        let prefix = if plain { "" } else { "◇ " };
        return (format!("{prefix}{} {noun}", slot.petitions), Ink::Apricot);
    }
    if slot.active_runs > 0 {
        let noun = if slot.active_runs == 1 { "run" } else { "runs" };
        return (format!("{} active {noun}", slot.active_runs), Ink::Violet);
    }
    ("at rest".to_string(), Ink::Dim)
}

fn union_rect(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn pad_rect(r: (f32, f32, f32, f32), px_pad: f32, py_pad: f32) -> (f32, f32, f32, f32) {
    (r.0 - px_pad, r.1 - py_pad, r.2 + px_pad, r.3 + py_pad)
}

/// Ray parameter `t` where ray `origin + t * dir` enters `rect` (or `None` if it
/// misses or only intersects at `t < 0`).
fn ray_enter_rect(
    origin: (f32, f32),
    dir: (f32, f32),
    rect: (f32, f32, f32, f32),
) -> Option<f32> {
    let mut t_min = f32::NEG_INFINITY;
    let mut t_max = f32::INFINITY;

    for (o, d, min_b, max_b) in [
        (origin.0, dir.0, rect.0, rect.2),
        (origin.1, dir.1, rect.1, rect.3),
    ] {
        if d.abs() < 1e-6 {
            if o < min_b || o > max_b {
                return None;
            }
        } else {
            let t1 = (min_b - o) / d;
            let t2 = (max_b - o) / d;
            t_min = t_min.max(t1.min(t2));
            t_max = t_max.min(t1.max(t2));
            if t_min > t_max {
                return None;
            }
        }
    }

    if t_max < 0.0 {
        None
    } else {
        Some(t_min.max(0.0))
    }
}

#[derive(Clone, Copy)]
struct LabelBox {
    slot_idx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn separate_labels(
    labels: &mut [LabelBox],
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    cx: f32,
) {
    if labels.len() <= 1 {
        return;
    }

    let mut left_indices = Vec::new();
    let mut right_indices = Vec::new();
    for (idx, lb) in labels.iter().enumerate() {
        let center_x = lb.x + lb.w * 0.5;
        if center_x < cx - 0.5 {
            left_indices.push(idx);
        } else {
            right_indices.push(idx);
        }
    }

    for group in [&mut left_indices, &mut right_indices] {
        group.sort_by(|&a, &b| {
            labels[a]
                .y
                .partial_cmp(&labels[b].y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(&b))
        });
        let gap = 3.0_f32;
        for k in 1..group.len() {
            let prev = labels[group[k - 1]];
            let cur = &mut labels[group[k]];
            let min_allowed = prev.y + prev.h + gap;
            if cur.y < min_allowed {
                cur.y = min_allowed;
            }
        }
        if let Some(&last_idx) = group.last() {
            let overflow = (labels[last_idx].y + labels[last_idx].h) - max_y;
            if overflow > 0.0 {
                labels[last_idx].y = (labels[last_idx].y - overflow).max(min_y);
                for k in (0..group.len().saturating_sub(1)).rev() {
                    let next = labels[group[k + 1]];
                    let cur = &mut labels[group[k]];
                    let max_allowed = next.y - cur.h - gap;
                    if cur.y > max_allowed {
                        cur.y = max_allowed.max(min_y);
                    }
                }
            }
        }
    }

    for _ in 0..8 {
        let mut changed = false;
        for i in 0..labels.len() {
            for j in (i + 1)..labels.len() {
                let a = labels[i];
                let b = labels[j];
                let overlap_x = a.x < b.x + b.w + 2.0 && b.x < a.x + a.w + 2.0;
                let overlap_y = a.y < b.y + b.h + 2.0 && b.y < a.y + a.h + 2.0;
                if overlap_x && overlap_y {
                    changed = true;
                    if a.x + a.w * 0.5 <= b.x + b.w * 0.5 {
                        let push = ((a.x + a.w + 3.0) - b.x) * 0.5;
                        labels[i].x = (labels[i].x - push).max(min_x);
                        labels[j].x = (labels[j].x + push).min((max_x - b.w).max(min_x));
                        if labels[i].x + labels[i].w + 2.0 > labels[j].x {
                            labels[j].y = (labels[i].y + labels[i].h + 3.0).min(max_y - b.h);
                        }
                    } else {
                        let push = ((b.x + b.w + 3.0) - a.x) * 0.5;
                        labels[j].x = (labels[j].x - push).max(min_x);
                        labels[i].x = (labels[i].x + push).min((max_x - a.w).max(min_x));
                        if labels[j].x + labels[j].w + 2.0 > labels[i].x {
                            labels[i].y = (labels[j].y + labels[j].h + 3.0).min(max_y - a.h);
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

pub fn layout_circle(
    realm: &Realm,
    w: f32,
    h: f32,
    t_ms: u64,
    reduced_motion: bool,
) -> CircleScene {
    let mut items = Vec::new();
    let pad_x = 32.0_f32;
    let pad_top = 20.0_f32;
    let rail_w = if w >= 1400.0 {
        560.0
    } else {
        (w * 0.34).min(560.0)
    };
    let circle_w = (w - rail_w).max(240.0);
    let header_h = if h >= 720.0 { 88.0 } else { 56.0 };
    let footer_h = 30.0_f32;
    let body_h = (h - header_h - footer_h).max(160.0);
    let cx = circle_w * 0.5;
    let cy = header_h + body_h * 0.5;
    let rubricate = !realm.plain;

    // 1. Rings first (drawn beneath backdrops and labels).
    let base_r = if h >= 700.0 {
        (circle_w.min(body_h) * 0.165).clamp(96.0, 126.0)
    } else {
        (circle_w.min(body_h) * 0.18).clamp(64.0, 86.0)
    };
    items.push(Item::Ring {
        c: (cx, cy),
        r: base_r,
        ink: Ink::VioletDeep,
    });
    let outer_r = (circle_w.min(body_h) * 0.44).max(base_r + 30.0);
    items.push(Item::Ring {
        c: (cx, cy),
        r: outer_r,
        ink: Ink::Faint,
    });

    // Header: window title with rubricated initial (52px on 34px in realm mode).
    let title_size = if h >= 720.0 { 34.0 } else { 22.0 };
    let title_init_size = if h >= 720.0 { 52.0 } else { 32.0 };
    let title_y = if rubricate {
        pad_top + (title_init_size - title_size) * 0.55
    } else {
        pad_top
    };
    let mut header_items = Vec::new();
    let title_rect = push_display_title(
        &mut header_items,
        pad_x,
        title_y,
        &realm.title,
        title_size,
        title_init_size,
        Ink::Apricot,
        Ink::Ink,
        rubricate,
    );
    if realm.demo {
        header_items.push(Item::Text {
            x: title_rect.2 + 16.0,
            y: title_y + (title_size - 12.0).max(0.0) * 0.5,
            text: "DEMO".to_string(),
            ink: Ink::Apricot,
            font: Font::Mono,
            size: 12.0,
        });
    }
    if let Some(notice) = &realm.notice {
        let notice_ink = if notice.starts_with("core unreachable") {
            Ink::Rubric
        } else {
            Ink::Apricot
        };
        header_items.push(Item::Text {
            x: pad_x,
            y: title_rect.3 + 4.0,
            text: notice.clone(),
            ink: notice_ink,
            font: Font::Mono,
            size: 11.5,
        });
    }

    // 2. Precompute slots (seals, separated labels, obstacle rects) so spokes can
    //    trim cleanly against every seal and label before emitting backdrops + text.
    let n = realm.slots.len();
    struct PreparedSlot {
        anchor: (f32, f32),
        seal_rect: Option<(f32, f32, f32, f32)>,
        block_rect: (f32, f32, f32, f32),
        label: LabelBox,
        spoke_lit: bool,
        name_size: f32,
        name_init_size: f32,
        show_full_seal: bool,
        show_details: bool,
    }

    let mut prepared = Vec::with_capacity(n);
    if n > 0 {
        let compact = n > 8 || h < 700.0;
        let rx = if compact {
            (circle_w * 0.5 - 64.0).max(80.0)
        } else {
            (circle_w * 0.5 - 110.0).max(100.0)
        };
        let ry = if compact {
            (body_h * 0.5 - 32.0).max(60.0)
        } else {
            (body_h * 0.5 - 84.0).max(80.0)
        };
        let name_size = if n <= 8 && circle_w >= 800.0 && h >= 700.0 {
            21.0
        } else if n <= 8 {
            15.0
        } else if n <= 12 {
            if h >= 700.0 { 15.0 } else { 11.5 }
        } else if h >= 700.0 {
            13.0
        } else {
            9.0
        };
        let name_init_size = name_size * (27.0 / 21.0);
        let show_full_seal = !realm.plain && !compact;
        let show_details = !compact || n <= 12;
        let label_offset_y = if show_full_seal { 40.0 } else { 6.0 };

        let mut anchors = Vec::with_capacity(n);
        let mut label_boxes = Vec::with_capacity(n);

        for (i, slot) in realm.slots.iter().enumerate() {
            let theta = -FRAC_PI_2 + TAU * (i as f32) / (n as f32);
            let sx = cx + rx * theta.cos();
            let sy = cy + ry * theta.sin();
            anchors.push((sx, sy));

            let lw = rubricated_width(&slot.name, name_size, name_init_size, rubricate);
            let lh = name_size * 1.2;
            let lx = (sx - lw * 0.5).clamp(pad_x, (circle_w - pad_x - lw).max(pad_x));
            let ly = (sy + label_offset_y).clamp(header_h, (h - footer_h - lh).max(header_h));
            label_boxes.push(LabelBox {
                slot_idx: i,
                x: lx,
                y: ly,
                w: lw,
                h: lh,
            });
        }

        separate_labels(
            &mut label_boxes,
            pad_x,
            circle_w - pad_x,
            header_h,
            h - footer_h,
            cx,
        );

        let plate_w = 13.0 * 7.2;
        for lb in &label_boxes {
            let i = lb.slot_idx;
            let slot = &realm.slots[i];
            let (sx, sy) = anchors[i];
            let seal_rect = if show_full_seal {
                Some((sx - plate_w * 0.5, sy - 35.0, sx + plate_w * 0.5, sy + 35.0))
            } else {
                None
            };
            let lift = if rubricate {
                (name_init_size - name_size) * 0.72
            } else {
                0.0
            };
            let mut text_block = (
                lb.x,
                (lb.y - lift).max(2.0),
                lb.x + lb.w,
                lb.y + lb.h,
            );
            if show_details {
                let mut detail_y = lb.y + lb.h + 2.0;
                if let Some(twin) = &slot.twin {
                    if !realm.plain {
                        let tw = approx_text_width(twin, 11.0);
                        text_block = union_rect(
                            text_block,
                            (lb.x, detail_y, lb.x + tw, detail_y + 13.2),
                        );
                        detail_y += 14.0;
                    }
                }
                let (status_text, _) = slot_status(slot, realm.plain);
                let sw = approx_text_width(&status_text, 11.0);
                text_block = union_rect(
                    text_block,
                    (lb.x, detail_y, lb.x + sw, detail_y + 13.2),
                );
            }

            prepared.push(PreparedSlot {
                anchor: (sx, sy),
                seal_rect,
                block_rect: text_block,
                label: *lb,
                spoke_lit: slot.petitions > 0 || slot.demo_spoke_lit,
                name_size,
                name_init_size,
                show_full_seal,
                show_details,
            });
        }

        // Collect every slot's obstacle rects (seal + label block) so spokes stop cleanly
        // outside them and never cross any seal or label.
        let mut obstacles: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(n * 2);
        for ps in &prepared {
            if let Some(sr) = ps.seal_rect {
                obstacles.push(pad_rect(sr, 6.0, 6.0));
            }
            obstacles.push(pad_rect(ps.block_rect, 6.0, 6.0));
        }

        // Emit trimmed spokes (still before Paper backdrops and Text).
        for ps in &prepared {
            let (sx, sy) = ps.anchor;
            let dx = sx - cx;
            let dy = sy - cy;
            let dist = dx.hypot(dy);
            if dist > base_r + 4.0 {
                let dir = (dx / dist, dy / dist);
                let t_start = base_r + 2.0;
                let mut t_end = dist;
                for &obs in &obstacles {
                    if let Some(t_hit) = ray_enter_rect((cx, cy), dir, obs) {
                        if t_hit > t_start {
                            t_end = t_end.min(t_hit);
                        }
                    }
                }
                if t_end > t_start + 1.0 {
                    items.push(Item::Line {
                        from: (cx + dir.0 * t_start, cy + dir.1 * t_start),
                        to: (cx + dir.0 * t_end, cy + dir.1 * t_end),
                        ink: if ps.spoke_lit {
                            Ink::Apricot
                        } else {
                            Ink::Faint
                        },
                        width: if ps.spoke_lit { 1.5 } else { 1.0 },
                        dashed: !ps.spoke_lit,
                    });
                }
            }
        }

        // 3. Emit Paper backdrop quads AFTER the rings and spokes so the outer ring
        //    never strikes through any slot's seal or label block.
        for ps in &prepared {
            if let Some(sr) = ps.seal_rect {
                items.push(Item::Quad {
                    rect: pad_rect(sr, 8.0, 4.0),
                    ink: Ink::Paper,
                });
            }
            items.push(Item::Quad {
                rect: pad_rect(ps.block_rect, 8.0, 4.0),
                ink: Ink::Paper,
            });
        }
    }

    // Emit header items.
    items.extend(header_items);

    // Core torus and centre labels.
    let total_active: u32 = realm.magus.active_runs
        + realm.slots.iter().map(|s| s.active_runs).sum::<u32>();
    let has_active = total_active > 0
        || realm
            .slots
            .iter()
            .any(|s| s.demo_imps.iter().any(|d| d.at_work > 0));
    let frame = if reduced_motion || !has_active {
        0
    } else {
        ((t_ms / 150) % 32) as u32
    };
    let mark = if realm.magus.petitions_total > 0 {
        '?'
    } else {
        '·'
    };
    let centre_title = if realm.plain { "You" } else { "The Magus" };
    let centre_font = if realm.plain {
        Font::Mono
    } else {
        Font::SmallCaps
    };
    let torus_size = if h >= 700.0 { 12.0 } else { 7.5 };
    let torus_half_h = 5.5 * torus_size;
    let centre_title_size = if h >= 700.0 { 17.0 } else { 13.0 };
    let centre_w = approx_text_width(centre_title, centre_title_size);
    items.push(Item::Text {
        x: cx - centre_w * 0.5,
        y: cy - torus_half_h - centre_title_size - 8.0,
        text: centre_title.to_string(),
        ink: Ink::Ink,
        font: centre_font,
        size: centre_title_size,
    });

    if !realm.plain {
        let torus = core_torus(frame, mark);
        let torus_w = 31.0 * (torus_size * 0.6);
        for (row_idx, line) in torus.lines().enumerate() {
            items.push(Item::Text {
                x: cx - torus_w * 0.5,
                y: cy - torus_half_h + row_idx as f32 * torus_size,
                text: line.to_string(),
                ink: if row_idx == 5 && mark == '?' {
                    Ink::ApricotBright
                } else {
                    Ink::Violet
                },
                font: Font::Mono,
                size: torus_size,
            });
        }
    } else {
        let core_text = if total_active > 0 {
            format!("{total_active} at work")
        } else {
            "core ready".to_string()
        };
        let cw = approx_text_width(&core_text, 12.0);
        items.push(Item::Text {
            x: cx - cw * 0.5,
            y: cy - 6.0,
            text: core_text,
            ink: if total_active > 0 {
                Ink::Violet
            } else {
                Ink::Dim
            },
            font: Font::Mono,
            size: 12.0,
        });
    }

    let base_magus_line = if realm.magus.petitions_total > 0 {
        let count = realm.magus.petitions_total;
        let noun = if count == 1 { "petition" } else { "petitions" };
        if realm.plain {
            format!("{count} {noun}")
        } else {
            format!("◇ {count} {noun}")
        }
    } else {
        "nothing waits on you".to_string()
    };
    let below_core = if total_active > 0 {
        format!("{base_magus_line} · {total_active} at work")
    } else {
        base_magus_line
    };
    let below_size = if h >= 700.0 { 12.0 } else { 10.5 };
    let below_w = approx_text_width(&below_core, below_size);
    items.push(Item::Text {
        x: cx - below_w * 0.5,
        y: cy + torus_half_h + 10.0,
        text: below_core,
        ink: if realm.magus.petitions_total > 0 {
            Ink::Apricot
        } else if total_active > 0 {
            Ink::Violet
        } else {
            Ink::Dim
        },
        font: Font::Mono,
        size: below_size,
    });

    items.push(Item::Hit {
        rect: (cx - base_r, cy - base_r, cx + base_r, cy + base_r),
        target: HitTarget::Magus,
    });

    // 4. Emit slot seals, demo imp dots, rubricated office names, status lines, and hit rects.
    if n == 0 {
        let empty = "no familiars yet";
        let ew = approx_text_width(empty, 13.0);
        items.push(Item::Text {
            x: cx - ew * 0.5,
            y: cy + 108.0,
            text: empty.to_string(),
            ink: Ink::Dim,
            font: Font::Mono,
            size: 13.0,
        });
    } else {
        for ps in &prepared {
            let i = ps.label.slot_idx;
            let slot = &realm.slots[i];
            let (sx, sy) = ps.anchor;

            if ps.show_full_seal {
                let plate = seal_with_initial(slot.motif.as_ref(), slot_initial(slot));
                let plate_w = 13.0 * 7.2;
                let plate_ink = if !slot.seated { Ink::Faint } else { Ink::Dim };
                for (row_idx, row) in plate.iter().enumerate() {
                    items.push(Item::Text {
                        x: sx - plate_w * 0.5,
                        y: sy - 35.0 + row_idx as f32 * 14.0,
                        text: row.clone(),
                        ink: plate_ink,
                        font: Font::Mono,
                        size: 12.0,
                    });
                }
            }

            if realm.demo {
                let total_cap: u32 = slot.demo_imps.iter().map(|d| d.cap).sum();
                let total_work: u32 = slot.demo_imps.iter().map(|d| d.at_work).sum();
                if total_cap > 0 {
                    let orbit_r = if ps.show_full_seal { 56.0 } else { 20.0 };
                    let phase_deg = if reduced_motion {
                        0.0
                    } else {
                        (t_ms as f32 / 1000.0) * 12.0
                    };
                    let phase_rad = phase_deg.to_radians();
                    for k in 0..total_cap {
                        let ang = phase_rad + TAU * (k as f32) / (total_cap as f32);
                        let dx = sx + orbit_r * ang.cos();
                        let dy = sy + orbit_r * 0.45 * ang.sin();
                        let working = k < total_work;
                        items.push(Item::Text {
                            x: dx,
                            y: dy,
                            text: if working { "●" } else { "○" }.to_string(),
                            ink: if working { Ink::Violet } else { Ink::Faint },
                            font: Font::Mono,
                            size: 11.0,
                        });
                    }
                }
            }

            let name_ink = if !slot.seated { Ink::Faint } else { Ink::Ink };
            push_display_title(
                &mut items,
                ps.label.x,
                ps.label.y,
                &slot.name,
                ps.name_size,
                ps.name_init_size,
                Ink::Apricot,
                name_ink,
                rubricate,
            );

            if ps.show_details {
                let mut detail_y = ps.label.y + ps.label.h + 2.0;
                if let Some(twin) = &slot.twin {
                    if !realm.plain {
                        items.push(Item::Text {
                            x: ps.label.x,
                            y: detail_y,
                            text: twin.clone(),
                            ink: if !slot.seated { Ink::Faint } else { Ink::Mute },
                            font: Font::Mono,
                            size: 11.0,
                        });
                        detail_y += 14.0;
                    }
                }
                let (status_text, status_ink) = slot_status(slot, realm.plain);
                items.push(Item::Text {
                    x: ps.label.x,
                    y: detail_y,
                    text: status_text,
                    ink: status_ink,
                    font: Font::Mono,
                    size: 11.0,
                });
            }

            let hit_rect = match ps.seal_rect {
                Some(sr) => union_rect(sr, ps.block_rect),
                None => ps.block_rect,
            };
            items.push(Item::Hit {
                rect: pad_rect(hit_rect, 4.0, 4.0),
                target: HitTarget::Slot(i),
            });
        }
    }

    // Chain summary footer along the bottom of the circle area.
    let head_short: String = realm.chain.head.chars().take(12).collect();
    let ended_word = if realm.plain { "ended" } else { "graveyard" };
    let chain_line = if head_short.is_empty() {
        format!(
            "chain {} · {ended_word} {}",
            realm.chain.count, realm.chain.graveyard
        )
    } else {
        format!(
            "chain {} ({head_short}) · {ended_word} {}",
            realm.chain.count, realm.chain.graveyard
        )
    };
    items.push(Item::Text {
        x: pad_x,
        y: h - footer_h + 6.0,
        text: chain_line,
        ink: Ink::Mute,
        font: Font::Mono,
        size: 11.5,
    });

    // Right rail: "Waiting on you", "Moving now", and optional adversary section.
    let rail_x = circle_w + 24.0;
    let sec_size = if h >= 720.0 { 24.0 } else { 18.0 };
    let sec_init_size = if h >= 720.0 { 30.0 } else { 24.0 };
    let mut rail_y = pad_top + if rubricate { 6.0 } else { 0.0 };

    push_display_title(
        &mut items,
        rail_x,
        rail_y,
        "Waiting on you",
        sec_size,
        sec_init_size,
        Ink::Apricot,
        Ink::Ink,
        rubricate,
    );
    rail_y += if h >= 720.0 { 34.0 } else { 26.0 };

    if realm.magus.petitions_total == 0 {
        items.push(Item::Text {
            x: rail_x,
            y: rail_y,
            text: "Nothing awaits approval.".to_string(),
            ink: Ink::Dim,
            font: Font::Mono,
            size: 12.0,
        });
        rail_y += 22.0;
    } else {
        let prefix = if realm.plain { "" } else { "◇ " };
        items.push(Item::Text {
            x: rail_x,
            y: rail_y,
            text: format!(
                "{prefix}{} waiting for your word",
                realm.magus.petitions_total
            ),
            ink: Ink::Apricot,
            font: Font::Mono,
            size: 12.0,
        });
        rail_y += 20.0;
        for slot in realm.slots.iter().filter(|s| s.petitions > 0) {
            items.push(Item::Text {
                x: rail_x + 8.0,
                y: rail_y,
                text: format!("{} · {}", slot.name, slot.petitions),
                ink: Ink::Apricot,
                font: Font::Mono,
                size: 11.5,
            });
            rail_y += 18.0;
        }
    }

    rail_y += 22.0;
    push_display_title(
        &mut items,
        rail_x,
        rail_y,
        "Moving now",
        sec_size,
        sec_init_size,
        Ink::Apricot,
        Ink::Ink,
        rubricate,
    );
    rail_y += if h >= 720.0 { 34.0 } else { 26.0 };

    let mut combined_feed: Vec<&FeedItem> = realm.feed.iter().collect();
    if realm.demo {
        combined_feed.extend(realm.demo_feed.iter());
    }
    combined_feed.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.text.cmp(&a.text)));
    combined_feed.truncate(12);

    let feed_bottom = if realm.adversary.is_some() && !realm.plain {
        h - 110.0
    } else {
        h - 24.0
    };

    if combined_feed.is_empty() {
        items.push(Item::Text {
            x: rail_x,
            y: rail_y,
            text: "No recent activity.".to_string(),
            ink: Ink::Dim,
            font: Font::Mono,
            size: 12.0,
        });
        rail_y += 22.0;
    } else {
        for entry in combined_feed {
            if rail_y > feed_bottom {
                break;
            }
            items.push(Item::Text {
                x: rail_x,
                y: rail_y,
                text: format!("{} · {}", entry.who, entry.text),
                ink: Ink::Ink2,
                font: Font::Mono,
                size: 12.0,
            });
            rail_y += 20.0;
        }
    }

    // Adversary section (realm mode only, RUBRIC initial per style guide).
    if let Some(adv) = &realm.adversary {
        if !realm.plain && rail_y + 54.0 < h {
            rail_y += 22.0;
            let title = format!("{}'s night", adv.name);
            push_display_title(
                &mut items,
                rail_x,
                rail_y,
                &title,
                sec_size,
                sec_init_size,
                Ink::Rubric,
                Ink::Ink,
                true,
            );
            rail_y += if h >= 720.0 { 34.0 } else { 26.0 };
            items.push(Item::Text {
                x: rail_x,
                y: rail_y,
                text: "No whispers recorded.".to_string(),
                ink: Ink::Dim,
                font: Font::Mono,
                size: 12.0,
            });
        }
    }

    CircleScene { items }
}
