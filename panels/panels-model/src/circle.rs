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
    Hit {
        rect: (f32, f32, f32, f32),
        target: HitTarget,
    },
}

fn approx_text_width(text: &str, size: f32) -> f32 {
    (text.chars().count() as f32 * size * 0.62).max(size)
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

    // Separate right-side and left-side arcs independently along Y so even 24
    // labels at 960×540 stay cleanly anchored to their side with zero overlap.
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
        // Pull back upward if the bottom overflowed max_y.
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

    // Resolve any remaining horizontal overlap across the centre seam (top/bottom slots).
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
    let header_h = if h >= 720.0 { 82.0 } else { 54.0 };
    let footer_h = 30.0_f32;
    let body_h = (h - header_h - footer_h).max(160.0);
    let cx = circle_w * 0.5;
    let cy = header_h + body_h * 0.5;

    // Header: title, optional DEMO mark, optional notice.
    let title_size = if h >= 720.0 { 34.0 } else { 22.0 };
    items.push(Item::Text {
        x: pad_x,
        y: pad_top,
        text: realm.title.clone(),
        ink: Ink::Ink,
        font: Font::Display,
        size: title_size,
    });
    if realm.demo {
        let demo_x = pad_x + approx_text_width(&realm.title, title_size) + 16.0;
        items.push(Item::Text {
            x: demo_x,
            y: pad_top + (title_size - 12.0).max(0.0) * 0.5,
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
        items.push(Item::Text {
            x: pad_x,
            y: pad_top + title_size + 4.0,
            text: notice.clone(),
            ink: notice_ink,
            font: Font::Mono,
            size: 11.5,
        });
    }

    // Core rings (Magus' ring and outer chain ring).
    let base_r = (circle_w.min(body_h) * 0.14).clamp(44.0, 110.0);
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

    // Core torus and centre labels.
    let has_active = realm.magus.active_runs > 0
        || realm
            .slots
            .iter()
            .any(|s| s.active_runs > 0 || s.demo_imps.iter().any(|d| d.at_work > 0));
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
    let centre_w = approx_text_width(centre_title, 17.0);
    items.push(Item::Text {
        x: cx - centre_w * 0.5,
        y: cy - 86.0,
        text: centre_title.to_string(),
        ink: Ink::Ink,
        font: centre_font,
        size: 17.0,
    });

    if !realm.plain {
        let torus = core_torus(frame, mark);
        let torus_w = 31.0 * 7.2;
        for (row_idx, line) in torus.lines().enumerate() {
            items.push(Item::Text {
                x: cx - torus_w * 0.5,
                y: cy - 66.0 + row_idx as f32 * 12.0,
                text: line.to_string(),
                ink: if row_idx == 5 && mark == '?' {
                    Ink::ApricotBright
                } else {
                    Ink::Violet
                },
                font: Font::Mono,
                size: 12.0,
            });
        }
    } else {
        let core_text = if realm.magus.active_runs > 0 {
            format!("{} active", realm.magus.active_runs)
        } else {
            "core ready".to_string()
        };
        let cw = approx_text_width(&core_text, 12.0);
        items.push(Item::Text {
            x: cx - cw * 0.5,
            y: cy - 6.0,
            text: core_text,
            ink: if realm.magus.active_runs > 0 {
                Ink::Violet
            } else {
                Ink::Dim
            },
            font: Font::Mono,
            size: 12.0,
        });
    }

    let below_core = if realm.magus.petitions_total > 0 {
        let n = realm.magus.petitions_total;
        let noun = if n == 1 { "petition" } else { "petitions" };
        if realm.plain {
            format!("{n} {noun}")
        } else {
            format!("◇ {n} {noun}")
        }
    } else {
        "nothing waits on you".to_string()
    };
    let below_w = approx_text_width(&below_core, 12.0);
    items.push(Item::Text {
        x: cx - below_w * 0.5,
        y: cy + 72.0,
        text: below_core,
        ink: if realm.magus.petitions_total > 0 {
            Ink::Apricot
        } else {
            Ink::Dim
        },
        font: Font::Mono,
        size: 12.0,
    });

    items.push(Item::Hit {
        rect: (cx - 110.0, cy - 90.0, cx + 110.0, cy + 90.0),
        target: HitTarget::Magus,
    });

    // Slots around the ellipse, starting at top (-pi/2) going clockwise.
    let n = realm.slots.len();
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
        let show_full_seal = !realm.plain && !compact;
        let label_offset_y = if show_full_seal { 38.0 } else { 6.0 };

        let mut anchors = Vec::with_capacity(n);
        let mut label_boxes = Vec::with_capacity(n);

        for (i, slot) in realm.slots.iter().enumerate() {
            let theta = -FRAC_PI_2 + TAU * (i as f32) / (n as f32);
            let sx = cx + rx * theta.cos();
            let sy = cy + ry * theta.sin();
            anchors.push((sx, sy));

            let spoke_lit = slot.petitions > 0 || slot.demo_spoke_lit;
            items.push(Item::Line {
                from: (sx, sy),
                to: (cx, cy),
                ink: if spoke_lit { Ink::Apricot } else { Ink::Faint },
                width: if spoke_lit { 1.5 } else { 1.0 },
                dashed: !spoke_lit,
            });

            if show_full_seal {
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

            // Demo imp dots orbiting the slot (only when realm.demo is true).
            if realm.demo {
                let total_cap: u32 = slot.demo_imps.iter().map(|d| d.cap).sum();
                let total_work: u32 = slot.demo_imps.iter().map(|d| d.at_work).sum();
                if total_cap > 0 {
                    let orbit_r = if show_full_seal { 56.0 } else { 20.0 };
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

            let lw = approx_text_width(&slot.name, name_size);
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

        for lb in &label_boxes {
            let i = lb.slot_idx;
            let slot = &realm.slots[i];
            let (sx, sy) = anchors[i];
            let name_ink = if !slot.seated { Ink::Faint } else { Ink::Ink };
            items.push(Item::Text {
                x: lb.x,
                y: lb.y,
                text: slot.name.clone(),
                ink: name_ink,
                font: Font::Display,
                size: name_size,
            });

            if !compact || n <= 12 {
                let mut detail_y = lb.y + lb.h + 2.0;
                if let Some(twin) = &slot.twin {
                    if !realm.plain {
                        items.push(Item::Text {
                            x: lb.x,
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
                    x: lb.x,
                    y: detail_y,
                    text: status_text,
                    ink: status_ink,
                    font: Font::Mono,
                    size: 11.0,
                });
            }

            items.push(Item::Hit {
                rect: (
                    lb.x.min(sx - 44.0),
                    (sy - 36.0).min(lb.y),
                    (lb.x + lb.w).max(sx + 44.0),
                    lb.y + lb.h + 28.0,
                ),
                target: HitTarget::Slot(i),
            });
        }
    }

    // Chain summary footer along the bottom of the circle area.
    let head_short: String = realm.chain.head.chars().take(12).collect();
    let ended_word = if realm.plain { "ended" } else { "graveyard" };
    let chain_line = if head_short.is_empty() {
        format!("chain {} · {ended_word} {}", realm.chain.count, realm.chain.graveyard)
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

    // Right rail: "Waiting on you" and "Moving now".
    let rail_x = circle_w + 24.0;
    let mut rail_y = pad_top;
    items.push(Item::Text {
        x: rail_x,
        y: rail_y,
        text: "Waiting on you".to_string(),
        ink: Ink::Ink,
        font: Font::Display,
        size: if h >= 720.0 { 24.0 } else { 18.0 },
    });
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

    rail_y += 18.0;
    items.push(Item::Text {
        x: rail_x,
        y: rail_y,
        text: "Moving now".to_string(),
        ink: Ink::Ink,
        font: Font::Display,
        size: if h >= 720.0 { 24.0 } else { 18.0 },
    });
    rail_y += if h >= 720.0 { 34.0 } else { 26.0 };

    let mut combined_feed: Vec<&FeedItem> = realm.feed.iter().collect();
    if realm.demo {
        combined_feed.extend(realm.demo_feed.iter());
    }
    combined_feed.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.text.cmp(&a.text)));
    combined_feed.truncate(12);

    if combined_feed.is_empty() {
        items.push(Item::Text {
            x: rail_x,
            y: rail_y,
            text: "No recent activity.".to_string(),
            ink: Ink::Dim,
            font: Font::Mono,
            size: 12.0,
        });
    } else {
        for entry in combined_feed {
            if rail_y > h - 24.0 {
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

    CircleScene { items }
}
