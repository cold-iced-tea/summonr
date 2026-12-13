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
                    self.value(v);
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.value(v);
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
                if x.operation != "data.switch" {
                    for v in x.arguments.values() {
                        next.value(v);
                    }
                }
                if let Some(h) = &x.hold {
                    next.value(h);
                }
                if let Some(v) = &x.verify {
                    next.value(&json!(v));
                }
            }
            Step::Model(x) => {
                next.value(&json!(x.model));
                if let Some(e) = x
                    .model
                    .abstain_if
                    .as_deref()
                    .and_then(|s| ritual::parse_expr(s).ok())
                {
                    next.expr(&e);
                }
            }
        }
        next
    }
}

#[derive(Default)]
pub(crate) struct Ledger {
    edges: BTreeMap<String, Names>,
    files: BTreeMap<String, History>,
    /// Steps were restored from checkpoints, which keep no observations.
    lost: bool,
}

/// The premise recorded when a revived run cannot say what its restored
/// steps read. It is stale from the start: no later read makes it valid.
pub(crate) const LOST_EVIDENCE: &str = "what this run read before it was revived (not kept; run it again)";

#[derive(Default)]
struct History {
    reads: Vec<(String, Option<String>)>,
    mutations: Vec<Value>,
    drift: bool,
    last: Option<String>,
}

impl Ledger {
    pub fn finish(&mut self, flow: &Flow) {
        if flow.site.is_empty() {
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
    pub fn observe(&mut self, path: String, step: &str, digest: Option<String>) {
        let h = self.files.entry(path).or_default();
        h.drift |= !h.reads.is_empty() && h.last != digest;
        h.last = digest.clone();
        h.reads.push((step.into(), digest));
    }
    pub fn mutate(&mut self, path: &str, step: &str, op: &str, out: &Value) {
        if let Some(h) = self.files.get_mut(path) {
            h.last = out["sha256"].as_str().map(str::to_owned);
            h.mutations
                .push(json!({"step":step,"operation":op,"digest":h.last}));
        }
    }
    pub fn snapshot(&self, flow: &Flow, forced: bool) -> BTreeMap<String, Value> {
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
        for (path, h) in &self.files {
            let relevant: Vec<_> = h
                .reads
                .iter()
                .filter(|(step, _)| all || needed.contains(step))
                .collect();
            let Some((_, expected)) = relevant.first().copied() else {
                continue;
            };
            let stale =
                h.drift || expected.is_none() || relevant.iter().any(|(_, d)| d != expected);
            pins.insert(
                path.clone(),
                json!({"first":h.reads[0].1,"expected":expected,
                "steps":h.reads.iter().map(|x|&x.0).collect::<Vec<_>>(),
                "observations":h.reads,"mutations":h.mutations,"drift":h.drift,"stale":stale,
                "unpinned":expected.is_none()}),
            );
        }
        if self.lost {
            pins.insert(
                LOST_EVIDENCE.into(),
                json!({"first":null,"expected":null,"steps":[],"observations":[],"mutations":[],
                "drift":false,"stale":true,"unpinned":true,"lost":true}),
            );
        }
        pins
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
    }));
    let pins = ledger.snapshot(&flow, false);
    assert_eq!(pins.len(), 3);
    assert!(!pins.contains_key("unrelated"));
}
