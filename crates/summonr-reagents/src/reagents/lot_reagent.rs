//! The `lot` reagent: core-provided, recorded random draws bound to the run and
//! step inputs.
//!
//! `data.*` operations remain pure and deterministic. Random selection lives
//! here as a non-pure `read` (`determinism: "random draw, recorded"`) so every
//! draw is recorded in run evidence and cassettes and reproduces identically on
//! replay.
//!
//! ## Multi-source randomness (Mowbray & Gollmann)
//!
//! Following Mowbray & Gollmann ("Electing the Doge of Venice: analysis of a
//! 13th Century protocol", IEEE CSF 2007), the draw seed combines multiple
//! independent sources with SHA-256 so the outcome remains unpredictable if any
//! single source is unpredictable:
//! 1. `os_csprng`: 32 bytes from the OS CSPRNG (`getrandom`).
//! 2. `run_id`: SHA-256 of the run's summon ID.
//! 3. `step_inputs`: SHA-256 of the canonical JSON of the step's arguments
//!    (binding the draw to the candidate pool and constraints that already
//!    exist when the draw runs).
//!
//! Additional sources can implement [`EntropySource`] and be appended to the
//! source list without changing the draw algorithm or output shape.

use crate::reagent::{self, Authority, Fail, Reagent, ToolSpec};
use crate::ritual::{self, closed_obj, Env, Ty};
use crate::util::canonical_json;
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct Lot;

pub(crate) const TOOLS: &[ToolSpec] = &[ToolSpec::read(
    "lot",
    "draw",
    "Draw `count` items without replacement using multi-source CSPRNG randomness bound to the run and inputs, optionally enforcing `distinct_by`",
)
.with_determinism("random draw, recorded")];

const DOMAIN: &[u8] = b"summonr-lot-draw-v1";

/// Context available to an [`EntropySource`] when contributing to a draw seed.
pub struct DrawContext<'a> {
    pub run_id: &'a str,
    pub args: &'a Value,
}

/// One independent 32-byte contribution mixed into a draw's seed.
pub struct EntropyContribution {
    pub name: &'static str,
    pub bytes: [u8; 32],
}

/// Extension point for mixing additional independent entropy sources into
/// `lot.draw` (following Mowbray & Gollmann's multi-source fix).
pub trait EntropySource: Sync {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail>;
}

struct OsCsprngSource;
impl EntropySource for OsCsprngSource {
    fn contribute(&self, _: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Ok(EntropyContribution {
            name: "os_csprng",
            bytes,
        })
    }
}

struct RunIdSource;
impl EntropySource for RunIdSource {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut h = Sha256::new();
        h.update(b"run_id:");
        h.update(ctx.run_id.as_bytes());
        Ok(EntropyContribution {
            name: "run_id",
            bytes: h.finalize().into(),
        })
    }
}

struct StepInputsSource;
impl EntropySource for StepInputsSource {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut h = Sha256::new();
        h.update(b"step_inputs:");
        h.update(canonical_json(ctx.args).as_bytes());
        Ok(EntropyContribution {
            name: "step_inputs",
            bytes: h.finalize().into(),
        })
    }
}

static DEFAULT_SOURCES: &[&dyn EntropySource] = &[&OsCsprngSource, &RunIdSource, &StepInputsSource];

fn combine_sources(contributions: &[EntropyContribution]) -> ([u8; 32], Vec<&'static str>) {
    let mut h = Sha256::new();
    h.update(DOMAIN);
    let mut names = Vec::with_capacity(contributions.len());
    for c in contributions {
        h.update((c.name.len() as u64).to_be_bytes());
        h.update(c.name.as_bytes());
        h.update(c.bytes);
        names.push(c.name);
    }
    (h.finalize().into(), names)
}

use crate::util::hex as hex_encode;

/// Deterministic counter-mode SHA-256 stream derived from the 32-byte seed,
/// with rejection sampling for exact uniformity.
struct SeedStream {
    seed: [u8; 32],
    counter: u64,
    buf: [u8; 32],
    pos: usize,
}

impl SeedStream {
    fn new(seed: [u8; 32]) -> Self {
        Self {
            seed,
            counter: 0,
            buf: [0u8; 32],
            pos: 32,
        }
    }

    fn next_u64(&mut self) -> u64 {
        if self.pos + 8 > 32 {
            let mut h = Sha256::new();
            h.update(self.seed);
            h.update(self.counter.to_be_bytes());
            self.buf = h.finalize().into();
            self.counter = self.counter.wrapping_add(1);
            self.pos = 0;
        }
        let chunk: [u8; 8] = self.buf[self.pos..self.pos + 8].try_into().unwrap();
        self.pos += 8;
        u64::from_be_bytes(chunk)
    }

    /// Uniform integer in `0..bound` without modulo bias.
    fn gen_range(&mut self, bound: usize) -> usize {
        debug_assert!(bound > 0);
        let b = bound as u64;
        let zone = u64::MAX - (u64::MAX % b);
        loop {
            let v = self.next_u64();
            if v < zone {
                return (v % b) as usize;
            }
        }
    }
}

pub(crate) use crate::ritual::validate_distinct_by;

struct ItemEnv(Value);
impl Env for ItemEnv {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        ritual::descend(self.0.clone(), path, path)
    }
}

#[cfg(test)]
pub(crate) fn draw_with_sources(
    args: &Value,
    run_id: &str,
    sources: &[&dyn EntropySource],
) -> Result<Value, Fail> {
    draw_with_limit(args, run_id, sources, crate::stdlib::DEFAULT_DATA_BYTES)
}

/// Draw with `limit` (the owner's `limits.data_bytes`) bounding each
/// `distinct_by` key and the total bytes of distinct keys kept for the pool.
pub(crate) fn draw_with_limit(
    args: &Value,
    run_id: &str,
    sources: &[&dyn EntropySource],
    limit: usize,
) -> Result<Value, Fail> {
    let from = args["from"]
        .as_array()
        .ok_or_else(|| Fail::Invalid("lot.draw requires `from` to be a non-empty array".into()))?;
    let count = args["count"]
        .as_u64()
        .ok_or_else(|| Fail::Invalid("lot.draw requires `count` to be a positive integer".into()))?
        as usize;
    if count == 0 {
        return Err(Fail::Invalid("lot.draw `count` must be at least 1".into()));
    }
    if count > from.len() {
        return Err(Fail::Invalid(format!(
            "lot.draw cannot draw {count} item(s) from a pool of {}",
            from.len()
        )));
    }

    let distinct_expr = match args.get("distinct_by") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some((
            s.as_str(),
            validate_distinct_by(s).map_err(Fail::Invalid)?,
        )),
        Some(_) => {
            return Err(Fail::Invalid(
                "lot.draw `distinct_by` must be an expression string".into(),
            ))
        }
    };

    let ctx = DrawContext { run_id, args };
    let mut contributions = Vec::with_capacity(sources.len());
    for src in sources {
        contributions.push(src.contribute(&ctx)?);
    }
    let (seed, source_names) = combine_sources(&contributions);
    let mut stream = SeedStream::new(seed);

    let drawn: Vec<Value> = match distinct_expr {
        None => {
            let mut idxs: Vec<usize> = (0..from.len()).collect();
            for i in 0..count {
                let j = i + stream.gen_range(idxs.len() - i);
                idxs.swap(i, j);
            }
            idxs.into_iter().take(count).map(|i| from[i].clone()).collect()
        }
        Some((expr_src, expr)) => {
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            let mut key_bytes = 0usize;
            for (idx, item) in from.iter().enumerate() {
                let env = ItemEnv(json!({"item": item, "index": idx}));
                let key_val = ritual::eval_with_limit(&expr, &env, limit).map_err(|e| {
                    Fail::Invalid(format!(
                        "lot.draw `distinct_by` failed on item {idx}: {e}"
                    ))
                })?;
                let key = canonical_json(&key_val);
                if !groups.contains_key(&key) {
                    key_bytes = key_bytes.saturating_add(key.len());
                    if key_bytes > limit {
                        return Err(Fail::Invalid(crate::stdlib::data_limit_error(
                            &format!("the distinct keys of lot.draw `distinct_by` (`{expr_src}`)"),
                            key_bytes,
                            limit,
                        )));
                    }
                }
                groups.entry(key).or_default().push(idx);
            }
            if groups.len() < count {
                return Err(Fail::Invalid(format!(
                    "lot.draw cannot draw {count} item(s) distinct by `{expr_src}`: only {} distinct group(s) exist in pool of {}",
                    groups.len(),
                    from.len()
                )));
            }
            let mut group_lists: Vec<Vec<usize>> = groups.into_values().collect();
            for i in 0..count {
                let j = i + stream.gen_range(group_lists.len() - i);
                group_lists.swap(i, j);
            }
            let mut picked = Vec::with_capacity(count);
            for members in group_lists.into_iter().take(count) {
                let pick = members[stream.gen_range(members.len())];
                picked.push(from[pick].clone());
            }
            picked
        }
    };

    Ok(json!({
        "drawn": drawn,
        "seed": hex_encode(&seed),
        "sources": source_names,
    }))
}

impl Reagent for Lot {
    fn name(&self) -> &'static str {
        "lot"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        (tool == "draw").then(|| {
            let drawn_ty = match arg_types.get("from") {
                Some(Ty::List(elem)) => Ty::List(elem.clone()),
                _ => Ty::List(Box::new(Ty::Any)),
            };
            closed_obj([
                ("drawn", drawn_ty),
                ("seed", Ty::Str),
                ("sources", Ty::List(Box::new(Ty::Str))),
            ])
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        (name == "draw").then(|| {
            reagent::object_schema(
                &[
                    ("from", json!({"type": "array", "minItems": 1, "maxItems": 10000})),
                    ("count", json!({"type": "integer", "minimum": 1, "maximum": 10000})),
                    ("distinct_by", json!({"type": "string", "minLength": 1, "maxLength": 4096})),
                ],
                &["from", "count"],
            )
        })
    }
    fn authorize(
        &self,
        _: Option<&str>,
        name: &str,
        _: &Value,
        _: &Authority,
    ) -> Result<(), Fail> {
        // `lot.draw` reads nothing outside the run, so it needs no grant.
        if name == "draw" {
            Ok(())
        } else {
            Err(Fail::Failed(format!("reagent `lot` has no tool `{name}`")))
        }
    }
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        match name {
            "draw" => {
                let limit = auth
                    .config
                    .map_or(crate::stdlib::DEFAULT_DATA_BYTES, crate::util::Config::data_bytes);
                draw_with_limit(args, auth.summon_id.unwrap_or("direct"), DEFAULT_SOURCES, limit)
            }
            other => Err(Fail::Failed(format!("reagent `lot` has no tool `{other}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn distinct_by_keys_are_capped_by_the_owner_data_limit() {
        let big = "k".repeat(30_000);
        let from: Vec<Value> = (0..10).map(|i| json!({"s": format!("{i}{big}")})).collect();
        let args = json!({"from": from, "count": 2, "distinct_by": "[item.s, item.s]"});
        // Each key is about 60 KB; ten distinct keys exceed a 64 KiB limit in total.
        let err = draw_with_limit(&args, "sm-1", DEFAULT_SOURCES, 65_536).unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains("distinct keys of lot.draw `distinct_by`") && msg.contains("limits.data_bytes"), "{msg}");
        // The owner's larger limit is the one applied.
        draw_with_limit(&args, "sm-1", DEFAULT_SOURCES, 1 << 20).unwrap();
        // A single key past the limit is refused while it is built.
        let wide = json!({"from": from, "count": 2, "distinct_by": "[item.s, item.s, item.s]"});
        let msg = format!("{:?}", draw_with_limit(&wide, "sm-1", DEFAULT_SOURCES, 65_536).unwrap_err());
        assert!(msg.contains("list built with `[...]`"), "{msg}");
    }

    fn pool() -> Value {
        json!([
            {"model": "mock/qwen-a", "family": "qwen"},
            {"model": "mock/qwen-b", "family": "qwen"},
            {"model": "mock/gemma-a", "family": "gemma"},
            {"model": "mock/llama-a", "family": "llama"},
            {"model": "mock/mistral-a", "family": "mistral"},
            {"model": "mock/phi-a", "family": "phi"},
        ])
    }

    #[test]
    fn draw_returns_shape_enforces_distinct_by_and_fails_when_impossible() {
        let args = json!({
            "from": pool(),
            "count": 5,
            "distinct_by": "item.family"
        });
        let out = draw_with_sources(&args, "sm-1", DEFAULT_SOURCES).unwrap();
        let drawn = out["drawn"].as_array().unwrap();
        assert_eq!(drawn.len(), 5);
        assert_eq!(out["seed"].as_str().unwrap().len(), 64);
        assert_eq!(out["sources"], json!(["os_csprng", "run_id", "step_inputs"]));

        // No two drawn judges share a family.
        let families: HashSet<&str> = drawn
            .iter()
            .map(|j| j["family"].as_str().unwrap())
            .collect();
        assert_eq!(families.len(), 5, "families must all be distinct: {drawn:?}");

        // Impossible constraint: only 5 distinct families exist, cannot draw 6.
        let impossible = json!({
            "from": pool(),
            "count": 6,
            "distinct_by": "item.family"
        });
        let err = draw_with_sources(&impossible, "sm-1", DEFAULT_SOURCES).unwrap_err();
        assert!(
            err.message().contains("only 5 distinct group(s)"),
            "{}",
            err.message()
        );

        // Drawing more than pool length fails clearly.
        let too_many = json!({"from": ["a", "b"], "count": 3});
        let err2 = draw_with_sources(&too_many, "sm-1", DEFAULT_SOURCES).unwrap_err();
        assert!(err2.message().contains("pool of 2"), "{}", err2.message());
    }

    #[test]
    fn two_live_draws_have_distinct_seeds() {
        let args = json!({"from": pool(), "count": 4, "distinct_by": "item.family"});
        let a = draw_with_sources(&args, "sm-a", DEFAULT_SOURCES).unwrap();
        let b = draw_with_sources(&args, "sm-a", DEFAULT_SOURCES).unwrap();
        assert_ne!(a["seed"], b["seed"], "OS CSPRNG must produce distinct seeds");
    }

    #[test]
    fn extra_entropy_source_changes_seed() {
        struct FixedSource;
        impl EntropySource for FixedSource {
            fn contribute(&self, _: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
                Ok(EntropyContribution {
                    name: "fixed_test",
                    bytes: [7u8; 32],
                })
            }
        }
        let args = json!({"from": ["a", "b", "c"], "count": 2});
        let base_sources: &[&dyn EntropySource] = &[&RunIdSource, &StepInputsSource];
        let ext_sources: &[&dyn EntropySource] = &[&RunIdSource, &StepInputsSource, &FixedSource];
        let r1 = draw_with_sources(&args, "sm-x", base_sources).unwrap();
        let r2 = draw_with_sources(&args, "sm-x", ext_sources).unwrap();
        assert_ne!(r1["seed"], r2["seed"]);
        assert_eq!(r2["sources"], json!(["run_id", "step_inputs", "fixed_test"]));
    }
}
