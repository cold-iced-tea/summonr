mod board_art;
mod camera;
mod client;
mod drafts;
mod inscription;
#[path = "../../crates/summonr-proto/src/ipc_frame.rs"]
mod ipc_frame;
mod laboratory;
mod nucleus;
mod orrery;
mod realm;
mod review;
mod review_ui;
mod sanitize;
mod seal;
mod tools;
#[path = "../../crates/summonr-proto/src/window_design.rs"]
mod window_design;
mod wordmark;
use client::{Board, Monitor};
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{Input, InputEvent, InputState},
};
use std::{collections::HashMap, path::PathBuf, time::Duration};

const INK: u32 = 0xd6dfbc;
const DIM: u32 = 0xa0ac8b;
const VIOLET: u32 = 0xb39cc5;
const APRICOT: u32 = 0xffb885;
const RULE: u32 = 0x333b2a;
const ROW: u32 = 0x242e1d;
const PAPER: u32 = 0x090b09;

struct BoardFont(SharedString);
impl Global for BoardFont {}
fn board_font(cx: &App) -> SharedString {
    cx.try_global::<BoardFont>()
        .map(|f| f.0.clone())
        .unwrap_or_else(|| "monospace".into())
}
struct DisplayFont(SharedString);
impl Global for DisplayFont {}
fn display_font(cx: &App) -> SharedString {
    cx.try_global::<DisplayFont>()
        .map(|f| f.0.clone())
        .unwrap_or_else(|| "serif".into())
}
fn reduced_motion() -> bool {
    std::env::var("SUMMONR_REDUCED_MOTION")
        .is_ok_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}
fn page(cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_3()
        .p_5()
        .bg(rgb(PAPER))
        .text_color(rgb(INK))
        .font_family(board_font(cx))
}
fn type_line(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .child(text.into())
}

fn artwork(text: &str, size: f32, color: u32) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .text_size(px(size))
        .line_height(px(size * 1.06))
        .text_color(rgb(color))
        .child(text.to_owned())
}

fn column(text: impl Into<SharedString>, width: f32, color: u32) -> Div {
    type_line(text, 12., color)
        .w(px(width))
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
}
fn elapsed(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.)
    } else {
        format!("{}:{:02}", ms / 60_000, ms / 1000 % 60)
    }
}
fn outcome_ink(status: &str) -> u32 {
    match status {
        "failed" | "invalid" | "interrupted" | "exhausted" => 0xf49686,
        "running" | "pending_owner" | "held" => APRICOT,
        "returned" | "accepted" => 0xb9d799,
        _ => DIM,
    }
}
fn run_status(state: &str, waiting: bool) -> String {
    if waiting {
        return "Needs your review".into();
    }
    match state {
        "returned" => "Completed",
        "running" => "Running",
        "exhausted" => "Reached a resource limit",
        "interrupted" => "Interrupted",
        "failed" => "Failed",
        "" => "Loading…",
        other => other,
    }
    .into()
}
fn options(w: f32, h: f32, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(w), px(h)),
            cx,
        ))),
        app_id: Some("summonr-desktop".into()),
        ..Default::default()
    }
}
struct RunWindow {
    socket: PathBuf,
    reading: Option<usize>,
    inline: bool,
    id: String,
    data: Monitor,
    error: String,
}
impl RunWindow {
    fn new(path: PathBuf, id: String, inline: bool, cx: &mut Context<Self>) -> Self {
        let key = id.clone();
        let socket = path.clone();
        cx.spawn(async move |this, cx| {
            if inline {
                cx.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
                if this.upgrade().is_none() {
                    return;
                }
            }
            let mut data = Monitor::default();
            loop {
                let socket = path.clone();
                let key = key.clone();
                let (fresh, err) = cx
                    .background_executor()
                    .spawn(async move {
                        let err = data.refresh(&socket, &key).err().unwrap_or_default();
                        (data, err)
                    })
                    .await;
                data = fresh;
                let delay_ms = if err.is_empty() && data.more_events {
                    0
                } else if err.is_empty() && data.state == "running" {
                    160
                } else {
                    1000
                };
                if this
                    .update(cx, |v, cx| {
                        v.error = err;
                        v.data = data.clone();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                if this.upgrade().is_none() {
                    break;
                }
            }
        })
        .detach();
        Self {
            id,
            socket,
            inline,
            reading: None,
            data: Default::default(),
            error: String::new(),
        }
    }
}
impl RunWindow {
    fn open_review(&mut self, cx: &mut Context<Self>) {
        let run = (!self.id.starts_with("rite-")).then(|| self.id.clone());
        if let Err(error) = review::open(self.socket.clone(), run, cx) {
            self.error = error;
            cx.notify();
        }
    }

    fn seal_view(&self, cx: &mut Context<Self>) -> Div {
        let d = &self.data;
        let seal = &d.seal;
        let selected = self.reading.or(seal.last);
        let strokes = seal.strokes.clone();
        let mut drawing = div()
            .relative()
            .flex_shrink_0()
            .w(px(91. * seal.sites.len().div_ceil(9) as f32))
            .h(px(62.))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, win, _| {
                        let mut pen = PathBuilder::stroke(px(1.));
                        for &(a, b) in &strokes {
                            let (x, y) = seal::position(a);
                            pen.move_to(bounds.origin + point(px(x), px(y)));
                            let (x, y) = seal::position(b);
                            pen.line_to(bounds.origin + point(px(x), px(y)));
                        }
                        if let Ok(path) = pen.build() {
                            win.paint_path(path, rgb(VIOLET));
                        }
                    },
                )
                .absolute()
                .size_full(),
            );
        for (i, site) in seal.sites.iter().enumerate() {
            let held = d.questions.iter().any(|(step, _)| step == &site.name);
            if site.evidence.is_none() && !held {
                continue;
            }
            let (x, y) = seal::position(i);
            let color = if held || selected == Some(i) {
                APRICOT
            } else {
                VIOLET
            };
            drawing = drawing.child(
                div()
                    .id(("seal-site", i))
                    .absolute()
                    .left(px(x - 8.))
                    .top(px(y - 8.))
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(if held { 8. } else { 5. }))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(color))
                            .bg(rgb(if held { PAPER } else { color })),
                    )
                    .on_hover(cx.listener(move |v, over, _, cx| {
                        if *over && v.reading != Some(i) {
                            v.reading = Some(i);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if held {
                            v.open_review(cx);
                        }
                        v.reading = Some(i);
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(div().id("seal-scroll").overflow_x_scroll().child(drawing))
            .when_some(selected.and_then(|i| seal.sites.get(i)), |el, site| {
                el.child(type_line(
                    format!("{}   {}", site.name, site.evidence.as_deref().unwrap_or("")),
                    12.,
                    INK,
                ))
            })
    }
}

impl Render for RunWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let seal = self.seal_view(cx);
        let d = &self.data;
        let has_seal = d.seal.last.is_some()
            || d.seal
                .sites
                .iter()
                .any(|s| d.questions.iter().any(|(step, _)| step == &s.name));
        let questions = || {
            d.questions
                .iter()
                .map(|(_, q)| type_line(q.clone(), 13., APRICOT))
        };
        if self.inline {
            let rite = self.id.starts_with("rite-");
            return div()
                .id("preview-evidence")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .child(type_line("RUN PREVIEW", 12., DIM))
                .child(
                    type_line(
                        if d.name.is_empty() {
                            "Reading record…".to_owned()
                        } else {
                            d.name.clone()
                        },
                        18.,
                        INK,
                    )
                    .mt_2(),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .mt_1()
                        .child(seal::id_sigil(&self.id, outcome_ink(&d.state)))
                        .child(type_line(self.id.clone(), 12., DIM)),
                )
                .child(
                    type_line(run_status(&d.state, d.waiting), 14., outcome_ink(&d.state)).mt_1(),
                )
                .when(!self.error.is_empty(), |el| {
                    el.child(type_line(self.error.clone(), 13., APRICOT))
                })
                .when(has_seal, |el| el.child(seal))
                .children(questions())
                .when(d.waiting, |el| {
                    el.child(
                        tools::button("Review pending actions", APRICOT)
                            .on_click(cx.listener(|v, _, _, cx| v.open_review(cx))),
                    )
                })
                .when_some(d.run_error.clone(), |el, error| {
                    el.child(type_line("Recorded error", 12., DIM).mt_3())
                        .child(type_line(error, 14., 0xf49686))
                })
                .when_some(d.last_step.clone().filter(|_| !has_seal), |el, step| {
                    el.child(
                        type_line(
                            if d.more_events {
                                "Step observed · reading ledger…"
                            } else {
                                "Last observed step"
                            },
                            12.,
                            DIM,
                        )
                        .mt_3(),
                    )
                    .child(type_line(step, 14., INK))
                })
                .when_some(
                    client::child_progress(&d.record["children"]),
                    |el, progress| el.child(type_line(progress, 12., DIM).mt_2()),
                )
                .when(d.run_error.is_none() && !d.result.is_empty(), |el| {
                    let summary = client::result_summary(&d.record["result"]);
                    el.child(type_line("Result", 12., DIM).mt_3())
                        .when(!summary.is_empty(), |el| {
                            el.child(
                                type_line(summary.join("  ·  "), 13., VIOLET)
                                    .bg(rgb(ROW))
                                    .p_2(),
                            )
                        })
                        .child(type_line(d.result.clone(), 13., INK))
                })
                .child(type_line(if rite { "Stages" } else { "Recent evidence" }, 12., DIM).mt_3())
                .children(
                    d.lines
                        .iter()
                        .take(if rite { d.lines.len() } else { 4 })
                        .map(|l| type_line(format!("{}  {}", l.position, l.text), 12., INK).mt_1()),
                )
                .into_any_element();
        }
        let design = &d.design;
        let accent =
            u32::from_str_radix(design.accent.trim_start_matches('#'), 16).unwrap_or(VIOLET);
        let title = if design.title.is_empty() {
            &d.name
        } else {
            &design.title
        };
        window.set_window_title(&format!(
            "{} · {}",
            if title.is_empty() { "Summonr" } else { title },
            self.id
        ));
        let side = design.layout == Some(window_design::WindowLayout::Sidebar)
            && window.viewport_size().width >= px(540.);
        let header = div()
            .flex()
            .flex_col()
            .gap_2()
            .when(side, |el| {
                el.w(px(188.))
                    .flex_shrink_0()
                    .pr_3()
                    .border_r_1()
                    .border_color(rgb(0x46414b))
            })
            .overflow_hidden()
            .when(!design.masthead.is_empty(), |el| {
                el.child(artwork(&design.masthead.join("\n"), 13., accent))
            })
            .child(div().text_xl().text_color(rgb(accent)).child(title.clone()))
            .when(!design.by.is_empty(), |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(rgb(DIM))
                        .child(format!("by {}", design.by)),
                )
            });
        let body = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().child(format!(
                "{}   {}   {}",
                d.name,
                self.id,
                run_status(&d.state, d.waiting)
            )))
            .when(has_seal, |el| el.child(seal))
            .when(d.waiting, |el| {
                el.child(
                    tools::button("Review pending actions", APRICOT)
                        .on_click(cx.listener(|v, _, _, cx| v.open_review(cx))),
                )
            })
            .children(questions())
            .when(!self.error.is_empty(), |el| {
                el.child(format!("Last observation · {}", self.error))
            })
            .child(
                div()
                    .flex()
                    .justify_between()
                    .border_b_1()
                    .pb_1()
                    .border_color(rgb(RULE))
                    .child(type_line(
                        if self.id.starts_with("rite-") {
                            "Stage sequence"
                        } else {
                            "Run ledger"
                        },
                        12.,
                        DIM,
                    ))
                    .child(type_line(
                        if d.waiting {
                            "? Waiting for you"
                        } else if self.id.starts_with("rite-") {
                            "gate"
                        } else {
                            "elapsed"
                        },
                        12.,
                        if d.waiting { APRICOT } else { DIM },
                    )),
            )
            .child(
                div()
                    .id("trace")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(d.lines.iter().map(|l| {
                        div()
                            .flex()
                            .gap_2()
                            .items_start()
                            .px_1()
                            .py_1()
                            .when(l.current, |el| el.bg(rgb(ROW)))
                            .child(type_line(if l.current { "›" } else { " " }, 14., APRICOT))
                            .child(type_line(l.position.clone(), 12., accent))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(14.))
                                    .child(l.text.clone()),
                            )
                            .child(type_line(l.clock.clone(), 12., DIM))
                    })),
            )
            .when(!d.result.is_empty(), |el| {
                el.child(
                    div()
                        .id("result")
                        .max_h(px(100.))
                        .overflow_y_scroll()
                        .text_color(rgb(accent))
                        .child(d.result.clone()),
                )
            });
        page(cx)
            .when(side, |el| el.flex_row())
            .child(header)
            .child(body)
            .into_any_element()
    }
}

struct Console {
    filter: Entity<InputState>,
    search_open: bool,
    orrery: Option<WindowHandle<orrery::Orrery>>,
    marain: bool,
    reading: &'static inscription::Reading,
    inscription_fade: f32,
    wake_frame: u8,
    translation: Option<Task<()>>,
    selected: Option<String>,
    preview: Option<Entity<RunWindow>>,
    directory_scroll: ScrollHandle,
    host: String,
    orbit: u32,
    motion: Option<Task<()>>,
    still: bool,
    socket: Option<PathBuf>,
    board: Board,
    connection: String,
    message: String,
    busy: bool,
    input: Entity<InputState>,
    windows: HashMap<String, WindowHandle<RunWindow>>,
}
impl Console {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("run NAME …   /   rite start FILE   /   open ID")
        });
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Ritual, run ID or status"));
        cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.directory_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        })
        .detach();
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, win, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.submit(win, cx)
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut path = None;
            loop {
                let (socket, board) = cx
                    .background_executor()
                    .spawn(async move {
                        let found = path.map(Ok).unwrap_or_else(client::socket);
                        let data = found
                            .as_ref()
                            .map_err(Clone::clone)
                            .and_then(|p| client::board(p));
                        (found.ok(), data)
                    })
                    .await;
                path = socket.clone();
                let delay_ms = if board.as_ref().is_ok_and(|b| b.active > 0) {
                    300
                } else {
                    1000
                };
                if this
                    .update(cx, |v, cx| {
                        v.socket = socket;
                        match board {
                            Ok(b) => {
                                v.board = b;
                                v.connection.clear()
                            }
                            Err(e) => v.connection = e,
                        }
                        let animate = v.board.active > 0 && v.connection.is_empty() && !v.still;
                        if animate && v.motion.is_none() {
                            v.motion = Some(cx.spawn(async |this, cx| {
                                loop {
                                    cx.background_executor()
                                        .timer(Duration::from_millis(125))
                                        .await;
                                    if this
                                        .update(cx, |v, cx| {
                                            v.orbit = v.orbit.wrapping_add(1);
                                            cx.notify()
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }));
                        } else if !animate {
                            v.motion = None;
                            v.orbit = 0;
                        }
                        v.windows.retain(|_, h| h.read(cx).is_ok());
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                if this.upgrade().is_none() {
                    break;
                }
            }
        })
        .detach();
        let still = std::env::var_os("SUMMONR_REDUCED_MOTION").is_some();
        let wake = inscription::first_launch() && !still;
        if wake {
            cx.spawn(async |this, cx| {
                for frame in 1..=board_art::AWAKE {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                    if this
                        .update(cx, |v, cx| {
                            v.wake_frame = frame;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let translation = (!still).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(if wake { 4 } else { 3 }))
                    .await;
                for frame in 1..=12 {
                    if this
                        .update(cx, |v, cx| {
                            v.marain = frame < 6;
                            v.inscription_fade = (frame as f32 - 6.).abs() / 6.;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(45))
                        .await;
                }
            })
        });
        Self {
            filter,
            search_open: false,
            marain: !still,
            reading: inscription::Reading::desktop(),
            inscription_fade: 1.,
            wake_frame: if wake { 0 } else { board_art::AWAKE },
            translation,
            orrery: None,
            selected: None,
            preview: None,
            directory_scroll: ScrollHandle::new(),
            host: std::fs::read_to_string("/proc/sys/kernel/hostname")
                .unwrap_or_else(|_| "localhost".into())
                .trim()
                .to_owned(),
            orbit: 0,
            motion: None,
            still,
            socket: None,
            board: Default::default(),
            connection: "Connecting…".into(),
            message: String::new(),
            busy: false,
            input,
            windows: HashMap::new(),
        }
    }
    fn open_review(&mut self, cx: &mut Context<Self>) {
        let result = self
            .socket
            .clone()
            .ok_or_else(|| "Cannot review actions until the core is connected.".to_owned())
            .and_then(|path| review::open(path, None, cx));
        if let Err(e) = result {
            self.message = e;
            cx.notify();
        }
    }
    fn open_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = tools::open(window, cx) {
            self.message = e;
            cx.notify();
        }
    }
    fn open_orrery(&mut self, cx: &mut Context<Self>) {
        if self
            .orrery
            .is_some_and(|h| h.update(cx, |_, w, _| w.activate_window()).is_ok())
        {
            return;
        }
        let host = self.host.clone();
        let path = self.socket.clone();
        let options = options(920., 640., cx);
        match cx.open_window(options, move |_, cx| {
            cx.new(|cx| orrery::Orrery::new(host, path, cx))
        }) {
            Ok(handle) => self.orrery = Some(handle),
            Err(e) => self.message = format!("Cannot open Orrery: {e}"),
        }
        cx.notify();
    }
    fn open(&mut self, id: String, focus: bool, cx: &mut Context<Self>) {
        if let Some(handle) = self.windows.get(&id)
            && handle
                .update(cx, |_, w, _| {
                    if focus {
                        w.activate_window();
                    }
                })
                .is_ok()
        {
            return;
        }
        let Some(path) = self.socket.clone() else {
            self.message = "Waiting for core socket".into();
            cx.notify();
            return;
        };
        let key = id.clone();
        let mut options = options(570., 480., cx);
        options.focus = focus;
        match cx.open_window(options, move |_, cx| {
            cx.new(|cx| RunWindow::new(path, key, false, cx))
        }) {
            Ok(handle) => {
                self.windows.insert(id, handle);
            }
            Err(e) => self.message = format!("Cannot open window: {e}"),
        }
        cx.notify();
    }
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        let Some(args) = shlex::split(&raw) else {
            self.message = "Unclosed quote".into();
            cx.notify();
            return;
        };
        if args.is_empty() {
            return;
        }
        if args.as_slice() == ["tools"] {
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            if let Err(e) = tools::open(window, cx) {
                self.message = e;
                cx.notify();
            }
            return;
        }
        if args.as_slice() == ["laboratory"] {
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            if let Err(e) = laboratory::open(self.socket.clone(), None, cx) {
                self.message = e;
                cx.notify();
            }
            return;
        }
        if args.as_slice() == ["orrery"] {
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            self.open_orrery(cx);
            return;
        }
        if args[0] == "open" && args.len() == 2 {
            self.open(args[1].clone(), true, cx);
            return;
        }
        if self.busy {
            return;
        }
        if !(args[0] == "run" || (args[0] == "rite" && args.get(1).is_some_and(|s| s == "start"))) {
            self.message = "Use run NAME, rite start FILE, or open ID.".into();
            cx.notify();
            return;
        }
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        self.busy = true;
        self.message = format!("Submitted · {raw}");
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client::command(&args) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match result {
                    Ok(r) => {
                        if let Some(id) = r["summon"].as_str().or(r["id"].as_str()) {
                            v.message = format!("Opened {id}");
                            v.open(id.into(), false, cx);
                        } else {
                            v.message = r.to_string()
                        }
                    }
                    Err(e) => v.message = e,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
fn console_status_label(state: &str, active: u64, held: u64) -> String {
    match state {
        "CONNECTING" => "Connecting…".into(),
        "OFFLINE" => "Core offline".into(),
        "WAITING FOR YOU" => {
            if held == 1 {
                "1 needs review".into()
            } else {
                format!("{held} need review")
            }
        }
        "WORKING" => {
            if active == 1 {
                "1 running".into()
            } else {
                format!("{active} running")
            }
        }
        _ => "Ready".into(),
    }
}

fn console_row_status(status: &str, held: bool) -> String {
    if held {
        return "Needs review".into();
    }
    match status {
        "pending_owner" | "held" => "Needs review".into(),
        "running" => "Running".into(),
        "returned" => "Completed".into(),
        "accepted" => "Accepted".into(),
        "failed" => "Failed".into(),
        "invalid" => "Invalid".into(),
        "interrupted" => "Interrupted".into(),
        "exhausted" => "Limit reached".into(),
        "cancelled" => "Stopped".into(),
        "" => "—".into(),
        other => other.to_owned(),
    }
}

fn console_message_ink(msg: &str) -> u32 {
    if msg.starts_with("Opened ") {
        0xb9d799
    } else if msg.starts_with("Submitted ") {
        APRICOT
    } else if msg.starts_with("Cannot ")
        || msg.starts_with("Unclosed ")
        || msg.starts_with("Waiting ")
        || msg.starts_with("Use ")
        || msg.contains("failed")
        || msg.contains("Failed")
        || msg.contains("error")
        || msg.contains("Error")
    {
        0xf49686
    } else {
        INK
    }
}

fn console_nav_button(
    id: &'static str,
    label: impl Into<SharedString>,
    ink: u32,
    emphasized: bool,
) -> Stateful<Div> {
    let (bg, hover_bg, border) = if emphasized {
        if ink == APRICOT {
            (0x2b2016, 0x3b2c1d, APRICOT)
        } else if ink == 0xb9d799 {
            (0x192112, 0x26331b, 0xb9d799)
        } else {
            (0x1d1a26, 0x282336, ink)
        }
    } else {
        (0x10140e, ROW, RULE)
    };
    div()
        .id(id)
        .px_2()
        .py_1()
        .border_1()
        .rounded_md()
        .border_color(rgb(border))
        .bg(rgb(bg))
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .hover(move |el| el.bg(rgb(hover_bg)).border_color(rgb(ink)))
        .child(type_line(label, 12.5, ink))
}

fn console_count_summary(
    shown: usize,
    total: usize,
    active: u64,
    held: u64,
    filtered: bool,
) -> String {
    if total == 0 {
        return "No runs yet".into();
    }
    let mut parts = vec![if filtered {
        format!("Showing {shown} of {total}")
    } else if total == 1 {
        "1 run".into()
    } else {
        format!("{total} runs")
    }];
    if active > 0 {
        parts.push(format!("{active} running"));
    }
    if held > 0 {
        parts.push(format!("{held} awaiting review"));
    }
    parts.join("  ·  ")
}

impl Render for Console {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_window_title("Summonr · Console");
        let connecting = self.connection == "Connecting…";
        let offline = !self.connection.is_empty() && !connecting;
        let (mark, state) = if connecting {
            ('·', "CONNECTING")
        } else if offline {
            ('×', "OFFLINE")
        } else if self.board.held > 0 {
            ('?', "WAITING FOR YOU")
        } else if self.board.active > 0 {
            ('◆', "WORKING")
        } else {
            ('◇', "IDLE")
        };
        let state_ink = if offline {
            0xf49686
        } else if mark == '?' {
            APRICOT
        } else if self.board.active > 0 {
            0xb9d799
        } else if connecting {
            DIM
        } else {
            VIOLET
        };
        let (plate_light, ring_offset) = board_art::awakening(self.wake_frame);
        let width = f32::from(window.viewport_size().width);
        let wide = width >= 620.;
        let split = width >= 1000.;
        let filter_query = self.filter.read(cx).value().to_string();
        let filtered = !filter_query.trim().is_empty();
        let items = self.board.filtered(&filter_query);
        if !items
            .iter()
            .any(|item| Some(&item.id) == self.selected.as_ref())
        {
            self.selected = items.first().map(|item| item.id.clone());
        }
        if split {
            if let (Some(id), Some(path)) = (&self.selected, &self.socket) {
                if !self.preview.as_ref().is_some_and(|p| p.read(cx).id == *id) {
                    self.preview =
                        Some(cx.new(|cx| RunWindow::new(path.clone(), id.clone(), true, cx)));
                }
            } else {
                self.preview = None
            }
        } else {
            self.preview = None
        }

        let directory_body = if self.board.items.is_empty() && self.connection.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .justify_center()
                .items_start()
                .gap_3()
                .p_4()
                .bg(rgb(0x10130f))
                .border_1()
                .border_color(rgb(RULE))
                .child(type_line("No runs yet", 15., INK))
                .child(type_line(
                    "Choose Workflows and tools to start your first run.",
                    12.5,
                    DIM,
                ))
                .into_any_element()
        } else if self.board.items.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .p_3()
                .child(type_line(
                    if connecting {
                        "Waiting for local Summonr core…"
                    } else {
                        "Runs will appear here as soon as the local core is connected."
                    },
                    12.5,
                    DIM,
                ))
                .into_any_element()
        } else if items.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .p_3()
                .bg(rgb(0x10130f))
                .border_1()
                .border_color(rgb(RULE))
                .child(type_line(
                    format!("No runs match “{}”.", filter_query.trim()),
                    13.,
                    INK,
                ))
                .child(
                    console_nav_button("empty-clear-search", "Clear filter", APRICOT, false)
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.search_open = false;
                            v.filter.update(cx, |input, cx| input.set_value("", w, cx));
                            v.input.read(cx).focus_handle(cx).focus(w, cx);
                            v.directory_scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(
                    div()
                        .flex()
                        .px_2()
                        .gap_2()
                        .bg(rgb(0x181e14))
                        .items_center()
                        .h(px(23.))
                        .child(column("#", 34., DIM))
                        .when(wide, |el| el.child(column("RUN ID", 92., DIM)))
                        .when(wide, |el| el.child(div().w(px(64.)).flex_shrink_0()))
                        .child(type_line("WORKFLOW", 11., DIM).flex_1())
                        .when(wide, |el| {
                            el.child(column("DURATION", 68., DIM))
                                .child(column("CALLS", 48., DIM))
                        })
                        .child(column("STATUS", 98., DIM)),
                )
                .child(
                    div()
                        .id("runs")
                        .track_scroll(&self.directory_scroll)
                        .overflow_y_scroll()
                        .flex_1()
                        .min_h_0()
                        .children(items.iter().enumerate().map(|(index, item)| {
                            let id = item.id.clone();
                            let open = self.windows.contains_key(&id);
                            let hover_id = id.clone();
                            let selected =
                                (split || self.search_open) && self.selected.as_ref() == Some(&id);
                            let row_status = console_row_status(&item.status, item.held);
                            let status_ink = if item.held {
                                APRICOT
                            } else {
                                outcome_ink(&item.status)
                            };
                            div()
                                .id(SharedString::from(id.clone()))
                                .px_2()
                                .h(px(28.))
                                .flex()
                                .gap_2()
                                .items_center()
                                .when(selected, |el| el.bg(rgb(ROW)))
                                .when(!selected && index % 2 == 1, |el| el.bg(rgb(0x10130f)))
                                .border_l_2()
                                .border_color(rgb(if selected {
                                    APRICOT
                                } else if open {
                                    VIOLET
                                } else if item.held {
                                    APRICOT
                                } else {
                                    RULE
                                }))
                                .cursor_pointer()
                                .hover(|el| el.bg(rgb(0x293520)).border_color(rgb(0xcfed9c)))
                                .child(column(
                                    if index < 9 {
                                        format!("[{}]", index + 1)
                                    } else {
                                        String::new()
                                    },
                                    32.,
                                    APRICOT,
                                ))
                                .when(wide, |el| {
                                    el.child(column(
                                        id.chars().take(10).collect::<String>(),
                                        92.,
                                        DIM,
                                    ))
                                })
                                .when(wide, |el| {
                                    el.child(seal::id_sigil(
                                        &id,
                                        if item.held { APRICOT } else { VIOLET },
                                    ))
                                })
                                .child(
                                    type_line(
                                        item.name.clone(),
                                        13.5,
                                        if item.held { APRICOT } else { INK },
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap(),
                                )
                                .when(wide, |el| {
                                    el.child(column(
                                        item.duration_ms.map(elapsed).unwrap_or_else(|| "—".into()),
                                        68.,
                                        DIM,
                                    ))
                                    .child(column(
                                        item.requests
                                            .map(|v| v.to_string())
                                            .unwrap_or_else(|| "—".into()),
                                        48.,
                                        DIM,
                                    ))
                                })
                                .child(column(row_status, 98., status_ink))
                                .on_hover(cx.listener(move |v, over: &bool, _, cx| {
                                    if split && *over && v.selected.as_ref() != Some(&hover_id) {
                                        v.selected = Some(hover_id.clone());
                                        cx.notify();
                                    }
                                }))
                                .on_click(
                                    cx.listener(move |v, _, _, cx| v.open(id.clone(), true, cx)),
                                )
                        })),
                )
                .into_any_element()
        };

        let review_label = if self.board.held > 0 {
            format!("Review actions ({})", self.board.held)
        } else {
            "Review actions".into()
        };
        let review_ink = if self.board.held > 0 { APRICOT } else { VIOLET };

        page(cx)
            .capture_key_down(cx.listener(move |v, event: &KeyDownEvent, w, cx| {
                let key = &event.keystroke;
                let plain = key.modifiers == Modifiers::default();
                let command_empty = v.input.read(cx).value().is_empty();
                if plain && key.key == "/" && !v.search_open && command_empty {
                    v.search_open = true;
                    v.filter.read(cx).focus_handle(cx).focus(w, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if plain && key.key == "escape" && v.search_open {
                    v.search_open = false;
                    v.filter.update(cx, |input, cx| input.set_value("", w, cx));
                    v.input.read(cx).focus_handle(cx).focus(w, cx);
                    v.directory_scroll.set_offset(point(px(0.), px(0.)));
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let items = v.board.filtered(&v.filter.read(cx).value());
                if plain
                    && !items.is_empty()
                    && (v.search_open && v.filter.read(cx).focus_handle(cx).is_focused(w)
                        || split && command_empty)
                {
                    let index = items
                        .iter()
                        .position(|item| Some(&item.id) == v.selected.as_ref())
                        .unwrap_or(0);
                    let next = match key.key.as_str() {
                        "up" => Some(index.saturating_sub(1)),
                        "down" => Some((index + 1).min(items.len() - 1)),
                        "enter" => {
                            v.open(items[index].id.clone(), true, cx);
                            cx.stop_propagation();
                            return;
                        }
                        _ => None,
                    };
                    if let Some(i) = next {
                        v.selected = Some(items[i].id.clone());
                        v.directory_scroll.scroll_to_item(i);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                if key.modifiers.alt
                    && !key.modifiers.control
                    && !key.modifiers.platform
                    && !key.modifiers.shift
                    && let Some(item) = key
                        .key
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=9).contains(n))
                        .and_then(|n| items.get(n - 1))
                {
                    let id = item.id.clone();
                    cx.stop_propagation();
                    v.open(id, true, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .relative()
                    .h(px(if wide { 108. } else { 88. }))
                    .flex_shrink_0()
                    .rounded_lg()
                    .bg(rgb(0x0c100b))
                    .border_1()
                    .border_color(rgb(0x2b3523))
                    .overflow_hidden()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, win, _| {
                                let w = f32::from(bounds.size.width);
                                let h = f32::from(bounds.size.height);
                                board_art::sky(bounds, win);
                                let mut paint =
                                    |x: f32, y: f32, width: f32, height: f32, color: u32| {
                                        win.paint_quad(fill(
                                            Bounds::new(
                                                bounds.origin + point(px(x), px(y)),
                                                size(px(width), px(height)),
                                            ),
                                            rgb(color),
                                        ));
                                    };
                                let available = w - if wide { 180. } else { 110. };
                                let letter_height = h - 25.;
                                let scale = (available / wordmark::W as f32)
                                    .min((letter_height - 18.) / wordmark::H as f32)
                                    .max(0.1);
                                let top = (letter_height - scale * wordmark::H as f32) / 2.;
                                for strip in wordmark::strips() {
                                    paint(
                                        10. + strip.x as f32 * scale,
                                        top + strip.y as f32 * scale,
                                        strip.width as f32 * scale,
                                        scale + 0.05,
                                        board_art::lit_ink(strip.ink, plate_light),
                                    );
                                }

                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                            .when(width >= 360., |el| {
                                let glyph_ink = if mark == '?' { APRICOT } else { VIOLET };
                                el.child(
                                    div()
                                        .id("state-marain")
                                        .opacity(self.inscription_fade)
                                        .absolute().left_3().bottom_1()
                                        .cursor_pointer()
                                        .h(px(22.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(if self.marain {
                                            seal::state_glyphs(state, glyph_ink).into_any_element()
                                        } else {
                                            type_line(self.reading.state(state), 16., glyph_ink)
                                                .font_family("serif").into_any_element()
                                        })
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.translation = None;
                                            v.inscription_fade = 1.;
                                            v.marain = !v.marain;
                                            cx.notify();
                                        })),
                                )
                            })
                    .when(width >= 280., |el| {
                        el.child(div().absolute().right_2().top(px(7.)).child(artwork(
                            &board_art::core(self.orbit.wrapping_add(ring_offset), mark),
                            if wide { 8. } else { 6. },
                            0xc4e677,
                        )))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .pb_2()
                    .border_color(rgb(RULE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(type_line(format!("●  {}", self.host), 12., DIM))
                                    .child(type_line(
                                        console_status_label(
                                            state,
                                            self.board.active,
                                            self.board.held,
                                        ),
                                        12.,
                                        state_ink,
                                    )),
                            )
,
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                console_nav_button(
                                    "open-tools",
                                    "Workflows and tools",
                                    if self.board.held == 0 { 0xb9d799 } else { INK },
                                    self.board.held == 0,
                                )
                                .on_click(cx.listener(|v, _, window, cx| {
                                    v.open_tools(window, cx);
                                })),
                            )
                            .child(
                                console_nav_button("open-review", review_label, review_ink, self.board.held > 0)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.open_review(cx);
                                    })),
                            )
                            .child(
                                console_nav_button("open-laboratory", "⚗ Laboratory", VIOLET, false)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Err(e) =
                                            laboratory::open(v.socket.clone(), None, cx)
                                        {
                                            v.message = e;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                console_nav_button("open-orrery", "◎ Orrery", VIOLET, false)
                                    .on_click(cx.listener(|v, _, _, cx| v.open_orrery(cx))),
                            ),
                    ),
            )
            .when(connecting, |el| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(rgb(0x11150f))
                        .border_l_2()
                        .border_color(rgb(VIOLET))
                        .child(type_line(
                            "Connecting to your local Summonr core…",
                            12.,
                            DIM,
                        )),
                )
            })
            .when(offline, |el| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(rgb(0x1a1414))
                        .border_l_2()
                        .border_color(rgb(0xf49686))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(type_line("Local Summonr core is offline", 13., 0xf49686))
                        .child(type_line(
                            "Run `summonr core` in a terminal. This window reconnects automatically.",
                            12.,
                            INK,
                        ))
                        .child(type_line(self.connection.clone(), 11., DIM)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .pb_2()
                    .border_color(rgb(RULE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(type_line("RUNS", 12.5, INK))
                            .child(
                                console_nav_button(
                                    "toggle-search",
                                    if self.search_open {
                                        "Close filter (Esc)"
                                    } else {
                                        "Filter (/)"
                                    },
                                    if self.search_open { APRICOT } else { DIM },
                                    false,
                                )
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.search_open = !v.search_open;
                                    if v.search_open {
                                        v.filter.read(cx).focus_handle(cx).focus(w, cx);
                                    } else {
                                        v.filter
                                            .update(cx, |input, cx| input.set_value("", w, cx));
                                        v.input.read(cx).focus_handle(cx).focus(w, cx);
                                        v.directory_scroll.set_offset(point(px(0.), px(0.)));
                                    }
                                    cx.notify();
                                })),
                            )
                            .when(!self.board.items.is_empty() && wide, |el| {
                                el.child(type_line(
                                    if split {
                                        "↑↓ preview  ·  Enter open"
                                    } else {
                                        "Alt+1–9 open"
                                    },
                                    11.5,
                                    DIM,
                                ))
                            }),
                    )
                    .child(type_line(
                        console_count_summary(
                            items.len(),
                            self.board.items.len(),
                            self.board.active,
                            self.board.held,
                            filtered,
                        ),
                        12.,
                        if self.board.held > 0 { APRICOT } else { DIM },
                    )),
            )
            .when(self.search_open, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .bg(rgb(0x11150f))
                        .border_b_1()
                        .border_color(rgb(APRICOT))
                        .child(type_line("Filter", 12., APRICOT))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.filter)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false),
                            ),
                        )
                        .child(
                            div()
                                .id("clear-search")
                                .cursor_pointer()
                                .px_1()
                                .child(type_line("Clear (Esc)", 11.5, DIM))
                                .hover(|el| el.text_color(rgb(INK)))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.search_open = false;
                                    v.filter.update(cx, |input, cx| input.set_value("", w, cx));
                                    v.input.read(cx).focus_handle(cx).focus(w, cx);
                                    v.directory_scroll.set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(directory_body)
                    .when(split, |el| {
                        el.child(
                            div()
                                .w(px((width * 0.36).min(550.)))
                                .flex_shrink_0()
                                .border_l_1()
                                .border_color(rgb(RULE))
                                .when_some(self.preview.clone(), |el, p| el.child(p))
                                .when(self.preview.is_none(), |el| {
                                    el.child(
                                        type_line(
                                            "Select a run to inspect its live trace and result.",
                                            12.5,
                                            DIM,
                                        )
                                        .p_3(),
                                    )
                                }),
                        )
                    }),
            )
            .when(
                wide && items.iter().any(|i| i.duration_ms.is_some()),
                |el| {
                    let mut ended: Vec<_> = items
                        .iter()
                        .copied()
                        .filter(|i| i.duration_ms.is_some())
                        .collect();
                    ended.sort_by_key(|i| i.started);
                    let ended = &ended[ended.len().saturating_sub(35)..];
                    let peak = ended
                        .iter()
                        .filter_map(|i| i.duration_ms)
                        .max()
                        .unwrap_or(0);
                    el.child(
                        div()
                            .flex()
                            .gap_3()
                            .items_center()
                            .border_t_1()
                            .pt_1()
                            .border_color(rgb(RULE))
                            .child(type_line("RUN TIMES", 11., DIM))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .gap(px(2.))
                                    .items_end()
                                    .h(px(27.))
                                    .children(ended.iter().map(|item| {
                                        let ms = item.duration_ms.unwrap_or(0);
                                        let height = 2. + 24. * ms as f32 / peak.max(1) as f32;
                                        let id = item.id.clone();
                                        div()
                                            .id(SharedString::from(format!("timing-{id}")))
                                            .flex_1()
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .justify_end()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(ROW)))
                                            .items_center()
                                            .child(div().size(px(5.)).rounded_full().bg(rgb(
                                                if split && self.selected.as_ref() == Some(&id) { APRICOT }
                                                else { outcome_ink(&item.status) }
                                            )))
                                            .child(div().h(px((height - 2.).max(0.))).w(px(1.)).bg(rgb(RULE)))
                                            .on_hover(cx.listener({
                                                let id = id.clone();
                                                move |v, over: &bool, _, cx| {
                                                    if split
                                                        && *over
                                                        && v.selected.as_ref() != Some(&id)
                                                    {
                                                        v.selected = Some(id.clone());
                                                        if let Some(i) = v
                                                            .board
                                                            .filtered(&v.filter.read(cx).value())
                                                            .iter()
                                                            .position(|r| r.id == id)
                                                        {
                                                            v.directory_scroll.scroll_to_item(i);
                                                        }
                                                        cx.notify();
                                                    }
                                                }
                                            }))
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                v.open(id.clone(), true, cx)
                                            }))
                                    })),
                            )
                            .child(type_line(format!("peak {}", elapsed(peak)), 11., DIM)),
                    )
                },
            )
            .when(!self.message.is_empty(), |el| {
                let ink = console_message_ink(&self.message);
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .bg(rgb(0x11150f))
                        .border_l_2()
                        .border_color(rgb(ink))
                        .child(type_line(self.message.clone(), 12.5, ink).flex_1().min_w_0())
                        .child(
                            div()
                                .id("dismiss-message")
                                .cursor_pointer()
                                .px_1()
                                .child(type_line("×", 13., DIM))
                                .hover(|el| el.text_color(rgb(INK)))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.message.clear();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(RULE))
                    .pt_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(type_line("❯", 19., APRICOT))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false),
                        ),
                    )
                    .when(self.busy, |el| {
                        el.child(type_line("Running…", 11.5, APRICOT))
                    }),
            )
    }
}
fn main() {
    gpui_platform::application().run(|cx| {
        gpui_component::init(cx);
        let installed = cx.text_system().all_font_names();
        let mono = [
            "JetBrainsMono Nerd Font",
            "JetBrains Mono",
            "IBM Plex Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
        ]
        .into_iter()
        .find(|name| installed.iter().any(|f| f == name))
        .unwrap_or("monospace");
        let serif = [
            "IM Fell English",
            "Liberation Serif",
            "DejaVu Serif",
            "Noto Serif",
        ]
        .into_iter()
        .find(|name| installed.iter().any(|f| f == name))
        .unwrap_or("serif");
        cx.set_global(BoardFont(mono.into()));
        cx.set_global(DisplayFont(serif.into()));
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        cx.open_window(options(1440., 900., cx), |w, cx| {
            let home = cx.new(|cx| nucleus::Nucleus::new(w, cx));
            cx.new(|cx| Root::new(home, w, cx))
        })
        .expect("open Summonr nucleus");
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn reopening_a_run_reuses_then_recreates_its_window() {
        gpui_platform::headless().run(|cx| {
            gpui_component::init(cx);
            let console = cx
                .open_window(options(620., 460., cx), |w, cx| {
                    cx.new(|cx| Console::new(w, cx))
                })
                .unwrap();
            let first = console
                .update(cx, |v, window, cx| {
                    v.socket = Some(PathBuf::from("/nonexistent/summonr-test.sock"));
                    v.input.update(cx, |input, cx| {
                        input.set_value("unfinished command", window, cx)
                    });
                    v.open("s-example".into(), true, cx);
                    v.open("s-example".into(), true, cx);
                    v.windows["s-example"]
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 2);
            first
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            assert_eq!(cx.windows().len(), 1);
            console
                .update(cx, |v, _, cx| {
                    assert_eq!(v.input.read(cx).value().as_ref(), "unfinished command");
                    v.open("s-example".into(), true, cx);
                    assert_ne!(first, v.windows["s-example"]);
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 2);
            let orrery = console
                .update(cx, |v, _, cx| {
                    v.open_orrery(cx);
                    v.open_orrery(cx);
                    v.orrery.unwrap()
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 3);
            orrery.update(cx, |_, w, _| w.remove_window()).unwrap();
            console
                .update(cx, |v, _, cx| {
                    assert_eq!(v.input.read(cx).value().as_ref(), "unfinished command");
                    v.open_orrery(cx);
                    assert_ne!(v.orrery.unwrap(), orrery);
                })
                .unwrap();
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
    }
}
