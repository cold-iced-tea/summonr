//! The fixed attunement probe suite. The caller supplies transport and accounting.

use crate::util::{AttunementLevel, SchemaMode, SeedMode};
use serde::Serialize;
use serde_json::{json, Value};
use std::cmp::Ordering;

pub const PROBE_SUITE_VERSION: u32 = 1;
const CAP_PROMPT: &str = "Reply with the word OK.";
const SCHEMA_PROMPT: &str = "Name one colour.";
const SCHEMA_TRIALS: usize = 3;
const SCHEMA_TEMPERATURE: f64 = 0.0;
const SEED_PROMPT: &str = "Write one short sentence about the sea.";
const SEEDS: [u64; 3] = [7, 7, 8];
const SEED_TEMPERATURE: f64 = 1.0;
const CAP_TEMPERATURE: f64 = 0.0;
const SHORT_OUTPUT_TOKENS: u64 = 64;
const INCONCLUSIVE: &str = "inconclusive";

#[derive(Clone, Debug)]
pub struct ProbeReq {
    pub user: String,
    pub schema: Option<Value>,
    pub schema_in_prompt: bool,
    pub temperature: f64,
    pub seed: Option<u64>,
    pub max_tokens: u64,
}

#[derive(Debug)]
pub enum ProbeErr {
    Unreachable(String),
    Failed(String),
    Exhausted,
}

impl ProbeErr {
    pub fn message(&self) -> &str {
        match self {
            Self::Unreachable(message) | Self::Failed(message) => message,
            Self::Exhausted => "probe mana exhausted",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AttuneReport {
    pub capabilities: Vec<Capability>,
    pub suggestion: String,
    pub unreachable: bool,
    pub exhausted: bool,
}

#[derive(Debug, Serialize)]
pub struct Capability {
    pub name: &'static str,
    pub declared: Option<String>,
    pub observed: String,
    pub verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Match,
    Mismatch,
    Exceeds,
    Undeclared,
    Inconclusive,
}

impl AttuneReport {
    pub fn model_suggestion(&self, model: &str) -> String {
        suggestion_yaml(&self.capabilities, Some(model))
    }

    pub fn exit_code(&self) -> i32 {
        if self.unreachable {
            8
        } else if self.exhausted {
            10
        } else if self
            .capabilities
            .iter()
            .any(|cap| cap.verdict == Verdict::Mismatch)
        {
            12
        } else if self
            .capabilities
            .iter()
            .any(|cap| cap.declared.is_some() && cap.verdict == Verdict::Inconclusive)
        {
            13
        } else {
            0
        }
    }
}

pub fn suite_hash() -> String {
    let suite = json!({
        "version": PROBE_SUITE_VERSION,
        "probes": [
            {"name": "output_cap", "prompt": CAP_PROMPT, "temperature": CAP_TEMPERATURE,
             "max_tokens": "declared cap"},
            {"name": "schema", "prompt": SCHEMA_PROMPT, "temperature": SCHEMA_TEMPERATURE,
             "max_tokens": SHORT_OUTPUT_TOKENS, "trials": SCHEMA_TRIALS, "schema": marker_schema(),
             "schema_in_prompt": crate::backend::SCHEMA_IN_PROMPT},
            {"name": "seed", "prompt": SEED_PROMPT, "temperature": SEED_TEMPERATURE,
             "max_tokens": SHORT_OUTPUT_TOKENS, "seeds": SEEDS}
        ],
    });
    crate::util::sha256_hex(suite.to_string().as_bytes())
}

#[cfg(test)]
pub fn probe(
    declared: Option<&AttunementLevel>,
    declared_cap: Option<u64>,
    send: &mut dyn FnMut(&ProbeReq) -> Result<String, ProbeErr>,
) -> AttuneReport {
    probe_with_context(declared, declared_cap, None, send)
}

pub fn probe_with_context(
    declared: Option<&AttunementLevel>,
    declared_cap: Option<u64>,
    observed_context: Option<u64>,
    send: &mut dyn FnMut(&ProbeReq) -> Result<String, ProbeErr>,
) -> AttuneReport {
    let mut unreachable = false;
    let mut exhausted = false;
    let mut request = |req: &ProbeReq| {
        if unreachable || exhausted {
            return None;
        }
        match send(req) {
            Ok(reply) => Some(Ok(reply)),
            Err(ProbeErr::Failed(message)) => Some(Err(message)),
            Err(ProbeErr::Unreachable(_)) => {
                unreachable = true;
                None
            }
            Err(ProbeErr::Exhausted) => {
                exhausted = true;
                None
            }
        }
    };

    let mut capabilities = Vec::with_capacity(3);
    if let Some(max_tokens) = declared_cap {
        let reply = request(&ProbeReq {
            user: CAP_PROMPT.into(),
            schema: None,
            schema_in_prompt: false,
            temperature: CAP_TEMPERATURE,
            seed: None,
            max_tokens,
        });
        let (observed, verdict) = match reply {
            Some(Ok(_)) => ("accepted".into(), Verdict::Match),
            Some(Err(message)) => (format!("rejected ({message})"), Verdict::Mismatch),
            None => (INCONCLUSIVE.into(), Verdict::Inconclusive),
        };
        capabilities.push(Capability {
            name: "output_cap",
            declared: Some(max_tokens.to_string()),
            observed,
            verdict,
        });
    }

    let schema = compare(
        "schema",
        declared.and_then(|level| level.schema),
        probe_schema(&mut request),
        |mode| match mode {
            SchemaMode::Enforced => "enforced",
            SchemaMode::Prompt => "prompt",
            SchemaMode::None => "none",
        },
    );
    let seed = compare(
        "seed",
        declared.and_then(|level| level.seed),
        probe_seed(&mut request),
        |mode| match mode {
            SeedMode::Honored => "honored",
            SeedMode::Ignored => "ignored",
        },
    );

    capabilities.extend([schema, seed]);
    let declared_context = declared.and_then(|level| level.context).map(std::num::NonZero::get);
    if declared_context.is_some() || observed_context.is_some() {
        let verdict = match (declared_context, observed_context) {
            (_, None) => Verdict::Inconclusive,
            (None, Some(_)) => Verdict::Undeclared,
            (Some(d), Some(o)) => match o.cmp(&d) {
                Ordering::Less => Verdict::Mismatch,
                Ordering::Equal => Verdict::Match,
                Ordering::Greater => Verdict::Exceeds,
            },
        };
        capabilities.push(Capability {
            name: "context",
            declared: declared_context.map(|n| n.to_string()),
            observed: observed_context.map_or_else(|| INCONCLUSIVE.into(), |n| n.to_string()),
            verdict,
        });
    }
    let suggestion = suggestion_yaml(&capabilities, None);
    AttuneReport {
        capabilities,
        suggestion,
        unreachable,
        exhausted,
    }
}

fn suggestion_yaml(capabilities: &[Capability], model: Option<&str>) -> String {
    let fields = capabilities
        .iter()
        .filter(|cap| matches!(cap.name, "schema" | "seed" | "context") && cap.observed != INCONCLUSIVE)
        .map(|cap| {
            let val = if cap.name == "context" {
                cap.observed
                    .parse::<u64>()
                    .map_or_else(|_| json!(cap.observed), |n| json!(n))
            } else {
                json!(cap.observed)
            };
            (cap.name, val)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let level = match model {
        Some(model) if !fields.is_empty() => json!({"models": {model: fields}}),
        _ => json!(fields),
    };
    serde_yaml::to_string(&json!({"attunement": level})).expect("suggestion contains only strings")
}

fn compare<T: Copy + Ord>(
    name: &'static str,
    declared: Option<T>,
    observed: Option<T>,
    spelling: impl Fn(T) -> &'static str,
) -> Capability {
    let verdict = match (declared, observed) {
        (_, None) => Verdict::Inconclusive,
        (None, Some(_)) => Verdict::Undeclared,
        (Some(declared), Some(observed)) => match observed.cmp(&declared) {
            Ordering::Less => Verdict::Mismatch,
            Ordering::Equal => Verdict::Match,
            Ordering::Greater => Verdict::Exceeds,
        },
    };
    Capability {
        name,
        declared: declared.map(|value| spelling(value).into()),
        observed: observed.map_or(INCONCLUSIVE, spelling).into(),
        verdict,
    }
}

fn marker_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"zq_marker": {"type": "string"}},
        "required": ["zq_marker"],
        "additionalProperties": false,
    })
}

/// Whether a provider rejection message indicates an unsupported request
/// parameter/feature (e.g. HTTP 400/422 rejecting native `response_format` or
/// `seed`) rather than a transient server/transport error (HTTP 500, timeout).
fn is_unsupported_feature_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("http 400")
        || lower.contains("status 400")
        || lower.contains("400 bad request")
        || lower.contains("http 422")
        || lower.contains("status 422")
        || lower.contains("unsupported")
        || lower.contains("not supported")
        || lower.trim() == "400"
}

fn probe_schema(
    send: &mut impl FnMut(&ProbeReq) -> Option<Result<String, String>>,
) -> Option<SchemaMode> {
    let schema = marker_schema();
    let mut req = ProbeReq {
        user: SCHEMA_PROMPT.into(),
        schema: Some(schema.clone()),
        schema_in_prompt: false,
        temperature: SCHEMA_TEMPERATURE,
        seed: None,
        max_tokens: SHORT_OUTPUT_TOKENS,
    };
    // Parse only generated text here. A malformed provider response is a
    // transport failure and arrives through the separate error path.
    let matches_schema = |reply: &str| {
        serde_json::from_str::<Value>(reply)
            .is_ok_and(|value| crate::schema::check(&schema, &value, "").is_ok())
    };
    let mut trial = || {
        req.schema_in_prompt = false;
        match send(&req)? {
            Ok(reply) => {
                if matches_schema(&reply) {
                    return Some(SchemaMode::Enforced);
                }
            }
            Err(msg) if is_unsupported_feature_error(&msg) => {
                // Provider rejected native response_format; fall back to prompt schema.
            }
            Err(_) => return None,
        }

        req.schema_in_prompt = true;
        match send(&req)? {
            Ok(reply) => {
                if matches_schema(&reply) {
                    Some(SchemaMode::Prompt)
                } else {
                    Some(SchemaMode::None)
                }
            }
            Err(msg) if is_unsupported_feature_error(&msg) => Some(SchemaMode::None),
            Err(_) => None,
        }
    };

    let first = trial()?;
    let mut consistent = true;
    for _ in 1..SCHEMA_TRIALS {
        consistent &= trial()? == first;
    }
    consistent.then_some(first)
}

fn probe_seed(
    send: &mut impl FnMut(&ProbeReq) -> Option<Result<String, String>>,
) -> Option<SeedMode> {
    let mut req = ProbeReq {
        user: SEED_PROMPT.into(),
        schema: None,
        schema_in_prompt: false,
        temperature: SEED_TEMPERATURE,
        seed: None,
        max_tokens: SHORT_OUTPUT_TOKENS,
    };
    let mut sample = |seed| {
        req.seed = Some(seed);
        send(&req)
    };
    let [seed, repeated_seed, different_seed] = SEEDS;
    let mut samples = Vec::with_capacity(3);
    for s in [seed, repeated_seed, different_seed] {
        match sample(s)? {
            Ok(reply) => samples.push(reply),
            Err(msg) if is_unsupported_feature_error(&msg) => return Some(SeedMode::Ignored),
            Err(_) => return None,
        }
    }
    let [first, repeated, different]: [String; 3] = samples.try_into().ok()?;

    if first != repeated {
        Some(SeedMode::Ignored)
    } else if first != different {
        Some(SeedMode::Honored)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VALID_SCHEMA_REPLY: &str = r#"{"zq_marker":"blue"}"#;

    fn declared(schema: SchemaMode, seed: SeedMode) -> AttunementLevel {
        AttunementLevel {
            schema: Some(schema),
            seed: Some(seed),
            context: None,
        }
    }

    fn enforcing_reply(req: &ProbeReq) -> Result<String, ProbeErr> {
        Ok(match req.seed {
            Some(7) => "The sea is blue.",
            Some(8) => "The sea is rough.",
            _ if req.schema.is_some() => VALID_SCHEMA_REPLY,
            _ => "OK",
        }
        .into())
    }

    fn capability<'a>(report: &'a AttuneReport, name: &str) -> &'a Capability {
        report
            .capabilities
            .iter()
            .find(|cap| cap.name == name)
            .unwrap()
    }

    #[test]
    fn enforcing_engine_matches() {
        let mut requests = Vec::new();
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            Some(1024),
            &mut |req| {
                requests.push(req.clone());
                enforcing_reply(req)
            },
        );
        assert_eq!(PROBE_SUITE_VERSION, 1);
        assert_eq!(report.exit_code(), 0);
        assert_eq!(report.capabilities.len(), 3);
        assert!(report
            .capabilities
            .iter()
            .all(|cap| cap.verdict == Verdict::Match));
        assert_eq!(
            capability(&report, "output_cap").declared.as_deref(),
            Some("1024")
        );
        assert_eq!(capability(&report, "output_cap").observed, "accepted");
        assert_eq!(requests.len(), 7);
        let cap = &requests[0];
        assert_eq!(cap.user, "Reply with the word OK.");
        assert_eq!(cap.max_tokens, 1024);
        assert_eq!(cap.temperature, 0.0);
        assert!(cap.schema.is_none());
        assert!(!cap.schema_in_prompt);
        assert_eq!(cap.seed, None);
        for req in &requests[1..4] {
            assert_eq!(req.user, "Name one colour.");
            assert_eq!(req.max_tokens, 64);
            assert_eq!(req.temperature, 0.0);
            assert_eq!(req.seed, None);
            assert!(!req.schema_in_prompt);
            assert_eq!(
                req.schema,
                Some(json!({
                    "type": "object",
                    "properties": {"zq_marker": {"type": "string"}},
                    "required": ["zq_marker"],
                    "additionalProperties": false
                }))
            );
        }
        for (req, seed) in requests[4..].iter().zip([7, 7, 8]) {
            assert_eq!(req.user, "Write one short sentence about the sea.");
            assert_eq!(req.max_tokens, 64);
            assert_eq!(req.temperature, 1.0);
            assert_eq!(req.seed, Some(seed));
            assert!(req.schema.is_none());
            assert!(!req.schema_in_prompt);
        }
    }

    #[test]
    fn loom_like_engine_ignores_schema() {
        let mut placements = Vec::new();
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.schema.is_some() {
                    placements.push(req.schema_in_prompt);
                    assert_eq!(req.user, "Name one colour.");
                    if !req.schema_in_prompt {
                        return Ok(r#"{"calculation":"blue"}"#.into());
                    }
                }
                enforcing_reply(req)
            },
        );
        assert_eq!(placements, [false, true, false, true, false, true]);
        let schema = capability(&report, "schema");
        assert_eq!(schema.observed, "prompt");
        assert_eq!(schema.verdict, Verdict::Mismatch);
        assert_eq!(report.exit_code(), 12);
    }

    #[test]
    fn exceeds_is_not_drift() {
        let report = probe(
            Some(&declared(SchemaMode::Prompt, SeedMode::Ignored)),
            None,
            &mut enforcing_reply,
        );
        assert_eq!(capability(&report, "schema").verdict, Verdict::Exceeds);
        assert_eq!(capability(&report, "seed").verdict, Verdict::Exceeds);
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn greedy_engine_seed_inconclusive() {
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.seed.is_some() {
                    return Ok("The sea is blue.".into());
                }
                enforcing_reply(req)
            },
        );
        let seed = capability(&report, "seed");
        assert_eq!(seed.observed, "inconclusive");
        assert_eq!(seed.verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), 13);
    }

    #[test]
    fn seed_ignored_detected() {
        let mut seed_calls = 0;
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.seed.is_some() {
                    seed_calls += 1;
                    return Ok(format!("Sentence {seed_calls}."));
                }
                enforcing_reply(req)
            },
        );
        assert_eq!(seed_calls, 3);
        assert_eq!(capability(&report, "seed").observed, "ignored");
        assert_eq!(capability(&report, "seed").verdict, Verdict::Mismatch);
        assert_eq!(report.exit_code(), 12);
    }

    #[test]
    fn flaky_schema_trials_inconclusive() {
        let mut decoder_calls = 0;
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.schema.is_some() && !req.schema_in_prompt {
                    decoder_calls += 1;
                    if decoder_calls == 2 {
                        return Ok(r#"{"zq_marker":"blue","extra":true}"#.into());
                    }
                }
                enforcing_reply(req)
            },
        );
        assert_eq!(decoder_calls, 3);
        assert_eq!(capability(&report, "schema").verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), 13);
    }

    #[test]
    fn one_probe_error_isolated() {
        for failure in ["HTTP 500", "non-JSON HTTP body", "timeout"] {
            let report = probe(
                Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
                None,
                &mut |req| {
                    if req.schema.is_some() {
                        return Err(ProbeErr::Failed(failure.into()));
                    }
                    enforcing_reply(req)
                },
            );
            assert_eq!(capability(&report, "schema").verdict, Verdict::Inconclusive);
            assert_eq!(capability(&report, "seed").verdict, Verdict::Match);
            assert_eq!(report.exit_code(), 13);
        }
    }

    #[test]
    fn unreachable_exit_8() {
        let mut calls = 0;
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |_| {
                calls += 1;
                Err(ProbeErr::Unreachable("connection refused".into()))
            },
        );
        assert_eq!(calls, 1);
        assert!(report.unreachable);
        assert!(!report.exhausted);
        assert_eq!(report.exit_code(), 8);
    }

    #[test]
    fn exhausted_mid_probe_exit_10() {
        let mut calls = 0;
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            Some(1024),
            &mut |_| {
                calls += 1;
                match calls {
                    1 => Err(ProbeErr::Failed("HTTP 400".into())),
                    2 => Ok(VALID_SCHEMA_REPLY.into()),
                    _ => Err(ProbeErr::Exhausted),
                }
            },
        );
        assert_eq!(calls, 3);
        assert!(report.exhausted);
        assert_eq!(capability(&report, "output_cap").verdict, Verdict::Mismatch);
        assert_eq!(capability(&report, "schema").verdict, Verdict::Inconclusive);
        assert_eq!(capability(&report, "seed").verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), 10);
    }

    #[test]
    fn cap_rejected_is_mismatch() {
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            Some(1024),
            &mut |req| {
                if req.max_tokens == 1024 {
                    return Err(ProbeErr::Failed("HTTP 400".into()));
                }
                if req.seed.is_some() {
                    return Ok("The sea is blue.".into());
                }
                enforcing_reply(req)
            },
        );
        let cap = capability(&report, "output_cap");
        assert_eq!(cap.observed, "rejected (HTTP 400)");
        assert_eq!(cap.verdict, Verdict::Mismatch);
        assert_eq!(capability(&report, "schema").verdict, Verdict::Match);
        assert_eq!(capability(&report, "seed").verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), 12);
    }

    #[test]
    fn suggestion_yaml_omits_inconclusive() {
        let report = probe(None, Some(1024), &mut |req| {
            if req.seed.is_some() {
                return Ok("The sea is blue.".into());
            }
            enforcing_reply(req)
        });
        assert_eq!(capability(&report, "schema").verdict, Verdict::Undeclared);
        assert_eq!(report.exit_code(), 0);
        assert_eq!(
            serde_yaml::from_str::<Value>(&report.suggestion).unwrap(),
            json!({"attunement": {"schema": "enforced"}})
        );
    }

    #[test]
    fn plain_text_schema_reply_can_show_no_schema_support() {
        let mut schema_calls = 0;
        let report = probe(
            Some(&declared(SchemaMode::None, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.schema.is_some() {
                    schema_calls += 1;
                    return Ok("Blue.".into());
                }
                enforcing_reply(req)
            },
        );
        assert_eq!(schema_calls, 6);
        let schema = capability(&report, "schema");
        assert_eq!(schema.observed, "none");
        assert_eq!(schema.verdict, Verdict::Match);
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn r20_0004_unreachable_mid_run_marks_unreachable_exit_8() {
        // Probe #1 (output_cap) succeeds, then provider drops connectivity on probe #2 (schema).
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            Some(1024),
            &mut |req| {
                if req.schema.is_some() {
                    return Err(ProbeErr::Unreachable("connection closed".into()));
                }
                enforcing_reply(req)
            },
        );
        assert!(report.unreachable);
        assert_eq!(capability(&report, "output_cap").verdict, Verdict::Match);
        assert_eq!(capability(&report, "schema").verdict, Verdict::Inconclusive);
        assert_eq!(capability(&report, "seed").verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), 8);

        // Even with undeclared capabilities (declared = None), mid-run outage must return exit 8 (not 0).
        let undeclared_report = probe(None, Some(1024), &mut |req| {
            if req.schema.is_some() {
                return Err(ProbeErr::Unreachable("connection refused".into()));
            }
            enforcing_reply(req)
        });
        assert!(undeclared_report.unreachable);
        assert_eq!(undeclared_report.exit_code(), 8);
    }

    #[test]
    fn r20_0004_http_400_unsupported_feature_falls_back_cleanly() {
        // Provider rejects native response_format with HTTP 400, supports schema_in_prompt,
        // and rejects seed with HTTP 400.
        let report = probe(
            Some(&declared(SchemaMode::Enforced, SeedMode::Honored)),
            None,
            &mut |req| {
                if req.schema.is_some() && !req.schema_in_prompt {
                    return Err(ProbeErr::Failed(
                        "HTTP 400: response_format json_schema unsupported".into(),
                    ));
                }
                if req.seed.is_some() {
                    return Err(ProbeErr::Failed("HTTP 400: unknown parameter seed".into()));
                }
                enforcing_reply(req)
            },
        );
        assert!(!report.unreachable);
        let schema = capability(&report, "schema");
        assert_eq!(schema.observed, "prompt");
        assert_eq!(schema.verdict, Verdict::Mismatch);
        let seed = capability(&report, "seed");
        assert_eq!(seed.observed, "ignored");
        assert_eq!(seed.verdict, Verdict::Mismatch);
        assert_eq!(report.exit_code(), 12);
    }
}
