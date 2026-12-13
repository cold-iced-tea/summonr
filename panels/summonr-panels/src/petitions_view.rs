use crate::paint::PanelFonts;
use gpui::{prelude::*, *};
use panels_model::art::seal_with_initial;
use panels_model::nucleus::Ink;
use panels_model::petitions::{
    build_inbox, decide_petition, decide_proposal, demo_inbox, fetch_inbox_envelopes, format_age,
    InboxState, InboxTab, PetitionCard, ProposalCard,
};
use panels_model::summonr_bin;
use std::time::Duration;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn ink_rgba(ink: Ink, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(ink.hex())
    }
}

fn render_seal(name: &str, ink: Ink, fonts: &PanelFonts) -> impl IntoElement {
    let initial = name
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .unwrap_or('S')
        .to_ascii_uppercase();
    let lines = seal_with_initial(None, initial);
    div()
        .flex()
        .flex_col()
        .px_2()
        .py_1()
        .bg(rgb(Ink::Panel.hex()))
        .border_1()
        .border_color(rgb(Ink::Rule.hex()))
        .rounded_sm()
        .font_family(fonts.mono.clone())
        .text_size(px(10.0))
        .line_height(px(12.0))
        .text_color(rgb(ink.hex()))
        .children(lines.into_iter().map(|row| div().child(row)))
}

fn render_code_block(text: &str, fonts: &PanelFonts) -> impl IntoElement {
    let mut box_el = div()
        .flex()
        .flex_col()
        .bg(rgb(Ink::Paper.hex()))
        .border_l_2()
        .border_color(rgb(Ink::Rule.hex()))
        .px_3()
        .py_2()
        .font_family(fonts.mono.clone())
        .text_size(px(12.0))
        .line_height(px(18.0));

    for (i, raw_line) in text.lines().take(120).enumerate() {
        let trimmed = raw_line.trim_start();
        let line_color = if trimmed.starts_with('#') {
            Ink::Faint
        } else if trimmed.contains("hold: model") || trimmed.contains("model:") {
            Ink::Violet
        } else if trimmed.starts_with("ritual:") || trimmed.starts_with("version:") || trimmed.starts_with("op:") {
            Ink::Apricot
        } else {
            Ink::Ink2
        };
        box_el = box_el.child(
            div()
                .flex()
                .gap_3()
                .child(
                    div()
                        .w(px(24.0))
                        .text_color(rgb(Ink::Faint.hex()))
                        .child(format!("{:>2}", i + 1)),
                )
                .child(
                    div()
                        .text_color(rgb(line_color.hex()))
                        .child(raw_line.to_string()),
                ),
        );
    }
    box_el
}

pub struct PetitionsView {
    pub inbox: InboxState,
    pub tab: InboxTab,
    pub selected_petition_id: Option<String>,
    pub selected_proposal_id: Option<String>,
    pub demo: bool,
    pub busy: bool,
    pub status_msg: Option<(String, bool)>,
    focus: FocusHandle,
}

impl PetitionsView {
    pub fn new(
        initial: InboxState,
        demo: bool,
        start_polling: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let tab = if initial.petitions.is_empty() && !initial.proposals.is_empty() {
            InboxTab::Proposals
        } else {
            InboxTab::Petitions
        };
        let selected_petition_id = initial.petitions.first().map(|p| p.id.clone());
        let selected_proposal_id = initial.proposals.first().map(|p| p.id.clone());
        let view = Self {
            inbox: initial,
            tab,
            selected_petition_id,
            selected_proposal_id,
            demo,
            busy: false,
            status_msg: None,
            focus,
        };
        if start_polling {
            view.start_poller(cx);
        }
        view
    }

    fn start_poller(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            let demo_mode = this
                .update(cx, |view, _| view.demo)
                .unwrap_or(false);
            if demo_mode {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                continue;
            }
            let bin = summonr_bin();
            let next = cx
                .background_executor()
                .spawn(async move {
                    let env = fetch_inbox_envelopes(&bin);
                    build_inbox(&env)
                })
                .await;
            let ok = this.update(cx, |view, cx| {
                if !view.demo {
                    view.apply_inbox(next);
                    cx.notify();
                }
            });
            if ok.is_err() {
                break;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        })
        .detach();
    }

    pub fn apply_inbox(&mut self, next: InboxState) {
        self.inbox = next;
        self.reconcile_selection();
    }

    /// Pin selection by stable card ID across poll refreshes. If the previously
    /// selected card disappeared (resolved/expired), clear the selection rather
    /// than silently rebinding to another card at the same index (TOCTOU).
    fn reconcile_selection(&mut self) {
        if let Some(ref id) = self.selected_petition_id {
            if !self.inbox.petitions.iter().any(|p| p.id == *id) {
                self.selected_petition_id = None;
            }
        }
        if let Some(ref id) = self.selected_proposal_id {
            if !self.inbox.proposals.iter().any(|p| p.id == *id) {
                self.selected_proposal_id = None;
            }
        }
    }

    pub fn switch_tab(&mut self, tab: InboxTab) {
        self.tab = tab;
        self.reconcile_selection();
    }

    pub fn toggle_tab(&mut self) {
        let next = match self.tab {
            InboxTab::Petitions => InboxTab::Proposals,
            InboxTab::Proposals => InboxTab::Petitions,
        };
        self.switch_tab(next);
    }

    pub fn move_selection(&mut self, delta: isize) {
        match self.tab {
            InboxTab::Petitions => {
                let len = self.inbox.petitions.len();
                if len == 0 {
                    self.selected_petition_id = None;
                    return;
                }
                let next_idx = match self
                    .selected_petition_id
                    .as_deref()
                    .and_then(|id| self.inbox.petitions.iter().position(|p| p.id == id))
                {
                    Some(idx) => (idx as isize + delta).clamp(0, len as isize - 1) as usize,
                    None => {
                        if delta < 0 {
                            len - 1
                        } else {
                            0
                        }
                    }
                };
                self.selected_petition_id = Some(self.inbox.petitions[next_idx].id.clone());
            }
            InboxTab::Proposals => {
                let len = self.inbox.proposals.len();
                if len == 0 {
                    self.selected_proposal_id = None;
                    return;
                }
                let next_idx = match self
                    .selected_proposal_id
                    .as_deref()
                    .and_then(|id| self.inbox.proposals.iter().position(|p| p.id == id))
                {
                    Some(idx) => (idx as isize + delta).clamp(0, len as isize - 1) as usize,
                    None => {
                        if delta < 0 {
                            len - 1
                        } else {
                            0
                        }
                    }
                };
                self.selected_proposal_id = Some(self.inbox.proposals[next_idx].id.clone());
            }
        }
    }

    pub fn toggle_demo(&mut self) {
        self.demo = !self.demo;
        if self.demo {
            self.inbox = demo_inbox(now_ms());
            self.status_msg = Some(("demo inbox loaded (actions are local only)".into(), false));
        } else {
            self.inbox = InboxState {
                petitions: Vec::new(),
                proposals: Vec::new(),
                notice: None,
                demo: false,
            };
            self.status_msg = Some(("switched to live core".into(), false));
        }
        self.selected_petition_id = self.inbox.petitions.first().map(|p| p.id.clone());
        self.selected_proposal_id = self.inbox.proposals.first().map(|p| p.id.clone());
    }

    pub fn current_petition(&self) -> Option<&PetitionCard> {
        let id = self.selected_petition_id.as_deref()?;
        self.inbox.petitions.iter().find(|p| p.id == id)
    }

    pub fn current_proposal(&self) -> Option<&ProposalCard> {
        let id = self.selected_proposal_id.as_deref()?;
        self.inbox.proposals.iter().find(|p| p.id == id)
    }

    pub fn refresh_now(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            self.inbox = demo_inbox(now_ms());
            self.status_msg = Some(("demo inbox reset".into(), false));
            self.selected_petition_id = self.inbox.petitions.first().map(|p| p.id.clone());
            self.selected_proposal_id = self.inbox.proposals.first().map(|p| p.id.clone());
            cx.notify();
            return;
        }
        let bin = summonr_bin();
        cx.spawn(async move |this, cx| {
            let next = cx
                .background_executor()
                .spawn(async move {
                    let env = fetch_inbox_envelopes(&bin);
                    build_inbox(&env)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.demo {
                    view.apply_inbox(next);
                    view.status_msg = Some(("refreshed".into(), false));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn decide_selected(&mut self, approve: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.tab {
            InboxTab::Petitions => {
                let Some(card) = self.current_petition().cloned() else {
                    return;
                };
                if self.demo {
                    self.inbox.petitions.retain(|p| p.id != card.id);
                    self.reconcile_selection();
                    self.status_msg = Some((
                        format!(
                            "demo: {} {} (no core change)",
                            card.id,
                            if approve { "permitted" } else { "denied" }
                        ),
                        false,
                    ));
                    cx.notify();
                    return;
                }
                self.busy = true;
                let bin = summonr_bin();
                let id = card.id.clone();
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { decide_petition(&bin, &id, approve) })
                        .await;
                    let bin2 = summonr_bin();
                    let next = cx
                        .background_executor()
                        .spawn(async move {
                            let env = fetch_inbox_envelopes(&bin2);
                            build_inbox(&env)
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.busy = false;
                        if !view.demo {
                            view.apply_inbox(next);
                            view.status_msg = match res {
                                Ok(msg) => Some((msg, false)),
                                Err(err) => Some((err, true)),
                            };
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            InboxTab::Proposals => {
                let Some(card) = self.current_proposal().cloned() else {
                    return;
                };
                if self.demo {
                    self.inbox.proposals.retain(|p| p.id != card.id);
                    self.reconcile_selection();
                    self.status_msg = Some((
                        format!(
                            "demo: {} {} (no core change)",
                            card.id,
                            if approve { "accepted" } else { "rejected" }
                        ),
                        false,
                    ));
                    cx.notify();
                    return;
                }
                self.busy = true;
                let bin = summonr_bin();
                let id = card.id.clone();
                let confirm = card.needs_confirm;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { decide_proposal(&bin, &id, approve, confirm) })
                        .await;
                    let bin2 = summonr_bin();
                    let next = cx
                        .background_executor()
                        .spawn(async move {
                            let env = fetch_inbox_envelopes(&bin2);
                            build_inbox(&env)
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.busy = false;
                        if !view.demo {
                            view.apply_inbox(next);
                            view.status_msg = match res {
                                Ok(msg) => Some((msg, false)),
                                Err(err) => Some((err, true)),
                            };
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn open_strand_for_selected(&mut self, cx: &mut Context<Self>) {
        if self.tab != InboxTab::Petitions {
            return;
        }
        let Some(card) = self.current_petition() else {
            return;
        };
        if card.summon.is_empty() {
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.arg("strand");
            if self.demo {
                cmd.arg("--demo");
            } else {
                cmd.arg("--").arg(&card.summon);
            }
            match cmd.spawn() {
                Ok(_) => {
                    self.status_msg =
                        Some((format!("opened strand for {}", card.summon), false));
                }
                Err(e) => {
                    self.status_msg = Some((format!("could not launch strand: {e}"), true));
                }
            }
            cx.notify();
        }
    }

    fn render_header(&self, fonts: &PanelFonts, cx: &mut Context<Self>) -> impl IntoElement {
        let pet_count = self.inbox.petitions.len();
        let prop_count = self.inbox.proposals.len();

        let pet_active = self.tab == InboxTab::Petitions;
        let prop_active = self.tab == InboxTab::Proposals;

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_6()
            .py_3()
            .border_b_1()
            .border_color(rgb(Ink::Rule.hex()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .font_family(fonts.display.clone())
                            .text_size(px(24.0))
                            .text_color(rgb(Ink::Ink.hex()))
                            .child("Petitions & Proposals"),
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
                                .text_size(px(11.0))
                                .text_color(rgb(Ink::Apricot.hex()))
                                .child("DEMO"),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .ml_4()
                            .child(
                                div()
                                    .id("tab-petitions")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if pet_active {
                                        rgb(Ink::Apricot.hex())
                                    } else {
                                        rgb(Ink::Rule.hex())
                                    })
                                    .bg(if pet_active {
                                        ink_rgba(Ink::Apricot, 0.12)
                                    } else {
                                        ink_rgba(Ink::Paper, 1.0)
                                    })
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(if pet_active {
                                        rgb(Ink::Apricot.hex())
                                    } else {
                                        rgb(Ink::Dim.hex())
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.switch_tab(InboxTab::Petitions);
                                        cx.notify();
                                    }))
                                    .child(format!("Petitions ({pet_count})")),
                            )
                            .child(
                                div()
                                    .id("tab-proposals")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if prop_active {
                                        rgb(Ink::Violet.hex())
                                    } else {
                                        rgb(Ink::Rule.hex())
                                    })
                                    .bg(if prop_active {
                                        ink_rgba(Ink::Violet, 0.12)
                                    } else {
                                        ink_rgba(Ink::Paper, 1.0)
                                    })
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(if prop_active {
                                        rgb(Ink::Violet.hex())
                                    } else {
                                        rgb(Ink::Dim.hex())
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.switch_tab(InboxTab::Proposals);
                                        cx.notify();
                                    }))
                                    .child(format!("Proposals ({prop_count})")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .when_some(self.status_msg.clone(), |el, (msg, is_err)| {
                        el.child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.0))
                                .text_color(if is_err {
                                    rgb(Ink::Rubric.hex())
                                } else {
                                    rgb(Ink::Ink2.hex())
                                })
                                .child(msg),
                        )
                    })
                    .when_some(self.inbox.notice.clone(), |el, note| {
                        el.child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.0))
                                .text_color(rgb(Ink::Rubric.hex()))
                                .child(note),
                        )
                    })
                    .child(
                        div()
                            .font_family(fonts.mono.clone())
                            .text_size(px(11.0))
                            .text_color(rgb(Ink::Faint.hex()))
                            .child("Tab switch · a approve · x deny · s strand · d demo · q quit"),
                    ),
            )
    }

    fn render_list(&self, fonts: &PanelFonts, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let mut list = div()
            .id("inbox-list")
            .w(px(390.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .bg(rgb(Ink::Panel.hex()))
            .border_r_1()
            .border_color(rgb(Ink::Rule.hex()))
            .p_4()
            .gap_2();

        match self.tab {
            InboxTab::Petitions => {
                if self.inbox.petitions.is_empty() {
                    list = list.child(
                        div()
                            .p_4()
                            .font_family(fonts.display.clone())
                            .text_size(px(15.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child("No petitions await your decision."),
                    );
                } else {
                    for (idx, p) in self.inbox.petitions.iter().enumerate() {
                        let selected = self.selected_petition_id.as_deref() == Some(p.id.as_str());
                        let pid = p.id.clone();
                        let age = format_age(p.created_ms, now);
                        let who = p
                            .familiar
                            .as_deref()
                            .map(|f| format!("familiar:{f}"))
                            .unwrap_or_else(|| "owner".into());
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("pet-{idx}")))
                                .cursor_pointer()
                                .p_3()
                                .rounded_sm()
                                .border_1()
                                .border_color(if selected {
                                    rgb(Ink::Apricot.hex())
                                } else {
                                    rgb(Ink::Rule.hex())
                                })
                                .bg(if selected {
                                    ink_rgba(Ink::Apricot, 0.08)
                                } else {
                                    ink_rgba(Ink::Paper, 1.0)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected_petition_id = Some(pid.clone());
                                    cx.notify();
                                }))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .font_family(fonts.mono.clone())
                                                .text_size(px(12.0))
                                                .text_color(rgb(Ink::Ink.hex()))
                                                .child(p.id.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family(fonts.mono.clone())
                                                .text_size(px(11.0))
                                                .text_color(rgb(Ink::Dim.hex()))
                                                .child(age),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family(fonts.display.clone())
                                        .text_size(px(15.0))
                                        .text_color(rgb(Ink::Ink.hex()))
                                        .child(format!("{} · {}", p.ritual, p.operation)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .font_family(fonts.mono.clone())
                                                .text_size(px(11.0))
                                                .text_color(rgb(Ink::Dim.hex()))
                                                .child(who),
                                        )
                                        .when(p.is_model_held, |el| {
                                            el.child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(ink_rgba(Ink::Violet, 0.14))
                                                    .border_1()
                                                    .border_color(rgb(Ink::Violet.hex()))
                                                    .font_family(fonts.mono.clone())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(Ink::Violet.hex()))
                                                    .child("hold: model"),
                                            )
                                        }),
                                ),
                        );
                    }
                }
            }
            InboxTab::Proposals => {
                if self.inbox.proposals.is_empty() {
                    list = list.child(
                        div()
                            .p_4()
                            .font_family(fonts.display.clone())
                            .text_size(px(15.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child("No pending ritual proposals."),
                    );
                } else {
                    for (idx, p) in self.inbox.proposals.iter().enumerate() {
                        let selected = self.selected_proposal_id.as_deref() == Some(p.id.as_str());
                        let pid = p.id.clone();
                        let age = format_age(p.created_ms, now);
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("prop-{idx}")))
                                .cursor_pointer()
                                .p_3()
                                .rounded_sm()
                                .border_1()
                                .border_color(if selected {
                                    rgb(Ink::Violet.hex())
                                } else {
                                    rgb(Ink::Rule.hex())
                                })
                                .bg(if selected {
                                    ink_rgba(Ink::Violet, 0.08)
                                } else {
                                    ink_rgba(Ink::Paper, 1.0)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected_proposal_id = Some(pid.clone());
                                    cx.notify();
                                }))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .font_family(fonts.display.clone())
                                                .text_size(px(16.0))
                                                .text_color(rgb(Ink::Ink.hex()))
                                                .child(p.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family(fonts.mono.clone())
                                                .text_size(px(11.0))
                                                .text_color(rgb(Ink::Dim.hex()))
                                                .child(age),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family(fonts.mono.clone())
                                        .text_size(px(11.0))
                                        .text_color(rgb(Ink::Dim.hex()))
                                        .child(format!("{} · {}", p.id, p.submitter)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .when(p.crystallized, |el| {
                                            el.child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(ink_rgba(Ink::Violet, 0.14))
                                                    .border_1()
                                                    .border_color(rgb(Ink::Violet.hex()))
                                                    .font_family(fonts.mono.clone())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(Ink::Violet.hex()))
                                                    .child("MODEL → CODE"),
                                            )
                                        })
                                        .when_some(p.revises_version, |el, v| {
                                            el.child(
                                                div()
                                                    .font_family(fonts.mono.clone())
                                                    .text_size(px(10.0))
                                                    .text_color(rgb(Ink::ApricotBright.hex()))
                                                    .child(format!("revises v{v}")),
                                            )
                                        }),
                                ),
                        );
                    }
                }
            }
        }
        list
    }

    fn render_detail(&self, fonts: &PanelFonts, cx: &mut Context<Self>) -> impl IntoElement {
        let mut pane = div()
            .id("inbox-detail")
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .p_6()
            .gap_5();

        match self.tab {
            InboxTab::Petitions => {
                let Some(p) = self.current_petition() else {
                    return pane.child(
                        div()
                            .font_family(fonts.display.clone())
                            .text_size(px(16.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child("Select a petition on the left to inspect its arguments, provenance, and authority."),
                    );
                };
                pane = pane
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_4()
                                    .child(render_seal(
                                        &p.ritual,
                                        if p.is_model_held {
                                            Ink::Violet
                                        } else {
                                            Ink::Apricot
                                        },
                                        fonts,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .font_family(fonts.display.clone())
                                                    .text_size(px(24.0))
                                                    .text_color(rgb(Ink::Ink.hex()))
                                                    .child(format!("{} · {}", p.ritual, p.operation)),
                                            )
                                            .child(
                                                div()
                                                    .font_family(fonts.mono.clone())
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(Ink::Dim.hex()))
                                                    .child(format!(
                                                        "petition {} · run {} · step {} · effect {}",
                                                        p.id, p.summon, p.step, p.effect
                                                    )),
                                            ),
                                    ),
                            )
                            .when(p.is_model_held, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(ink_rgba(Ink::Violet, 0.14))
                                        .border_1()
                                        .border_color(rgb(Ink::Violet.hex()))
                                        .font_family(fonts.mono.clone())
                                        .text_size(px(12.0))
                                        .text_color(rgb(Ink::Violet.hex()))
                                        .child("HOLD: MODEL TAINT"),
                                )
                            }),
                    )
                    .when(!p.held_by.is_empty(), |el| {
                        el.child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.0))
                                .text_color(rgb(Ink::Apricot.hex()))
                                .child(format!("held_by: {}", p.held_by.join(", "))),
                        )
                    })
                    .when_some(p.digest.clone(), |el, d| {
                        el.child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(11.0))
                                .text_color(rgb(Ink::Faint.hex()))
                                .child(format!("bound to {d}")),
                        )
                    })
                    .when(!p.because_text.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgb(Ink::Rule.hex()))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .font_family(fonts.small_caps.clone())
                                        .text_size(px(11.0))
                                        .text_color(rgb(Ink::Violet.hex()))
                                        .child("REASONING (MODEL / STEP CONTEXT)"),
                                )
                                .child(
                                    div()
                                        .font_family(fonts.display.clone())
                                        .text_size(px(14.0))
                                        .text_color(rgb(Ink::Ink.hex()))
                                        .child(p.because_text.clone()),
                                ),
                        )
                    })
                    .child(
                        div()
                            .p_4()
                            .rounded_sm()
                            .bg(rgb(Ink::Panel.hex()))
                            .border_l_2()
                            .border_color(rgb(Ink::Apricot.hex()))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(12.0))
                                    .text_color(rgb(Ink::Dim.hex()))
                                    .child("ARGUMENTS"),
                            )
                            .child(render_code_block(&p.arguments_pretty, fonts)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_2()
                            .child(
                                div()
                                    .id("btn-permit")
                                    .cursor_pointer()
                                    .px_4()
                                    .py_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(Ink::Ink2.hex()))
                                    .bg(ink_rgba(Ink::Ink2, 0.12))
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(rgb(Ink::Ink2.hex()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.decide_selected(true, cx);
                                    }))
                                    .child("Permit (a)"),
                            )
                            .child(
                                div()
                                    .id("btn-deny")
                                    .cursor_pointer()
                                    .px_4()
                                    .py_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(Ink::Rubric.hex()))
                                    .bg(ink_rgba(Ink::Rubric, 0.10))
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(rgb(Ink::Rubric.hex()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.decide_selected(false, cx);
                                    }))
                                    .child("Deny (x)"),
                            )
                            .when(!p.summon.is_empty(), |el| {
                                el.child(
                                    div()
                                        .id("btn-open-strand")
                                        .cursor_pointer()
                                        .px_4()
                                        .py_2()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(rgb(Ink::Rule.hex()))
                                        .font_family(fonts.small_caps.clone())
                                        .text_size(px(13.0))
                                        .text_color(rgb(Ink::Dim.hex()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_strand_for_selected(cx);
                                        }))
                                        .child("Open Strand (s)"),
                                )
                            }),
                    );
            }
            InboxTab::Proposals => {
                let Some(p) = self.current_proposal() else {
                    return pane.child(
                        div()
                            .font_family(fonts.display.clone())
                            .text_size(px(16.0))
                            .text_color(rgb(Ink::Dim.hex()))
                            .child("Select a proposal on the left to inspect its revision evidence and YAML definition."),
                    );
                };
                let accept_label = if p.needs_confirm {
                    "Accept --confirm (a)"
                } else {
                    "Accept (a)"
                };
                pane = pane
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_4()
                                    .child(render_seal(
                                        &p.name,
                                        if p.crystallized {
                                            Ink::Violet
                                        } else {
                                            Ink::Ink2
                                        },
                                        fonts,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .font_family(fonts.display.clone())
                                                    .text_size(px(24.0))
                                                    .text_color(rgb(Ink::Ink.hex()))
                                                    .child(p.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(fonts.mono.clone())
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(Ink::Dim.hex()))
                                                    .child(format!(
                                                        "proposal {} · by {} · hash {}",
                                                        p.id, p.submitter, p.hash
                                                    )),
                                            ),
                                    ),
                            )
                            .when(p.crystallized, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(ink_rgba(Ink::Violet, 0.14))
                                        .border_1()
                                        .border_color(rgb(Ink::Violet.hex()))
                                        .font_family(fonts.mono.clone())
                                        .text_size(px(12.0))
                                        .text_color(rgb(Ink::Violet.hex()))
                                        .child("MODEL → CODE CRYSTALLIZATION"),
                                )
                            }),
                    )
                    .when_some(p.revises_version, |el, v| {
                        let rev_hash = p.revises_hash.as_deref().unwrap_or("");
                        el.child(
                            div()
                                .font_family(fonts.mono.clone())
                                .text_size(px(12.0))
                                .text_color(rgb(Ink::ApricotBright.hex()))
                                .child(format!("revises version v{v} ({rev_hash})")),
                        )
                    })
                    .when(!p.summary_lines.is_empty(), |el| {
                        let mut box_el = div()
                            .p_3()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(Ink::Rule.hex()))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(11.0))
                                    .text_color(rgb(Ink::Violet.hex()))
                                    .child("TRANSMUTATION EVIDENCE"),
                            );
                        for line in &p.summary_lines {
                            box_el = box_el.child(
                                div()
                                    .font_family(fonts.mono.clone())
                                    .text_size(px(12.0))
                                    .text_color(rgb(Ink::Ink.hex()))
                                    .child(format!("• {line}")),
                            );
                        }
                        el.child(box_el)
                    })
                    .child(
                        div()
                            .p_4()
                            .rounded_sm()
                            .bg(rgb(Ink::Panel.hex()))
                            .border_l_2()
                            .border_color(rgb(Ink::Violet.hex()))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(12.0))
                                    .text_color(rgb(Ink::Dim.hex()))
                                    .child("RITUAL DEFINITION"),
                            )
                            .child(render_code_block(
                                p.definition
                                    .as_deref()
                                    .unwrap_or("(definition not loaded)"),
                                fonts,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_2()
                            .child(
                                div()
                                    .id("btn-accept")
                                    .cursor_pointer()
                                    .px_4()
                                    .py_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(Ink::Ink2.hex()))
                                    .bg(ink_rgba(Ink::Ink2, 0.12))
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(rgb(Ink::Ink2.hex()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.decide_selected(true, cx);
                                    }))
                                    .child(accept_label),
                            )
                            .child(
                                div()
                                    .id("btn-reject")
                                    .cursor_pointer()
                                    .px_4()
                                    .py_2()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(rgb(Ink::Rubric.hex()))
                                    .bg(ink_rgba(Ink::Rubric, 0.10))
                                    .font_family(fonts.small_caps.clone())
                                    .text_size(px(13.0))
                                    .text_color(rgb(Ink::Rubric.hex()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.decide_selected(false, cx);
                                    }))
                                    .child("Reject (x)"),
                            ),
                    );
            }
        }
        pane
    }
}

impl Render for PetitionsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fonts = cx.global::<PanelFonts>().clone();

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(Ink::Paper.hex()))
            .text_color(rgb(Ink::Ink.hex()))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "q" | "escape" => window.remove_window(),
                    "tab" => {
                        this.toggle_tab();
                        cx.notify();
                    }
                    "up" | "k" => {
                        this.move_selection(-1);
                        cx.notify();
                    }
                    "down" | "j" => {
                        this.move_selection(1);
                        cx.notify();
                    }
                    "a" => this.decide_selected(true, cx),
                    "x" => this.decide_selected(false, cx),
                    "s" => this.open_strand_for_selected(cx),
                    "d" => {
                        this.toggle_demo();
                        cx.notify();
                    }
                    "r" => this.refresh_now(cx),
                    _ => {}
                }
            }))
            .child(self.render_header(&fonts, cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h(px(0.0))
                    .child(self.render_list(&fonts, cx))
                    .child(self.render_detail(&fonts, cx)),
            )
    }
}
