//! Review the definition proposed by an agent before saving a workflow.
use super::tools::button;
use super::*;
use serde_json::{Value, json};

struct Drafts {
    socket: PathBuf,
    pending: Vec<Value>,
    detail: Option<Value>,
    busy: bool,
    list_loaded: bool,
    notice: String,
    expanded: bool,
}
pub(super) fn open(socket: PathBuf, cx: &mut App) -> Result<(), String> {
    cx.open_window(options(800., 680., cx), move |_, cx| {
        cx.new(|cx| {
            let mut v = Drafts {
                socket,
                pending: vec![],
                detail: None,
                busy: false,
                list_loaded: false,
                notice: String::new(),
                expanded: false,
            };
            v.request("proposal_list", None, cx);
            v
        })
    })
    .map(|_| ())
    .map_err(|e| e.to_string())
}
impl Drafts {
    fn request(&mut self, method: &'static str, id: Option<String>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = "Contacting the core…".into();
        let path = self.socket.clone();
        if method == "proposal_list" {
            self.list_loaded = false;
        }
        cx.spawn(async move |this, cx| {
            let params = id.as_ref().map(|s| json!({"id": s})).unwrap_or(json!({}));
            let reply = cx.background_executor()
                .spawn(async move { client::request(&path, method, params) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.notice.clear();
                match reply {
                    Err(err) => v.notice = format!("{err}. Refresh drafts to check the current status."),
                    Ok(data) => match method {
                        "proposal_list" => {
                            v.detail = None;
                            if let Some(rows) = data.as_array() {
                                v.pending = rows.clone();
                                v.list_loaded = true;
                            } else {
                                v.notice = "The core returned an unreadable draft list.".into();
                            }
                        }
                        "proposal_show" => {
                            v.detail = Some(data);
                            v.expanded = false;
                        }
                        _ => {
                            match data["status"].as_str() {
                                Some("accepted") => v.notice = "Workflow saved. Tool permissions and agent access are managed separately.".into(),
                                Some("rejected") => v.notice = "Draft declined.".into(),
                                _ => {
                                    v.notice = "Decision status unknown. Refresh drafts to check.".into();
                                    cx.notify();
                                    return;
                                }
                            }
                            v.detail = None;
                            v.pending.retain(|p| p["id"].as_str() != id.as_deref());
                        }
                    },
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
}
fn label(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn access(req: &Value) -> String {
    let op = format!("{}.{}", label(&req["reagent"]), label(&req["action"]));
    let mut scope = Vec::new();
    for key in ["on", "into"] {
        for (k, v) in req[key].as_object().into_iter().flatten() {
            scope.push(format!("{key} {k} = {}", label(v)));
        }
    }
    if scope.is_empty() {
        op
    } else {
        format!("{op} · {}", scope.join(", "))
    }
}
impl Render for Drafts {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        w.set_window_title("Proposed workflows · Summonr");
        let mut content = div()
            .id("draft-scroll")
            .overflow_y_scroll()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap_2();
        if let Some(d) = &self.detail {
            let id = d["id"].as_str().unwrap_or("").to_owned();
            content = content
                .child(type_line(label(&d["name"]), 22., INK))
                .child(type_line(
                    format!("Submitted by {}", label(&d["submitter"])),
                    14.,
                    DIM,
                ))
                .child(type_line("Requested access", 16., INK).mt_2());
            let review = &d["review"];
            let reqs = review["requires"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            if reqs.is_empty() {
                content = content.child(type_line("No tool permissions requested.", 14., DIM));
            }
            for req in reqs {
                content = content.child(type_line(access(req), 14., INK));
            }
            content = content.child(type_line("Steps and limits", 16., INK).mt_2());
            for effect in review["effects"].as_array().into_iter().flatten() {
                let notes = effect["notes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(label)
                    .collect::<Vec<_>>()
                    .join(" · ");
                content = content.child(type_line(
                    format!(
                        "{}   {}   {}",
                        label(&effect["step"]),
                        label(&effect["what"]),
                        notes
                    ),
                    14.,
                    INK,
                ));
            }
            for (key, value) in review["essence"].as_object().into_iter().flatten() {
                content = content.child(type_line(format!("{key}   {}", label(value)), 14., DIM));
            }
            content = content.child(
                button(
                    if self.expanded {
                        "Hide exact definition"
                    } else {
                        "Show exact definition and review"
                    },
                    VIOLET,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.expanded = !v.expanded;
                    cx.notify();
                })),
            );
            if self.expanded {
                for txt in [
                    label(&d["hash"]),
                    label(&d["definition"]),
                    serde_json::to_string_pretty(review).unwrap_or_default(),
                ] {
                    content = content.child(type_line(txt, 13., INK).bg(rgb(ROW)).p_2());
                }
            }
            if !self.busy && d["status"] == "pending" {
                content=content.child(type_line("Saving adds this version to your workflows. Running it and granting access are separate actions.",14.,DIM));
                let reject_id = id.clone();
                content = content.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("Save workflow", APRICOT).on_click(cx.listener(
                            move |v, _, _, cx| v.request("proposal_accept", Some(id.clone()), cx),
                        )))
                        .child(button("Decline draft", INK).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.request("proposal_reject", Some(reject_id.clone()), cx)
                            },
                        ))),
                );
            }
        } else {
            if self.pending.is_empty() && self.list_loaded && !self.busy {
                content = content.child(type_line("No drafts waiting for review.", 16., DIM));
            }
            for p in &self.pending {
                let id = label(&p["id"]);
                content = content.child(
                    div()
                        .id(SharedString::from(id.clone()))
                        .cursor_pointer()
                        .p_2()
                        .border_b_1()
                        .border_color(rgb(RULE))
                        .hover(|d| d.bg(rgb(ROW)))
                        .child(type_line(label(&p["name"]), 16., INK))
                        .child(type_line(
                            format!("From {} · {}", label(&p["submitter"]), id),
                            13.,
                            DIM,
                        ))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.request("proposal_show", Some(id.clone()), cx)
                        })),
                );
            }
        }
        page(cx)
            .child(type_line("Proposed workflows", 24., INK))
            .child(
                button(
                    if self.detail.is_some() {
                        "Back to drafts"
                    } else {
                        "Refresh drafts"
                    },
                    VIOLET,
                )
                .on_click(cx.listener(|v, _, _, cx| v.request("proposal_list", None, cx))),
            )
            .when(!self.notice.is_empty(), |d| {
                d.child(type_line(self.notice.clone(), 14., APRICOT))
            })
            .child(content)
    }
}
