//! Dynamic edges are collected only for executed steps. Duplicate names
//! (iterations, parallel workers, child frames) union their dependencies.
use super::*;
type Names = BTreeSet<String>;

#[derive(Default, Clone)]
pub(crate) struct Flow {
    pub deps: Names,
    pub owners: Names,
    pub site: String,
    pub returns: Arc<Names>,
}

impl Flow {
    fn path(&mut self, p: &[String]) {
        if p.first().is_some_and(|x| x == "steps") {
            if let Some(id) = p.get(1) {
                self.deps.insert(id.clone());
            }
        }
    }
    pub fn expr(&mut self, e: &ritual::Expr) {
        let mut refs = vec![];
        ritual::expr_refs(e, &mut refs);
        for p in refs {
            self.path(&p);
        }
    }
    pub fn value(&mut self, v: &Value) {
        self.value_depth(v, 0);
    }
    fn value_depth(&mut self, v: &Value, depth: usize) {
        const MAX_VALUE_DEPTH: usize = 64;
        if depth > MAX_VALUE_DEPTH {
            self.deps.insert("*".into());
            return;
        }
        match v {
            Value::String(s) => match ritual::template_refs(s) {
                Ok(paths) => {
                    for p in paths {
                        self.path(&p);
                    }
                }
                Err(_) => {
                    self.deps.insert("*".into());
                }
            },
            Value::Object(m) => {
                for v in m.values() {
                    self.value_depth(v, depth + 1);
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.value_depth(v, depth + 1);
                }
            }
            _ => {}
        }
    }
    pub fn enter(&self, s: &Step) -> Self {
        let mut next = self.clone();
        if !self.site.is_empty() {
            next.owners.insert(self.site.clone());
        }
        next.site = s.id().cloned().unwrap_or_default();
        match s {
            Step::If(x) => next.expr(&x.condition),
            Step::Match(x) => next.expr(&x.value),
            Step::Each(x) => next.path(&x.source),
            Step::Ritual(x) => {
                for v in x.arguments.values() {
                    next.value(v);
                }
            }
            Step::Operation(x) => {
                if x.operation == "data.switch" {
                    // `cases`, `else`, and `unknown` are tracked dynamically in
                    // `run_data_switch` for the evaluated `when` clauses and the
                    // chosen arm so untaken arms do not pollute premises; any
                    // other argument keys are still tracked eagerly here.
                    for (k, v) in &x.arguments {
                        if !matches!(k.as_str(), "cases" | "else" | "unknown") {
                            next.value(v);
                        }
                    }
                } else {
                    for v in x.arguments.values() {
                        next.value(v);
                    }
                }
                if let Some(h) = &x.hold {
                    next.value(h);
                }
                if let Some(f) = &x.forecast {
                    next.value(f);
                }
                if let Some(v) = &x.verify {
                    next.value(&json!(v));
                }
            }
            Step::Model(x) => {
                next.value(&json!(x.model));
                if let Some(raw) = x.model.abstain_if.as_deref() {
                    match ritual::parse_expr(raw) {
                        Ok(e) => next.expr(&e),
                        Err(_) => {
                            next.deps.insert("*".into());
                        }
                    }
                }
            }
        }
        next
    }
}

/// Maximum number of distinct `O_PATH` descriptors retained per run in `Ledger`.
/// Beyond this bound, reads still record `(dev, ino, ctime_sec, ctime_nsec)` metadata
/// for S3 verification without exhausting `RLIMIT_NOFILE`.
pub(crate) const MAX_LEDGER_FDS: usize = 256;

/// Normalize a premise file path lexically so aliases like `a`, `./a`, and
/// `sub/../a` map to the same ledger key.
fn normalize_premise_path(path: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    let mut out = PathBuf::new();
    let mut has_root = false;
    let mut normals: Vec<&std::ffi::OsStr> = Vec::new();
    let mut leading_parents = 0usize;
    for comp in Path::new(path).components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                has_root = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normals.pop().is_none() && !has_root {
                    leading_parents += 1;
                }
            }
            Component::Normal(seg) => normals.push(seg),
        }
    }
    for _ in 0..leading_parents {
        out.push("..");
    }
    for seg in normals {
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        ".".to_string()
    } else {
        out.to_string_lossy().into_owned()
    }
}

#[derive(Default)]
pub(crate) struct Ledger {
    edges: BTreeMap<String, Names>,
    files: BTreeMap<String, History>,
    /// Steps were restored from checkpoints, which keep no observations.
    lost: bool,
    /// Distinct `O_PATH` descriptors currently retained by this ledger.
    open_fds: usize,
}

/// The premise recorded when a revived run cannot say what its restored
/// steps read. It is stale from the start: no later read makes it valid.
pub(crate) const LOST_EVIDENCE: &str = "what this run read before it was revived (not kept; run it again)";

struct Observation {
    step: String,
    digest: Option<String>,
    identity: Option<crate::file_reagent::FileIdentity>,
    opath_fd: Option<Arc<std::fs::File>>,
    require_identity: bool,
}

#[derive(Default, PartialEq, Eq)]
enum LastDigest {
    #[default]
    Unset,
    Known(String),
    UnknownRead,
    UnknownMutation,
}

#[derive(Default)]
struct History {
    reads: Vec<Observation>,
    mutations: Vec<Value>,
    drift: bool,
    last: LastDigest,
    last_identity: Option<crate::file_reagent::FileIdentity>,
}

impl Ledger {
    pub fn finish(&mut self, flow: &Flow) {
        if flow.site.is_empty() {
            for owner in &flow.owners {
                self.edges
                    .entry(owner.clone())
                    .or_default()
                    .extend(flow.deps.iter().cloned());
            }
            return;
        }
        self.edges
            .entry(flow.site.clone())
            .or_default()
            .extend(flow.deps.iter().cloned());
        for owner in &flow.owners {
            self.edges
                .entry(owner.clone())
                .or_default()
                .insert(flow.site.clone());
        }
    }
    pub fn lose(&mut self) {
        self.lost = true;
    }
    #[cfg(test)]
    pub fn observe(&mut self, path: String, step: &str, digest: Option<String>) {
        self.observe_with_pin(path, step, digest, None, false);
    }
    pub fn observe_with_pin(
        &mut self,
        path: String,
        step: &str,
        digest: Option<String>,
        pin: Option<(std::fs::File, crate::file_reagent::FileIdentity)>,
        require_identity: bool,
    ) {
        let key = normalize_premise_path(&path);
        let h = self.files.entry(key).or_default();
        let (opath_fd, identity) = match pin {
            Some((f, id)) => {
                // Reuse an existing Arc<File> if this run already pinned the same inode,
                // keeping at most one O_PATH fd per (path, identity) and at most MAX_LEDGER_FDS
                // distinct descriptors per run (falling back cleanly to metadata-only pinning).
                let reused = h
                    .reads
                    .iter()
                    .rev()
                    .find(|o| o.identity.as_ref() == Some(&id))
                    .and_then(|o| o.opath_fd.clone());
                let fd_opt = if reused.is_some() {
                    reused
                } else if self.open_fds < MAX_LEDGER_FDS {
                    self.open_fds += 1;
                    Some(Arc::new(f))
                } else {
                    drop(f);
                    None
                };
                (fd_opt, Some(id))
            }
            None => (None, None),
        };
        let identity_drifted =
            h.last_identity.is_some() && identity.is_some() && h.last_identity != identity;
        let current = match &digest {
            Some(d) => LastDigest::Known(d.clone()),
            None => LastDigest::UnknownRead,
        };
        if !h.reads.is_empty() {
            h.drift |= h.last != current
                || matches!(h.last, LastDigest::UnknownMutation)
                || identity_drifted;
        }
        h.last = current;
        if identity.is_some() {
            h.last_identity = identity.clone();
        }
        h.reads.push(Observation {
            step: step.into(),
            digest,
            identity,
            opath_fd,
            require_identity,
        });
    }
    pub fn mutate(&mut self, path: &str, step: &str, op: &str, out: &Value) {
        let key = normalize_premise_path(path);
        if let Some(h) = self.files.get_mut(&key) {
            let digest = out["sha256"].as_str().map(str::to_owned);
            match &digest {
                Some(d) => h.last = LastDigest::Known(d.clone()),
                None => {
                    h.last = LastDigest::UnknownMutation;
                    h.drift = true;
                }
            }
            h.last_identity = None;
            h.mutations
                .push(json!({"step":step,"operation":op,"digest":digest}));
        }
    }
    #[cfg(test)]
    pub fn snapshot(&self, flow: &Flow, forced: bool) -> BTreeMap<String, Value> {
        self.snapshot_with_fds(flow, forced).0
    }
    pub fn snapshot_with_fds(
        &self,
        flow: &Flow,
        forced: bool,
    ) -> (BTreeMap<String, Value>, std::collections::HashMap<String, std::fs::File>) {
        let mut needed = Names::new();
        let mut todo: Vec<_> = flow.deps.iter().collect();
        while let Some(step) = todo.pop() {
            if needed.insert(step.clone()) {
                if let Some(parents) = self.edges.get(step) {
                    todo.extend(parents);
                }
            }
        }
        // A literal action may be justified by the whole preceding frame.
        let all = forced
            || needed.is_empty()
            || needed.contains("*")
            || needed.iter().any(|s| !self.edges.contains_key(s));
        let mut pins = BTreeMap::new();
        let mut fds = std::collections::HashMap::new();
        for (path, h) in &self.files {
            let relevant: Vec<_> = h
                .reads
                .iter()
                .filter(|obs| all || needed.contains(&obs.step))
                .collect();
            let Some(first_rel) = relevant.first().copied() else {
                continue;
            };
            let expected = &first_rel.digest;
            let expected_id = &first_rel.identity;
            let require_id = first_rel.require_identity;
            let stale = h.drift
                || expected.is_none()
                || (require_id && expected_id.is_none())
                || relevant.iter().any(|obs| {
                    &obs.digest != expected
                        || (expected_id.is_some()
                            && obs.identity.is_some()
                            && &obs.identity != expected_id)
                });
            let obs_pairs: Vec<(&str, &Option<String>)> =
                h.reads.iter().map(|o| (o.step.as_str(), &o.digest)).collect();
            let mut pin_val = json!({
                "first": h.reads[0].digest,
                "expected": expected,
                "steps": h.reads.iter().map(|o| &o.step).collect::<Vec<_>>(),
                "observations": obs_pairs,
                "mutations": h.mutations,
                "drift": h.drift,
                "stale": stale,
                "unpinned": expected.is_none(),
            });
            if require_id {
                pin_val["pin_version"] = json!(2);
            }
            if let Some(sha) = expected.as_deref() {
                pin_val["sha256"] = json!(sha);
            }
            if let Some(id) = expected_id {
                pin_val["dev"] = json!(id.dev);
                pin_val["ino"] = json!(id.ino);
                pin_val["ctime_sec"] = json!(id.ctime_sec);
                pin_val["ctime_nsec"] = json!(id.ctime_nsec);
            }
            if let Some(fd) = first_rel.opath_fd.as_ref().and_then(|f| f.try_clone().ok()) {
                fds.insert(path.clone(), fd);
            }
            pins.insert(path.clone(), pin_val);
        }
        if self.lost {
            pins.insert(
                LOST_EVIDENCE.into(),
                json!({"first":null,"expected":null,"steps":[],"observations":[],"mutations":[],
                "drift":false,"stale":true,"unpinned":true,"lost":true}),
            );
        }
        (pins, fds)
    }
}

#[test]
fn drift_is_sticky_and_mutation_does_not_erase_shared_support() {
    let mut l = Ledger::default();
    for step in ["before", "after"] {
        l.finish(&Flow {
            site: step.into(),
            ..Default::default()
        });
    }
    let flow = Flow {
        deps: Names::from(["before".into(), "after".into()]),
        ..Default::default()
    };
    l.observe("f".into(), "before", Some("a".into()));
    l.observe("f".into(), "after", Some("b".into()));
    l.observe("f".into(), "after", Some("a".into()));
    assert_eq!(l.snapshot(&flow, false)["f"]["stale"], true);
    l.observe("missing".into(), "after", None);
    assert_eq!(l.snapshot(&flow, false)["missing"]["unpinned"], true);
}

#[test]
fn post_mutation_read_does_not_replace_earlier_dependencies() {
    let mut ledger = Ledger::default();
    for site in ["before", "after"] {
        ledger.finish(&Flow {
            site: site.to_owned(),
            ..Default::default()
        });
    }
    ledger.observe("f".into(), "before", Some("a".into()));
    ledger.mutate("f", "edit", "file.write_text", &json!({"sha256":"b"}));
    ledger.observe("f".into(), "after", Some("b".into()));
    let mut flow = Flow::default();
    flow.deps.insert("after".into());
    let fresh = ledger.snapshot(&flow, false);
    assert_eq!(fresh["f"]["expected"], "b");
    assert_eq!(fresh["f"]["stale"], false);
    flow.deps.insert("before".into());
    assert_eq!(ledger.snapshot(&flow, false)["f"]["stale"], true);
}

#[test]
fn nested_match_loop_and_child_inherit_premises() {
    let mut ledger = Ledger::default();
    let mut flow = Flow::default();
    for site in ["choice", "list", "binding", "unrelated"] {
        ledger.finish(&Flow {
            site: site.into(),
            ..Default::default()
        });
        ledger.observe(site.into(), site, Some("digest".into()));
    }
    flow = flow.enter(&Step::Match(plan::MatchBranch {
        id: Some("gate".into()),
        value: ritual::parse_expr("steps.choice.output.text").unwrap(),
        value_source: "steps.choice.output.text".into(),
        cases: Default::default(),
        otherwise: vec![],
    }));
    flow = flow.enter(&Step::Each(plan::Each {
        id: Some("loop".into()),
        variable: "item".into(),
        source: vec!["steps".into(), "list".into(), "output".into()],
        literal: None,
        steps: vec![],
        keep_going: false,
        parallel: 1,
        keep: None,
    }));
    flow = flow.enter(&Step::Ritual(plan::Ritual {
        id: Some("call".into()),
        ritual: "child".into(),
        version: Some(1),
        hash: None,
        arguments: BTreeMap::from([("text".into(), json!("${steps.binding.output.text}"))]),
        forbid_hearsay: false,
    }));
    let pins = ledger.snapshot(&flow, false);
    assert_eq!(pins.len(), 3);
    assert!(!pins.contains_key("unrelated"));
}

#[test]
fn ledger_caps_open_opath_fds_while_preserving_identity_metadata() {
    let dir = crate::store::test_support::TempDir::new("summonr-ledger-fd-cap");
    let mut ledger = Ledger::default();
    let total = MAX_LEDGER_FDS + 10;
    for i in 0..total {
        let p = dir.join(format!("f-{i}.txt"));
        std::fs::write(&p, format!("data-{i}")).unwrap();
        let path_str = p.to_str().unwrap().to_string();
        let pin = crate::file_reagent::open_path_pin(&path_str);
        assert!(pin.is_some());
        ledger.observe_with_pin(path_str, "s", Some(format!("sha-{i}")), pin, true);
    }
    assert_eq!(ledger.open_fds, MAX_LEDGER_FDS);
    let (pins, fds) = ledger.snapshot_with_fds(&Flow::default(), true);
    assert_eq!(pins.len(), total);
    assert!(fds.len() <= MAX_LEDGER_FDS);
    for pin in pins.values() {
        assert_eq!(pin["stale"], false);
        assert_eq!(pin["pin_version"], 2);
        assert!(pin["ino"].is_u64());
    }
}

#[test]
fn bb_r19_0003_premises_normalization_absent_sha_abstain_if_and_anonymous_finish() {
    // 1. Path normalization + absent sha256 mutation must not mask drift.
    let mut ledger = Ledger::default();
    for site in ["r1", "r2"] {
        ledger.finish(&Flow {
            site: site.into(),
            ..Default::default()
        });
    }
    ledger.observe("a".into(), "r1", Some("d1".into()));
    ledger.mutate("./a", "del", "file.delete", &json!({}));
    ledger.observe("sub/../a".into(), "r2", None);
    let mut flow = Flow::default();
    flow.deps.insert("r1".into());
    let pins = ledger.snapshot(&flow, false);
    assert_eq!(pins.len(), 1);
    assert_eq!(pins["a"]["drift"], true);
    assert_eq!(pins["a"]["stale"], true);

    // 2. abstain_if parse error fails closed with "*".
    let model_spec: ritual::ModelStep = serde_json::from_value(json!({
        "prompt": "hi",
        "abstain_if": "((( invalid expr"
    }))
    .unwrap();
    let model_step = Step::Model(plan::Model {
        id: Some("m".into()),
        model: model_spec,
        retry: 0,
        fallback: vec![],
        forbid_hearsay: false,
    });
    let entered = Flow::default().enter(&model_step);
    assert!(entered.deps.contains("*"));

    // 3. Anonymous block (empty site) propagates deps to owners in Ledger::finish.
    let mut l2 = Ledger::default();
    l2.finish(&Flow {
        site: "read_a".into(),
        ..Default::default()
    });
    l2.observe("x".into(), "read_a", Some("h1".into()));
    let mut anon = Flow::default();
    anon.owners.insert("outer".into());
    anon.deps.insert("read_a".into());
    l2.finish(&anon);
    let mut outer_flow = Flow::default();
    outer_flow.deps.insert("outer".into());
    let pins2 = l2.snapshot(&outer_flow, false);
    assert!(pins2.contains_key("x"));

    // 4. data.switch tracks non-arm arguments eagerly while leaving cases/else/unknown to dynamic execution.
    let switch_step = Step::Operation(plan::Operation {
        id: Some("sw".into()),
        operation: "data.switch".into(),
        arguments: BTreeMap::from([
            ("extra".into(), json!("${steps.read_a.output.text}")),
            ("else".into(), json!("${steps.unused.output.text}")),
        ]),
        hold: None,
        verify: None,
        unbound: false,
        open_target: false,
        petition_ttl: None,
        forecast: None,
        retry: 0,
        fallback: vec![],
        forbid_hearsay: false,
    });
    let sw_flow = Flow::default().enter(&switch_step);
    assert!(sw_flow.deps.contains("read_a"));
    assert!(!sw_flow.deps.contains("unused"));
}
