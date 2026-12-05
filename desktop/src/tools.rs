//! Guided workflow launcher and the installed CLI's command reference.
use super::*;
use serde_json::{Map, Value, json};

struct Tools {
    workflows: Vec<Value>,
    commands: Vec<Value>,
    selected: Option<Value>,
    fields: Vec<(String, Entity<InputState>)>,
    filter: Entity<InputState>,
    reference: bool,
    busy: bool,
    message: String,
    socket: Option<PathBuf>,
    run_id: Option<String>,
}

pub(super) fn open(_window: &mut Window, cx: &mut App) -> Result<(), String> {
    cx.open_window(options(820., 650., cx), |w, cx| {
        let tools = cx.new(|cx| {
            let filter = cx.new(|cx| InputState::new(w, cx).placeholder("Search commands"));
            cx.observe(&filter, |_, _, cx| cx.notify()).detach();
            let mut view = Tools {
                workflows: vec![],
                commands: vec![],
                selected: None,
                fields: vec![],
                filter,
                reference: false,
                busy: false,
                message: String::new(),
                socket: None,
                run_id: None,
            };
            view.load(cx);
            view
        });
        cx.new(|cx| Root::new(tools, w, cx))
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub(super) fn button(label: impl Into<SharedString>, color: u32) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(label.clone())
        .cursor_pointer()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(RULE))
        .hover(|d| d.bg(rgb(ROW)))
        .child(type_line(label, 14., color))
}

impl Tools {
    fn load(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.message = "Loading workflows…".into();
        cx.spawn(async |this, cx| {
            let (commands, catalog) = cx
                .background_executor()
                .spawn(async {
                    let commands = client::command(&["help".into()]);
                    let catalog = client::socket().and_then(|path| {
                        let rows = client::request(&path, "rituals", json!({}))?;
                        Ok((path, rows))
                    });
                    (commands, catalog)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.message.clear();
                match commands {
                    Ok(help) => {
                        v.commands = help["commands"].as_array().cloned().unwrap_or_default()
                    }
                    Err(e) => v.message = e,
                }
                match catalog {
                    Ok((path, rows)) => {
                        v.socket = Some(path);
                        v.workflows = rows.as_array().cloned().unwrap_or_default();
                    }
                    Err(e) => v.message = e,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, workflow: Value, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.message.clear();
        self.run_id = None;
        self.fields.clear();
        for (key, decl) in workflow["input_decls"].as_object().into_iter().flatten() {
            let field = cx.new(|cx| {
                let mut field = InputState::new(w, cx);
                if let Some(value) = decl.get("default") {
                    let text = value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string());
                    field.set_value(text, w, cx);
                }
                field
            });
            self.fields.push((key.clone(), field));
        }
        self.selected = Some(workflow);
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(path), Some(workflow)) = (self.socket.clone(), self.selected.as_ref()) else {
            return;
        };
        let mut args = Map::new();
        for (key, input) in &self.fields {
            let raw = input.read(cx).value();
            match typed_value(&workflow["input_decls"][key], raw.as_ref()) {
                Ok(value) => {
                    args.insert(key.clone(), value);
                }
                Err(msg) => {
                    self.message = format!("{key}: {msg}");
                    cx.notify();
                    return;
                }
            }
        }
        let params = json!({"target":workflow["ritual"],"version":workflow["version"],"args":args});
        self.busy = true;
        self.run_id = None;
        self.message = "Starting workflow…".into();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_executor()
                .spawn(async move { client::request(&path, "invoke", params) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match answer {
                    Ok(r) => {
                        v.run_id = r["summon"].as_str().map(str::to_owned);
                        v.message = "Workflow started.".into();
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

fn typed_value(decl: &Value, raw: &str) -> Result<Value, String> {
    let ty = decl["type"].as_str().unwrap_or("string");
    if ty == "string" {
        return Ok(Value::String(raw.into()));
    }
    let value: Value =
        serde_json::from_str(raw).map_err(|_| format!("Enter a valid {ty} value."))?;
    let valid = match ty {
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" | "decimal" => value.is_number(),
        "array" | "list" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    };
    if valid {
        Ok(value)
    } else {
        Err(format!("Expected {ty}."))
    }
}

impl Render for Tools {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        w.set_window_title("Workflows and tools · Summonr");
        let mut body = div()
            .id("tools-scroll")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2();
        if self.reference {
            let query = self.filter.read(cx).value().to_lowercase();
            body = body.child(Input::new(&self.filter));
            let mut count = 0;
            for cmd in &self.commands {
                let name = cmd["plain"].as_str().unwrap_or("");
                let meaning = cmd["meaning"].as_str().unwrap_or("");
                let keyword = cmd["ritual"].as_str().unwrap_or("");
                if !format!("{name} {meaning} {keyword}")
                    .to_lowercase()
                    .contains(&query)
                {
                    continue;
                }
                count += 1;
                body = body.child(
                    div()
                        .border_b_1()
                        .border_color(rgb(RULE))
                        .py_2()
                        .child(type_line(name.to_owned(), 16., INK))
                        .child(type_line(meaning.to_owned(), 13., DIM)),
                );
            }
            if count == 0 {
                body = body.child(type_line("No matching commands.", 14., DIM));
            }
        } else if let Some(flow) = self.selected.as_ref() {
            body = body
                .child(type_line(
                    flow["ritual"].as_str().unwrap_or("").to_owned(),
                    21.,
                    INK,
                ))
                .child(type_line(
                    flow["description"].as_str().unwrap_or("").to_owned(),
                    14.,
                    DIM,
                ));
            for (key, input) in &self.fields {
                let decl = &flow["input_decls"][key];
                let kind = decl["type"].as_str().unwrap_or("string");
                let mut hint = match kind {
                    "string" => "Text",
                    "boolean" => "true or false",
                    "array" | "list" => "JSON list",
                    "object" => "JSON object",
                    other => other,
                }
                .to_owned();
                let choices = decl["enum"]
                    .as_array()
                    .cloned()
                    .or_else(|| (kind == "boolean").then(|| vec![json!(true), json!(false)]));
                let field_label = key.replace('_', " ");
                if let Some(choices) = choices {
                    body = body.child(type_line(field_label, 14., INK).mt_2());
                    let mut row = div().flex().flex_wrap().gap_2();
                    for choice in choices {
                        let value = choice
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| choice.to_string());
                        let label = match choice.as_bool() {
                            Some(true) => "Yes".to_owned(),
                            Some(false) => "No".to_owned(),
                            None => value.clone(),
                        };
                        let field = input.clone();
                        let selected = field.read(cx).value().as_ref() == value;
                        row = row.child(
                            button(label, if selected { APRICOT } else { INK })
                                .id(SharedString::from(format!("{key}-{value}")))
                                .when(selected, |d| d.bg(rgb(RULE)))
                                .on_click(cx.listener(move |_, _, w, cx| {
                                    field.update(cx, |f, cx| f.set_value(value.clone(), w, cx));
                                    cx.notify();
                                })),
                        );
                    }
                    body = body.child(row);
                } else {
                    if let Some(min) = decl.get("min") {
                        hint.push_str(&format!(" · minimum {min}"));
                    }
                    if let Some(max) = decl.get("max") {
                        hint.push_str(&format!(" · maximum {max}"));
                    }
                    body = body
                        .child(type_line(format!("{field_label} · {hint}"), 14., INK).mt_2())
                        .child(Input::new(input));
                }
            }
            if !self.busy {
                body = body.child(
                    button("Start this workflow", APRICOT)
                        .on_click(cx.listener(|v, _, _, cx| v.run(cx))),
                );
            }
            if let (Some(id), Some(path)) = (self.run_id.clone(), self.socket.clone()) {
                body = body.child(button("View run", VIOLET).on_click(move |_, _, cx| {
                    let id = id.clone();
                    let path = path.clone();
                    let _ = cx.open_window(options(660., 540., cx), move |_, cx| {
                        cx.new(|cx| RunWindow::new(path, id, false, cx))
                    });
                }));
            }
        } else {
            body = body.child(type_line("Saved workflows", 20., INK));
            if self.workflows.is_empty() && !self.busy && self.message.is_empty() {
                body = body.child(type_line(
                    "No workflows have been saved in this workspace.",
                    14.,
                    DIM,
                ));
            }
            for flow in &self.workflows {
                let row = flow.clone();
                body = body.child(
                    div()
                        .id(SharedString::from(
                            flow["ritual"].as_str().unwrap_or("").to_owned(),
                        ))
                        .cursor_pointer()
                        .border_b_1()
                        .border_color(rgb(RULE))
                        .p_2()
                        .hover(|d| d.bg(rgb(ROW)))
                        .child(type_line(
                            flow["ritual"].as_str().unwrap_or("").to_owned(),
                            16.,
                            INK,
                        ))
                        .child(type_line(
                            flow["description"].as_str().unwrap_or("").to_owned(),
                            13.,
                            DIM,
                        ))
                        .on_click(cx.listener(move |v, _, w, cx| v.select(row.clone(), w, cx))),
                );
            }
        }
        page(cx)
            .child(type_line("Workflows and tools", 24., INK))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("Workflows", if self.reference { DIM } else { APRICOT }).on_click(
                            cx.listener(|v, _, _, cx| {
                                if !v.busy {
                                    v.reference = false;
                                    v.selected = None;
                                    v.message.clear();
                                    v.load(cx);
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(
                        button(
                            "Command reference",
                            if self.reference { APRICOT } else { DIM },
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.reference = true;
                            cx.notify();
                        })),
                    )
                    .when_some(self.socket.clone(), |el, path| {
                        el.child(button("Proposed workflows", VIOLET).on_click(cx.listener(
                            move |v, _, _, cx| {
                                if let Err(e) = super::drafts::open(path.clone(), cx) {
                                    v.message = e;
                                    cx.notify();
                                }
                            },
                        )))
                    })
                    .child(
                        button("Open terminal workbench", VIOLET).on_click(cx.listener(
                            |v, _, _, cx| {
                                if let Err(e) = std::process::Command::new("xdg-terminal-exec")
                                    .args(["-e"])
                                    .arg(client::binary())
                                    .spawn()
                                {
                                    v.message =
                                        format!("Could not open the terminal workbench: {e}");
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            )
            .when(!self.message.is_empty(), |d| {
                d.child(type_line(self.message.clone(), 14., APRICOT))
            })
            .child(body)
    }
}
