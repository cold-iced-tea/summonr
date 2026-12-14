//! Scope: the values a summon's steps can see, and its `Env` view.

use super::*;

impl Scope {
    pub(crate) fn is_control_tainted(&self) -> bool {
        self.frames.iter().any(|f| f.control_tainted)
    }

    /// Whether a step abstained in an enclosing frame, here or at any call
    /// site above this run. An abstained result cannot authorize a write.
    pub(crate) fn is_under_abstention(&self) -> bool {
        self.caller_abstained || self.frames.iter().any(|f| f.abstained && !f.unknown_branch)
    }

    pub(crate) fn is_abstain_control(&self) -> bool {
        self.frames.iter().any(|f| f.abstain_control || f.abstain_sticky)
    }

    /// Whether a reference depends on an abstention: the abstain mark.
    pub(crate) fn path_is_abstain_marked(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path.get(1).is_some_and(|k| self.input_abstain.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.abstain_steps.contains(id))),
            Some(var) => self.frames.iter().rev().any(|f| f.abstain_vars.contains(var)),
            None => false,
        }
    }

    /// Walk a JSON value up to `MAX_TAINT_JSON_DEPTH` checking template references
    /// against `pred`. Fails CLOSED (`true`) on template parse errors or excessive
    /// JSON nesting depth so malformed templates or deep payloads cannot bypass IFC.
    pub(super) fn value_matches_template_ref(
        &self,
        raw: &Value,
        depth: usize,
        pred: &impl Fn(&[String]) -> bool,
    ) -> bool {
        const MAX_TAINT_JSON_DEPTH: usize = 64;
        if depth > MAX_TAINT_JSON_DEPTH {
            return true;
        }
        match raw {
            Value::String(s) => match ritual::template_refs(s) {
                Ok(refs) => refs.iter().any(|p| pred(p)),
                Err(_) => true,
            },
            Value::Array(a) => a
                .iter()
                .any(|v| self.value_matches_template_ref(v, depth + 1, pred)),
            Value::Object(m) => m
                .values()
                .any(|v| self.value_matches_template_ref(v, depth + 1, pred)),
            _ => false,
        }
    }

    pub(crate) fn value_is_abstain_marked(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_abstain_marked(p))
    }

    pub(crate) fn expr_is_abstain_marked(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_abstain_marked(p))
    }

    pub(super) fn note_withheld(&self, message: String) -> String {
        *self.withheld_read.0.lock().unwrap() = Some(message.clone());
        message
    }

    /// The withheld read seen since the last call, if any.
    pub(crate) fn take_withheld(&self) -> Option<String> {
        self.withheld_read.0.lock().unwrap().take()
    }

    /// A failure as the step runner must treat it: a withheld read behind
    /// it makes it one that stops the frame, whatever it surfaced as.
    pub(crate) fn withheld_fail(&self, f: Fail) -> Fail {
        match (self.take_withheld(), f) {
            (_, f @ (Fail::Exhausted(_) | Fail::Cancelled | Fail::Withheld(_))) | (None, f) => f,
            (Some(m), _) => Fail::Withheld(m),
        }
    }

    pub(crate) fn path_is_model_tainted(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path
                .get(1)
                .is_some_and(|k| self.input_tainted.contains(k)),
            Some("steps") => path.get(1).is_some_and(|id| {
                self.frames
                    .iter()
                    .rev()
                    .any(|f| f.model_tainted_steps.contains(id))
            }),
            Some(var) => self
                .frames
                .iter()
                .rev()
                .any(|f| f.model_tainted_vars.contains(var)),
            None => false,
        }
    }

    pub(crate) fn value_is_model_tainted(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_model_tainted(p))
    }

    pub(crate) fn expr_is_model_tainted(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_model_tainted(p))
    }

    pub(crate) fn is_partial_failure_control(&self) -> bool {
        self.frames.iter().any(|f| f.partial_failure_control || f.partial_failure_sticky)
    }

    pub(crate) fn path_is_partial_failure(&self, path: &[String]) -> bool {
        match path.first().map(String::as_str) {
            Some("inputs") => path
                .get(1)
                .is_some_and(|k| self.input_partial_failure.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.partial_failure_steps.contains(id))),
            Some(var) => self
                .frames
                .iter()
                .rev()
                .any(|f| f.partial_failure_vars.contains(var)),
            None => false,
        }
    }

    /// `steps.<loop>.counts`, or one field of it, for a loop that ran.
    pub(crate) fn is_loop_counts(&self, path: &[String]) -> bool {
        let [root, id, counts, field @ ..] = path else {
            return false;
        };
        if root != "steps" || counts != "counts" || field.len() > 1 {
            return false;
        }
        let Some(rec) = self.frames.iter().rev().find_map(|f| f.steps.get(id)) else {
            return false;
        };
        rec.kind == StepKind::Each
            && rec.counts.as_ref().is_some_and(|c| {
                field.first().is_none_or(|f| {
                    serde_json::to_value(c).is_ok_and(|v| v.get(f.as_str()).is_some())
                })
            })
    }

    pub(crate) fn value_is_partial_failure(&self, raw: &Value) -> bool {
        self.value_matches_template_ref(raw, 0, &|p| self.path_is_partial_failure(p))
    }

    pub(crate) fn expr_is_partial_failure(&self, expr: &ritual::Expr) -> bool {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter().any(|p| self.path_is_partial_failure(p))
    }

    pub(crate) fn is_secret_control(&self) -> bool {
        self.frames.iter().any(|f| f.secret_control)
    }

    pub(crate) fn path_taint(&self, path: &[String]) -> Taint {
        let secret = match path.first().map(String::as_str) {
            Some("inputs") => path.get(1).is_some_and(|k| self.input_secret.contains(k)),
            Some("steps") => path
                .get(1)
                .is_some_and(|id| self.frames.iter().rev().any(|f| f.secret_tainted_steps.contains(id))),
            Some(var) => self.frames.iter().rev().any(|f| f.secret_tainted_vars.contains(var)),
            None => false,
        };
        if secret { Taint::Secret } else { Taint::Public }
    }

    pub(crate) fn value_taint(&self, raw: &Value) -> Taint {
        match raw {
            Value::String(s) => ritual::template_refs(s)
                .unwrap_or_default()
                .iter()
                .fold(Taint::Public, |acc, p| acc.join(self.path_taint(p))),
            Value::Array(a) => a
                .iter()
                .fold(Taint::Public, |acc, v| acc.join(self.value_taint(v))),
            Value::Object(m) => m
                .values()
                .fold(Taint::Public, |acc, v| acc.join(self.value_taint(v))),
            _ => Taint::Public,
        }
    }

    pub(crate) fn expr_taint(&self, expr: &ritual::Expr) -> Taint {
        let mut refs = Vec::new();
        ritual::expr_refs(expr, &mut refs);
        refs.iter()
            .fold(Taint::Public, |acc, p| acc.join(self.path_taint(p)))
    }

    /// Replace every `Secret`-tainted field in `rendered` (guided by raw templates in `raw`)
    /// with the constant, length-independent sentinel `"<REDACTED>"`.
    pub(crate) fn redact_value(&self, raw: &Value, rendered: &Value) -> (Value, bool) {
        match (raw, rendered) {
            (Value::Object(raw_map), Value::Object(ren_map)) => {
                let mut out = Map::new();
                let mut changed = false;
                for (k, rv) in ren_map {
                    if let Some(raw_v) = raw_map.get(k) {
                        let (red, c) = self.redact_value(raw_v, rv);
                        changed |= c;
                        out.insert(k.clone(), red);
                    } else {
                        out.insert(k.clone(), rv.clone());
                    }
                }
                (Value::Object(out), changed)
            }
            (Value::Array(raw_arr), Value::Array(ren_arr)) if raw_arr.len() == ren_arr.len() => {
                let mut out = Vec::with_capacity(ren_arr.len());
                let mut changed = false;
                for (raw_v, rv) in raw_arr.iter().zip(ren_arr.iter()) {
                    let (red, c) = self.redact_value(raw_v, rv);
                    changed |= c;
                    out.push(red);
                }
                (Value::Array(out), changed)
            }
            _ => {
                if self.value_taint(raw).is_secret() {
                    (Value::String(REDACTED_SENTINEL.into()), true)
                } else {
                    (rendered.clone(), false)
                }
            }
        }
    }
}

impl Env for Scope {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        let shown = || path.join(".");
        match path[0].as_str() {
            "inputs" => ritual::descend(&self.inputs, &path[1..], path),
            "steps" => {
                let id = path
                    .get(1)
                    .ok_or_else(|| format!("`{}` must name a step", shown()))?;
                let found = self.frames.iter().rev().find_map(|f| f.steps.get(id));
                match found {
                    Some(v) => {
                        if v.status == StepStatus::Skipped
                            && matches!(path.get(2).map(String::as_str), Some("output" | "values"))
                        {
                            return Ok(Value::Null);
                        }
                        if let Some(why) = withheld_reason(id, v, path) {
                            return Err(self.note_withheld(why));
                        }
                        if v.kind == StepKind::Each
                            && path.get(2).map(String::as_str) == Some("values")
                        {
                            let returned: Vec<&Value> = v
                                .output
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|item| {
                                    item.get("status").and_then(Value::as_str) == Some("returned")
                                })
                                .map(|item| item.get("outputs").unwrap_or(&Value::Null))
                                .collect();
                            // One item's part is taken from that item; only
                            // the list asked for whole is copied whole.
                            let Some(seg) = path.get(3) else {
                                return Ok(Value::Array(returned.into_iter().cloned().collect()));
                            };
                            let i: usize = seg
                                .parse()
                                .map_err(|_| format!("`{}`: `{seg}` is not a list index", shown()))?;
                            let item = returned
                                .get(i)
                                .ok_or_else(|| format!("`{}`: index {i} is out of range", shown()))?;
                            return ritual::descend(item, &path[4..], path);
                        }
                        // The output is read where it is; the record's other
                        // fields are small, and are read without it.
                        match path.get(2).map(String::as_str) {
                            Some("output") => ritual::descend(&v.output, &path[3..], path),
                            None => Ok(serde_json::to_value(v).expect("step record serializes")),
                            Some(_) => {
                                let rest = StepRecord {
                                    status: v.status,
                                    kind: v.kind,
                                    output: Value::Null,
                                    counts: v.counts.clone(),
                                    direct: v.direct,
                                };
                                ritual::descend(
                                    &serde_json::to_value(&rest).expect("step record serializes"),
                                    &path[2..],
                                    path,
                                )
                            }
                        }
                    }
                    None => Err(format!(
                        "`{}`: step `{id}` has not produced a value",
                        shown()
                    )),
                }
            }
            var => match self.frames.iter().rev().find_map(|f| f.vars.get(var)) {
                Some(v) => ritual::descend(v, &path[1..], path),
                None => Err(format!("`{}` is not a known reference", shown())),
            },
        }
    }

    fn render_allowance(&self) -> usize {
        self.data_bytes
    }

    fn withheld(&self, path: &[String]) -> bool {
        if path.first().map(String::as_str) != Some("steps") {
            return false;
        }
        let Some(id) = path.get(1) else { return false };
        self.frames
            .iter()
            .rev()
            .find_map(|f| f.steps.get(id))
            .is_some_and(|v| withheld_reason(id, v, path).is_some())
    }
}
