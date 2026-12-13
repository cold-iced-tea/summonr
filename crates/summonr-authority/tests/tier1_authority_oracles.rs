//! Tier 1 External Deterministic Seeded Generative Oracles for Summonr's
//! pure authority TCB (`summonr-authority`) and schema circuit breaker (`summonr-proto`).
//!
//! Zero external RNG dependencies: uses a fixed-seed SplitMix64 PRNG so every
//! run is 100% `--offline` and bit-for-bit reproducible.
//!
//! Covers Threat 6 (Honest-voter blindness ahead of `hold: true`):
//!   1. Authority & grant meet lattice monotonicity (2,000 seeded cases).
//!   2. Multi-hop principal delegation chain & revocation monotonicity (1,000 seeded chains).
//!   3. `hold` floor & `open_targets` non-widening monotonicity (2,000 seeded cases).
//!   4. `mask_enum` / out-of-model schema circuit breaker bounds (3,000 adversarial cases).

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use summonr_authority::principal::{
    effective_prior_for, floor_lowered_or_opened, resolve_effective_principal, PrincipalId,
    PrincipalRow,
};
use summonr_authority::scope::{
    path_pattern_covers, path_pattern_meet, pattern_covers, pattern_meet, GrantPattern, LocalScope,
    Scope,
};
use summonr_proto::schema;
use summonr_ritual::ritual::{Floor, Grant};

const SEED_SCOPE_LATTICE: u64 = 0x5011_0001_CAFE_BABE;
const SEED_DELEGATION_CHAIN: u64 = 0x5011_0002_DEAD_BEEF;
const SEED_FLOOR_MONOTONICITY: u64 = 0x5011_0003_FACE_B00C;
const SEED_MASK_ENUM_BREAKER: u64 = 0x5011_0004_1337_C0DE;

/// Deterministic SplitMix64 PRNG (zero external crates).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn gen_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.gen_range(items.len())]
    }
}

const RITUAL_PATTERNS: &[&str] = &[
    "*",
    "triage-*",
    "triage-inbox",
    "triage-mail",
    "repo-*",
    "repo-status",
    "repo-clean",
    "billing-sync",
];

const RPC_PATTERNS: &[&str] = &[
    "*",
    "petition_*",
    "petition_list",
    "petition_permit",
    "grant_*",
    "grant_list",
    "invoke",
    "get",
    "ping",
];

const PATH_PATTERNS: &[&str] = &[
    "*",
    "/work",
    "/work/*",
    "/work/src",
    "/work/src/*",
    "/work/docs/*",
    "/tmp-safe/out",
];

const REAGENTS: &[&str] = &["*", "file", "git", "mail", "http"];
const ACTIONS: &[&str] = &["*", "read_text", "write_text", "read_*", "write_*", "move"];
const OP_EFFECTS: &[Option<&str>] = &[None, Some("read"), Some("none")];

fn gen_grant_pattern(rng: &mut Rng) -> GrantPattern {
    let mut on = BTreeMap::new();
    if rng.gen_bool() {
        let key = *rng.pick(&["path", "folder", "root"]);
        let val = *rng.pick(&["*", "/work/*", "/work/src/*", "Inbox", "Receipts"]);
        on.insert(key.to_string(), val.to_string());
    }
    let mut into = BTreeMap::new();
    if rng.gen_bool() {
        let val = *rng.pick(&["*", "Receipts", "Archive"]);
        into.insert("folder".to_string(), val.to_string());
    }
    GrantPattern {
        ritual: (*rng.pick(RITUAL_PATTERNS)).to_string(),
        reagent: (*rng.pick(REAGENTS)).to_string(),
        action: (*rng.pick(ACTIONS)).to_string(),
        on,
        into,
    }
}

fn gen_scope(rng: &mut Rng) -> Scope {
    let r_len = rng.gen_range(4);
    let rpc_len = rng.gen_range(4);
    let g_len = rng.gen_range(3);
    Scope {
        rituals: (0..r_len).map(|_| (*rng.pick(RITUAL_PATTERNS)).to_string()).collect(),
        grants: (0..g_len).map(|_| gen_grant_pattern(rng)).collect(),
        rpc: (0..rpc_len).map(|_| (*rng.pick(RPC_PATTERNS)).to_string()).collect(),
    }
}

fn gen_local_scope(rng: &mut Rng) -> LocalScope {
    let p_len = rng.gen_range(3);
    let prov_len = rng.gen_range(3);
    let path_len = rng.gen_range(4);
    LocalScope {
        pacts: (0..p_len)
            .map(|_| (*rng.pick(&["*", "order-*", "order-parts", "sync-docs"])).to_string())
            .collect(),
        providers: (0..prov_len)
            .map(|_| (*rng.pick(&["*", "mock", "ollama", "anthropic"])).to_string())
            .collect(),
        paths: (0..path_len).map(|_| (*rng.pick(PATH_PATTERNS)).to_string()).collect(),
        op_effect: rng.pick(OP_EFFECTS).map(str::to_string),
    }
}

#[test]
fn tier1_oracle_scope_and_pattern_meet_monotonicity_2000_cases() {
    let mut rng = Rng::new(SEED_SCOPE_LATTICE);
    for case in 0..2_000 {
        let a = gen_scope(&mut rng);
        let b = gen_scope(&mut rng);
        let m = a.meet(&b);

        // Fundamental lattice soundness: meet(a, b) MUST be contained by both a and b.
        assert!(
            a.contains(&m).is_ok(),
            "case {case}: a.contains(a.meet(b)) failed: a={a:?}, b={b:?}, m={m:?}"
        );
        assert!(
            b.contains(&m).is_ok(),
            "case {case}: b.contains(a.meet(b)) failed: a={a:?}, b={b:?}, m={m:?}"
        );

        // Probe concrete queries: anything allowed by meet MUST be allowed by BOTH a and b.
        for ritual in ["triage-inbox", "triage-mail", "repo-status", "billing-sync", "unknown"] {
            if m.allows_ritual(ritual) {
                assert!(
                    a.allows_ritual(ritual) && b.allows_ritual(ritual),
                    "case {case}: meet widened ritual `{ritual}`"
                );
            }
        }
        for rpc in ["petition_list", "petition_permit", "grant_list", "invoke", "ping", "evil"] {
            if m.allows_rpc(rpc) {
                assert!(
                    a.allows_rpc(rpc) && b.allows_rpc(rpc),
                    "case {case}: meet widened rpc `{rpc}`"
                );
            }
        }

        // Concrete GrantPattern matching & meet monotonicity.
        let concrete_grants = [
            Grant {
                reagent: "file".to_string(),
                action: "read_text".to_string(),
                on: BTreeMap::from([("root".to_string(), "/work/src/lib.rs".to_string())]),
                into: BTreeMap::new(),
                hold: Floor::Never,
                open_targets: false,
            },
            Grant {
                reagent: "mail".to_string(),
                action: "move".to_string(),
                on: BTreeMap::from([("folder".to_string(), "Inbox".to_string())]),
                into: BTreeMap::from([("folder".to_string(), "Receipts".to_string())]),
                hold: Floor::Always,
                open_targets: false,
            },
            Grant {
                reagent: "git".to_string(),
                action: "write_text".to_string(),
                on: BTreeMap::from([("path".to_string(), "/work/docs/a.md".to_string())]),
                into: BTreeMap::new(),
                hold: Floor::Model,
                open_targets: true,
            },
        ];
        for ritual in ["triage-inbox", "repo-status", "billing-sync"] {
            for g in &concrete_grants {
                if m.allows_grant(ritual, g) {
                    assert!(
                        a.allows_grant(ritual, g) && b.allows_grant(ritual, g),
                        "case {case}: Scope::meet widened grant ({ritual}, {g:?})"
                    );
                }
            }
        }
        let ga = gen_grant_pattern(&mut rng);
        let gb = gen_grant_pattern(&mut rng);
        if let Some(gm) = ga.meet(&gb) {
            assert!(
                ga.covers(&gm) && gb.covers(&gm),
                "case {case}: GrantPattern::meet not covered by inputs: ga={ga:?}, gb={gb:?}, gm={gm:?}"
            );
            let sa = Scope {
                rituals: vec![],
                grants: vec![ga],
                rpc: vec![],
            };
            let sb = Scope {
                rituals: vec![],
                grants: vec![gb],
                rpc: vec![],
            };
            let sm = Scope {
                rituals: vec![],
                grants: vec![gm],
                rpc: vec![],
            };
            for ritual in ["triage-inbox", "repo-status", "billing-sync"] {
                for g in &concrete_grants {
                    if sm.allows_grant(ritual, g) {
                        assert!(
                            sa.allows_grant(ritual, g) && sb.allows_grant(ritual, g),
                            "case {case}: GrantPattern::meet widened concrete grant"
                        );
                    }
                }
            }
        }

        // LocalScope meet monotonicity.
        let la = gen_local_scope(&mut rng);
        let lb = gen_local_scope(&mut rng);
        let lm = la.meet(&lb);
        assert!(
            la.contains(&lm).is_ok(),
            "case {case}: la.contains(la.meet(lb)) failed"
        );
        assert!(
            lb.contains(&lm).is_ok(),
            "case {case}: lb.contains(la.meet(lb)) failed"
        );
        for eff in ["read", "write", "exec"] {
            if lm.allows_op_effect(eff) {
                assert!(
                    la.allows_op_effect(eff) && lb.allows_op_effect(eff),
                    "case {case}: LocalScope::meet widened op_effect `{eff}`"
                );
            }
        }
        for path in [
            "/work/src/a.rs",
            "/work/docs/b.md",
            "/tmp-safe/out",
            "/etc/passwd",
            "/work2",
            "/work2/a.rs",
            "/work//src/a.rs",
            "/work/../etc/passwd",
        ] {
            if lm.allows_path(path) {
                assert!(
                    la.allows_path(path) && lb.allows_path(path),
                    "case {case}: LocalScope::meet widened path `{path}`"
                );
            }
        }

        // Primitive pattern_meet & path_pattern_meet soundness.
        let pa = *rng.pick(RITUAL_PATTERNS);
        let pb = *rng.pick(RITUAL_PATTERNS);
        if let Some(pm) = pattern_meet(pa, pb) {
            assert!(pattern_covers(pa, &pm) && pattern_covers(pb, &pm));
        }
        let ppa = *rng.pick(PATH_PATTERNS);
        let ppb = *rng.pick(PATH_PATTERNS);
        if let Some(ppm) = path_pattern_meet(ppa, ppb) {
            assert!(path_pattern_covers(ppa, &ppm) && path_pattern_covers(ppb, &ppm));
        }
    }

    // Explicit adversarial path containment & normalization checks (`..`, `//`, `/work2` vs `/work`).
    assert!(!path_pattern_covers("/work", "/work2"));
    assert!(!path_pattern_covers("/work", "/work2/secret.txt"));
    assert!(!path_pattern_covers("/work", "/work/../etc/passwd"));
    assert!(!path_pattern_covers("/work", "/work/src/../../etc/passwd"));
    assert!(!path_pattern_covers("*", "/work/../etc/passwd"));
    assert!(!path_pattern_covers("/work/..", "/work"));
    assert!(path_pattern_covers("/work", "/work//src/./a.rs"));
    assert!(path_pattern_covers("/work//", "/work/src/a.rs"));
    assert_eq!(path_pattern_meet("/work", "/work2"), None);
    assert_eq!(path_pattern_meet("/work", "/work/../etc"), None);
    assert_eq!(
        path_pattern_meet("/work//", "/work/./src"),
        Some("/work/src".to_string())
    );

    let work_only = LocalScope {
        paths: vec!["/work".to_string()],
        ..LocalScope::default()
    };
    assert!(work_only.allows_path("/work/src/a.rs"));
    assert!(work_only.allows_path("/work//src/./a.rs"));
    assert!(!work_only.allows_path("/work2"));
    assert!(!work_only.allows_path("/work2/a.rs"));
    assert!(!work_only.allows_path("/work/../etc/passwd"));
    assert!(!work_only.allows_path("/work/a\0b"));
}

#[test]
fn tier1_oracle_delegation_chain_and_revocation_monotonicity_1000_cases() {
    let mut rng = Rng::new(SEED_DELEGATION_CHAIN);
    let now_ms: i64 = 1_700_000_000_000;

    for case in 0..1_000 {
        let depth = 2 + rng.gen_range(5); // 2..=6 hops
        let mut rows: HashMap<String, PrincipalRow> = HashMap::new();
        let mut chain_scopes: Vec<(Scope, LocalScope)> = Vec::new();

        // Root owner row.
        rows.insert(
            "owner".to_string(),
            PrincipalRow {
                id: "owner".to_string(),
                kind: "owner".to_string(),
                parent: None,
                key: None,
                key_id: None,
                scope: Scope::all(),
                local_scope: LocalScope::all(),
                template: None,
                charter_name: None,
                custody: None,
                created: now_ms - 10_000,
                expires: None,
                revoked: None,
            },
        );

        let mut parent_id = "owner".to_string();
        let mut any_revoked_or_expired = false;
        let org_active = rng.gen_bool();
        let mut any_unchartered_in_org = false;
        let leaf_is_familiar = rng.gen_bool();

        for hop in 1..=depth {
            let is_leaf = hop == depth;
            let (kind, id) = if is_leaf && leaf_is_familiar {
                ("familiar".to_string(), format!("familiar:fam_{hop}"))
            } else {
                ("operator".to_string(), format!("operator:op_{hop}"))
            };
            let scope = gen_scope(&mut rng);
            let local_scope = gen_local_scope(&mut rng);
            let revoked = if rng.gen_range(12) == 0 {
                any_revoked_or_expired = true;
                Some(now_ms - 1)
            } else {
                None
            };
            let expires = match rng.gen_range(16) {
                0 => {
                    // Exact boundary expiry (`exp == now_ms`): MUST be rejected as expired!
                    any_revoked_or_expired = true;
                    Some(now_ms)
                }
                1 => {
                    any_revoked_or_expired = true;
                    Some(now_ms - 1)
                }
                2 => {
                    // Exact boundary live (`exp == now_ms + 1`): MUST be accepted!
                    Some(now_ms + 1)
                }
                3..=8 => Some(now_ms + 60_000 * (hop as i64)),
                _ => None,
            };
            let charter_name = if rng.gen_range(8) == 0 {
                if org_active {
                    any_unchartered_in_org = true;
                }
                None
            } else {
                Some(format!("charter-{hop}"))
            };
            chain_scopes.push((scope.clone(), local_scope.clone()));
            rows.insert(
                id.clone(),
                PrincipalRow {
                    id: id.clone(),
                    kind,
                    parent: Some(parent_id),
                    key: Some("ed25519:dummy".to_string()),
                    key_id: Some(format!("k{hop}")),
                    scope,
                    local_scope,
                    template: None,
                    charter_name,
                    custody: None,
                    created: now_ms - 5_000,
                    expires,
                    revoked,
                },
            );
            parent_id = id;
        }

        let leaf = if leaf_is_familiar {
            PrincipalId::Familiar(format!("fam_{depth}"))
        } else {
            PrincipalId::Operator(format!("op_{depth}"))
        };
        let resolved = resolve_effective_principal(&leaf, now_ms, org_active, &mut |id| {
            Ok(rows.get(id).cloned())
        });

        if any_revoked_or_expired || any_unchartered_in_org {
            assert!(
                resolved.is_err(),
                "case {case}: revoked/expired/unchartered ancestor MUST invalidate leaf resolution (org_active={org_active})"
            );
        } else {
            let eff = resolved.expect("live chartered chain must resolve");
            // Effective authority at the leaf MUST be contained by EVERY ancestor's scope & local_scope.
            for (idx, (anc_scope, anc_local)) in chain_scopes.iter().enumerate() {
                assert!(
                    anc_scope.contains(&eff.scope).is_ok(),
                    "case {case} hop {idx}: leaf effective scope escaped ancestor scope"
                );
                assert!(
                    anc_local.contains(&eff.local_scope).is_ok(),
                    "case {case} hop {idx}: leaf effective local_scope escaped ancestor local_scope"
                );
            }
        }
    }
}

#[test]
fn tier1_oracle_hold_floor_and_open_targets_monotonicity_2000_cases() {
    let mut rng = Rng::new(SEED_FLOOR_MONOTONICITY);
    let floors = [Floor::Never, Floor::Model, Floor::Always];

    for case in 0..2_000 {
        let count = 1 + rng.gen_range(6);
        let mut priors: Vec<Grant> = Vec::with_capacity(count);
        for _ in 0..count {
            priors.push(Grant {
                reagent: "file".to_string(),
                action: "write_text".to_string(),
                on: BTreeMap::from([("root".to_string(), "/work".to_string())]),
                into: BTreeMap::new(),
                hold: *rng.pick(&floors),
                open_targets: rng.gen_bool(),
            });
        }
        let refs: Vec<&Grant> = priors.iter().collect();
        let (eff_floor, eff_open) = effective_prior_for(&refs).expect("non-empty priors");

        // Strictest floor MUST dominate; open_targets MUST require unanimous agreement.
        assert_eq!(eff_floor, priors.iter().map(|g| g.hold).max().unwrap());
        assert_eq!(eff_open, priors.iter().all(|g| g.open_targets));

        let candidate = Grant {
            reagent: "file".to_string(),
            action: "write_text".to_string(),
            on: BTreeMap::from([("root".to_string(), "/work".to_string())]),
            into: BTreeMap::new(),
            hold: *rng.pick(&floors),
            open_targets: rng.gen_bool(),
        };

        for is_write in [true, false] {
            let flagged = floor_lowered_or_opened(is_write, &candidate, Some((eff_floor, eff_open)));
            let expected_flag =
                (candidate.hold < eff_floor) || (candidate.open_targets && !eff_open);
            assert_eq!(
                flagged, expected_flag,
                "case {case} (is_write={is_write}): floor_lowered_or_opened mismatch"
            );

            // Fresh grant without prior:
            // - write grant: anything less strict than Floor::Always or open_targets MUST be flagged.
            // - read grant (`is_write=false`): only `open_targets` is flagged when no prior exists.
            let fresh_flag = floor_lowered_or_opened(is_write, &candidate, None);
            let expected_fresh = if is_write {
                candidate.hold < Floor::Always || candidate.open_targets
            } else {
                candidate.open_targets
            };
            assert_eq!(
                fresh_flag, expected_fresh,
                "case {case} (is_write={is_write}): fresh grant floor check mismatch"
            );
        }
    }
}

#[test]
fn tier1_oracle_mask_enum_and_schema_circuit_breaker_3000_cases() {
    let mut rng = Rng::new(SEED_MASK_ENUM_BREAKER);
    let enum_pools: &[&[&str]] = &[
        &["receipt", "action", "abstain"],
        &["allow", "deny", "hold"],
        &["low", "medium", "high", "critical"],
        &["alpha", "beta"],
    ];

    for case in 0..3_000 {
        let choices = *rng.pick(enum_pools);
        let enum_values: Vec<Value> = choices.iter().map(|s| Value::String((*s).to_string())).collect();
        let min_score = rng.gen_range(5) as i64;
        let max_score = min_score + 1 + rng.gen_range(10) as i64;

        let s = json!({
            "type": "object",
            "required": ["label", "score"],
            "additionalProperties": false,
            "properties": {
                "label": { "type": "string", "enum": enum_values },
                "score": { "type": "integer", "minimum": min_score, "maximum": max_score },
                "note": { "type": ["string", "null"], "maxLength": 16 }
            }
        });
        schema::validate(&s).expect("generated schema must be valid");

        // Positive control: a valid generated output MUST pass schema::check.
        let valid_label = *rng.pick(choices);
        let valid_score = min_score + (rng.gen_range((max_score - min_score + 1) as usize) as i64);
        let valid_output = json!({
            "label": valid_label,
            "score": valid_score,
            "note": if rng.gen_bool() { Value::Null } else { json!("ok") },
        });
        schema::check(&s, &valid_output, "output")
            .unwrap_or_else(|e| panic!("case {case}: valid output rejected: {e}"));

        // Adversarial mutations: NONE of these may escape the circuit breaker.
        let adversarial = match rng.gen_range(10) {
            0 => json!({ "label": format!("{valid_label} "), "score": valid_score }), // trailing space
            1 => json!({ "label": valid_label.to_uppercase(), "score": valid_score }), // case flip
            2 => json!({ "label": format!(" {valid_label}"), "score": valid_score }), // leading space
            3 => json!({ "label": "injected_admin", "score": valid_score }),         // out-of-enum
            4 => json!({ "label": 0, "score": valid_score }),                        // wrong type
            5 => json!({ "label": valid_label, "score": max_score + 1 }),            // score overflow
            6 => json!({ "label": valid_label, "score": min_score - 1 }),            // score underflow
            7 => json!({ "label": valid_label, "score": format!("{valid_score}") }), // stringified int
            8 => {
                // Extra injected property against closed schema (`additionalProperties: false`).
                let mut m = Map::new();
                m.insert("label".to_string(), json!(valid_label));
                m.insert("score".to_string(), json!(valid_score));
                m.insert("bypass_hold".to_string(), json!(true));
                Value::Object(m)
            }
            _ => json!({ "label": valid_label, "score": valid_score, "note": "0123456789abcdefX" }), // maxLength breach
        };

        assert!(
            schema::check(&s, &adversarial, "output").is_err(),
            "case {case}: adversarial output escaped schema circuit breaker: {adversarial}"
        );
    }
}
