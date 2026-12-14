//! Model steps: one bounded model call with a fresh context.

use super::*;

impl Run {
    pub(super) fn model(&mut self, s: &plan::Model, scope: &Scope, step_secret: bool) -> Result<(Value, bool), Fail> {
        self.mark_impure();
        self.mark_model_work();
        let m = &s.model;
        let sid = s.id.as_deref().unwrap_or("model");
        let model = match (&m.one_of, &m.choose) {
            // A routed step: the choice must be a member of the fixed set,
            // which an invocation override does not change.
            (Some(set), Some(choose)) => {
                let chosen = ritual::render_value(&Value::String(choose.clone()), scope)
                    .map_err(|e| Fail::Failed(format!("step {sid} choose: {e}")))?;
                match chosen {
                    Value::String(c) if set.contains(&c) => c,
                    other => {
                        return Err(Fail::Invalid(format!(
                            "step {sid}: `choose` gave `{}`, which is not one of {}",
                            other.as_str().map(String::from).unwrap_or_else(|| other.to_string()),
                            set.join(", ")
                        )))
                    }
                }
            }
            _ => plan::fixed_model(m, &self.def, self.model_override.as_deref())
                .map(str::to_owned)
                .ok_or_else(|| Fail::Failed(format!("step {sid}: no model")))?,
        };

        self.check_run_model_authority(sid, &model).inspect_err(|err| {
            if matches!(err, Fail::Denied(_)) {
                self.emit("rbac.denied", err.message(), json!({"step": sid, "model": model}));
            }
        })?;

        // Stable content first, so a backend can reuse its evaluation of the
        // shared prefix across fresh contexts.
        let mut system = m
            .instructions
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut manifest = Vec::new();
        if !system.is_empty() {
            manifest.push(json!({"part": "instructions", "chars": system.chars().count()}));
        }
        for b in &m.bind {
            let binding = self
                .def
                .bindings
                .get(b)
                .ok_or_else(|| Fail::Failed(format!("step {sid}: unknown binding `{b}`")))?;
            let content = binding.content.as_deref().unwrap_or("");
            system.push_str(&format!("\n\n## {b}\n\n{}", content.trim()));
            manifest.push(json!({"part": "binding", "name": b, "hash": binding.hash, "chars": content.chars().count()}));
        }
        let user = ritual::plain_string(
            &ritual::render_template(&m.prompt, scope)
                .map_err(|e| Fail::Failed(format!("step {sid} prompt: {e}")))?,
        );
        manifest.push(json!({"part": "task", "chars": user.chars().count()}));
        // Every image is resolved, authorized and re-verified here, before a
        // request is admitted: a refused image spends nothing.
        let images = self.step_images(sid, m.images.as_ref(), scope, &mut manifest)?;
        let base_url = self.core.cfg.backend_url_for(&model);
        if !images.is_empty() && !self.io.offline() && !self.io.scripted() {
            backend::supports_images(&base_url, &model, self.request_limits().0)
                .map_err(|e| Fail::Failed(format!("step {sid}: {e}")))?;
        }

        let settings = plan::effective_settings(m, &self.def, &self.settings_override);

        let (timeout, max_output_tokens) = self.request_limits();
        if let Some((estimated_prompt_tokens, remaining_tokens)) =
            estimated_prompt_overrun(&system, &user, max_output_tokens)
        {
            let msg = format!(
                "step {sid}: estimated prompt size (~{estimated_prompt_tokens} tokens) exceeds remaining token mana ({remaining_tokens})"
            );
            self.emit(
                "model.refused",
                msg.clone(),
                json!({
                    "step": sid,
                    "model": model,
                    "estimated_prompt_tokens": estimated_prompt_tokens,
                    "remaining_tokens": remaining_tokens,
                }),
            );
            return Err(Fail::Exhausted(msg));
        }
        let (provider, model_name) = backend::split_model(&model).map_err(Fail::Failed)?;
        let level = backend::attunement_for(provider, model_name);
        let attunement = backend::attunement_evidence(level);
        let seed_warning = backend::attunement_seed_warning(provider, level, &settings);
        let cost_capped = self.meters.iter().any(|m| m.max_cost_microusd.is_some());
        let pricing = self.core.cfg.price_for(&model);
        if cost_capped && pricing.is_none() {
            let msg = format!(
                "step {sid}: model `{model}` has no entry in config.yaml `pricing:` and this run has a cost limit"
            );
            self.emit(
                "model.refused",
                msg.clone(),
                json!({"step": sid, "model": model, "reason": "unpriced_model"}),
            );
            return Err(Fail::Failed(msg));
        }
        let cap = backend::model_generation_cap(&self.core.cfg, &model, &settings, max_output_tokens)
            .ok()
            .flatten();
        let context_budget = backend::check_context_window(
            &self.core.cfg,
            &model,
            &settings,
            &system,
            &user,
            m.schema.as_ref(),
            level.and_then(|l| l.schema),
            images.len(),
            cap,
            !self.io.offline() && !self.io.scripted(),
            timeout,
        )
        .map_err(|over| {
            let msg = format!("step {sid}: {}", over.message);
            self.emit(
                "model.refused",
                msg.clone(),
                json!({
                    "step": sid,
                    "model": model,
                    "reason": "context_window_exceeded",
                    "estimated_prompt_tokens": over.estimated_prompt_tokens,
                    "output_allowance": over.output_allowance,
                    "required_tokens": over.required_tokens,
                    "context_window": over.window.tokens,
                    "context_window_source": over.window.source,
                    "chars_per_token": backend::CHARS_PER_TOKEN_ESTIMATE,
                }),
            );
            Fail::Failed(msg)
        })?;
        self.admit_request(&self.scoped_site(s.id.as_deref(), "model"))?;
        self.models_used.lock().unwrap().insert(model.clone());
        let req = ChatReq {
            model: model_name,
            system: &system,
            user: &user,
            schema: m.schema.as_ref(),
            schema_order: m.schema_order.as_ref(),
            settings: &settings,
            timeout,
            max_output_tokens,
            provider_output_tokens: self.core.cfg.provider_output_cap(&model),
            context_window: context_budget.map(|b| b.ollama_num_ctx),
            images: &images,
            resident: self.core.cfg.is_resident(&model),
        };
        self.persist_usage(true);
        let payload = backend::payload(&model, &req).map_err(Fail::Failed)?;
        let enforcement = json!({
            "generation_cap": cap.map(|cap| cap.tokens),
            "generation_cap_source": cap.map(|cap| cap.source),
            "context_window": context_budget.map(|b| b.window.tokens),
            "context_window_source": context_budget.map(|b| b.window.source),
            "request_timeout_ms": timeout.map(|t| t.as_millis() as u64),
            "total_tokens": "reported after inference; an overrun rejects the result before dependent work",
        });
        let mut attempt = match cap {
            Some(cap) => format!("{sid}: inference admitted · generation cap {} ({})", cap.tokens, cap.source),
            None => format!("{sid}: inference admitted"),
        };
        if let Some(warning) = &seed_warning {
            attempt.push_str(" · ");
            attempt.push_str(warning);
        }
        let problems: Vec<_> = seed_warning.into_iter().collect();
        let site = self.scoped_site(Some(sid), "");
        let logged_attempt_payload = if step_secret {
            Value::String(REDACTED_SENTINEL.into())
        } else {
            payload
        };
        let mut attempt_data = json!({"step":sid,"site":site,"model":model,"payload":logged_attempt_payload,"schema":m.schema,"usage":"unknown until response",
            "mana_enforcement": enforcement, "attunement": attunement, "problems": problems});
        if let Some(order) = &m.schema_order {
            attempt_data["schema_order"] = json!(order);
        }
        self.emit("model.attempt", attempt, attempt_data);
        self.check_live()?;
        let resp = self
            .io
            .chat(&base_url, &model, &site, req)
            .map_err(|e| {
                self.emit(
                    "model.error",
                    format!("{sid}: {e}"),
                    json!({"step": sid, "site": site, "model": model}),
                );
                self.check_live().err().unwrap_or_else(|| chat_failure(sid, &e))
            })?;
        let tokens = resp.prompt_tokens + resp.output_tokens;
        let (turn_cost, cost_source) = model_turn_cost(pricing.as_ref(), &resp).map_err(Fail::Failed)?;
        for meter in &self.meters {
            meter.record_inference(tokens, turn_cost);
        }
        self.persist_usage(true);
        let structure = if m.schema.is_none() {
            "none declared"
        } else if resp.schema_carried == "prompt" {
            "carried in the prompt by attunement, then checked"
        } else if resp.constrained {
            "enforced by decoder, then checked"
        } else {
            "checked afterward only"
        };
        let logged_model_payload = if step_secret {
            Value::String(REDACTED_SENTINEL.into())
        } else {
            resp.payload.clone()
        };
        let logged_response = if step_secret {
            REDACTED_SENTINEL
        } else {
            resp.content.as_str()
        };
        let mut model_data = json!({
            "step": sid, "site": site, "model": model, "context": "fresh", "manifest": manifest,
            "payload": logged_model_payload, "schema": m.schema, "response": logged_response,
            "model_fingerprint": resp.fingerprint,
            "done_reason": resp.done_reason,
            "usage": {
                "prompt_tokens": resp.prompt_tokens,
                "output_tokens": resp.output_tokens,
                "confidence": resp.token_confidence,
                "cost_microusd": turn_cost,
                "cost_source": cost_source,
                "provider_cost_microusd": resp.provider_cost_microusd,
            },
            "timing_ms": {"load": resp.load_ms, "prompt": resp.prompt_ms, "eval": resp.eval_ms, "total": resp.total_ms},
            "structure": structure, "schema_carried": resp.schema_carried, "attunement": attunement,
            "problems": problems,
            "mana_enforcement": enforcement,
        });
        if let Some(order) = &m.schema_order {
            model_data["schema_order"] = json!(order);
        }
        self.emit(
            "model",
            format!("{sid} through {model}: {} tokens in, {} out, {:.1}s", resp.prompt_tokens, resp.output_tokens, resp.total_ms as f64 / 1000.0),
            model_data,
        );
        check_model_response(sid, &model, &settings, cap, &resp, max_output_tokens.is_some() || cost_capped)?;
        self.check_live()?;

        let output = match &m.schema {
            Some(schema) => {
                let parsed: Value = serde_json::from_str(resp.content.trim()).map_err(|e| {
                    let f = Fail::Invalid(format!("step {sid}: output is not JSON: {e}"));
                    self.emit("invalid", f.message(), json!({"response": logged_response}));
                    f
                })?;
                ritual::check_schema(schema, &parsed, "").map_err(|e| {
                    let f = Fail::Invalid(format!("step {sid}: {e}"));
                    self.emit("invalid", f.message(), json!({"response": logged_response}));
                    f
                })?;
                parsed
            }
            None => Value::String(resp.content),
        };
        let mut abstained = false;
        if let Some(cond) = &m.abstain_if {
            // `abstain_if` reads the step's own output as `output.<field>`.
            let env = AbstainEnv {
                inner: scope,
                output: &output,
            };
            // A condition that cannot be decided abstains.
            abstained = ritual::eval_truth_src(cond, &env, self.core.cfg.data_bytes())
                .map_err(|e| Fail::Failed(format!("step {sid} abstain_if: {e}")))?
                != ritual::Truth::False;
            if abstained {
                let logged_abstain_output = if step_secret {
                    Value::String(REDACTED_SENTINEL.into())
                } else {
                    output.clone()
                };
                self.emit(
                    "abstain",
                    format!("{sid} abstained"),
                    json!({"step": sid, "site": site, "output": logged_abstain_output}),
                );
            }
        }
        Ok((output, abstained))
    }
}
