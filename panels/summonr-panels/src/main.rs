mod paint;

use gpui::{prelude::*, *};
use paint::{hit_test, render_scene, PanelFonts};
use panels_model::{
    apply_demo, build_realm, fetch_envelopes, layout_circle, load_realm, parse_demo, parse_realm,
    summonr_bin, CircleScene, DemoEvent, HitTarget, Realm, RealmError, RealmFile,
};
use std::borrow::Cow;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

const FONT_IM_FELL: &[u8] = include_bytes!("../assets/fonts/IMFellEnglish-Regular.ttf");
const FONT_IM_FELL_SC: &[u8] = include_bytes!("../assets/fonts/IMFellEnglishSC-Regular.ttf");
const FONT_JETBRAINS_MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
const DEMO_SCRIPT: &str = include_str!("../../panels-model/demo/pandaemonium.jsonl");

const USAGE: &str = "usage: summonr-panels circle [--demo]";

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    demo: bool,
}

fn parse_cli_args(args: &[String]) -> Result<CliArgs, String> {
    match args {
        [panel] if panel == "circle" => Ok(CliArgs { demo: false }),
        [panel, flag] if panel == "circle" && flag == "--demo" => Ok(CliArgs { demo: true }),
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

struct CircleView {
    realm: Realm,
    demo_script: Option<Vec<DemoEvent>>,
    reduced_motion: bool,
    started_at: Instant,
    selected: Option<HitTarget>,
    focus: FocusHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_scene: Rc<Cell<Option<CircleScene>>>,
}

impl CircleView {
    fn new(
        initial_realm: Realm,
        demo_script: Option<Vec<DemoEvent>>,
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
            demo_script,
            reduced_motion,
            started_at: Instant::now(),
            selected: None,
            focus,
            bounds: Rc::new(Cell::new(None)),
            last_scene: Rc::new(Cell::new(None)),
        }
    }

    fn current_realm(&self, t_ms: u64) -> Realm {
        let mut realm = self.realm.clone();
        if let Some(script) = &self.demo_script {
            apply_demo(&mut realm, script, t_ms);
        }
        realm
    }

    fn status_line(&self) -> Option<String> {
        let target = self.selected?;
        match target {
            HitTarget::Magus => {
                let label = if self.realm.plain { "You" } else { "The Magus" };
                Some(format!("{label} · opens in a later panel"))
            }
            HitTarget::Slot(idx) => self
                .realm
                .slots
                .get(idx)
                .map(|slot| format!("{} · opens in a later panel", slot.name)),
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "q" => {
                window.remove_window();
            }
            "escape" => {
                self.selected = None;
                cx.notify();
            }
            "0" | "space" => {
                self.selected = Some(HitTarget::Magus);
                cx.notify();
            }
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                let idx = (key.as_bytes()[0] - b'1') as usize;
                if idx < self.realm.slots.len() {
                    self.selected = Some(HitTarget::Slot(idx));
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn handle_click(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(bounds) = self.bounds.get() else {
            return;
        };
        let scene = self.last_scene.take();
        if let Some(scene) = scene {
            let hit = hit_test(&scene, event.position, bounds.origin);
            self.last_scene.set(Some(scene));
            self.selected = hit;
            cx.notify();
        }
    }
}

impl Render for CircleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t_ms = if self.reduced_motion {
            0
        } else {
            self.started_at.elapsed().as_millis() as u64
        };
        let realm = self.current_realm(t_ms);
        let vp = window.viewport_size();
        let w = f32::from(vp.width).max(640.0);
        let h = f32::from(vp.height).max(400.0);
        let scene = layout_circle(&realm, w, h, t_ms, self.reduced_motion);
        self.last_scene.set(Some(scene.clone()));

        let status = self.status_line();
        let fonts = cx.global::<PanelFonts>();
        let content = render_scene(scene, self.selected, status, fonts, self.bounds.clone());

        div()
            .id("circle-panel")
            .track_focus(&self.focus)
            .size_full()
            .on_key_down(cx.listener(Self::handle_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e, _, cx| v.handle_click(e, cx)),
            )
            .child(content)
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
        plain,
        notice,
        demo,
        active_runs: Vec::new(),
        graveyard_runs: Vec::new(),
        demo_feed: Vec::new(),
    }
}

fn window_options(title: &str, cx: &App) -> WindowOptions {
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
        app_id: Some("summonr.circle".into()),
        ..Default::default()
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

    let demo_script = if cli.demo {
        match parse_demo(DEMO_SCRIPT) {
            Ok(script) => Some(script),
            Err(err) => {
                eprintln!("summonr-panels: invalid bundled demo feed: {err}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    let reduced_motion = reduced_motion_enabled();
    let realm_file = load_configured_realm();
    let initial = initial_placeholder_realm(realm_file, cli.demo);
    let title = initial.title.clone();

    gpui_platform::application().run(move |cx| {
        let fonts = register_fonts(cx);
        cx.set_global(fonts);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let initial_realm = initial.clone();
        let demo_for_view = demo_script.clone();
        if let Err(err) = cx.open_window(window_options(&title, cx), |w, cx| {
            cx.new(|cx| CircleView::new(initial_realm, demo_for_view, reduced_motion, true, w, cx))
        }) {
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
    use panels_model::{ChainState, MagusState, Slot};

    #[::core::prelude::v1::test]
    fn cli_args_accept_only_circle_and_optional_demo() {
        assert_eq!(
            parse_cli_args(&["circle".into()]),
            Ok(CliArgs { demo: false })
        );
        assert_eq!(
            parse_cli_args(&["circle".into(), "--demo".into()]),
            Ok(CliArgs { demo: true })
        );
        assert!(parse_cli_args(&[]).is_err());
        assert!(parse_cli_args(&["petitions".into()]).is_err());
        assert!(parse_cli_args(&["circle".into(), "--unknown".into()]).is_err());
    }

    #[::core::prelude::v1::test]
    fn bundled_demo_script_parses() {
        let events = parse_demo(DEMO_SCRIPT).expect("bundled demo script");
        assert!(!events.is_empty());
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
                plain: true,
                notice: None,
                demo: false,
                active_runs: Vec::new(),
                graveyard_runs: Vec::new(),
                demo_feed: Vec::new(),
            };
            let win = cx
                .open_window(window_options("Summonr", cx), |w, cx| {
                    cx.new(|cx| CircleView::new(realm, None, true, false, w, cx))
                })
                .expect("open headless circle window");

            win.update(cx, |view, _, _| {
                assert!(view.selected.is_none());
                view.selected = Some(HitTarget::Slot(0));
                assert_eq!(
                    view.status_line().as_deref(),
                    Some("alpha · opens in a later panel")
                );
                view.selected = Some(HitTarget::Magus);
                assert_eq!(
                    view.status_line().as_deref(),
                    Some("You · opens in a later panel")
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
