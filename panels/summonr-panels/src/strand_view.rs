use crate::paint::{render_strand_scene, PanelFonts};
use gpui::{prelude::*, *};
use panels_model::nucleus::Ink;
use panels_model::space::Camera;
use panels_model::strand::{
    demo_baseline_strand, demo_strand, diff_strands, fetch_baseline_run, fetch_recent_runs,
    fetch_strand, hit_strand, layout_strand, layout_strand_compare, BeadKind, FoldMode,
    RunListEntry, Strand, StrandDiff, StrandFrame, StrandScene, StrandTarget, WeightMode,
};
use panels_model::summonr_bin;
use std::rc::Rc;
use std::time::{Duration, Instant};

struct Drag {
    last: Point<Pixels>,
    distance: f32,
}

fn ink_rgba(ink: Ink, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(ink.hex())
    }
}

pub struct StrandView {
    pub strand: Strand,
    pub recent_runs: Vec<RunListEntry>,
    pub run_id: Option<String>,
    pub demo: bool,
    pub reduced_motion: bool,
    pub flat_table: bool,
    pub weight: WeightMode,
    pub fold: FoldMode,
    pub focus_domain: Option<usize>,
    pub compare: Option<(Strand, StrandDiff)>,
    pub selected: Option<StrandTarget>,
    pub camera: Camera,
    pub scene: Rc<StrandScene>,
    generation: u64,
    drag: Option<Drag>,
    started_at: Instant,
    scan_started_at: Option<Instant>,
    focus: FocusHandle,
}

struct FetchPin<'a> {
    demo: bool,
    generation: u64,
    run_id: Option<&'a str>,
}

/// Apply an asynchronously fetched strand only when the view is still live
/// (not in demo mode), on the same generation, and pinned to `fetched_id`.
fn apply_polled_strand_state(
    pin: FetchPin<'_>,
    fetched_id: &str,
    expected_gen: u64,
    next: Strand,
    strand: &mut Strand,
    selected: &mut Option<StrandTarget>,
) -> bool {
    if pin.demo || pin.generation != expected_gen || pin.run_id != Some(fetched_id) {
        return false;
    }
    *strand = next;
    if selected.is_none() {
        *selected = strand.beads.first().map(|b| StrandTarget::Bead(b.id));
    }
    true
}

/// Apply an asynchronously fetched baseline comparison only when the view is
/// still live (not in demo mode), on the same generation, and still displaying
/// `expected_run_id` / `expected_ritual`.
fn apply_compare_baseline_state(
    pin: FetchPin<'_>,
    expected_ritual: &str,
    expected_gen: u64,
    found: Option<Strand>,
    strand: &mut Strand,
    compare: &mut Option<(Strand, StrandDiff)>,
) -> bool {
    if pin.demo
        || pin.generation != expected_gen
        || pin.run_id != Some(strand.run_id.as_str())
        || strand.ritual != expected_ritual
    {
        return false;
    }
    if let Some(base) = found {
        let diff = diff_strands(strand, &base);
        *compare = Some((base, diff));
    } else {
        strand.notice = Some(format!(
            "no other `{}` run found to compare against",
            strand.ritual
        ));
    }
    true
}

impl StrandView {
    pub fn new(
        initial: Strand,
        run_id: Option<String>,
        demo: bool,
        reduced_motion: bool,
        start_polling: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let selected = initial
            .beads
            .first()
            .map(|b| StrandTarget::Bead(b.id));
        let view = Self {
            strand: initial,
            recent_runs: Vec::new(),
            run_id,
            demo,
            reduced_motion,
            flat_table: false,
            weight: WeightMode::Time,
            fold: FoldMode::Auto,
            focus_domain: None,
            compare: None,
            selected,
            camera: Camera::default(),
            scene: Rc::new(StrandScene::default()),
            generation: 0,
            drag: None,
            started_at: Instant::now(),
            scan_started_at: None,
            focus,
        };
        if start_polling {
            view.start_poller(cx);
            if !reduced_motion {
                view.start_animator(cx);
            }
        }
        view
    }

    fn start_poller(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            let (is_demo, target_id, gen) =
                match this.update(cx, |v, _| (v.demo, v.run_id.clone(), v.generation)) {
                    Ok(triple) => triple,
                    Err(_) => break,
                };
            if is_demo {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                continue;
            }
            let bin = summonr_bin();
            if let Some(id) = target_id {
                let fetched_id = id.clone();
                let next = cx
                    .background_executor()
                    .spawn(async move { fetch_strand(&bin, &id) })
                    .await;
                let ok = this.update(cx, |v, cx| {
                    if apply_polled_strand_state(
                        FetchPin {
                            demo: v.demo,
                            generation: v.generation,
                            run_id: v.run_id.as_deref(),
                        },
                        &fetched_id,
                        gen,
                        next,
                        &mut v.strand,
                        &mut v.selected,
                    ) {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            } else {
                let runs = cx
                    .background_executor()
                    .spawn(async move { fetch_recent_runs(&bin) })
                    .await;
                let ok = this.update(cx, |v, cx| {
                    if !v.demo && v.generation == gen && v.run_id.is_none() {
                        match runs {
                            Ok(list) => {
                                v.recent_runs = list;
                                if let Some(first) = v.recent_runs.first() {
                                    if v.run_id.is_none() && v.strand.beads.is_empty() {
                                        v.run_id = Some(first.id.clone());
                                    }
                                }
                            }
                            Err(err) => {
                                v.strand.notice = Some(err);
                            }
                        }
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
        .detach();
    }

    fn start_animator(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(33))
                .await;
            let ok = this.update(cx, |v, cx| {
                let scanning = v.scan_progress().is_some();
                if v.strand.live || scanning {
                    cx.notify();
                }
            });
            if ok.is_err() {
                break;
            }
        })
        .detach();
    }

    pub fn trigger_scan(&mut self) {
        if self.reduced_motion {
            if self.scan_started_at.is_some() {
                self.scan_started_at = None;
            } else {
                self.scan_started_at = Some(Instant::now());
            }
        } else {
            self.scan_started_at = Some(Instant::now());
        }
    }

    pub fn scan_progress(&self) -> Option<f32> {
        let start = self.scan_started_at?;
        if self.reduced_motion {
            return Some(1.0);
        }
        let elapsed = start.elapsed().as_secs_f32();
        if elapsed > 4.2 {
            None
        } else {
            Some((elapsed / 1.4).min(1.0))
        }
    }

    pub fn step_selection(&mut self, delta: isize) {
        if self.strand.beads.is_empty() {
            return;
        }
        let cur = match self.selected {
            Some(StrandTarget::Bead(id)) => id as isize,
            _ => 0,
        };
        let next = (cur + delta).clamp(0, self.strand.beads.len() as isize - 1) as usize;
        self.selected = Some(StrandTarget::Bead(next));
    }

    pub fn jump_failure(&mut self) {
        let cur = match self.selected {
            Some(StrandTarget::Bead(id)) => Some(id),
            _ => None,
        };
        if let Some(id) = self.strand.next_failure_or_tip(cur) {
            self.selected = Some(StrandTarget::Bead(id));
        }
    }

    pub fn jump_knot(&mut self) {
        let cur = match self.selected {
            Some(StrandTarget::Bead(id)) => Some(id),
            _ => None,
        };
        if let Some(id) = self.strand.next_knot(cur) {
            self.selected = Some(StrandTarget::Bead(id));
        }
    }

    pub fn jump_effect(&mut self) {
        let cur = match self.selected {
            Some(StrandTarget::Bead(id)) => Some(id),
            _ => None,
        };
        if let Some(id) = self.strand.next_effect_bead(cur) {
            self.selected = Some(StrandTarget::Bead(id));
        }
    }

    pub fn toggle_weight(&mut self) {
        self.weight = match self.weight {
            WeightMode::Time => WeightMode::Tokens,
            WeightMode::Tokens => WeightMode::Time,
        };
    }

    pub fn toggle_fold(&mut self) {
        let is_currently_folded = match self.fold {
            FoldMode::Auto => self.strand.beads.len() > 14,
            FoldMode::Folded => true,
            FoldMode::Extended => false,
        };
        self.fold = if is_currently_folded {
            FoldMode::Extended
        } else {
            FoldMode::Folded
        };
    }

    pub fn toggle_focus_domain(&mut self) {
        let Some(StrandTarget::Bead(id)) = self.selected else {
            self.focus_domain = None;
            return;
        };
        if self.focus_domain == Some(id) {
            self.focus_domain = None;
        } else {
            self.focus_domain = Some(id);
        }
    }

    pub fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        if self.compare.is_some() {
            self.generation = self.generation.wrapping_add(1);
            self.compare = None;
            cx.notify();
            return;
        }
        if self.demo {
            let base = demo_baseline_strand();
            let diff = diff_strands(&self.strand, &base);
            self.compare = Some((base, diff));
            cx.notify();
            return;
        }
        let bin = summonr_bin();
        let ritual = self.strand.ritual.clone();
        let exclude = self.strand.run_id.clone();
        let expected_ritual = ritual.clone();
        let expected_run_id = exclude.clone();
        let expected_gen = self.generation;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { fetch_baseline_run(&bin, &ritual, &exclude) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if apply_compare_baseline_state(
                    FetchPin {
                        demo: v.demo,
                        generation: v.generation,
                        run_id: Some(expected_run_id.as_str()),
                    },
                    &expected_ritual,
                    expected_gen,
                    found,
                    &mut v.strand,
                    &mut v.compare,
                ) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn toggle_flat(&mut self) {
        self.flat_table = !self.flat_table;
    }

    pub fn toggle_demo(&mut self, cx: &mut Context<Self>) {
        self.demo = !self.demo;
        self.generation = self.generation.wrapping_add(1);
        self.compare = None;
        if self.demo {
            self.strand = demo_strand();
            self.selected = Some(StrandTarget::Bead(0));
            cx.notify();
            return;
        }
        if let Some(id) = self.run_id.clone() {
            let bin = summonr_bin();
            let fetched_id = id.clone();
            let expected_gen = self.generation;
            cx.spawn(async move |this, cx| {
                let next = cx
                    .background_executor()
                    .spawn(async move { fetch_strand(&bin, &id) })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    if apply_polled_strand_state(
                        FetchPin {
                            demo: v.demo,
                            generation: v.generation,
                            run_id: v.run_id.as_deref(),
                        },
                        &fetched_id,
                        expected_gen,
                        next,
                        &mut v.strand,
                        &mut v.selected,
                    ) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn open_petitions(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.arg("petitions");
            if self.demo {
                cmd.arg("--demo");
            }
            let _ = cmd.spawn();
        }
    }

    fn begin_drag(&mut self, pos: Point<Pixels>) {
        self.drag = Some(Drag {
            last: pos,
            distance: 0.0,
        });
    }

    fn drag_to(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(ref mut drag) = self.drag else {
            return;
        };
        let dx: f32 = (ev.position.x - drag.last.x).into();
        let dy: f32 = (ev.position.y - drag.last.y).into();
        drag.last = ev.position;
        drag.distance += dx.hypot(dy);
        if ev.modifiers.shift {
            self.camera.turn(0.0, dy * 0.008);
        } else {
            self.camera.turn(dx * 0.008, dy * 0.005);
        }
        cx.notify();
    }

    fn finish_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.distance < 6.0 {
            let x: f32 = pos.x.into();
            let y: f32 = pos.y.into();
            // Account for top header height (~52px).
            let hit = hit_strand(&self.scene, x, y - 52.0);
            if hit.is_some() {
                self.selected = hit;
                cx.notify();
            }
        }
    }

    fn render_header(&self, fonts: &PanelFonts) -> impl IntoElement {
        let weight_label = match self.weight {
            WeightMode::Time => "weight: time",
            WeightMode::Tokens => "weight: tokens",
        };
        let mode_label = if self.flat_table {
            "TABLE"
        } else if self.compare.is_some() {
            "COMPARE"
        } else if self.focus_domain.is_some() {
            "DOMAIN UNFOLD"
        } else {
            let folded = match self.fold {
                FoldMode::Auto => self.strand.beads.len() > 14,
                FoldMode::Folded => true,
                FoldMode::Extended => false,
            };
            if folded {
                "FOLDED HELIX"
            } else {
                "3D CORD"
            }
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(rgb(Ink::Rule.hex()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .font_family(fonts.display.clone())
                            .text_size(px(22.0))
                            .text_color(rgb(Ink::Ink.hex()))
                            .child(format!("Strand · {}", self.strand.ritual)),
                    )
                    .child(
                        div()
                            .font_family(fonts.mono.clone())
                            .text_size(px(12.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child(format!(
                                "{} · {}",
                                self.strand.run_id, self.strand.outcome
                            )),
                    )
                    .when(self.demo, |el| {
                        el.child(
                            div()
                                .px_2()
                                .py(px(2.0))
                                .rounded_sm()
                                .bg(ink_rgba(Ink::Apricot, 0.16))
                                .border_1()
                                .border_color(rgb(Ink::Apricot.hex()))
                                .font_family(fonts.mono.clone())
                                .text_size(px(10.0))
                                .text_color(rgb(Ink::Apricot.hex()))
                                .child("DEMO"),
                        )
                    })
                    .child(
                        div()
                            .px_2()
                            .py(px(2.0))
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(Ink::Rule.hex()))
                            .font_family(fonts.mono.clone())
                            .text_size(px(10.0))
                            .text_color(rgb(Ink::Violet.hex()))
                            .child(format!("{mode_label} · {weight_label}")),
                    ),
            )
            .child(
                div()
                    .font_family(fonts.mono.clone())
                    .text_size(px(11.0))
                    .text_color(rgb(Ink::Faint.hex()))
                    .child("Space/Q scan · Enter unfold · C compare · V fold · ←/→ walk · F fray · K knot · L table · q quit"),
            )
    }

    fn render_flat_table(&self, fonts: &PanelFonts, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .p_4()
            .gap_1();

        for bead in &self.strand.beads {
            let is_sel = self.selected == Some(StrandTarget::Bead(bead.id));
            let kind_str = match bead.kind {
                BeadKind::Root => "root",
                BeadKind::Code => "code",
                BeadKind::Model => "model",
                BeadKind::Branch => "branch",
                BeadKind::Bundle => "bundle",
                BeadKind::Child => "child",
                BeadKind::Knot => "knot",
                BeadKind::Tip => "tip",
            };
            let id = bead.id;
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("row-{id}")))
                    .cursor_pointer()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(if is_sel {
                        rgb(Ink::Violet.hex())
                    } else {
                        rgb(Ink::Rule.hex())
                    })
                    .bg(if is_sel {
                        ink_rgba(Ink::Violet, 0.12)
                    } else {
                        ink_rgba(Ink::Paper, 1.0)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(StrandTarget::Bead(id));
                        cx.notify();
                    }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(36.0))
                                    .font_family(fonts.mono.clone())
                                    .text_size(px(11.0))
                                    .text_color(rgb(Ink::Faint.hex()))
                                    .child(format!("#{}", bead.seq)),
                            )
                            .child(
                                div()
                                    .w(px(64.0))
                                    .font_family(fonts.mono.clone())
                                    .text_size(px(11.0))
                                    .text_color(if bead.failed {
                                        rgb(Ink::Rubric.hex())
                                    } else if bead.waiting {
                                        rgb(Ink::Apricot.hex())
                                    } else if bead.kind == BeadKind::Model {
                                        rgb(Ink::Violet.hex())
                                    } else {
                                        rgb(Ink::Dim.hex())
                                    })
                                    .child(kind_str),
                            )
                            .child(
                                div()
                                    .font_family(fonts.mono.clone())
                                    .text_size(px(12.0))
                                    .text_color(rgb(Ink::Ink.hex()))
                                    .child(bead.label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .font_family(fonts.mono.clone())
                            .text_size(px(11.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child(format!("{}ms · {} tok", bead.duration_ms, bead.tokens)),
                    ),
            );
        }
        rows
    }

    fn render_right_column(&self, fonts: &PanelFonts, cx: &mut Context<Self>) -> impl IntoElement {
        let knots: Vec<_> = self
            .strand
            .beads
            .iter()
            .filter(|b| b.kind == BeadKind::Knot)
            .collect();

        let mut col = div()
            .id("strand-rail")
            .w(px(390.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(rgb(Ink::Rule.hex()))
            .bg(rgb(Ink::Panel.hex()))
            .px_5()
            .py_5()
            .gap_5();

        // 1. Selected bead or outpost evidence
        let mut sel_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(rgb(Ink::Rule.hex()))
            .child(
                div()
                    .font_family(fonts.small_caps.clone())
                    .text_size(px(12.0))
                    .text_color(rgb(Ink::Violet.hex()))
                    .child("SELECTED"),
            );

        match self.selected {
            Some(StrandTarget::Bead(id)) => {
                if let Some(b) = self.strand.beads.get(id) {
                    sel_box = sel_box
                        .child(
                            div()
                                .font_family(fonts.display.clone())
                                .text_size(px(17.0))
                                .text_color(rgb(Ink::Ink.hex()))
                                .child(b.label.clone()),
                        )
                        .child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(11.0))
                                .text_color(rgb(Ink::Dim.hex()))
                                .child(format!(
                                    "seq {} · {}ms · {} tok{}",
                                    b.seq,
                                    b.duration_ms,
                                    b.tokens,
                                    if b.retried > 0 {
                                        format!(" · {} retry", b.retried)
                                    } else {
                                        String::new()
                                    }
                                )),
                        )
                        .child(
                            div()
                                .p_3()
                                .bg(rgb(Ink::Paper.hex()))
                                .border_l_2()
                                .border_color(rgb(Ink::Violet.hex()))
                                .font_family(fonts.mono.clone())
                                .text_size(px(11.0))
                                .line_height(px(17.0))
                                .text_color(rgb(Ink::Ink2.hex()))
                                .child(b.detail.clone()),
                        );
                }
            }
            Some(StrandTarget::Outpost(id)) => {
                if let Some(o) = self.strand.outposts.get(id) {
                    sel_box = sel_box
                        .child(
                            div()
                                .font_family(fonts.display.clone())
                                .text_size(px(17.0))
                                .text_color(rgb(Ink::Apricot.hex()))
                                .child(format!("Outpost [{}]", o.kind)),
                        )
                        .child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.0))
                                .text_color(rgb(Ink::Ink.hex()))
                                .child(o.target.clone()),
                        )
                        .when(!o.other_runs.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(fonts.mono.clone())
                                    .text_size(px(11.0))
                                    .text_color(rgb(Ink::Dim.hex()))
                                    .child(format!("also touched by: {}", o.other_runs.join(", "))),
                            )
                        });
                }
            }
            None => {
                sel_box = sel_box.child(
                    div()
                        .font_family(fonts.display.clone())
                        .text_size(px(14.0))
                        .text_color(rgb(Ink::Dim.hex()))
                        .child("Click a bead or outpost, or press ←/→ to walk the strand."),
                );
            }
        }
        col = col.child(sel_box);

        // 2. Run summary + receipt check
        let receipt_str = match (self.strand.receipt_verified, &self.strand.epitaph_hash) {
            (Some(true), Some(h)) => format!("verified · {h}"),
            (Some(false), _) => "UNVERIFIED".into(),
            _ => "live / unsealed".into(),
        };
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(rgb(Ink::Rule.hex()))
                .child(
                    div()
                        .font_family(fonts.small_caps.clone())
                        .text_size(px(12.0))
                        .text_color(rgb(Ink::Dim.hex()))
                        .child("THE RUN"),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Ink.hex()))
                        .child(format!(
                            "outcome: {} · beads: {} · outposts: {}",
                            self.strand.outcome,
                            self.strand.beads.len(),
                            self.strand.outposts.len()
                        )),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Dim.hex()))
                        .child(format!(
                            "mana: {} tok · {}ms",
                            self.strand.total_tokens, self.strand.total_duration_ms
                        )),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Faint.hex()))
                        .child(format!("receipt: {receipt_str}")),
                ),
        );

        // 2b. Compare summary (when `C` compare mode is active)
        if let Some((_, ref diff)) = self.compare {
            let mut cmp_box = div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(rgb(Ink::Rule.hex()))
                .child(
                    div()
                        .font_family(fonts.small_caps.clone())
                        .text_size(px(12.0))
                        .text_color(rgb(Ink::ApricotBright.hex()))
                        .child("COMPARE VS BASELINE"),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Ink.hex()))
                        .child(format!(
                            "baseline: {} ({})",
                            diff.baseline_id, diff.baseline_outcome
                        )),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Dim.hex()))
                        .child(format!(
                            "delta: {:+} tok · {:+}ms · {:+} beads",
                            diff.token_delta, diff.duration_delta_ms, diff.bead_delta
                        )),
                );
            if let Some(ref vd) = diff.version_diff {
                cmp_box = cmp_box.child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Violet.hex()))
                        .child(format!("version: {vd}")),
                );
            }
            if let Some((_, _, ref reason)) = diff.first_divergence {
                cmp_box = cmp_box.child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::ApricotBright.hex()))
                        .child(format!("⚡ diverges: {reason}")),
                );
            }
            col = col.child(cmp_box);
        }

        // 3. Waiting on you (knots)
        let mut knots_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_family(fonts.small_caps.clone())
                    .text_size(px(12.0))
                    .text_color(rgb(Ink::Apricot.hex()))
                    .child(format!("WAITING ON YOU ({})", knots.len())),
            );
        if knots.is_empty() {
            knots_box = knots_box.child(
                div()
                    .font_family(fonts.mono.clone())
                    .text_size(px(11.0))
                    .text_color(rgb(Ink::Faint.hex()))
                    .child("No knots on this strand."),
            );
        } else {
            for k in &knots {
                knots_box = knots_box.child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.0))
                        .text_color(rgb(Ink::Apricot.hex()))
                        .child(format!("◇ {}", k.label)),
                );
            }
            knots_box = knots_box.child(
                div()
                    .id("strand-open-petitions")
                    .cursor_pointer()
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(Ink::Apricot.hex()))
                    .bg(ink_rgba(Ink::Apricot, 0.10))
                    .font_family(fonts.small_caps.clone())
                    .text_size(px(12.0))
                    .text_color(rgb(Ink::Apricot.hex()))
                    .on_click(cx.listener(|this, _, _, _| {
                        this.open_petitions();
                    }))
                    .child("Open in Petitions (P)"),
            );
        }
        col = col.child(knots_box);

        if let Some(ref note) = self.strand.notice {
            col = col.child(
                div()
                    .font_family(fonts.mono.clone())
                    .text_size(px(11.0))
                    .text_color(rgb(Ink::Rubric.hex()))
                    .child(note.clone()),
            );
        }

        col
    }
}

impl Render for StrandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fonts = cx.global::<PanelFonts>().clone();
        let vp = window.viewport_size();
        let canvas_w = (f32::from(vp.width) - 390.0).max(320.0);
        let canvas_h = (f32::from(vp.height) - 52.0).max(240.0);

        let frame = StrandFrame {
            w: canvas_w,
            h: canvas_h,
            t: self.started_at.elapsed().as_secs_f32(),
            reduced_motion: self.reduced_motion,
            weight: self.weight,
            fold: self.fold,
            focus_domain: self.focus_domain,
            scan: self.scan_progress(),
        };
        self.scene = Rc::new(if let Some((ref base, ref diff)) = self.compare {
            layout_strand_compare(&self.strand, base, diff, &self.camera, &frame)
        } else {
            layout_strand(&self.strand, &self.camera, &frame)
        });
        let scene = self.scene.clone();
        let selected = self.selected;

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(Ink::Paper.hex()))
            .text_color(rgb(Ink::Ink.hex()))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        if this.focus_domain.is_some() {
                            this.focus_domain = None;
                        } else if this.compare.is_some() {
                            this.compare = None;
                        } else {
                            this.selected = None;
                        }
                        cx.notify();
                    }
                    "enter" => {
                        this.toggle_focus_domain();
                        cx.notify();
                    }
                    "c" => {
                        this.toggle_compare(cx);
                    }
                    "q" => {
                        if ev.keystroke.modifiers.shift {
                            this.trigger_scan();
                            cx.notify();
                        } else {
                            window.remove_window();
                        }
                    }
                    "space" => {
                        this.trigger_scan();
                        cx.notify();
                    }
                    "left" => {
                        this.step_selection(-1);
                        cx.notify();
                    }
                    "right" => {
                        this.step_selection(1);
                        cx.notify();
                    }
                    "up" => {
                        this.camera.turn(0.0, 0.08);
                        cx.notify();
                    }
                    "down" => {
                        this.camera.turn(0.0, -0.08);
                        cx.notify();
                    }
                    "f" => {
                        this.jump_failure();
                        cx.notify();
                    }
                    "k" => {
                        this.jump_knot();
                        cx.notify();
                    }
                    "e" => {
                        this.jump_effect();
                        cx.notify();
                    }
                    "t" => {
                        this.toggle_weight();
                        cx.notify();
                    }
                    "v" => {
                        this.toggle_fold();
                        cx.notify();
                    }
                    "l" => {
                        this.toggle_flat();
                        cx.notify();
                    }
                    "p" => this.open_petitions(),
                    "r" => {
                        this.camera.reset();
                        cx.notify();
                    }
                    "d" => {
                        this.toggle_demo(cx);
                    }
                    _ => {}
                }
            }))
            .child(self.render_header(&fonts))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h(px(0.0))
                    .child(if self.flat_table {
                        self.render_flat_table(&fonts, cx).into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .h_full()
                            .relative()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.begin_drag(ev.position);
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                this.drag_to(ev, cx);
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    this.finish_drag(ev.position, cx);
                                }),
                            )
                            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                let dy = match ev.delta {
                                    ScrollDelta::Lines(p) => p.y * 120.0,
                                    ScrollDelta::Pixels(p) => f32::from(p.y) * 2.0,
                                };
                                this.camera.zoom(-dy);
                                cx.notify();
                            }))
                            .child(render_strand_scene(scene, selected, fonts.clone()))
                            .into_any_element()
                    })
                    .child(self.render_right_column(&fonts, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_compare_baseline_state, apply_polled_strand_state, demo_strand, FetchPin, Strand,
    };

    fn stub_strand(run_id: &str, ritual: &str) -> Strand {
        let mut s = demo_strand();
        s.run_id = run_id.to_string();
        s.ritual = ritual.to_string();
        s
    }

    #[test]
    fn poller_discards_stale_run_id_demo_and_generation_responses() {
        let mut active = stub_strand("run-2", "triage");
        let mut selected = None;
        let stale = stub_strand("run-1", "triage");

        // Mismatched run_id is discarded.
        assert!(!apply_polled_strand_state(
            FetchPin {
                demo: false,
                generation: 3,
                run_id: Some("run-2"),
            },
            "run-1",
            3,
            stale.clone(),
            &mut active,
            &mut selected,
        ));
        assert_eq!(active.run_id, "run-2");

        // Demo mode active discards live fetch.
        assert!(!apply_polled_strand_state(
            FetchPin {
                demo: true,
                generation: 3,
                run_id: Some("run-2"),
            },
            "run-2",
            3,
            stale.clone(),
            &mut active,
            &mut selected,
        ));
        assert_eq!(active.run_id, "run-2");

        // Stale generation discards fetch even for the same run_id.
        assert!(!apply_polled_strand_state(
            FetchPin {
                demo: false,
                generation: 4,
                run_id: Some("run-2"),
            },
            "run-2",
            3,
            stale,
            &mut active,
            &mut selected,
        ));
        assert_eq!(active.run_id, "run-2");

        // Matching live state accepts the update.
        let fresh = stub_strand("run-2", "triage-v2");
        assert!(apply_polled_strand_state(
            FetchPin {
                demo: false,
                generation: 4,
                run_id: Some("run-2"),
            },
            "run-2",
            4,
            fresh,
            &mut active,
            &mut selected,
        ));
        assert_eq!(active.ritual, "triage-v2");
        assert!(selected.is_some());
    }

    #[test]
    fn compare_baseline_discards_stale_demo_run_id_or_generation() {
        let mut active = stub_strand("run-2", "triage");
        let mut compare = None;
        let base = stub_strand("run-0", "triage");

        // Demo mode rejects in-flight baseline comparison.
        assert!(!apply_compare_baseline_state(
            FetchPin {
                demo: true,
                generation: 1,
                run_id: Some("run-2"),
            },
            "triage",
            1,
            Some(base.clone()),
            &mut active,
            &mut compare,
        ));
        assert!(compare.is_none());

        // Switched active run_id rejects comparison started for run-1.
        assert!(!apply_compare_baseline_state(
            FetchPin {
                demo: false,
                generation: 1,
                run_id: Some("run-1"),
            },
            "triage",
            1,
            Some(base.clone()),
            &mut active,
            &mut compare,
        ));
        assert!(compare.is_none());

        // Stale generation rejects comparison.
        assert!(!apply_compare_baseline_state(
            FetchPin {
                demo: false,
                generation: 2,
                run_id: Some("run-2"),
            },
            "triage",
            1,
            Some(base.clone()),
            &mut active,
            &mut compare,
        ));
        assert!(compare.is_none());

        // Matching state attaches the comparison.
        assert!(apply_compare_baseline_state(
            FetchPin {
                demo: false,
                generation: 2,
                run_id: Some("run-2"),
            },
            "triage",
            2,
            Some(base),
            &mut active,
            &mut compare,
        ));
        assert!(compare.is_some());
    }
}
