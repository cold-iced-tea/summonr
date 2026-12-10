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
        self.request_with(method, id, false, cx);
    }

    fn request_with(
        &mut self,
        method: &'static str,
        id: Option<String>,
        confirm: bool,
        cx: &mut Context<Self>,
    ) {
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
            let params = match (&id, confirm) {
                (Some(s), true) => json!({"id": s, "confirm": true}),
                (Some(s), false) => json!({"id": s}),
                (None, _) => json!({}),
            };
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
struct TransmutationSummary {
    headline: String,
    execution_line: String,
    proof_line: String,
    telemetry_line: String,
    grants_line: String,
    risk_flags: Vec<String>,
    requires_confirm: bool,
}

fn transmutation_summary(d: &Value) -> Option<TransmutationSummary> {
    let rev = d.get("revises").filter(|v| v.is_object())?;
    let base_v = rev["version"].as_u64().unwrap_or(0);
    let review = &d["review"];
    let diff = &review["revision_diff"];
    let proof = &review["transmutation_proof"];
    let grants = &review["grant_impact"];
    let kind = diff["kind"]
        .as_str()
        .or_else(|| d["kind"].as_str())
        .unwrap_or("general_revision");
    let headline = format!("Revision v{base_v} → v{} · {kind}", base_v + 1);
    let execution_line = format!(
        "{} → {}",
        diff["model"]["base_execution_class"].as_str().unwrap_or("?"),
        diff["model"]["candidate_execution_class"].as_str().unwrap_or("?"),
    );
    let proof_line = if proof["offline_executed"].as_bool() == Some(true) {
        format!(
            "Offline proof: baseline {}/{}, historical replay {}/{}, schema_valid={}",
            proof["baseline_passed"].as_u64().unwrap_or(0),
            proof["baseline_cases_checked"].as_u64().unwrap_or(0),
            proof["exact_output_matches"].as_u64().unwrap_or(0),
            proof["historical_runs_checked"].as_u64().unwrap_or(0),
            proof["schema_valid"].as_bool().unwrap_or(false),
        )
    } else {
        "Offline proof: skipped (not pure deterministic)".into()
    };
    let tel = &proof["observed_telemetry"];
    let telemetry_line = format!(
        "Telemetry: {} run(s) sampled · max req={} tok={} · would_exhaust={}",
        tel["runs_sampled"].as_u64().unwrap_or(0),
        tel["max_requests"].as_u64().unwrap_or(0),
        tel["max_tokens"].as_u64().unwrap_or(0),
        tel["would_exhaust_historical_runs"].as_bool().unwrap_or(false),
    );
    let grants_line = format!(
        "Grants: {} pinned (stay on v{base_v}), {} unpinned, {} approval floor(s) preserved",
        grants["pinned_grants"].as_u64().unwrap_or(0),
        grants["unpinned_grants"].as_u64().unwrap_or(0),
        grants["approval_floors"].as_u64().unwrap_or(0),
    );
    let risk_flags: Vec<String> = diff["risk_flags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let requires_confirm = diff["requires_confirm"].as_bool() == Some(true);
    Some(TransmutationSummary {
        headline,
        execution_line,
        proof_line,
        telemetry_line,
        grants_line,
        risk_flags,
        requires_confirm,
    })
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
                ));
            let transmutation = transmutation_summary(d);
            if let Some(ts) = &transmutation {
                content = content
                    .child(type_line("Transmutation review", 16., INK).mt_2())
                    .child(type_line(ts.headline.clone(), 14., INK))
                    .child(type_line(ts.execution_line.clone(), 14., DIM))
                    .child(type_line(ts.proof_line.clone(), 14., INK))
                    .child(type_line(ts.telemetry_line.clone(), 13., DIM))
                    .child(type_line(ts.grants_line.clone(), 13., DIM));
                if !ts.risk_flags.is_empty() {
                    content = content.child(type_line(
                        format!("Risk flags: {}", ts.risk_flags.join(", ")),
                        14.,
                        APRICOT,
                    ));
                }
            }
            content = content.child(type_line("Requested access", 16., INK).mt_2());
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
            for (key, value) in review["mana"].as_object().into_iter().flatten() {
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
                let needs_confirm = transmutation
                    .as_ref()
                    .is_some_and(|t| t.requires_confirm);
                let note = if needs_confirm {
                    "This revision widens risk. Confirming inscribes the new version; existing pinned grants stay on the prior version."
                } else {
                    "Saving adds this version to your workflows. Running it and granting access are separate actions."
                };
                content = content.child(type_line(note, 14., DIM));
                let reject_id = id.clone();
                let save_label = if needs_confirm {
                    "Confirm & save revision"
                } else {
                    "Save workflow"
                };
                content = content.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button(save_label, APRICOT).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.request_with("proposal_accept", Some(id.clone()), needs_confirm, cx)
                            },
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
                let rev_suffix = if let Some(v) = p["revises"]["version"].as_u64() {
                    let kind = p["kind"].as_str().unwrap_or("revision");
                    format!(" · revises v{v} ({kind})")
                } else {
                    String::new()
                };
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
                            format!("From {} · {}{rev_suffix}", label(&p["submitter"]), id),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn transmutation_summary_extracts_revision_proof_and_confirm_gate() {
        assert!(transmutation_summary(&json!({"id": "pr-1", "name": "new"})).is_none());
        let d: Value = serde_json::from_str(
            r#"{
              "id": "pr-2",
              "name": "tagger",
              "revises": {"version": 1, "hash": "abc"},
              "kind": "crystallization",
              "review": {
                "revision_diff": {
                  "kind": "crystallization",
                  "model": {
                    "base_execution_class": "model_dependent",
                    "candidate_execution_class": "pure_deterministic"
                  },
                  "risk_flags": ["relaxes_step_hold"],
                  "requires_confirm": true
                },
                "transmutation_proof": {
                  "offline_executed": true,
                  "baseline_cases_checked": 3,
                  "baseline_passed": 3,
                  "historical_runs_checked": 5,
                  "exact_output_matches": 5,
                  "schema_valid": true,
                  "observed_telemetry": {
                    "runs_sampled": 5,
                    "max_requests": 1,
                    "max_tokens": 80,
                    "would_exhaust_historical_runs": false
                  }
                },
                "grant_impact": {
                  "pinned_grants": 2,
                  "unpinned_grants": 0,
                  "approval_floors": 1
                }
              }
            }"#,
        )
        .unwrap();
        let s = transmutation_summary(&d).expect("revision summary");
        assert!(s.headline.contains("v1 → v2"));
        assert!(s.headline.contains("crystallization"));
        assert!(s.execution_line.contains("model_dependent → pure_deterministic"));
        assert!(s.proof_line.contains("baseline 3/3"));
        assert!(s.proof_line.contains("historical replay 5/5"));
        assert!(s.grants_line.contains("2 pinned"));
        assert_eq!(s.risk_flags, vec!["relaxes_step_hold"]);
        assert!(s.requires_confirm);
    }
}
