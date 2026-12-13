mod paint;
mod petitions_view;
mod strand_view;

use gpui::{prelude::*, *};
use paint::{render_scene, PanelFonts};
use panels_model::nucleus::{hit, layout_nucleus, Body, Frame, Ink, NucleusScene};
use panels_model::petitions::{demo_inbox, InboxState};
use panels_model::souls::Souls;
use panels_model::space::Camera;
use panels_model::strand::{demo_strand, Strand};
use panels_model::{
    build_realm, fetch_envelopes, load_realm, parse_realm, summonr_bin, Realm, RealmError,
    RealmFile,
};
use petitions_view::PetitionsView;
use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use strand_view::StrandView;

const FONT_IM_FELL: &[u8] = include_bytes!("../assets/fonts/IMFellEnglish-Regular.ttf");
const FONT_IM_FELL_SC: &[u8] = include_bytes!("../assets/fonts/IMFellEnglishSC-Regular.ttf");
const FONT_JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

const USAGE: &str = "usage: summonr-panels <circle|petitions|strand [RUN_ID]> [--demo]";

#[derive(Debug, Clone, PartialEq, Eq)]
enum PanelKind {
    Circle,
    Petitions,
    Strand { run_id: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    panel: PanelKind,
    demo: bool,
}

fn parse_cli_args(args: &[String]) -> Result<CliArgs, String> {
    let Some((first, rest)) = args.split_first() else {
        return Err(USAGE.to_string());
    };
    match first.as_str() {
        "circle" => match rest {
            [] => Ok(CliArgs {
                panel: PanelKind::Circle,
                demo: false,
            }),
            [flag] if flag == "--demo" => Ok(CliArgs {
                panel: PanelKind::Circle,
                demo: true,
            }),
            _ => Err(USAGE.to_string()),
        },
        "petitions" => match rest {
            [] => Ok(CliArgs {
                panel: PanelKind::Petitions,
                demo: false,
            }),
            [flag] if flag == "--demo" => Ok(CliArgs {
                panel: PanelKind::Petitions,
                demo: true,
            }),
            _ => Err(USAGE.to_string()),
        },
        "strand" => {
            let mut demo = false;
            let mut run_id: Option<String> = None;
            let mut after_sep = false;
            for tok in rest {
                if !after_sep && tok == "--" {
                    after_sep = true;
                } else if !after_sep && tok == "--demo" {
                    demo = true;
                } else if (!after_sep && tok.starts_with('-')) || run_id.is_some() {
                    return Err(USAGE.to_string());
                } else {
                    run_id = Some(tok.clone());
                }
            }
            Ok(CliArgs {
                panel: PanelKind::Strand { run_id },
                demo,
            })
        }
        _ => Err(USAGE.to_string()),
    }
}

fn reduced_motion_enabled() -> bool {
    std::env::var("SUMMONR_REDUCED_MOTION")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

fn plain_mode_forced() -> bool {
    std::env::var_os("SUMMONR_PLAIN").is_some_and(|v| !v.is_empty())
        || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

fn display_available() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

fn load_configured_realm() -> Option<Result<RealmFile, RealmError>> {
    if plain_mode_forced() {
        return None;
    }
    if let Some(home) = std::env::var_os("SUMMONR_HOME") {
        let s = home.to_string_lossy();
        if !s.trim().is_empty() {
            return load_realm(&PathBuf::from(home));
        }
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    let path = config_dir.join("summonr").join("realm.yaml");
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(parse_realm(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(RealmError {
            message: format!("cannot read {}: {e}", path.display()),
            line: None,
        })),
    }
}

fn register_fonts(cx: &App) -> PanelFonts {
    let _ = cx.text_system().add_fonts(vec![
        Cow::Borrowed(FONT_IM_FELL),
        Cow::Borrowed(FONT_IM_FELL_SC),
        Cow::Borrowed(FONT_JETBRAINS_MONO),
    ]);
    let installed = cx.text_system().all_font_names();
    let pick = |candidates: &[&str], fallback: &str| -> SharedString {
        candidates
            .iter()
            .find(|name| installed.iter().any(|f| f == *name))
            .copied()
            .unwrap_or(fallback)
            .into()
    };
    PanelFonts {
        display: pick(&["IM FELL English", "IM Fell English"], "serif"),
        small_caps: pick(
            &[
                "IM FELL English SC",
                "IM Fell English SC",
                "IM FELL English",
            ],
            "serif",
        ),
        mono: pick(
            &[
                "JetBrains Mono",
                "JetBrainsMono Nerd Font",
                "DejaVu Sans Mono",
            ],
            "monospace",
        ),
    }
}

struct Drag {
    last: Point<Pixels>,
    distance: f32,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

struct CircleView {
    realm: Realm,
    demo: bool,
    reduced_motion: bool,
    started_at: Instant,
    selected: Option<Body>,
    focus: FocusHandle,
    scene: Rc<NucleusScene>,
    camera: Camera,
    drag: Option<Drag>,
    souls: Souls,
}

impl CircleView {
    fn new(
        initial_realm: Realm,
        demo: bool,
        reduced_motion: bool,
        start_polling: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        if start_polling {
            let bin = summonr_bin();
            cx.spawn(async move |this, cx| loop {
                let bin_clone = bin.clone();
                let snapshot = cx
                    .background_executor()
                    .spawn(async move {
                        let env = fetch_envelopes(&bin_clone);
                        let rf = load_configured_realm();
                        build_realm(&env, rf)
                    })
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        if let Some(Body::Familiar(index)) = view.selected {
                            view.selected = view
                                .realm
                                .slots
                                .get(index)
                                .and_then(|old| {
                                    snapshot
                                        .slots
                                        .iter()
                                        .position(|slot| slot.familiar == old.familiar)
                                })
                                .map(Body::Familiar);
                        }
                        let t = view.started_at.elapsed().as_secs_f32();
                        view.souls.observe(&view.realm, &snapshot, t);
                        view.realm = snapshot;
                        cx.notify();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(3)).await;
            })
            .detach();
        }

        if !reduced_motion {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let keep_going = this.update(cx, |_, cx| cx.notify()).is_ok();
                if !keep_going {
                    break;
                }
            })
            .detach();
        }

        Self {
            realm: initial_realm,
            demo,
            reduced_motion,
            started_at: Instant::now(),
            selected: None,
            focus,
            scene: Rc::new(NucleusScene { items: Vec::new() }),
            camera: Camera::default(),
            drag: None,
            souls: Souls::default(),
        }
    }

    fn toggle_demo(&mut self) {
        if self.demo
            && self.selected.as_ref().is_some_and(|body| {
                self.scene
                    .items
                    .iter()
                    .any(|item| item.demo && item.body.as_ref() == Some(body))
            })
        {
            self.selected = None;
        }
        self.demo = !self.demo;
    }

    fn selected_lines(&self) -> Option<Vec<String>> {
        let owner = if self.realm.plain { "You" } else { "The Magus" };
        let witness = if self.realm.plain {
            "Witness"
        } else {
            "the Oratory"
        };
        let history_label = if self.realm.plain {
            "Ended runs"
        } else {
            "Graveyard"
        };
        let realm = &self.realm;
        Some(match self.selected.as_ref()? {
            Body::Nucleus => vec![
                format!("{owner} · the core"),
                format!(
                    "{} running · {} petitions",
                    realm.active_runs.len(),
                    realm.magus.petitions_total
                ),
                format!(
                    "{history_label} {} · chain #{}",
                    realm.chain.graveyard, realm.chain.count
                ),
            ],
            Body::Familiar(index) => {
                let slot = realm.slots.get(*index)?;
                let mut lines = vec![format!("{} · familiar {}", slot.name, slot.familiar)];
                if slot.revoked {
                    lines.push("Revoked".into());
                }
                let granted = if slot.granted.is_empty() {
                    "nothing".into()
                } else {
                    slot.granted.join(", ")
                };
                let count = realm
                    .graveyard_runs
                    .iter()
                    .filter(|run| run.familiar.as_deref() == Some(&slot.familiar))
                    .count();
                lines.push(format!("Granted: {granted}"));
                lines.push(format!("{history_label}: {count}"));
                lines.push("Opens its domain window (later panel)".into());
                lines
            }
            Body::Ember(id) => {
                let run = realm.graveyard_runs.iter().find(|run| &run.id == id)?;
                vec![
                    format!("{} · {}", run.ritual, run.outcome),
                    format!("Run {}", run.id),
                    format!(
                        "By {} · {} · {} ms · {} tokens",
                        run.familiar.as_deref().unwrap_or("you"),
                        clock_time(run.started),
                        run.ended.saturating_sub(run.started),
                        run.tokens
                    ),
                    "Press Enter to open in Strand".into(),
                ]
            }
            Body::Run(id) => {
                if self.demo
                    && self
                        .scene
                        .items
                        .iter()
                        .any(|item| item.demo && item.body == self.selected)
                {
                    vec!["DEMO · invented run".into(), id.clone()]
                } else {
                    let run = realm.active_runs.iter().find(|run| &run.id == id)?;
                    let mut lines = vec![
                        format!("{} · running", run.ritual),
                        format!("Run {}", run.id),
                        format!("By {}", run.familiar.as_deref().unwrap_or("you")),
                    ];
                    if let Some(parent) = &run.parent {
                        lines.push(format!("Parent {parent}"));
                    }
                    lines
                }
            }
            Body::Witness => vec![
                format!("{witness} · witness"),
                "Countersigns this core's chain every 15 min".into(),
                format!(
                    "Chain head #{} {}",
                    realm.chain.count,
                    realm.chain.head.chars().take(12).collect::<String>()
                ),
            ],
        })
    }

    fn open_sibling_panel(&self, panel: &str, arg: Option<&str>) {
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.arg(panel);
            if let Some(a) = arg {
                cmd.arg(a);
            } else if self.demo {
                cmd.arg("--demo");
            }
            let _ = cmd.spawn();
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "q" => window.remove_window(),
            "escape" => self.selected = None,
            "r" => self.camera.reset(),
            "d" => self.toggle_demo(),
            "p" => {
                self.open_sibling_panel("petitions", None);
                return;
            }
            "enter" => {
                match self.selected.as_ref() {
                    Some(Body::Ember(id)) | Some(Body::Run(id)) => {
                        if self.demo {
                            self.open_sibling_panel("strand", None);
                        } else {
                            self.open_sibling_panel("strand", Some(id));
                        }
                    }
                    _ => {}
                }
                return;
            }
            "up" => self.camera.turn(0.0, 0.06),
            "down" => self.camera.turn(0.0, -0.06),
            "left" => self.camera.turn(-0.08, 0.0),
            "right" => self.camera.turn(0.08, 0.0),
            _ => return,
        }
        cx.notify();
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        let delta = event.position - drag.last;
        drag.last = event.position;
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        drag.distance += dx.abs() + dy.abs();
        if event.modifiers.shift {
            self.camera.turn(0.0, dy * 0.004);
        } else {
            self.camera.turn(dx * 0.006, dy * 0.004);
        }
        cx.notify();
    }

    fn finish_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            let final_delta = position - drag.last;
            if drag.distance + f32::from(final_delta.x).abs() + f32::from(final_delta.y).abs() < 4.0
            {
                self.selected = hit(&self.scene, f32::from(position.x), f32::from(position.y));
            }
        }
        cx.notify();
    }
}

fn clock_time(ms: i64) -> String {
    let seconds = ms.div_euclid(1000).rem_euclid(86400);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn heading(text: &str, size: f32, fonts: &PanelFonts) -> Div {
    let mut chars = text.chars();
    let initial = chars.next().map(String::from).unwrap_or_default();
    div()
        .flex()
        .items_baseline()
        .font_family(fonts.display.clone())
        .text_size(px(size))
        .text_color(rgb(Ink::Ink.hex()))
        .child(
            div()
                .text_size(px(size * 1.45))
                .text_color(rgb(Ink::Apricot.hex()))
                .child(initial),
        )
        .child(chars.as_str().to_owned())
}

fn rail_button(id: &'static str, text: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(9.0))
        .py(px(3.0))
        .border_1()
        .rounded(px(3.0))
        .border_color(rgb(Ink::Dim.hex()))
        .hover(|style| style.border_color(rgb(Ink::Violet.hex())))
        .cursor_pointer()
        .child(text)
}

impl Render for CircleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let rail_width = (f32::from(size.width) * 0.4).min(400.0);
        let mut realm = self.realm.clone();
        realm.demo = self.demo;
        let t = self.started_at.elapsed().as_secs_f32();
        self.souls.tick(&realm, t);
        self.scene = Rc::new(layout_nucleus(
            &realm,
            &self.souls,
            &self.camera,
            &Frame {
                w: (f32::from(size.width) - rail_width - 40.0).max(1.0),
                h: f32::from(size.height),
                t,
                now_ms: now_ms(),
                reduced_motion: self.reduced_motion,
            },
        ));

        let fonts = cx.global::<PanelFonts>().clone();
        let mut header = div().absolute().left(px(28.0)).top(px(18.0)).child(heading(
            &realm.title,
            34.0,
            &fonts,
        ));
        if let Some(notice) = &realm.notice {
            header = header.child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(Ink::Rubric.hex()))
                    .child(notice.clone()),
            );
        }
        let scene = div().relative().flex_1().min_w_0().h_full().overflow_hidden()
            .bg(rgb(Ink::Paper.hex()))
            .cursor(if self.drag.is_some() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
            .on_mouse_down(MouseButton::Left,cx.listener(|view,event: &MouseDownEvent,window,cx| {
                view.focus.focus(window,cx);
                view.drag = Some(Drag { last: event.position, distance: 0.0 });
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left,cx.listener(|view,event: &MouseUpEvent,_,cx| view.finish_drag(event.position,cx)))
            .on_scroll(cx.listener(|view,event: &ScrollEvent,_,cx| {
                view.camera.zoom(-f32::from(event.delta.pixel_delta(px(24.0)).y)*1.2);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(render_scene(self.scene.clone(),self.selected.clone(),fonts.clone()))
            .child(header)
            .child(div().absolute().left(px(28.0)).bottom(px(14.0)).text_size(px(11.0))
                .text_color(rgb(Ink::Faint.hex()))
                .child("Drag to turn · Shift-drag or ↑↓ to tilt · wheel to zoom · R reset · D demo · click a body"));

        let mut waiting = div().line_height(px(20.0));
        if realm.petitions.is_empty() && !self.demo {
            waiting = waiting.child(
                div()
                    .text_color(rgb(Ink::Faint.hex()))
                    .child("Nothing awaits you."),
            );
        }
        if self.demo {
            waiting = waiting.child(
                div()
                    .text_color(rgb(Ink::Apricot.hex()))
                    .child("DEMO · 1 invented petition"),
            );
        }
        for p in &realm.petitions {
            waiting = waiting.child(div().child(format!("{} · {}", p.who, p.text)));
        }
        let mut feed = div().line_height(px(20.0));
        if self.demo && !realm.slots.is_empty() {
            feed = feed.child(
                div()
                    .text_color(rgb(Ink::Apricot.hex()))
                    .child("DEMO · 3 invented runs at work"),
            );
        }
        for row in &realm.feed {
            feed = feed.child(div().child(format!(
                "{}  {}  {}",
                clock_time(row.at_ms),
                row.who,
                row.text
            )));
        }
        let selected = self
            .selected_lines()
            .unwrap_or_else(|| vec!["Click a body to view its details.".into()]);
        let selected = div()
            .bg(rgb(Ink::Panel.hex()))
            .border_l_2()
            .border_color(rgb(Ink::Violet.hex()))
            .px(px(10.0))
            .py(px(8.0))
            .line_height(px(19.0))
            .children(selected.into_iter().map(|line| div().child(line)));
        let rail = div()
            .id("nucleus-rail")
            .w(px(rail_width))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(rgb(Ink::Rule.hex()))
            .px(px(20.0))
            .py(px(22.0))
            .child(
                div()
                    .flex()
                    .gap(px(6.0))
                    .child(rail_button("demo", "D · demo").on_click(cx.listener(
                        |view, _, _, cx| {
                            view.toggle_demo();
                            cx.notify();
                        },
                    )))
                    .child(rail_button("reset", "R · reset").on_click(cx.listener(
                        |view, _, _, cx| {
                            view.camera.reset();
                            cx.notify();
                        },
                    )))
                    .child(rail_button("petitions", "P · inbox").on_click(cx.listener(
                        |view, _, _, _| {
                            view.open_sibling_panel("petitions", None);
                        },
                    ))),
            )
            .child(heading("Waiting on you", 22.0, &fonts).mt(px(15.0)))
            .child(waiting)
            .child(heading("Moving now", 22.0, &fonts).mt(px(15.0)))
            .child(feed)
            .child(heading("Selected", 22.0, &fonts).mt(px(15.0)))
            .child(selected);

        div()
            .id("circle-panel")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .font_family(fonts.mono)
            .text_size(px(12.0))
            .bg(rgb(Ink::Paper.hex()))
            .text_color(rgb(Ink::Ink2.hex()))
            .on_key_down(cx.listener(Self::handle_key))
            .on_mouse_move(cx.listener(|view, event, _, cx| view.drag_to(event, cx)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.drag = None;
                    cx.notify();
                }),
            )
            .child(scene)
            .child(div().w(px(40.0)).flex_shrink_0())
            .child(rail)
    }
}

fn initial_placeholder_realm(
    realm_file: Option<Result<RealmFile, RealmError>>,
    demo: bool,
) -> Realm {
    let (plain, title, notice) = match realm_file {
        Some(Ok(rf)) => (false, rf.name, None),
        Some(Err(err)) => (true, "Summonr".to_string(), Some(err.to_string())),
        None => (true, "Summonr".to_string(), None),
    };
    Realm {
        title,
        slots: Vec::new(),
        adversary: None,
        magus: Default::default(),
        chain: Default::default(),
        feed: Vec::new(),
        petitions: Vec::new(),
        plain,
        notice,
        demo,
        active_runs: Vec::new(),
        graveyard_runs: Vec::new(),
        demo_feed: Vec::new(),
    }
}

fn window_options(title: &str, app_id: &str, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1440.0), px(900.0)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::from(title.to_string())),
            ..Default::default()
        }),
        app_id: Some(app_id.to_string()),
        ..Default::default()
    }
}

fn empty_strand(run_id: Option<String>) -> Strand {
    Strand {
        run_id: run_id.unwrap_or_default(),
        ritual: "loading…".into(),
        version: None,
        familiar: None,
        outcome: "loading".into(),
        live: false,
        receipt_verified: None,
        epitaph_hash: None,
        total_tokens: 0,
        total_duration_ms: 0,
        beads: Vec::new(),
        outposts: Vec::new(),
        tethers: Vec::new(),
        notice: None,
        demo: false,
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_cli_args(&raw_args) {
        Ok(cli) => cli,
        Err(usage) => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };

    if !display_available() {
        eprintln!(
            "summonr-panels: no graphical display found (neither WAYLAND_DISPLAY nor DISPLAY is set)"
        );
        std::process::exit(1);
    }

    let reduced_motion = reduced_motion_enabled();
    let realm_file = load_configured_realm();

    gpui_platform::application().run(move |cx| {
        let fonts = register_fonts(cx);
        cx.set_global(fonts);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let res = match cli.panel.clone() {
            PanelKind::Circle => {
                let initial = initial_placeholder_realm(realm_file.clone(), cli.demo);
                let title = initial.title.clone();
                cx.open_window(window_options(&title, "summonr.circle", cx), |w, cx| {
                    cx.new(|cx| CircleView::new(initial, cli.demo, reduced_motion, true, w, cx))
                })
                .map(|_| ())
            }
            PanelKind::Petitions => {
                let initial = if cli.demo {
                    demo_inbox(now_ms())
                } else {
                    InboxState {
                        petitions: Vec::new(),
                        proposals: Vec::new(),
                        notice: None,
                        demo: false,
                    }
                };
                cx.open_window(
                    window_options("Petitions & Proposals", "summonr.petitions", cx),
                    |w, cx| cx.new(|cx| PetitionsView::new(initial, cli.demo, true, w, cx)),
                )
                .map(|_| ())
            }
            PanelKind::Strand { run_id } => {
                let initial = if cli.demo {
                    demo_strand()
                } else {
                    empty_strand(run_id.clone())
                };
                cx.open_window(
                    window_options("Strand of Fate", "summonr.strand", cx),
                    |w, cx| {
                        cx.new(|cx| {
                            StrandView::new(initial, run_id, cli.demo, reduced_motion, true, w, cx)
                        })
                    },
                )
                .map(|_| ())
            }
        };

        if let Err(err) = res {
            eprintln!("summonr-panels: failed to open window: {err}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use panels_model::petitions::InboxTab;
    use panels_model::strand::{StrandTarget, WeightMode};
    use panels_model::{ChainState, MagusState, Slot};

    #[::core::prelude::v1::test]
    fn cli_args_parse_circle_petitions_and_strand() {
        assert_eq!(
            parse_cli_args(&["circle".into()]),
            Ok(CliArgs {
                panel: PanelKind::Circle,
                demo: false
            })
        );
        assert_eq!(
            parse_cli_args(&["circle".into(), "--demo".into()]),
            Ok(CliArgs {
                panel: PanelKind::Circle,
                demo: true
            })
        );
        assert_eq!(
            parse_cli_args(&["petitions".into()]),
            Ok(CliArgs {
                panel: PanelKind::Petitions,
                demo: false
            })
        );
        assert_eq!(
            parse_cli_args(&["petitions".into(), "--demo".into()]),
            Ok(CliArgs {
                panel: PanelKind::Petitions,
                demo: true
            })
        );
        assert_eq!(
            parse_cli_args(&["strand".into(), "s-123".into()]),
            Ok(CliArgs {
                panel: PanelKind::Strand {
                    run_id: Some("s-123".into())
                },
                demo: false
            })
        );
        assert_eq!(
            parse_cli_args(&["strand".into(), "--demo".into()]),
            Ok(CliArgs {
                panel: PanelKind::Strand { run_id: None },
                demo: true
            })
        );
        assert!(parse_cli_args(&[]).is_err());
        assert!(parse_cli_args(&["unknown".into()]).is_err());
        assert!(parse_cli_args(&["circle".into(), "--unknown".into()]).is_err());
        assert_eq!(
            parse_cli_args(&["strand".into(), "--".into(), "-weird-id".into()]),
            Ok(CliArgs {
                panel: PanelKind::Strand {
                    run_id: Some("-weird-id".into()),
                },
                demo: false,
            })
        );
    }

    #[::core::prelude::v1::test]
    fn headless_petitions_pins_card_id_across_poll_refresh_preventing_toctou() {
        gpui_platform::headless().run(|cx| {
            let fonts = register_fonts(cx);
            cx.set_global(fonts);
            let initial = demo_inbox(1_000_000_000);
            let pet0_id = initial.petitions[0].id.clone();
            let pet1_id = initial.petitions[1].id.clone();
            let prop0_id = initial.proposals[0].id.clone();
            let prop1_id = initial.proposals[1].id.clone();
            let win = cx
                .open_window(
                    window_options("Petitions & Proposals", "summonr.petitions", cx),
                    |w, cx| cx.new(|cx| PetitionsView::new(initial.clone(), true, false, w, cx)),
                )
                .expect("open headless petitions window");

            win.update(cx, |view, _, cx| {
                // Select second petition (index 1).
                view.move_selection(1);
                assert_eq!(view.current_petition().map(|p| p.id.as_str()), Some(pet1_id.as_str()));

                // Poll refresh removes pet0 so pet1 shifts to index 0: selection stays pinned to pet1.
                let mut shifted = initial.clone();
                shifted.petitions.retain(|p| p.id != pet0_id);
                view.apply_inbox(shifted);
                assert_eq!(view.current_petition().map(|p| p.id.as_str()), Some(pet1_id.as_str()));

                // Poll refresh removes pet1 and replaces with pet0 at index 0: selection must clear,
                // and decide_selected must refuse to act on pet0.
                let mut replaced = initial.clone();
                replaced.petitions.retain(|p| p.id != pet1_id);
                view.apply_inbox(replaced);
                assert!(view.current_petition().is_none(), "disappeared petition must clear selection");
                let count_before = view.inbox.petitions.len();
                view.decide_selected(true, cx);
                assert_eq!(
                    view.inbox.petitions.len(),
                    count_before,
                    "decide_selected must not approve a shifted petition after pinned card disappeared"
                );

                // Same invariant for proposals.
                view.switch_tab(InboxTab::Proposals);
                view.move_selection(1);
                assert_eq!(view.current_proposal().map(|p| p.id.as_str()), Some(prop1_id.as_str()));
                let mut prop_replaced = initial.clone();
                prop_replaced.proposals.retain(|p| p.id != prop1_id);
                assert_eq!(prop_replaced.proposals[0].id, prop0_id);
                view.apply_inbox(prop_replaced);
                assert!(view.current_proposal().is_none(), "disappeared proposal must clear selection");
                let prop_before = view.inbox.proposals.len();
                view.decide_selected(true, cx);
                assert_eq!(
                    view.inbox.proposals.len(),
                    prop_before,
                    "decide_selected must not accept a shifted proposal after pinned card disappeared"
                );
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

    #[::core::prelude::v1::test]
    fn headless_petitions_window_switches_tabs_and_decides_demo_items() {
        gpui_platform::headless().run(|cx| {
            let fonts = register_fonts(cx);
            cx.set_global(fonts);
            let initial = demo_inbox(1_000_000_000);
            let win = cx
                .open_window(
                    window_options("Petitions & Proposals", "summonr.petitions", cx),
                    |w, cx| cx.new(|cx| PetitionsView::new(initial, true, false, w, cx)),
                )
                .expect("open headless petitions window");

            win.update(cx, |view, _, cx| {
                assert_eq!(view.tab, InboxTab::Petitions);
                assert_eq!(view.inbox.petitions.len(), 2);
                view.decide_selected(true, cx);
                assert_eq!(view.inbox.petitions.len(), 1);
                view.toggle_tab();
                assert_eq!(view.tab, InboxTab::Proposals);
                assert_eq!(view.inbox.proposals.len(), 2);
                view.decide_selected(false, cx);
                assert_eq!(view.inbox.proposals.len(), 1);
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

    #[::core::prelude::v1::test]
    fn headless_strand_window_walks_beads_scans_and_toggles_flat_table() {
        gpui_platform::headless().run(|cx| {
            let fonts = register_fonts(cx);
            cx.set_global(fonts);
            let initial = demo_strand();
            let win = cx
                .open_window(
                    window_options("Strand of Fate", "summonr.strand", cx),
                    |w, cx| {
                        cx.new(|cx| {
                            StrandView::new(initial, None, true, true, false, w, cx)
                        })
                    },
                )
                .expect("open headless strand window");

            win.update(cx, |view, _, _| {
                assert_eq!(view.selected, Some(StrandTarget::Bead(0)));
                view.jump_failure();
                assert_eq!(view.selected, Some(StrandTarget::Bead(8)));
                view.jump_knot();
                assert_eq!(view.selected, Some(StrandTarget::Bead(7)));
                view.toggle_weight();
                assert_eq!(view.weight, WeightMode::Tokens);
                view.toggle_flat();
                assert!(view.flat_table);
                view.trigger_scan();
                assert_eq!(view.scan_progress(), Some(1.0));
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

    #[::core::prelude::v1::test]
    fn headless_circle_window_builds_and_handles_selection() {
        gpui_platform::headless().run(|cx| {
            let fonts = register_fonts(cx);
            cx.set_global(fonts);
            let realm = Realm {
                title: "Summonr".into(),
                slots: vec![Slot {
                    name: "alpha".into(),
                    twin: None,
                    familiar: "alpha".into(),
                    revoked: false,
                    motif: None,
                    active_runs: 1,
                    petitions: 1,
                    granted: vec!["write-note".into()],
                    demo_imps: Vec::new(),
                    demo_spoke_lit: false,
                }],
                adversary: None,
                magus: MagusState {
                    active_runs: 0,
                    petitions_total: 1,
                },
                chain: ChainState {
                    count: 1,
                    head: "deadbeef".into(),
                    graveyard: 1,
                },
                feed: Vec::new(),
                petitions: Vec::new(),
                plain: true,
                notice: None,
                demo: false,
                active_runs: Vec::new(),
                graveyard_runs: Vec::new(),
                demo_feed: Vec::new(),
            };
            let win = cx
                .open_window(window_options("Summonr", "summonr.circle", cx), |w, cx| {
                    cx.new(|cx| CircleView::new(realm, false, true, false, w, cx))
                })
                .expect("open headless circle window");

            win.update(cx, |view, _, cx| {
                assert!(view.selected.is_none());
                view.scene = Rc::new(layout_nucleus(
                    &view.realm,
                    &view.souls,
                    &view.camera,
                    &Frame {
                        w: 1000.0,
                        h: 800.0,
                        t: 0.0,
                        now_ms: 0,
                        reduced_motion: true,
                    },
                ));
                let [nx, ny] = view
                    .scene
                    .items
                    .iter()
                    .find(|item| item.body == Some(Body::Nucleus))
                    .expect("nucleus drawn")
                    .centre;
                let centre = point(px(nx), px(ny));
                view.drag = Some(Drag {
                    last: centre,
                    distance: 0.0,
                });
                view.finish_drag(centre, cx);
                assert_eq!(view.selected, Some(Body::Nucleus));

                view.drag = Some(Drag {
                    last: centre,
                    distance: 0.0,
                });
                let destination = centre + point(px(20.0), px(10.0));
                view.drag_to(
                    &MouseMoveEvent {
                        position: destination,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                    },
                    cx,
                );
                view.finish_drag(destination, cx);
                assert_eq!(view.camera.yaw, Camera::default().yaw);
                assert!(view.camera.pitch > Camera::default().pitch);
                assert_eq!(view.selected, Some(Body::Nucleus));
                view.toggle_demo();
                assert!(view.demo);
                view.toggle_demo();
                assert!(!view.demo);
                view.selected = Some(Body::Familiar(0));
                assert_eq!(
                    view.selected_lines()
                        .map(|lines| lines[0].clone())
                        .as_deref(),
                    Some("alpha · familiar alpha")
                );
                view.selected = Some(Body::Nucleus);
                assert_eq!(
                    view.selected_lines()
                        .map(|lines| lines[0].clone())
                        .as_deref(),
                    Some("You · the core")
                );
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
