use crate::color::{edge_hex, keycap_patina_colors, PaletteHue};
use crate::nucleus::{Drawing, Font, Ink};
use crate::space::{project, Camera, LOOK_Y, PLAIN_Y};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeadKind {
    Root,
    Code,
    Model,
    Branch,
    Bundle,
    Child,
    Knot,
    Tip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightMode {
    Time,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldMode {
    /// Open catenary for small runs (<= 14 beads), 3D protein-folded coils for large runs.
    Auto,
    /// Always use 3D protein-folded helical domains.
    Folded,
    /// Always unfold onto a single open catenary cord.
    Extended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrandTarget {
    Bead(usize),
    Outpost(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bead {
    pub id: usize,
    pub seq: u64,
    pub kind: BeadKind,
    pub step: String,
    pub label: String,
    pub detail: String,
    pub duration_ms: u64,
    pub tokens: u64,
    pub failed: bool,
    pub retried: u32,
    pub outlier: bool,
    pub simulated: bool,
    pub waiting: bool,
    pub bundle_count: Option<u32>,
    pub branch_not_taken: Option<String>,
    pub side_strand_of: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outpost {
    pub id: usize,
    pub target: String,
    pub kind: String,
    pub other_runs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tether {
    pub bead_id: usize,
    pub outpost_id: usize,
    pub operation: String,
    pub simulated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strand {
    pub run_id: String,
    pub ritual: String,
    pub version: Option<u32>,
    pub familiar: Option<String>,
    pub outcome: String,
    pub live: bool,
    pub receipt_verified: Option<bool>,
    pub epitaph_hash: Option<String>,
    pub total_tokens: u64,
    pub total_duration_ms: u64,
    pub beads: Vec<Bead>,
    pub outposts: Vec<Outpost>,
    pub tethers: Vec<Tether>,
    pub notice: Option<String>,
    pub demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunListEntry {
    pub id: String,
    pub ritual: String,
    pub outcome: String,
    pub familiar: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StrandItem {
    pub target: Option<StrandTarget>,
    pub depth: f32,
    pub alpha: f32,
    pub centre: [f32; 2],
    pub hit_radius: f32,
    pub drawings: Vec<Drawing>,
}

#[derive(Debug, Clone, Default)]
pub struct StrandScene {
    pub items: Vec<StrandItem>,
}

#[derive(Debug, Clone, Copy)]
pub struct StrandFrame {
    pub w: f32,
    pub h: f32,
    pub t: f32,
    pub reduced_motion: bool,
    pub weight: WeightMode,
    pub fold: FoldMode,
    /// When `Some(bead_id)`, unfolds a local ±4-bead domain around that bead into an open front arc.
    pub focus_domain: Option<usize>,
    /// `None` when no scan is active, or `Some(0.0..=1.0)` during a `Q` scan pulse.
    pub scan: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandDiff {
    pub baseline_id: String,
    pub baseline_outcome: String,
    pub version_diff: Option<String>,
    pub token_delta: i64,
    pub duration_delta_ms: i64,
    pub bead_delta: i64,
    pub first_divergence: Option<(usize, usize, String)>,
}

fn saturating_u64_diff(a: u64, b: u64) -> i64 {
    let diff = i128::from(a) - i128::from(b);
    diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

pub fn diff_strands(primary: &Strand, baseline: &Strand) -> StrandDiff {
    let version_diff = match (primary.version, baseline.version) {
        (Some(a), Some(b)) if a != b => Some(format!("v{a} vs baseline v{b}")),
        _ => None,
    };
    let token_delta = saturating_u64_diff(primary.total_tokens, baseline.total_tokens);
    let duration_delta_ms =
        saturating_u64_diff(primary.total_duration_ms, baseline.total_duration_ms);
    let bead_delta = saturating_u64_diff(primary.beads.len() as u64, baseline.beads.len() as u64);

    let mut first_divergence = None;
    let n = primary.beads.len().min(baseline.beads.len());
    for i in 0..n {
        let a = &primary.beads[i];
        let b = &baseline.beads[i];
        if a.step != b.step {
            first_divergence = Some((i, i, format!("step `{}` vs `{}`", a.step, b.step)));
            break;
        }
        if a.failed != b.failed {
            first_divergence = Some((
                i,
                i,
                format!(
                    "`{}` {}",
                    a.step,
                    if a.failed { "failed" } else { "recovered" }
                ),
            ));
            break;
        }
        if a.waiting != b.waiting {
            first_divergence = Some((i, i, format!("`{}` held at knot", a.step)));
            break;
        }
        if a.kind != b.kind {
            first_divergence = Some((i, i, format!("`{}` kind changed", a.step)));
            break;
        }
    }
    if first_divergence.is_none() && primary.beads.len() != baseline.beads.len() {
        let idx_a = n.min(primary.beads.len().saturating_sub(1));
        let idx_b = n.min(baseline.beads.len().saturating_sub(1));
        first_divergence = Some((
            idx_a,
            idx_b,
            format!("length {} vs {}", primary.beads.len(), baseline.beads.len()),
        ));
    }

    StrandDiff {
        baseline_id: baseline.run_id.clone(),
        baseline_outcome: baseline.outcome.clone(),
        version_diff,
        token_delta,
        duration_delta_ms,
        bead_delta,
        first_divergence,
    }
}

/// Known-good returned baseline paired with `demo_strand()` for Compare (`C`).
pub fn demo_baseline_strand() -> Strand {
    let mut s = demo_strand();
    s.run_id = "s-demo-6b02".into();
    s.version = Some(1);
    s.outcome = "returned".into();
    s.live = false;
    s.total_tokens = 9_820;
    s.total_duration_ms = 7_410;
    if let Some(knot) = s.beads.get_mut(7) {
        knot.waiting = false;
        knot.label = "knot · file.write_text (permitted)".into();
    }
    if let Some(fail) = s.beads.get_mut(8) {
        fail.failed = false;
        fail.simulated = false;
        fail.label = "http.post · 200 OK".into();
        fail.detail = "op: http.post https://hooks.example.test/intake\nstatus: 200 OK".into();
    }
    if let Some(tip) = s.beads.get_mut(9) {
        tip.waiting = false;
        tip.label = "tip · returned".into();
    }
    s
}

impl Strand {
    pub fn is_flagged(bead: &Bead) -> bool {
        bead.failed || bead.retried > 0 || bead.outlier || bead.waiting
    }

    pub fn next_failure_or_tip(&self, from: Option<usize>) -> Option<usize> {
        let start = from.map(|i| i + 1).unwrap_or(0);
        if let Some(b) = self
            .beads
            .iter()
            .skip(start)
            .find(|b| b.failed)
            .or_else(|| self.beads.iter().find(|b| b.failed))
        {
            return Some(b.id);
        }
        self.beads.last().map(|b| b.id)
    }

    pub fn next_knot(&self, from: Option<usize>) -> Option<usize> {
        let start = from.map(|i| i + 1).unwrap_or(0);
        self.beads
            .iter()
            .skip(start)
            .find(|b| b.kind == BeadKind::Knot)
            .or_else(|| self.beads.iter().find(|b| b.kind == BeadKind::Knot))
            .map(|b| b.id)
    }

    pub fn next_effect_bead(&self, from: Option<usize>) -> Option<usize> {
        if self.tethers.is_empty() {
            return None;
        }
        let mut ids: Vec<usize> = self.tethers.iter().map(|t| t.bead_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let start = from.map(|i| i + 1).unwrap_or(0);
        ids.iter()
            .copied()
            .find(|&id| id >= start)
            .or_else(|| ids.first().copied())
    }
}

fn envelope_error(v: &Value) -> Option<String> {
    if v["ok"].as_bool() == Some(true) {
        return None;
    }
    let msg = v["error"]["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown error");
    Some(msg.to_string())
}

fn infer_outpost_target(data: &Value) -> Option<(String, String)> {
    let args = data.get("arguments").or_else(|| data.get("args")).unwrap_or(data);
    if let Some(path) = args["path"].as_str() {
        let root = args["root"].as_str().unwrap_or("");
        let target = if root.is_empty() {
            path.to_string()
        } else {
            format!("{root}/{path}")
        };
        return Some(("file".into(), target));
    }
    if let Some(to) = args["to"].as_str() {
        return Some(("mail".into(), format!("mail → {to}")));
    }
    if let Some(url) = args["url"].as_str() {
        return Some(("http".into(), url.to_string()));
    }
    if let Some(repo) = args["repo"].as_str() {
        return Some(("gh".into(), repo.to_string()));
    }
    if let Some(target) = data["target"].as_str() {
        return Some(("effect".into(), target.to_string()));
    }
    None
}

pub fn build_strand(record_env: &Value, logs_env: &Value) -> Strand {
    if let Some(err) = envelope_error(record_env) {
        return Strand {
            run_id: String::new(),
            ritual: "unknown".into(),
            version: None,
            familiar: None,
            outcome: "unavailable".into(),
            live: false,
            receipt_verified: None,
            epitaph_hash: None,
            total_tokens: 0,
            total_duration_ms: 0,
            beads: Vec::new(),
            outposts: Vec::new(),
            tethers: Vec::new(),
            notice: Some(err),
            demo: false,
        };
    }

    let rec = &record_env["data"];
    let run_id = rec["id"]
        .as_str()
        .or_else(|| rec["summon"]["id"].as_str())
        .unwrap_or("unknown")
        .to_string();
    let ritual = rec["ritual"]
        .as_str()
        .or_else(|| rec["summon"]["ritual"].as_str())
        .unwrap_or("unknown")
        .to_string();
    let version = rec["version"]
        .as_u64()
        .or_else(|| rec["summon"]["version"].as_u64())
        .map(|v| v as u32);
    let familiar = rec["familiar"]
        .as_str()
        .or_else(|| rec["summon"]["familiar"].as_str())
        .map(|s| s.strip_prefix("familiar:").unwrap_or(s).to_string())
        .filter(|s| !s.is_empty());
    let status = rec["status"]
        .as_str()
        .or_else(|| rec["summon"]["status"].as_str())
        .unwrap_or("ended");
    let outcome = rec["outcome"]
        .as_str()
        .or_else(|| rec["summon"]["outcome"].as_str())
        .unwrap_or(status)
        .to_string();
    let live = status == "running" || status == "held";
    let epitaph_hash = rec["epitaph"]["hash"]
        .as_str()
        .or_else(|| rec["hash"].as_str())
        .map(String::from);
    // Never fabricate `Some(true)` from the mere presence of an epitaph hash;
    // only report verified when explicit cryptographic verification succeeded.
    let receipt_verified = rec["verified"].as_bool();

    let events: Vec<&Value> = logs_env["data"]["events"]
        .as_array()
        .or_else(|| logs_env["data"].as_array())
        .or_else(|| rec["events"].as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let mut beads: Vec<Bead> = Vec::new();
    let mut outposts: Vec<Outpost> = Vec::new();
    let mut outpost_index: HashMap<String, usize> = HashMap::new();
    let mut tethers: Vec<Tether> = Vec::new();
    let mut prev_ts: Option<i64> = None;
    let mut total_tokens: u64 = 0;
    let mut total_duration_ms: u64 = 0;

    for ev in events {
        let seq = ev["seq"].as_u64().unwrap_or(beads.len() as u64 + 1);
        let ts = ev["ts"].as_i64().unwrap_or(0);
        let kind_str = ev["kind"].as_str().unwrap_or("step");
        if kind_str == "op.intent" {
            continue;
        }
        let text = ev["text"].as_str().unwrap_or("").to_string();
        let data = &ev["data"];
        let dt = prev_ts
            .map(|p| ts.saturating_sub(p).max(0) as u64)
            .unwrap_or(0);
        if ts > 0 {
            prev_ts = Some(ts);
        }
        let duration_ms = data["duration_ms"].as_u64().unwrap_or(dt);
        let tokens = data["tokens"]
            .as_u64()
            .or_else(|| {
                let p = data["prompt_tokens"].as_u64().unwrap_or(0);
                let c = data["completion_tokens"].as_u64().unwrap_or(0);
                let sum = p.saturating_add(c);
                (sum > 0).then_some(sum)
            })
            .unwrap_or(0);
        total_tokens = total_tokens.saturating_add(tokens);
        total_duration_ms = total_duration_ms.saturating_add(duration_ms);

        let step = data["step"]
            .as_str()
            .or_else(|| data["operation"].as_str())
            .unwrap_or(kind_str)
            .to_string();
        let failed = kind_str.contains("fail")
            || kind_str.contains("error")
            || data["error"].is_string()
            || data["ok"].as_bool() == Some(false);
        let simulated = data["simulated"].as_bool().unwrap_or(false);

        let bead_kind = match kind_str {
            "summon.start" => BeadKind::Root,
            "summon.end" => BeadKind::Tip,
            "model" | "model.attempt" => BeadKind::Model,
            "branch.then" | "branch.else" => BeadKind::Branch,
            k if k.starts_with("petition") => BeadKind::Knot,
            k if k.starts_with("child") || k.starts_with("summon.child") => BeadKind::Child,
            _ => BeadKind::Code,
        };

        // Merge consecutive model.attempt / model events on the same step into one bead.
        if matches!(kind_str, "model.attempt" | "model") {
            if let Some(last) = beads.last_mut() {
                if last.kind == BeadKind::Model && last.step == step {
                    if kind_str == "model.attempt" {
                        last.retried += 1;
                    }
                    last.duration_ms = last.duration_ms.saturating_add(duration_ms);
                    last.tokens = last.tokens.saturating_add(tokens);
                    last.failed = failed;
                    if !data.is_null() {
                        last.detail =
                            serde_json::to_string_pretty(data).unwrap_or_else(|_| text.clone());
                    }
                    continue;
                }
            }
        }

        // Only side-effecting ops (writes, sends, commits, holds) anchor outposts on the strand.
        let is_write_effect = matches!(
            data["effect"].as_str(),
            Some("write" | "mutate" | "send" | "commit" | "hold")
        ) || kind_str.starts_with("petition");
        let outpost_info = if is_write_effect {
            infer_outpost_target(data)
        } else {
            None
        };

        // Collapse consecutive routine pure code/read ops into a single Bundle bead.
        if bead_kind == BeadKind::Code && !failed && outpost_info.is_none() {
            if let Some(last) = beads.last_mut() {
                if matches!(last.kind, BeadKind::Code | BeadKind::Bundle)
                    && !last.failed
                    && !tethers.iter().any(|t| t.bead_id == last.id)
                {
                    let n = last.bundle_count.unwrap_or(1) + 1;
                    last.kind = BeadKind::Bundle;
                    last.bundle_count = Some(n);
                    last.duration_ms = last.duration_ms.saturating_add(duration_ms);
                    last.tokens = last.tokens.saturating_add(tokens);
                    last.label = format!("code ops ×{n}");
                    if last.detail.len() < 1200 {
                        last.detail.push_str(&format!("\n• #{seq} {step}"));
                    }
                    continue;
                }
            }
        }

        let id = beads.len();
        let label = match bead_kind {
            BeadKind::Root => format!("{ritual} · start"),
            BeadKind::Tip => format!("tip · {outcome}"),
            BeadKind::Branch => format!("{step} ({kind_str})"),
            _ => {
                if text.is_empty() {
                    step.clone()
                } else {
                    format!("{step}: {text}")
                }
            }
        };
        let detail = if !data.is_null() {
            serde_json::to_string_pretty(data).unwrap_or_else(|_| text.clone())
        } else {
            text.clone()
        };
        let branch_not_taken = match kind_str {
            "branch.then" => Some("else".into()),
            "branch.else" => Some("then".into()),
            _ => None,
        };
        let waiting = bead_kind == BeadKind::Knot
            && data["status"].as_str().unwrap_or("pending") == "pending";

        if let Some((okind, target)) = outpost_info {
            let oid = *outpost_index.entry(target.clone()).or_insert_with(|| {
                let idx = outposts.len();
                outposts.push(Outpost {
                    id: idx,
                    target: target.clone(),
                    kind: okind,
                    other_runs: Vec::new(),
                });
                idx
            });
            tethers.push(Tether {
                bead_id: id,
                outpost_id: oid,
                operation: data["operation"]
                    .as_str()
                    .unwrap_or(kind_str)
                    .to_string(),
                simulated,
            });
        }

        beads.push(Bead {
            id,
            seq,
            kind: bead_kind,
            step,
            label,
            detail,
            duration_ms,
            tokens,
            failed,
            retried: 0,
            outlier: false,
            simulated,
            waiting,
            bundle_count: None,
            branch_not_taken,
            side_strand_of: None,
        });
    }

    if beads.is_empty() {
        beads.push(Bead {
            id: 0,
            seq: 1,
            kind: BeadKind::Root,
            step: "summon.start".into(),
            label: format!("{ritual} · {run_id}"),
            detail: "No detailed event log returned for this run.".into(),
            duration_ms: 0,
            tokens: 0,
            failed: outcome == "failed",
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: status == "held",
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        });
    }

    Strand {
        run_id,
        ritual,
        version,
        familiar,
        outcome,
        live,
        receipt_verified,
        epitaph_hash,
        total_tokens,
        total_duration_ms,
        beads,
        outposts,
        tethers,
        notice: None,
        demo: false,
    }
}

pub fn demo_strand() -> Strand {
    let beads = vec![
        Bead {
            id: 0,
            seq: 1,
            kind: BeadKind::Root,
            step: "summon.start".into(),
            label: "sort-invoices v2 · familiar:scribe".into(),
            detail: "Started by familiar:scribe · ritual hash sha256:7d11e8c4\nInput: batch 2026-q4 (18 items)".into(),
            duration_ms: 12,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 1,
            seq: 2,
            kind: BeadKind::Code,
            step: "read_inbox".into(),
            label: "file.list · inbox/".into(),
            detail: "op: file.list\nroot: inbox\nreturned: 18 invoice documents (42.8 KB)".into(),
            duration_ms: 34,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 2,
            seq: 3,
            kind: BeadKind::Model,
            step: "classify_vendor".into(),
            label: "model · classify_vendor (1 retry)".into(),
            detail: "model: qwen3-32b\nattempt 1: schema drift (missing `category`)\nattempt 2: returned { category: \"infrastructure\", confidence: 0.94 }".into(),
            duration_ms: 1420,
            tokens: 1840,
            failed: false,
            retried: 1,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 3,
            seq: 4,
            kind: BeadKind::Branch,
            step: "amount_gate".into(),
            label: "branch.then · amount > 1000".into(),
            detail: "condition: item.total_cents > 100000 -> true\nbranch taken: then (require tax-id verification)".into(),
            duration_ms: 4,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: Some("else (auto-file)".into()),
            side_strand_of: None,
        },
        Bead {
            id: 4,
            seq: 5,
            kind: BeadKind::Bundle,
            step: "extract_lines".into(),
            label: "each: extract_lines ×18".into(),
            detail: "Bundled 18 loop iterations · 17 routine, 1 outlier popped\ntotal: 6.4s · 9,210 tokens".into(),
            duration_ms: 6400,
            tokens: 9210,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: Some(18),
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 5,
            seq: 6,
            kind: BeadKind::Model,
            step: "extract_lines[11]".into(),
            label: "outlier · item #11 (1.8s · 1,410 tok)".into(),
            detail: "Popped outlier from bundle `extract_lines`: scanned multi-page PDF table.\nModel output tainted downstream write target.".into(),
            duration_ms: 1840,
            tokens: 1410,
            failed: false,
            retried: 0,
            outlier: true,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: Some(4),
        },
        Bead {
            id: 6,
            seq: 7,
            kind: BeadKind::Child,
            step: "verify_tax_id".into(),
            label: "child · verify-tax-id".into(),
            detail: "Child ritual `verify-tax-id` (s-demo-7a1f-c1)\nReturned: { valid: true, registry: \"US-EIN\" }".into(),
            duration_ms: 310,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: Some(4),
        },
        Bead {
            id: 7,
            seq: 8,
            kind: BeadKind::Knot,
            step: "file_invoice".into(),
            label: "knot · file.write_text (waiting 14m · hold: model)".into(),
            detail: "Petition p-demo-01 · held_by: [floor, model_taint]\nTarget: ledger/2026-q4/acme-4091.json\nWaiting on owner decision in Petitions.".into(),
            duration_ms: 840_000,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: true,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 8,
            seq: 9,
            kind: BeadKind::Code,
            step: "notify_webhook".into(),
            label: "fray · http.post refused (no grant)".into(),
            detail: "op: http.post https://hooks.example.test/intake\nerror: authority_denied — no standing grant for host hooks.example.test".into(),
            duration_ms: 18,
            tokens: 0,
            failed: true,
            retried: 0,
            outlier: false,
            simulated: true,
            waiting: false,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
        Bead {
            id: 9,
            seq: 10,
            kind: BeadKind::Tip,
            step: "summon.end".into(),
            label: "tip · held (1 knot, 1 fray)".into(),
            detail: "Run is held waiting on petition p-demo-01.\nEpitaph chain sealed up to seq 9.".into(),
            duration_ms: 0,
            tokens: 0,
            failed: false,
            retried: 0,
            outlier: false,
            simulated: false,
            waiting: true,
            bundle_count: None,
            branch_not_taken: None,
            side_strand_of: None,
        },
    ];

    let outposts = vec![
        Outpost {
            id: 0,
            target: "inbox/".into(),
            kind: "file".into(),
            other_runs: vec!["s-demo-6b02".into()],
        },
        Outpost {
            id: 1,
            target: "ledger/2026-q4/acme-4091.json".into(),
            kind: "file".into(),
            other_runs: vec!["s-demo-6b02".into(), "s-demo-5a90".into()],
        },
        Outpost {
            id: 2,
            target: "https://hooks.example.test/intake".into(),
            kind: "http".into(),
            other_runs: Vec::new(),
        },
    ];

    let tethers = vec![
        Tether {
            bead_id: 1,
            outpost_id: 0,
            operation: "file.list".into(),
            simulated: false,
        },
        Tether {
            bead_id: 7,
            outpost_id: 1,
            operation: "file.write_text".into(),
            simulated: false,
        },
        Tether {
            bead_id: 8,
            outpost_id: 2,
            operation: "http.post".into(),
            simulated: true,
        },
    ];

    Strand {
        run_id: "s-demo-7a1f".into(),
        ritual: "sort-invoices".into(),
        version: Some(2),
        familiar: Some("scribe".into()),
        outcome: "held".into(),
        live: true,
        receipt_verified: Some(true),
        epitaph_hash: Some("sha256:9f3c2a8b14e0d712".into()),
        total_tokens: 12_460,
        total_duration_ms: 10_038,
        beads,
        outposts,
        tethers,
        notice: None,
        demo: true,
    }
}

fn bead_ink(bead: &Bead) -> Ink {
    if bead.failed {
        return Ink::Rubric;
    }
    match bead.kind {
        BeadKind::Root => Ink::Ink,
        BeadKind::Code => Ink::Dim,
        BeadKind::Model => Ink::Violet,
        BeadKind::Branch => Ink::ApricotBright,
        BeadKind::Bundle => Ink::Violet,
        BeadKind::Child => Ink::Ink2,
        BeadKind::Knot => Ink::Apricot,
        BeadKind::Tip => {
            if bead.waiting {
                Ink::Apricot
            } else {
                Ink::Ink
            }
        }
    }
}

fn bead_glyph(bead: &Bead) -> &'static str {
    if bead.failed {
        return "✕";
    }
    match bead.kind {
        BeadKind::Root => "●",
        BeadKind::Code => "○",
        BeadKind::Model => "◆",
        BeadKind::Branch => "⑂",
        BeadKind::Bundle => "◉",
        BeadKind::Child => "◈",
        BeadKind::Knot => {
            if bead.waiting {
                "◇"
            } else {
                "◆"
            }
        }
        BeadKind::Tip => "∎",
    }
}

fn cord_width(bead: &Bead, max_val: u64, weight: WeightMode) -> f32 {
    let val = match weight {
        WeightMode::Time => bead.duration_ms,
        WeightMode::Tokens => bead.tokens,
    };
    if max_val == 0 {
        return 1.6;
    }
    let frac = (val as f32 / max_val as f32).clamp(0.0, 1.0);
    1.2 + frac * 3.8
}

/// Pure 3D catenary / protein-folded layout for the Strand of Fate.
pub fn layout_strand(strand: &Strand, camera: &Camera, frame: &StrandFrame) -> StrandScene {
    layout_strand_shifted(strand, camera, frame, [0.0, 0.0, 0.0], 1.0, true, true)
}

/// Side-by-side 3D comparison of a primary strand against a known-good baseline,
/// with a luminous bridge marking the exact bead where they first diverge.
pub fn layout_strand_compare(
    primary: &Strand,
    baseline: &Strand,
    diff: &StrandDiff,
    camera: &Camera,
    frame: &StrandFrame,
) -> StrandScene {
    let mut scene = layout_strand_shifted(
        primary,
        camera,
        frame,
        [0.0, -40.0, 220.0],
        1.0,
        true,
        true,
    );
    let base_scene = layout_strand_shifted(
        baseline,
        camera,
        &StrandFrame {
            focus_domain: None,
            scan: None,
            ..*frame
        },
        [0.0, 210.0, -340.0],
        0.55,
        false,
        false,
    );

    if let Some((p_id, b_id, ref reason)) = diff.first_divergence {
        let p_centre = scene
            .items
            .iter()
            .find(|it| it.target == Some(StrandTarget::Bead(p_id)))
            .map(|it| it.centre);
        let b_centre = base_scene
            .items
            .iter()
            .find(|it| it.target == Some(StrandTarget::Bead(b_id)))
            .map(|it| it.centre);
        if let (Some(pc), Some(bc)) = (p_centre, b_centre) {
            let mid = [(pc[0] + bc[0]) * 0.5, (pc[1] + bc[1]) * 0.5];
            scene.items.push(StrandItem {
                target: None,
                depth: -1000.0,
                alpha: 0.95,
                centre: mid,
                hit_radius: 0.0,
                drawings: vec![
                    Drawing::Path {
                        points: vec![pc, bc],
                        ink: Ink::ApricotBright,
                        alpha: 0.9,
                        width: 2.0,
                        dash: Some([5.0, 4.0]),
                    },
                    Drawing::Text {
                        at: [mid[0], mid[1] - 8.0],
                        text: format!("⚡ {reason}"),
                        ink: Ink::ApricotBright,
                        font: Font::Mono,
                        size: 11.0,
                        centered: true,
                    },
                ],
            });
        }
    }

    // Add baseline items without interactive hit targets so clicks stay on the primary strand.
    for mut item in base_scene.items {
        item.target = None;
        item.hit_radius = 0.0;
        scene.items.push(item);
    }
    scene.items.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    scene
}

fn layout_strand_shifted(
    strand: &Strand,
    camera: &Camera,
    frame: &StrandFrame,
    shift: [f32; 3],
    alpha_scale: f32,
    draw_shore: bool,
    interactive: bool,
) -> StrandScene {
    let mut items: Vec<StrandItem> = Vec::new();
    let main_ids: Vec<usize> = strand
        .beads
        .iter()
        .filter(|b| b.side_strand_of.is_none())
        .map(|b| b.id)
        .collect();
    let n_main = main_ids.len().max(1);

    let max_weight = strand
        .beads
        .iter()
        .map(|b| match frame.weight {
            WeightMode::Time => b.duration_ms,
            WeightMode::Tokens => b.tokens,
        })
        .max()
        .unwrap_or(1);

    // 0. Subtle 3D graveyard shore grid below the strand (grounds depth & camera motion).
    if draw_shore {
        let shore_alpha = if frame.scan.is_some() { 0.12 } else { 0.24 };
        let grid_x = [-1200.0_f32, -800.0, -400.0, 0.0, 400.0, 800.0, 1200.0];
        let grid_z = [-900.0_f32, -600.0, -300.0, 0.0, 300.0, 600.0, 900.0];
        let mut shore_drawings = Vec::new();
        for &gx in &grid_x {
            let p0 = project(camera, [gx, PLAIN_Y, -900.0], frame.w, frame.h);
            let p1 = project(camera, [gx, PLAIN_Y, 900.0], frame.w, frame.h);
            shore_drawings.push(Drawing::Path {
                points: vec![[p0.x, p0.y], [p1.x, p1.y]],
                ink: Ink::Rule,
                alpha: 0.75,
                width: 0.9,
                dash: None,
            });
        }
        for &gz in &grid_z {
            let p0 = project(camera, [-1200.0, PLAIN_Y, gz], frame.w, frame.h);
            let p1 = project(camera, [1200.0, PLAIN_Y, gz], frame.w, frame.h);
            shore_drawings.push(Drawing::Path {
                points: vec![[p0.x, p0.y], [p1.x, p1.y]],
                ink: Ink::Rule,
                alpha: 0.75,
                width: 0.9,
                dash: None,
            });
        }
        items.push(StrandItem {
            target: None,
            depth: 10_000.0,
            alpha: shore_alpha,
            centre: [frame.w * 0.5, frame.h * 0.85],
            hit_radius: 0.0,
            drawings: shore_drawings,
        });
    }

    // Domain unfold window (`Enter` on a bead): ±4 main-strand beads unfolded across the front arc.
    let focus_range: Option<(usize, usize)> = frame.focus_domain.and_then(|fid| {
        let pos = main_ids.iter().position(|&id| id == fid)?;
        let start = pos.saturating_sub(4);
        let end = (pos + 4).min(n_main.saturating_sub(1));
        Some((start, end))
    });

    // 1. Place main-strand beads: open catenary for small runs, 3D protein-folded coils for large runs.
    let use_fold = match frame.fold {
        FoldMode::Auto => n_main > 14,
        FoldMode::Folded => true,
        FoldMode::Extended => false,
    };
    let mut positions: HashMap<usize, [f32; 3]> = HashMap::new();
    for (idx, &bead_id) in main_ids.iter().enumerate() {
        let u = if n_main <= 1 {
            0.5
        } else {
            idx as f32 / (n_main - 1) as f32
        };
        let bead = &strand.beads[bead_id];
        let sway = if frame.reduced_motion || !strand.live {
            0.0
        } else {
            12.0 * (frame.t * 1.4 + idx as f32 * 0.7).sin()
        };

        let raw_pos = if let Some((fs, fe)) = focus_range {
            if idx >= fs && idx <= fe {
                // Unfold the focused domain cleanly across the front center of the viewport!
                let span = (fe - fs).max(1) as f32;
                let fu = (idx - fs) as f32 / span;
                let fx = (fu - 0.5) * 1500.0;
                let fy = LOOK_Y + 90.0 - 150.0 * (1.0 - (2.0 * fu - 1.0).powi(2)) + sway;
                let fz = 260.0 - (fu - 0.5).abs() * 140.0;
                [fx, fy, fz]
            } else {
                // Push unfocused parts of the protein gently back so spatial context stays visible.
                let bx = (u - 0.5) * 1420.0;
                let by = LOOK_Y + 140.0 - u * 220.0;
                let bz = -480.0 + (0.5 - u) * 320.0;
                [bx, by, bz]
            }
        } else if use_fold {
            // Tertiary S-curve backbone keeping the whole protein compact inside the viewport.
            let bx = (u - 0.5) * 1420.0 + 180.0 * (u * std::f32::consts::TAU).sin();
            let by = LOOK_Y + 210.0 - u * 300.0 + 70.0 * (u * std::f32::consts::PI).sin();
            let bz = (0.5 - u) * 760.0 + 190.0 * (u * std::f32::consts::TAU).cos();

            // Secondary alpha-helix coil (~6.5 beads per turn); key beads project outward onto the surface.
            let theta = idx as f32 * (std::f32::consts::TAU / 6.5);
            let is_surface = bead.failed
                || bead.waiting
                || bead.outlier
                || matches!(
                    bead.kind,
                    BeadKind::Model
                        | BeadKind::Knot
                        | BeadKind::Child
                        | BeadKind::Root
                        | BeadKind::Tip
                );
            let r = if matches!(bead.kind, BeadKind::Root | BeadKind::Tip) {
                60.0
            } else if is_surface {
                310.0
            } else {
                165.0
            };
            let knot_sag = if bead.waiting { -110.0 } else { 0.0 };
            let px = bx + r * 0.35 * theta.cos();
            let py = by + r * theta.sin() + knot_sag + sway;
            let pz = bz + r * theta.cos();
            [px, py, pz]
        } else {
            let x = (u - 0.5) * 1800.0;
            let z = (0.5 - u) * 900.0;
            // Catenary sag: deepest near the middle, slightly elevated at root & tip.
            let catenary = -220.0 * (1.0 - (2.0 * u - 1.0).powi(2));
            let knot_sag = if bead.waiting { -130.0 } else { 0.0 };
            [x, LOOK_Y + 80.0 + catenary + knot_sag + sway, z]
        };
        positions.insert(
            bead_id,
            [
                raw_pos[0] + shift[0],
                raw_pos[1] + shift[1],
                raw_pos[2] + shift[2],
            ],
        );
    }

    let in_focus = |bead_id: usize| -> bool {
        let Some((fs, fe)) = focus_range else {
            return true;
        };
        main_ids
            .iter()
            .position(|&id| id == bead_id)
            .is_some_and(|idx| idx >= fs && idx <= fe)
    };

    // 1b. In protein-folded mode, add subtle hydrogen-bond struts linking adjacent helical turns.
    if use_fold && main_ids.len() > 7 {
        let mut hbond_drawings = Vec::new();
        for i in 0..main_ids.len().saturating_sub(6) {
            if !i.is_multiple_of(2) {
                continue;
            }
            let pa = positions[&main_ids[i]];
            let pb = positions[&main_ids[i + 6]];
            let p_a = project(camera, pa, frame.w, frame.h);
            let p_b = project(camera, pb, frame.w, frame.h);
            hbond_drawings.push(Drawing::Path {
                points: vec![[p_a.x, p_a.y], [p_b.x, p_b.y]],
                ink: Ink::Faint,
                alpha: 0.35,
                width: 0.9,
                dash: Some([2.0, 5.0]),
            });
        }
        items.push(StrandItem {
            target: None,
            depth: 5000.0,
            alpha: if frame.scan.is_some() { 0.15 } else { 0.55 },
            centre: [frame.w * 0.5, frame.h * 0.5],
            hit_radius: 0.0,
            drawings: hbond_drawings,
        });
    }

    // 2. Place side-strand / popped-outlier beads braided off their parent bead.
    let mut side_offsets: HashMap<usize, usize> = HashMap::new();
    for bead in &strand.beads {
        if let Some(parent_id) = bead.side_strand_of {
            let parent_pos = positions.get(&parent_id).copied().unwrap_or([0.0, LOOK_Y, 0.0]);
            let k = side_offsets.entry(parent_id).or_insert(0);
            let sign = if (*k).is_multiple_of(2) { 1.0 } else { -1.0 };
            let step = (*k / 2 + 1) as f32;
            *k += 1;
            let pos = [
                parent_pos[0] + 130.0 * step,
                parent_pos[1] + 240.0 * sign * step,
                parent_pos[2] + 180.0 * sign,
            ];
            positions.insert(bead.id, pos);
        }
    }

    // Helper for scan-pulse & domain-focus alpha attenuation (`Q` / `Enter`).
    let scan_alpha = |bead: &Bead, u_pos: f32| -> f32 {
        let base = if let Some(p) = frame.scan {
            if Strand::is_flagged(bead) {
                if frame.reduced_motion || p >= u_pos - 0.08 {
                    1.0
                } else {
                    0.35
                }
            } else {
                0.18
            }
        } else if strand.live {
            1.0
        } else {
            0.88
        };
        let focus_mult = if in_focus(bead.id) { 1.0 } else { 0.20 };
        base * focus_mult * alpha_scale
    };

    // 3. Draw hanging catenary cord segments between consecutive main-strand beads.
    for pair in main_ids.windows(2) {
        let a_id = pair[0];
        let b_id = pair[1];
        let a_bead = &strand.beads[a_id];
        let b_bead = &strand.beads[b_id];
        let pa = positions[&a_id];
        let pb = positions[&b_id];

        let u_mid = (a_id as f32 + 0.5) / n_main as f32;
        let seg_focus = if in_focus(a_id) && in_focus(b_id) {
            1.0
        } else {
            0.18
        };
        let seg_alpha = (if frame.scan.is_some() {
            if Strand::is_flagged(a_bead) || Strand::is_flagged(b_bead) {
                0.95
            } else {
                0.18
            }
        } else {
            0.85
        }) * seg_focus
            * alpha_scale;

        let sag = if a_bead.waiting || b_bead.waiting {
            140.0 // Visible slack at a waiting knot
        } else if use_fold {
            18.0 // Tight coiled ribbon in protein-folded mode
        } else if a_bead.kind == BeadKind::Bundle || b_bead.kind == BeadKind::Bundle {
            12.0 // Taut under bundle load
        } else {
            50.0
        };

        let seg_hue = if b_bead.failed || a_bead.failed {
            PaletteHue::Core
        } else if b_bead.waiting || a_bead.waiting {
            PaletteHue::Mutating
        } else if b_bead.kind == BeadKind::Model || a_bead.kind == BeadKind::Model {
            PaletteHue::Authority
        } else {
            bead_hue(b_bead)
        };
        let seg_hex = edge_hex(seg_hue);
        let width = cord_width(b_bead, max_weight, frame.weight);

        let sample_catenary = |offset_y: f32, offset_z: f32| -> (Vec<[f32; 2]>, f32) {
            let steps = 10;
            let mut pts = Vec::with_capacity(steps + 1);
            let mut depth_sum = 0.0;
            for i in 0..=steps {
                let s = i as f32 / steps as f32;
                let droop = -sag * 4.0 * s * (1.0 - s);
                let p = [
                    pa[0] + (pb[0] - pa[0]) * s,
                    pa[1] + (pb[1] - pa[1]) * s + droop + offset_y * 4.0 * s * (1.0 - s),
                    pa[2] + (pb[2] - pa[2]) * s + offset_z * 4.0 * s * (1.0 - s),
                ];
                let proj = project(camera, p, frame.w, frame.h);
                pts.push([proj.x, proj.y]);
                depth_sum += proj.depth;
            }
            (pts, depth_sum / (steps + 1) as f32)
        };

        let mut drawings = Vec::new();
        let (pts, depth) = sample_catenary(0.0, 0.0);
        let centre = pts[pts.len() / 2];

        // Failure fray: 3 split fibres!
        if b_bead.failed {
            for &(oy, oz) in &[(72.0, 44.0), (0.0, 0.0), (-72.0, -44.0)] {
                let (fpts, _) = sample_catenary(oy, oz);
                drawings.push(Drawing::Path {
                    points: fpts,
                    ink: Ink::Rubric,
                    alpha: 0.92,
                    width: 1.5,
                    dash: None,
                });
            }
        } else {
            // Soft ambient halo underlay + OKLCH core weighted cord + companion braided fibre.
            let (glow_pts, _) = sample_catenary(0.0, 0.0);
            drawings.push(Drawing::HexPath {
                points: glow_pts,
                hex: seg_hex,
                alpha: 0.16,
                width: width + 6.5,
                dash: None,
            });
            drawings.push(Drawing::HexPath {
                points: pts.clone(),
                hex: seg_hex,
                alpha: 0.90,
                width,
                dash: if b_bead.simulated {
                    Some([5.0, 4.0])
                } else {
                    None
                },
            });
            let (braid_pts, _) = sample_catenary(18.0, -14.0);
            drawings.push(Drawing::HexPath {
                points: braid_pts,
                hex: seg_hex,
                alpha: 0.32,
                width: 0.9,
                dash: Some([2.0, 4.0]),
            });
            // Fixed-length 14px laminar flow particle (Romat et al. 2019).
            if !frame.reduced_motion && frame.scan.is_none() {
                let speed = if b_bead.kind == BeadKind::Model {
                    0.55
                } else if b_bead.waiting {
                    0.20
                } else {
                    0.38
                };
                let phase = (frame.t * speed + a_bead.id as f32 * 0.17).fract();
                if let Some(particle) = fixed_length_particle(&pts, phase, 14.0) {
                    drawings.push(Drawing::HexPath {
                        points: particle,
                        hex: 0xffffff,
                        alpha: 0.85,
                        width: (width + 0.6).min(3.2),
                        dash: None,
                    });
                }
            }
        }

        // Scan pulse wave highlight travelling root -> tip.
        if let Some(p) = frame.scan {
            if !frame.reduced_motion && (p - u_mid).abs() < 0.12 {
                let (pulse_pts, _) = sample_catenary(0.0, 0.0);
                drawings.push(Drawing::Path {
                    points: pulse_pts,
                    ink: Ink::Apricot,
                    alpha: 0.95,
                    width: width + 2.2,
                    dash: None,
                });
            }
        }

        items.push(StrandItem {
            target: None,
            depth,
            alpha: seg_alpha,
            centre,
            hit_radius: 0.0,
            drawings,
        });
    }

    // 4. Draw side-strand braids (child rituals & popped bundle outliers).
    for bead in &strand.beads {
        if let Some(parent_id) = bead.side_strand_of {
            let pa = positions[&parent_id];
            let pb = positions[&bead.id];
            let p_a = project(camera, pa, frame.w, frame.h);
            let p_b = project(camera, pb, frame.w, frame.h);
            let mid = [
                (pa[0] + pb[0]) * 0.5,
                (pa[1] + pb[1]) * 0.5 + 45.0,
                (pa[2] + pb[2]) * 0.5,
            ];
            let p_m = project(camera, mid, frame.w, frame.h);
            items.push(StrandItem {
                target: None,
                depth: p_m.depth,
                alpha: scan_alpha(bead, 0.5),
                centre: [p_m.x, p_m.y],
                hit_radius: 0.0,
                drawings: vec![Drawing::Path {
                    points: vec![[p_a.x, p_a.y], [p_m.x, p_m.y], [p_b.x, p_b.y]],
                    ink: bead_ink(bead),
                    alpha: 0.8,
                    width: 1.4,
                    dash: if bead.outlier { Some([3.0, 3.0]) } else { None },
                }],
            });
        }
    }

    // 5. Place outposts around the strand and draw effect tethers.
    let mut outpost_positions: HashMap<usize, [f32; 3]> = HashMap::new();
    for (idx, outpost) in strand.outposts.iter().enumerate() {
        let anchor = strand
            .tethers
            .iter()
            .find(|t| t.outpost_id == outpost.id)
            .and_then(|t| positions.get(&t.bead_id).copied())
            .unwrap_or([0.0, LOOK_Y, 0.0]);
        let side = if idx.is_multiple_of(2) { 1.0 } else { -1.0 };
        let pos = [anchor[0] + 90.0 * side, anchor[1] - 420.0, anchor[2] + 520.0 * side];
        outpost_positions.insert(outpost.id, pos);
    }

    for tether in &strand.tethers {
        let Some(&pa) = positions.get(&tether.bead_id) else {
            continue;
        };
        let Some(&pb) = outpost_positions.get(&tether.outpost_id) else {
            continue;
        };
        let p_a = project(camera, pa, frame.w, frame.h);
        let p_b = project(camera, pb, frame.w, frame.h);
        let alpha = if frame.scan.is_some() { 0.75 } else { 0.7 };
        items.push(StrandItem {
            target: None,
            depth: (p_a.depth + p_b.depth) * 0.5,
            alpha,
            centre: [(p_a.x + p_b.x) * 0.5, (p_a.y + p_b.y) * 0.5],
            hit_radius: 0.0,
            drawings: vec![Drawing::Path {
                points: vec![[p_a.x, p_a.y], [p_b.x, p_b.y]],
                ink: if tether.simulated {
                    Ink::Rubric
                } else {
                    Ink::Apricot
                },
                alpha: 0.85,
                width: 1.2,
                dash: if tether.simulated {
                    Some([4.0, 4.0])
                } else {
                    None
                },
            }],
        });
    }

    for outpost in &strand.outposts {
        let pos = outpost_positions[&outpost.id];
        let proj = project(camera, pos, frame.w, frame.h);
        let floor_proj = project(camera, [pos[0], PLAIN_Y, pos[2]], frame.w, frame.h);
        let mut drawings = vec![
            // Vertical drop-tether anchoring the outpost beacon to the shore plain.
            Drawing::Path {
                points: vec![[proj.x, proj.y], [floor_proj.x, floor_proj.y]],
                ink: Ink::Faint,
                alpha: 0.45,
                width: 1.0,
                dash: Some([2.0, 4.0]),
            },
            Drawing::Dot {
                at: [floor_proj.x, floor_proj.y],
                radius: 2.2,
                ink: Ink::Faint,
            },
            Drawing::Dot {
                at: [proj.x, proj.y],
                radius: 10.0,
                ink: Ink::VioletDeep,
            },
            Drawing::Dot {
                at: [proj.x, proj.y],
                radius: 4.5,
                ink: Ink::Apricot,
            },
            Drawing::Text {
                at: [proj.x, proj.y + 20.0],
                text: format!("[{}] {}", outpost.kind, outpost.target),
                ink: Ink::Ink2,
                font: Font::Mono,
                size: 11.0,
                centered: true,
            },
        ];
        if !outpost.other_runs.is_empty() {
            let shared = format!("+ {} other run(s)", outpost.other_runs.len());
            drawings.push(Drawing::Text {
                at: [proj.x, proj.y + 31.0],
                text: shared,
                ink: Ink::Faint,
                font: Font::Mono,
                size: 10.0,
                centered: true,
            });
        }
        items.push(StrandItem {
            target: Some(StrandTarget::Outpost(outpost.id)),
            depth: proj.depth,
            alpha: if frame.scan.is_some() { 0.75 } else { 0.9 },
            centre: [proj.x, proj.y],
            hit_radius: 20.0,
            drawings,
        });
    }

    // 6. Draw each bead (glyph, retry curls, branch not-taken stub, label).
    for bead in &strand.beads {
        let pos = positions[&bead.id];
        let proj = project(camera, pos, frame.w, frame.h);
        let u_pos = bead.id as f32 / strand.beads.len().max(1) as f32;
        let alpha = scan_alpha(bead, u_pos);
        let hue = bead_hue(bead);
        let mut patina = bead_patina(bead);
        if bead.waiting && !frame.reduced_motion {
            patina = (0.72 + 0.28 * (frame.t * 2.4).sin().abs()).clamp(0.0, 1.0);
        }
        let colors = keycap_patina_colors(hue, patina);
        let glyph_size = (13.0 * proj.scale / 0.34).clamp(11.0, 16.0);

        let mut drawings = Vec::new();

        // Branch-not-taken faint stub.
        if let Some(ref stub_label) = bead.branch_not_taken {
            let stub_3d = [pos[0] + 100.0, pos[1] - 180.0, pos[2] - 160.0];
            let sp = project(camera, stub_3d, frame.w, frame.h);
            drawings.push(Drawing::Path {
                points: vec![[proj.x, proj.y], [sp.x, sp.y]],
                ink: Ink::Faint,
                alpha: 0.6,
                width: 1.0,
                dash: Some([3.0, 4.0]),
            });
            drawings.push(Drawing::Text {
                at: [sp.x, sp.y + 12.0],
                text: stub_label.clone(),
                ink: Ink::Faint,
                font: Font::Mono,
                size: 10.0,
                centered: true,
            });
        }

        // Retry loop-back curl.
        if bead.retried > 0 {
            let r = 13.0;
            let mut curl = Vec::new();
            for i in 0..=10 {
                let ang = std::f32::consts::TAU * (i as f32 / 10.0);
                curl.push([proj.x + r * ang.cos(), proj.y - r + r * 0.75 * ang.sin()]);
            }
            drawings.push(Drawing::Path {
                points: curl,
                ink: Ink::Apricot,
                alpha: 0.85,
                width: 1.2,
                dash: None,
            });
        }

        let show_label = if focus_range.is_some() {
            in_focus(bead.id)
        } else if use_fold {
            bead.failed
                || bead.waiting
                || bead.outlier
                || matches!(bead.kind, BeadKind::Root | BeadKind::Tip | BeadKind::Model | BeadKind::Knot)
        } else {
            n_main <= 14
                || bead.failed
                || bead.waiting
                || bead.outlier
                || matches!(
                    bead.kind,
                    BeadKind::Root | BeadKind::Tip | BeadKind::Model | BeadKind::Knot | BeadKind::Bundle
                )
        };
        if show_label {
            let tag = if let Some(n) = bead.bundle_count {
                format!("{} {} ×{n}", bead_glyph(bead), bead.step)
            } else {
                format!("{} {}", bead_glyph(bead), bead.step)
            };
            let char_w = glyph_size * 0.62;
            let cap_w = (tag.chars().count() as f32 * char_w + 14.0).clamp(52.0, 210.0);
            let cap_h = (glyph_size + 10.0).clamp(22.0, 28.0);
            drawings.push(Drawing::Keycap {
                at: [proj.x, proj.y],
                size: [cap_w, cap_h],
                plate_hex: colors.plate_hex,
                border_hex: colors.border_hex,
                fg_hex: colors.fg_hex,
                glyph: tag,
                font_size: glyph_size.min(12.5),
            });
        } else {
            let side = (glyph_size + 8.0).clamp(18.0, 24.0);
            drawings.push(Drawing::Keycap {
                at: [proj.x, proj.y],
                size: [side, side],
                plate_hex: colors.plate_hex,
                border_hex: colors.border_hex,
                fg_hex: colors.fg_hex,
                glyph: bead_glyph(bead).into(),
                font_size: glyph_size.min(13.0),
            });
        }

        items.push(StrandItem {
            target: Some(StrandTarget::Bead(bead.id)),
            depth: proj.depth,
            alpha,
            centre: [proj.x, proj.y],
            hit_radius: if interactive { 22.0 } else { 0.0 },
            drawings,
        });
    }

    // Painter's order: farthest first.
    items.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    StrandScene { items }
}

pub fn hit_strand(scene: &StrandScene, x: f32, y: f32) -> Option<StrandTarget> {
    scene
        .items
        .iter()
        .rev()
        .filter_map(|item| {
            let target = item.target?;
            if item.hit_radius <= 0.0 {
                return None;
            }
            let dist = (item.centre[0] - x).hypot(item.centre[1] - y);
            (dist <= item.hit_radius).then_some(target)
        })
        .next()
}

fn run_cli(bin: &OsStr, args: &[&str]) -> Value {
    let out = match Command::new(bin).args(args).output() {
        Ok(o) => o,
        Err(e) => {
            return json!({
                "ok": false,
                "error": { "code": "spawn_failed", "message": format!("could not run summonr: {e}") }
            })
        }
    };
    if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
        return v;
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = if stderr.is_empty() {
        format!("summonr exited with status {}", out.status)
    } else {
        stderr
    };
    json!({ "ok": false, "error": { "code": "bad_output", "message": msg } })
}

pub fn fetch_strand(bin: &OsStr, run_id: &str) -> Strand {
    let record = run_cli(bin, &["record", run_id, "--json"]);
    let logs = run_cli(bin, &["logs", run_id, "--json"]);
    build_strand(&record, &logs)
}

pub fn fetch_baseline_run(bin: &OsStr, ritual: &str, exclude_run_id: &str) -> Option<Strand> {
    let runs = fetch_recent_runs(bin).ok()?;
    let candidate = runs
        .iter()
        .find(|r| r.ritual == ritual && r.id != exclude_run_id && r.outcome == "returned")
        .or_else(|| {
            runs.iter()
                .find(|r| r.ritual == ritual && r.id != exclude_run_id)
        })?;
    Some(fetch_strand(bin, &candidate.id))
}

pub fn fetch_recent_runs(bin: &OsStr) -> Result<Vec<RunListEntry>, String> {
    let v = run_cli(bin, &["history", "--limit", "50", "--json"]);
    if let Some(err) = envelope_error(&v) {
        return Err(err);
    }
    let runs = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = r["id"].as_str()?.to_string();
            let ritual = r["ritual"].as_str().unwrap_or("unknown").to_string();
            let outcome = r["outcome"]
                .as_str()
                .or_else(|| r["status"].as_str())
                .unwrap_or("unknown")
                .to_string();
            let familiar = r["familiar"]
                .as_str()
                .map(|s| s.strip_prefix("familiar:").unwrap_or(s).to_string())
                .filter(|s| !s.is_empty());
            Some(RunListEntry {
                id,
                ritual,
                outcome,
                familiar,
            })
        })
        .collect();
    Ok(runs)
}

fn bead_hue(bead: &Bead) -> PaletteHue {
    if bead.failed {
        PaletteHue::Core
    } else if bead.waiting {
        PaletteHue::Mutating
    } else {
        match bead.kind {
            BeadKind::Root | BeadKind::Tip => PaletteHue::Verified,
            BeadKind::Model => PaletteHue::Authority,
            BeadKind::Knot => PaletteHue::Mutating,
            BeadKind::Branch => PaletteHue::Foundations,
            BeadKind::Child => PaletteHue::External,
            BeadKind::Code | BeadKind::Bundle => PaletteHue::Neutral,
        }
    }
}

fn bead_patina(bead: &Bead) -> f32 {
    if bead.failed || bead.waiting {
        1.0
    } else {
        match bead.kind {
            BeadKind::Model | BeadKind::Root | BeadKind::Tip => 0.88,
            BeadKind::Knot => 0.82,
            BeadKind::Branch | BeadKind::Child => 0.68,
            BeadKind::Code | BeadKind::Bundle => 0.24,
        }
    }
}

/// Extract a constant screen-space pixel length segment along a 2D polyline
/// (Romat et al. 2019: fixed-length particles preserve speed discriminability).
fn fixed_length_particle(
    pts: &[[f32; 2]],
    phase: f32,
    length_px: f32,
) -> Option<Vec<[f32; 2]>> {
    if pts.len() < 2 {
        return None;
    }
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0f32);
    let mut total = 0.0f32;
    for w in pts.windows(2) {
        total += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        cum.push(total);
    }
    if total < length_px * 1.1 {
        return None;
    }
    let head = phase.rem_euclid(1.0) * total;
    let tail = (head - length_px).max(0.0);
    let sample_at = |d: f32| -> [f32; 2] {
        let idx = cum.partition_point(|&c| c < d).saturating_sub(1);
        let idx = idx.min(pts.len() - 2);
        let seg_len = (cum[idx + 1] - cum[idx]).max(1e-5);
        let t = ((d - cum[idx]) / seg_len).clamp(0.0, 1.0);
        [
            pts[idx][0] + (pts[idx + 1][0] - pts[idx][0]) * t,
            pts[idx][1] + (pts[idx + 1][1] - pts[idx][1]) * t,
        ]
    };
    let mid = (tail + head) * 0.5;
    Some(vec![sample_at(tail), sample_at(mid), sample_at(head)])
}
