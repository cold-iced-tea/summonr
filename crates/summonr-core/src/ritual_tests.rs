use super::*;

fn no_ritual(_: &str, _: Option<u32>) -> Option<Resolved> {
    None
}

fn validate_def(def: &Ritual) -> Result<Vec<Effect>, Vec<String>> {
    validate(def, &no_ritual, &crate::reagent::tool, 3)
}

fn validate_yaml(src: &str) -> Result<Vec<Effect>, Vec<String>> {
    validate_def(&parse_file(src).unwrap())
}

fn prepare_and_validate_yaml(src: &str) -> Result<Vec<Effect>, Vec<String>> {
    let mut def = parse_file(src).unwrap();
    prepare(&mut def, std::path::Path::new("."), &no_ritual).unwrap();
    validate_def(&def)
}


#[cfg(test)]
mod core_tests {
    #[test]
    fn legacy_mana_name_is_refused_with_a_fix_in_yaml_and_json() {
        use std::path::Path;

        let yaml = "ritual: budget\nessence: {requests: 0}\nsteps: []\n";
        let json = r#"{"ritual":"budget","essence":{"requests":0},"steps":[]}"#;
        for (path, old) in [("budget.yaml", yaml), ("budget.json", json)] {
            let message = super::parse_definition(Path::new(path), old).unwrap_err();
            assert!(message.contains("Rename `essence:` to `mana:`"), "{message}");
            let valid = super::parse_definition(Path::new(path), &old.replace("essence", "mana")).unwrap();
            assert_eq!(valid.mana.requests, Some(0));
        }
    }

    use super::*;
    use super::coerce;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    struct E(Value);
    impl Env for E {
        fn lookup(&self, path: &[String]) -> Result<Value, String> {
            if path.first().map(String::as_str) == Some("steps")
                && path.get(2).map(String::as_str) == Some("output")
            {
                if let Some(step) = path.get(1).and_then(|id| self.0.get("steps")?.get(id)) {
                    if step.get("status").and_then(Value::as_str) == Some("skipped") {
                        return Ok(Value::Null);
                    }
                }
            }
            descend(self.0.clone(), path, path)
        }
    }

    fn obj_decl(schema: Option<Value>) -> InputDecl {
        let mut d = json!({"type": "object"});
        if let Some(s) = schema {
            d["schema"] = s;
        }
        serde_json::from_value(d).unwrap()
    }

    #[test]
    fn string_helpers_are_pure_strict_and_typed() {
        let env = E(json!({"item": {"claim": "  TODO: Maybe a bug  ", "line": "// note", "n": 3, "none": null}}));
        let t = |src: &str| eval(&parse_expr(src).unwrap(), &env).unwrap();
        assert_eq!(t("lower(item.claim)"), json!("  todo: maybe a bug  "));
        assert_eq!(t("upper('ab')"), json!("AB"));
        assert_eq!(t("trim(item.claim)"), json!("TODO: Maybe a bug"));
        assert_eq!(t("contains(lower(item.claim), 'maybe')"), json!(true));
        assert_eq!(t("starts_with(trim(item.line), '//')"), json!(true));
        assert_eq!(t("ends_with(item.line, 'note') and not contains(item.line, 'x')"), json!(true));
        assert_eq!(t("contains('', '')"), json!(true));
        // No implicit coercion: a number, a null or a list is an error.
        for bad in ["lower(item.n)", "trim(item.none)", "contains(item.line, 3)", "starts_with(item.n, '3')"] {
            let err = eval(&parse_expr(bad).unwrap(), &env).unwrap_err();
            assert!(err.contains("must be a string"), "{bad}: {err}");
        }
        // Unknown functions, wrong arity and stray commas fail to parse.
        assert!(parse_expr("shout(item.line)").unwrap_err().contains("unknown function `shout`"));
        assert!(parse_expr("lower(item.line, 'x')").unwrap_err().contains("takes 1 argument"));
        assert!(parse_expr("contains(item.line)").unwrap_err().contains("takes 2 arguments"));
        assert!(parse_expr("lower(item.line").is_err());
        assert!(parse_expr("item.a, item.b").is_err());
        // Calls count toward the token limit like everything else.
        assert!(parse_expr(&format!("{}x{}", "lower(".repeat(100), ")".repeat(100))).unwrap_err().contains("256 tokens"));
        let mut refs = Vec::new();
        expr_refs(&parse_expr("contains(lower(item.claim), params.word)").unwrap(), &mut refs);
        assert_eq!(refs, vec![vec!["item".to_string(), "claim".into()], vec!["params".to_string(), "word".into()]]);
    }

    #[test]
    fn string_helpers_are_checked_statically() {
        let errs = validate_yaml(
            r#"
ritual: r
inputs:
  count: {type: integer}
  name: {type: string}
reagents:
  data: {select: [assert]}
steps:
  - if: lower(inputs.count) == "x"
    then:
      - {id: a, operation: data.assert, arguments: {condition: true}}
  - if: contains(inputs.name, inputs.count)
    then:
      - {id: b, operation: data.assert, arguments: {condition: true}}
  - if: lower(inputs.name)
    then:
      - {id: c, operation: data.assert, arguments: {condition: true}}
  - if: starts_with(trim(inputs.name), "x") and upper(inputs.name) != "Y"
    then:
      - {id: d, operation: data.assert, arguments: {condition: true}}
"#,
        ).unwrap_err();
        assert_eq!(errs.iter().filter(|e| e.contains("argument 1 of `lower` has type integer, expected string")).count(), 1, "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("argument 2 of `contains` has type integer, expected string")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("condition has type string, expected boolean")), "{errs:?}");
        assert_eq!(errs.len(), 3, "{errs:?}");
    }

    #[test]
    fn lists_in_plus_and_count_evaluate() {
        let env = E(json!({"item": {"kind": "bug", "n": 2, "path": "a/b", "flag": true}, "params": {"files": "|a/b|c|"},
                           "steps": {"stale": {"output": []}, "x": {"output": ["a"]}}}));
        let t = |src: &str| eval(&parse_expr(src).unwrap(), &env).unwrap();
        assert_eq!(t(r#"item.kind in ["bug", "bypass"]"#), json!(true));
        assert_eq!(t(r#"item.kind in ["ok"]"#), json!(false));
        assert_eq!(t("2.0 in [1, item.n]"), json!(true));
        assert_eq!(t(r#""|" + item.path + "|" in params.files"#), json!(true));
        assert_eq!(t(r#""x" + "y" + "z""#), json!("xyz"));
        assert_eq!(t("steps.stale.output == []"), json!(true));
        assert_eq!(t("steps.x.output != []"), json!(true));
        assert_eq!(t("[item.n, [1]]"), json!([2, [1]]));
        assert_eq!(t("count(steps.x.output) > 0"), json!(true));
        assert_eq!(t("count(item)"), json!(4));
        assert_eq!(t("count('é🙂')"), json!(2));
        assert_eq!(t("not item.kind in ['bug'] or 1 in []"), json!(false));
        // Exponents still lex as numbers; `+` elsewhere is the operator.
        assert_eq!(t("1e+3 == 1000"), json!(true));
        let err = |src: &str| eval(&parse_expr(src).unwrap(), &env).unwrap_err();
        assert!(err("item.n + 1 == 3").contains("for numbers use data.arithmetic"));
        assert!(err("item.kind + item.flag == 'x'").contains("`+` joins strings only; `item.flag` is a boolean"));
        assert!(err("item.n in item.kind").contains("`in` on a string needs a string on the left"));
        assert!(err("'a' in item.n").contains("`in` needs a list or a string on the right"));
        assert!(err("count(item.n) > 0").contains("`count` takes a list, an object or a string"));
        let msg = err(r#"contains(steps.x.output, "a")"#);
        assert!(msg.starts_with(r#"for list membership write `"a" in steps.x.output`"#), "{msg}");
        // Wrong guesses name the right form when parsing.
        let perr = |src: &str| parse_expr(src).unwrap_err();
        assert!(perr("item.n - 1 > 0").contains("for numbers use data.arithmetic"));
        assert!(perr("item.n * 2 > 0").contains("for numbers use data.arithmetic"));
        // `x not in y` is `not (x in y)`, binding like `in`.
        assert_eq!(parse_expr("item.kind not in ['bug']").unwrap(), parse_expr("not (item.kind in ['bug'])").unwrap());
        assert_eq!(t("item.kind not in ['bug'] or 'x' not in item.kind"), json!(true));
        assert_eq!(t("item.kind not in []"), json!(true));
        assert_eq!(t(r#""|" + item.path + "|" not in params.files"#), json!(false));
        assert!(err("'a' not in item.n").contains("`in` needs a list or a string on the right"));
        assert!(perr("len(item) > 0").contains("did you mean `count`?"));
        assert!(perr("[1, 2").contains("missing `]`"));
        assert!(parse_expr("item in").is_err());
        let mut refs = Vec::new();
        expr_refs(&parse_expr("[item.a] != [] and item.b + 'x' in params.c").unwrap(), &mut refs);
        assert_eq!(refs.len(), 3, "{refs:?}");
    }

    #[test]
    fn expression_caps_hold_for_lists_and_plus() {
        // Deeply nested list literals hit the token cap before any recursion matters.
        let deep = format!("{}1{} == 1", "[".repeat(200), "]".repeat(200));
        assert!(parse_expr(&deep).unwrap_err().contains("256 tokens"));
        let nested = format!("{}1{} != []", "[".repeat(100), "]".repeat(100));
        assert!(parse_expr(&nested).is_ok());
        // `+` cannot build text past the data limit.
        let big = "x".repeat(600_000);
        let env = E(json!({"item": big}));
        let e = parse_expr("item + item == ''").unwrap();
        let msg = eval_with_limit(&e, &env, 1 << 20).unwrap_err();
        assert!(msg.contains("text built with `+`") && msg.contains("limits.data_bytes"), "{msg}");
        assert!(eval_with_limit(&e, &env, 2 << 20).is_ok());
        // A list literal is capped by total size as it is built: 125 copies of a
        // large item never materialise.
        let many = format!("[{}] == []", vec!["item"; 125].join(", "));
        let e = parse_expr(&many).unwrap();
        let msg = eval_with_limit(&e, &env, 1 << 20).unwrap_err();
        assert!(msg.contains("list built with `[...]`") && msg.contains("limits.data_bytes"), "{msg}");
        // Nested lists count toward their parent.
        let nested = parse_expr("[[item], [item]] == []").unwrap();
        assert!(eval_with_limit(&nested, &env, 1 << 20).unwrap_err().contains("list built with `[...]`"));
        assert!(eval_with_limit(&parse_expr("[[item]] == []").unwrap(), &env, 1 << 20).is_ok());
    }

    #[test]
    fn plus_in_a_filter_predicate_is_capped_per_item() {
        // 10,000 items whose predicate builds strings: each joined string is capped by
        // the data limit, so the predicate cannot grow memory without bound.
        let values: Vec<String> = (0..10_000).map(|i| format!("v{i}")).collect();
        let args = json!({"values": values, "predicate": r#""|" + item + "|" in params.s"#, "params": {"s": "|v7|v9999|"}});
        let out = summonr_ritual::stdlib::collection_with_limit("filter", &args, None, 1 << 20).unwrap();
        assert_eq!(out, json!(["v7", "v9999"]));
        let big = "y".repeat(40_000);
        let args = json!({"values": [big.clone(), big], "predicate": "item + item + item != ''"});
        let err = summonr_ritual::stdlib::collection_with_limit("filter", &args, None, 65_536).unwrap_err();
        assert!(format!("{err:?}").contains("text built with `+`"), "{err:?}");
    }

    #[test]
    fn lists_in_plus_and_count_are_checked_statically() {
        let ok = parse_file(
            r#"
ritual: r
inputs:
  kinds: {type: list, schema: {type: array, items: {type: string}}}
  name: {type: string}
reagents:
  data: {select: [assert, filter]}
steps:
  - id: hit
    operation: data.filter
    arguments:
      values: "${inputs.kinds}"
      predicate: 'item in ["bug", "bypass"] and "|" + item + "|" in params.name'
      params: {name: "${inputs.name}"}
  - if: count(steps.hit) > 0 and steps.hit != [] and inputs.name in inputs.kinds
    then:
      - {id: a, operation: data.assert, arguments: {condition: true}}
"#,
        )
        .unwrap();
        let (_, warnings) = validate_with_warnings(&ok, &no_ritual, &crate::reagent::tool, 3).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let errs = validate_yaml(
            r#"
ritual: r
inputs:
  kinds: {type: list, schema: {type: array, items: {type: string}}}
  n: {type: integer}
reagents:
  data: {select: [assert]}
steps:
  - if: inputs.n + 1 > 2
    then: [{id: a, operation: data.assert, arguments: {condition: true}}]
  - if: contains(inputs.kinds, "bug")
    then: [{id: b, operation: data.assert, arguments: {condition: true}}]
  - if: inputs.n in inputs.kinds
    then: [{id: c, operation: data.assert, arguments: {condition: true}}]
  - if: '"a" in inputs.n'
    then: [{id: d, operation: data.assert, arguments: {condition: true}}]
  - if: count(inputs.n) > 0
    then: [{id: e, operation: data.assert, arguments: {condition: true}}]
  - if: inputs.n not in inputs.kinds
    then: [{id: g, operation: data.assert, arguments: {condition: true}}]
  - if: count(inputs.kinds) + "x" == "1"
    then: [{id: f, operation: data.assert, arguments: {condition: true}}]
"#,
        )
        .unwrap_err();
        let has = |s: &str| errs.iter().any(|e| e.contains(s));
        assert!(has("`+` joins strings only; for numbers use data.arithmetic"), "{errs:?}");
        assert!(has(r#"for list membership write `"bug" in inputs.kinds`; `contains` takes strings"#), "{errs:?}");
        assert!(has("`inputs.n` has type integer and can never be in list of string"), "{errs:?}");
        assert!(has("`in` needs a list or a string on the right; `inputs.n` has type integer"), "{errs:?}");
        assert!(has("`count` takes a list, an object or a string; `inputs.n` has type integer"), "{errs:?}");
        assert_eq!(errs.iter().filter(|e| e.contains("can never be in list of string")).count(), 2, "{errs:?}");
        assert_eq!(errs.len(), 7, "{errs:?}");
    }

    #[test]
    fn unknown_arguments_name_what_the_operation_takes() {
        let errs = validate_yaml(
            r#"
ritual: r
inputs:
  name: {type: string}
reagents:
  data: {select: [starts_with, slice, lines]}
steps:
  - id: s
    operation: data.starts_with
    arguments: {value: "${inputs.name}", prefix: "x"}
  - id: l
    operation: data.slice
    arguments: {values: [1, 2], start: 0, ends: 1}
  - id: n
    operation: data.lines
    arguments: {txt: "a", from: 1}
  - id: p
    operation: data.starts_with
    arguments: {prefix: "x"}
"#,
        )
        .unwrap_err();
        let has = |s: &str| errs.iter().any(|e| e.contains(s));
        assert!(has(r#"unknown argument "value"; data.starts_with takes text, prefix; did you mean "text"?"#), "{errs:?}");
        assert!(has(r#"unknown argument "ends"; data.slice takes values, start; optional: end; did you mean "end"?"#), "{errs:?}");
        assert!(has(r#"unknown arguments "from", "txt"; data.lines takes text; optional: number_from; did you mean "text" for "txt"?"#), "{errs:?}");
        assert!(has(r#"step p: missing required argument "text"; data.starts_with takes text, prefix"#), "{errs:?}");
        // A missing argument alone still lists what the operation takes.
        let errs = validate_yaml(
            "ritual: r\nreagents:\n  data: {select: [trim]}\nsteps:\n  - {id: t, operation: data.trim, arguments: {}}\n",
        )
        .unwrap_err();
        assert!(errs.iter().any(|e| e.ends_with(r#"missing required argument "text"; data.trim takes text"#)), "{errs:?}");
    }

    #[test]
    fn value_and_path_parts_carry_model_taint_to_write_targets() {
        let base = r#"
ritual: taint
model: mock/keyword
reagents:
  data: {select: [OP]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {p: {type: string}}, required: [p]}}
  - id: shaped
    operation: data.OP
    arguments: ARGS
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "PATH", text: "ok"}
"#;
        for (op, args, path) in [
            ("path_parts", r#"{path: "${steps.ask.output.p}"}"#, "${steps.shaped.output.leaf}"),
            ("value", r#"{value: {p: "${steps.ask.output.p}"}}"#, "${steps.shaped.output.p}"),
            ("value", r#"{value: "${steps.ask.output.p}"}"#, "${steps.shaped.output}"),
        ] {
            let src = base.replace("OP", op).replace("ARGS", args).replace("PATH", path);
            let errs = prepare_and_validate_yaml(&src).unwrap_err();
            assert!(
                errs.iter().any(|e| e.contains("the write target depends on model output")),
                "{op} {args}: {errs:?}"
            );
            let open = src.replace("operation: file.write_text", "operation: file.write_text\n    open_target: true");
            prepare_and_validate_yaml(&open).unwrap();
        }
        // A literal through data.value is not tainted.
        let clean = base
            .replace("OP", "value")
            .replace("ARGS", r#"{value: {p: "notes.md"}}"#)
            .replace("PATH", "${steps.shaped.output.p}");
        prepare_and_validate_yaml(&clean).unwrap();
    }

    #[test]
    fn new_expression_forms_carry_model_taint_through_branches() {
        // A value made inside a branch whose condition reads model output is
        // model-derived, whichever new form the condition uses.
        let base = r#"
ritual: branch
model: mock/keyword
reagents:
  data: {select: [value]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {p: {type: string}}, required: [p]}}
  - if: 'COND'
    then:
      - id: name
        operation: data.value
        arguments: {value: notes.md}
      - id: w
        operation: file.write_text
        arguments: {root: /tmp/notes, path: "${steps.name.output}", text: "ok"}
"#;
        for cond in [
            r#"steps.ask.output.p + "x" == "yx""#,
            r#"steps.ask.output.p in ["a", "b"]"#,
            r#""a" in [steps.ask.output.p]"#,
            r#"count(steps.ask.output.p) > 0"#,
            r#"steps.ask.output.p not in ["a", "b"]"#,
        ] {
            let errs = prepare_and_validate_yaml(&base.replace("COND", cond)).unwrap_err();
            assert!(errs.iter().any(|e| e.contains("the write target depends on model output")), "{cond}: {errs:?}");
        }
        prepare_and_validate_yaml(&base.replace("COND", r#""a" + "b" in ["ab"]"#)).unwrap();
    }

    #[test]
    fn coalesce_with_a_non_null_element_is_not_nullable() {
        let def = parse_file(
            r#"
ritual: r
inputs:
  text: {type: string}
  flag: {type: boolean}
reagents:
  data: {select: [index_of, coalesce, range, trim]}
steps:
  - id: at
    operation: data.index_of
    arguments: {values: ["a", "b"], needle: "${inputs.text}"}
  - if: inputs.flag
    then:
      - id: t
        operation: data.trim
        arguments: {text: "${inputs.text}"}
  - id: pos
    operation: data.coalesce
    arguments: {values: ["${steps.at.output}", 0]}
  - id: name
    operation: data.coalesce
    arguments: {values: ["${steps.t.output}", "${inputs.text}", ""]}
  - id: first
    operation: data.coalesce
    arguments: {values: [null, 3, "${steps.t.output}"]}
  - id: mixed
    operation: data.coalesce
    arguments: {values: ["${steps.t.output}", 0]}
  - id: maybe
    operation: data.coalesce
    arguments: {values: ["${steps.at.output}", null]}
  - id: dynamic
    operation: data.coalesce
    arguments: {values: ["${steps.at.output}"]}
  - id: nums
    operation: data.range
    arguments: {start: 0, end: "${steps.pos.output}"}
return:
  pos: "${steps.pos.output}"
  name: "${steps.name.output}"
  first: "${steps.first.output}"
  mixed: "${steps.mixed.output}"
  maybe: "${steps.maybe.output}"
  dynamic: "${steps.dynamic.output}"
"#,
        )
        .unwrap();
        let (_, types, _) = validate_with_return_types_cfg(&def, &no_ritual, &crate::util::Config::default(), 3).unwrap();
        assert_eq!(types["pos"], "integer", "{types:?}");
        assert_eq!(types["name"], "string", "{types:?}");
        // Elements after the first certain one can never be chosen.
        assert_eq!(types["first"], "integer", "{types:?}");
        // Non-null, but the candidates disagree.
        assert_eq!(types["mixed"], "any", "{types:?}");
        assert_eq!(types["maybe"], "nullable integer", "{types:?}");
        assert_eq!(types["dynamic"], "nullable integer", "{types:?}");
    }

    #[test]
    fn a_grant_under_a_directory_covers_roots_beneath_it_and_narrows_to_them() {
        let g = |reagent: &str, on: &[(&str, &str)]| Grant {
            reagent: reagent.into(),
            action: "read_text".into(),
            on: on.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            into: BTreeMap::new(),
            ..Default::default()
        };
        let under = g("file", &[("under", "/home/u/Work")]);
        for root in ["/home/u/Work", "/home/u/Work/a", "/home/u/Work/a/b/", "/home/u//Work/a"] {
            assert!(under.covers(&g("file", &[("root", root)])), "{root}");
        }
        for root in ["/home/u/Work-other", "/home/u", "/home/u/Work/../x", "/home/u/Work/./a", "Work/a", "/"] {
            assert!(!under.covers(&g("file", &[("root", root)])), "{root}");
        }
        // Only directory-rooted reagents read `under` as a directory.
        assert!(!g("http", &[("under", "/home/u/Work")]).covers(&g("http", &[("root", "/home/u/Work/a")])));
        assert!(g("sight", &[("under", "/p")]).covers(&g("sight", &[("root", "/p/q")])));
        // Narrowing keeps the exact root, so run-time checks compare roots only.
        let need = [g("file", &[("root", "/home/u/Work/a")])];
        assert_eq!(intersect_grants(std::slice::from_ref(&under), &need), need.to_vec());
        assert!(intersect_grants(std::slice::from_ref(&under), &[g("file", &[("root", "/etc")])]).is_empty());
        // Two directories meet at the deeper one, or not at all.
        let deeper = g("file", &[("under", "/home/u/Work/a")]);
        assert_eq!(intersect_grants(std::slice::from_ref(&under), std::slice::from_ref(&deeper)), vec![deeper.clone()]);
        assert!(intersect_grants(&[deeper], &[g("file", &[("under", "/home/u/Work/b")])]).is_empty());
        assert!(root_is_under("/a/b", "/a") && !root_is_under("/ab", "/a") && !root_is_under("/a", "/a/b"));
    }

    #[test]
    fn a_model_step_routes_within_a_static_set() {
        let base = |model: Value| {
            parse_file(&serde_json::to_string(&json!({
                "ritual": "route",
                "inputs": {"size": {"type": "string"}, "n": {"type": "integer"}},
                "mana": {"requests": 1},
                "steps": [{"id": "c", "model": model}],
                "return": {"out": "${steps.c.output}"}
            })).unwrap())
            .unwrap()
        };
        let good = base(json!({"one_of": ["mock/fast", "ollama/big", "mycli/default"], "choose": "${inputs.size}", "prompt": "hi"}));
        let effects = validate_def(&good).unwrap();
        assert_eq!(effects[0].what, "one of mock/fast, ollama/big, mycli/default");
        // Every member is a model site, so fingerprints, rehearsal and assays see them all.
        let sites = model_sites(&good, &no_ritual, Some("mock/override"));
        assert_eq!(sites, ["mock/fast", "ollama/big", "mycli/default"].iter().map(std::string::ToString::to_string).collect());
        // The new fields are omitted when unused, so existing hashes are unchanged.
        let plain = base(json!({"name": "mock/fast", "prompt": "hi"}));
        let text = canonical_json(&plain).clone();
        assert!(!text.contains("one_of") && !text.contains("choose"), "{text}");
        for (model, why) in [
            (json!({"one_of": ["mock/a"], "prompt": "hi"}), "needs `choose`"),
            (json!({"choose": "${inputs.size}", "prompt": "hi"}), "`choose` needs `one_of`"),
            (json!({"name": "mock/a", "one_of": ["mock/a"], "choose": "${inputs.size}", "prompt": "hi"}), "either `name` or `one_of`"),
            (json!({"one_of": [], "choose": "${inputs.size}", "prompt": "hi"}), "at least one model"),
            (json!({"one_of": ["mock/a", "mock/a"], "choose": "${inputs.size}", "prompt": "hi"}), "twice"),
            (json!({"one_of": ["nobackend"], "choose": "${inputs.size}", "prompt": "hi"}), "backend/model"),
            (json!({"one_of": ["mock/a"], "choose": "mock/${inputs.size}", "prompt": "hi"}), "a single reference"),
            (json!({"one_of": ["mock/a"], "choose": "mock/a", "prompt": "hi"}), "a single reference"),
            (json!({"one_of": ["mock/a"], "choose": "${inputs.n}", "prompt": "hi"}), "has type integer, expected string"),
            (json!({"one_of": ["mock/a"], "choose": "${inputs.nope}", "prompt": "hi"}), "undeclared input"),
        ] {
            let errs = validate_def(&base(model.clone())).unwrap_err();
            assert!(errs.iter().any(|e| e.contains(why)), "{model}: {errs:?}");
        }
        let many: Vec<String> = (0..17).map(|i| format!("mock/m{i}")).collect();
        let errs = validate_def(&base(json!({"one_of": many, "choose": "${inputs.size}", "prompt": "hi"}))).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("at most 16")), "{errs:?}");
    }

    #[test]
    fn per_item_model_requires_closed_one_of_and_refuses_bare_template_name() {
        let each_ritual = |model_obj: Value, requests: u64| {
            parse_file(&serde_json::to_string(&json!({
                "ritual": "panel",
                "mana": {"requests": requests},
                "steps": [{
                    "id": "votes",
                    "each": "j in [\"mock/keyword\", \"mock/zzz\"]",
                    "parallel": 2,
                    "steps": [{"id": "vote", "model": model_obj}]
                }],
                "return": {"out": "${steps.votes.output}"}
            })).unwrap())
            .unwrap()
        };

        // Bare template in `name` must be refused at compile time (closing compile/run mismatch).
        let bare_tpl = each_ritual(json!({"name": "${j}", "prompt": "judge"}), 2);
        let errs = validate_def(&bare_tpl).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("cannot be a template") && e.contains("one_of")), "{errs:?}");

        // Malformed literal `name` (missing backend/model) is also refused at compile time.
        let bad_lit = each_ritual(json!({"name": "justmodel", "prompt": "judge"}), 2);
        let errs = validate_def(&bad_lit).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("backend/model")), "{errs:?}");

        // Declared closed set (`one_of` + `choose`) inside `each` compiles and lists all candidates.
        let good = each_ritual(
            json!({"one_of": ["mock/keyword", "mock/zzz"], "choose": "${j}", "prompt": "judge"}),
            2,
        );
        let effects = validate_def(&good).unwrap();
        assert!(effects.iter().any(|e| e.what == "one of mock/keyword, mock/zzz"), "{effects:?}");
        let sites = model_sites(&good, &no_ritual, None);
        assert_eq!(sites, ["mock/keyword", "mock/zzz"].iter().map(std::string::ToString::to_string).collect());

        // `mana.requests: 0` still refuses `one_of` + `choose` inside `each`.
        let zero = each_ritual(
            json!({"one_of": ["mock/keyword", "mock/zzz"], "choose": "${j}", "prompt": "judge"}),
            0,
        );
        let errs = validate_def(&zero).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("`mana.requests` is 0")), "{errs:?}");
    }

    #[test]
    fn object_input_accepts_object() {
        let v = coerce("delivery", &obj_decl(None), &json!({"accept": true})).unwrap();
        assert_eq!(v, json!({"accept": true}));
    }

    #[test]
    fn object_input_parses_cli_string() {
        let v = coerce("delivery", &obj_decl(None), &json!("{\"n\": 2}")).unwrap();
        assert_eq!(v, json!({"n": 2}));
    }

    #[test]
    fn object_input_refuses_list_and_scalar() {
        for raw in [json!([1]), json!(3), json!("[1]"), json!(true)] {
            assert!(coerce("delivery", &obj_decl(None), &raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn object_input_checks_schema() {
        let d = obj_decl(Some(json!({"type": "object", "required": ["accept"]})));
        let e = coerce("delivery", &d, &json!({})).unwrap_err();
        assert!(e.contains("delivery"), "{e}");
        assert!(coerce("delivery", &d, &json!({"accept": false})).is_ok());
    }

    #[test]
    fn object_input_validates_in_a_ritual() {
        let def = parse_file("ritual: r\ninputs:\n  delivery: {type: object}\nsteps: []\n").unwrap();
        assert!(def.inputs.contains_key("delivery"));
        assert_eq!(Ty::from_decl(&def.inputs["delivery"]), Ty::Any);
    }

    #[test]
    fn data_get_checks_literal_pointer_syntax() {
        let check = |path: &str, mapped: bool| {
            let step = if mapped {
                json!({
                    "id": "lookup",
                    "operation": "data.map",
                    "arguments": {
                        "values": ["/0"],
                        "operation": "data.get",
                        "arguments": {"value": [1, 2], "path": path}
                    }
                })
            } else {
                json!({
                    "id": "lookup",
                    "operation": "data.get",
                    "arguments": {"value": [1, 2], "path": path}
                })
            };
            let def = parse_file(&json!({
                "ritual": "pointers",
                "inputs": {"path": "string"},
                "reagents": {"data": {"select": ["get", "map"]}},
                "steps": [step],
            }).to_string()).unwrap();
            validate_with_cfg(&def, &|_, _| None, &crate::util::Config::default(), 3)
        };
        for mapped in [false, true] {
            for path in ["0", "/a~2", "/a~", "/a~/b", "$${literal}"] {
                let errors = check(path, mapped).unwrap_err();
                assert!(
                    errors.iter().any(|e| e.contains("step lookup")
                        && e.contains(&format!("path {path:?}"))
                        && e.contains("JSON pointer")),
                    "{errors:?}"
                );
            }
            for path in ["", "/", "/0", "/a~0~1", "/$${literal}"] {
                assert!(check(path, mapped).is_ok(), "{path:?}");
            }
        }
        assert!(check("${inputs.path}", false).is_ok());
        assert!(check("prefix${inputs.path}", false).is_ok());
        assert!(check("${item}", true).is_ok());
    }

    fn env() -> E {
        E(
            json!({"inputs": {"apply": true, "count": 3}, "steps": {"c": {"output": {"folder": "Receipts"}}, "skipped": {"status": "skipped", "output": null}}, "message": {"id": "m-1"}}),
        )
    }

    #[test]
    fn json_is_a_strict_frontend_and_python_is_never_a_definition() {
        let yaml = "ritual: sample\nsteps: []\n";
        let a = parse_definition(Path::new("sample.yaml"), yaml).unwrap();
        let b = parse_definition(
            Path::new("sample.json"),
            r#"{"language_version":1,"ritual":"sample","steps":[]}"#,
        )
        .unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(content_hash(&a), content_hash(&b));
        assert!(parse_definition(Path::new("sample.json"), yaml).is_err());
        assert!(parse_definition(
            Path::new("sample.json"),
            r#"{"ritual":"a","ritual":"b","steps":[]}"#
        )
        .is_err());
        assert!(
            parse_definition(Path::new("sample.py"), "print('must not run')")
                .unwrap_err()
                .contains("Python builders")
        );
    }

    #[test]
    fn conditions() {
        let e = env();
        assert!(
            eval_condition("inputs.apply and steps.c.output.folder != \"abstain\"", &e).unwrap()
        );
        assert!(
            !eval_condition("not inputs.apply or steps.c.output.folder == 'Action'", &e).unwrap()
        );
        assert!(eval_condition("inputs.count == 3", &e).unwrap());
        assert!(eval_condition("steps.skipped.output.folder == null", &e).unwrap());
        assert!(
            eval_condition("inputs.count", &e).is_err(),
            "a number is not a condition"
        );
        assert!(eval_condition("inputs.missing == 1", &e).is_err());
    }

    #[test]
    fn int_vs_float_ordering() {
        let e = env();
        assert!(eval_condition("1 > 0.5", &e).unwrap());
        assert!(eval_condition("0 < 0.5", &e).unwrap());
        assert!(eval_condition("2 == 2.0", &e).unwrap());
        assert!(eval_condition("0.5 < 1", &e).unwrap());
        assert!(eval_condition("0.5 > 0", &e).unwrap());
        assert!(eval_condition("-1 > -1.5", &e).unwrap());
        assert!(eval_condition("-2 < -1.5", &e).unwrap());
        assert!(eval_condition("0 == -0.0", &e).unwrap());

        // Exact comparison beyond 2^53 (no lossy integer-to-f64 cast).
        assert_eq!(
            compare_values(&json!(9007199254740993u64), &json!(9007199254740992.0)).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_values(&json!(9007199254740992.0), &json!(9007199254740993u64)).unwrap(),
            std::cmp::Ordering::Less
        );
        assert!(!values_equal(
            &json!(9007199254740993u64),
            &json!(9007199254740992.0)
        ));
        assert!(values_equal(
            &json!(9007199254740992u64),
            &json!(9007199254740992.0)
        ));
        assert_eq!(
            compare_values(&json!(-9007199254740993i64), &json!(-9007199254740992.0)).unwrap(),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_values(&json!(u64::MAX), &json!(18446744073709551616.0)).unwrap(),
            std::cmp::Ordering::Less
        );

        // Strings still never compare with numbers.
        assert!(compare_values(&json!("1"), &json!(1)).is_err());
        assert!(compare_values(&json!(1), &json!("1")).is_err());
        assert!(compare_values(&json!("1.0"), &json!(1.0)).is_err());
        assert!(compare_values(&json!(1.0), &json!("1.0")).is_err());
    }

    #[test]
    fn templates_keep_types() {
        let e = env();
        assert_eq!(render_template("${inputs.count}", &e).unwrap(), json!(3));
        assert_eq!(
            render_template("id ${message.id} x${inputs.count}", &e).unwrap(),
            json!("id m-1 x3")
        );
        assert_eq!(render_template("plain", &e).unwrap(), json!("plain"));
        assert!(render_template("${inputs.count + 1}", &e).is_err());
    }

    #[test]
    fn mixed_template_refuses_null_object_and_array() {
        let e = E(json!({
            "inputs": {
                "name": "ok",
                "count": 3,
                "score": 0.5,
                "apply": true,
                "o": {"score": 1},
                "items": [1, 2]
            },
            "steps": {
                "t": {"output": null}
            }
        }));
        // Single-ref templates keep returning typed values unchanged.
        assert_eq!(render_template("${inputs.o}", &e).unwrap(), json!({"score": 1}));
        assert_eq!(render_template("${inputs.items}", &e).unwrap(), json!([1, 2]));
        assert_eq!(render_template("${steps.t.output}", &e).unwrap(), Value::Null);

        // Mixed templates accept scalars (string, number, boolean).
        assert_eq!(
            render_template(
                "ok ${inputs.name} ${inputs.count} ${inputs.score} ${inputs.apply}",
                &e
            )
            .unwrap(),
            json!("ok ok 3 0.5 true")
        );

        // Mixed templates refuse null, object, and array with reference + fix.
        let err_null = render_template("val ${steps.t.output}", &e).unwrap_err();
        assert!(err_null.contains("${steps.t.output}"), "{err_null}");
        assert!(err_null.contains("is null"), "{err_null}");
        assert!(err_null.contains("data.get"), "{err_null}");
        assert!(err_null.contains("data.canonical_json"), "{err_null}");

        let err_obj = render_template("score ${inputs.o} and ${steps.t.output}", &e).unwrap_err();
        assert!(err_obj.contains("${inputs.o}"), "{err_obj}");
        assert!(err_obj.contains("data.canonical_json"), "{err_obj}");

        let err_arr = render_template("items: ${inputs.items}", &e).unwrap_err();
        assert!(err_arr.contains("${inputs.items}"), "{err_arr}");
        assert!(err_arr.contains("data.canonical_json"), "{err_arr}");
    }

    #[test]
    fn mixed_template_compile_error_on_known_non_scalar() {
        let errs = validate_yaml(
            r#"
ritual: r1-mixed
model: mock/keyword
inputs:
  o:
    type: object
    schema:
      type: object
      required: [score]
      properties:
        score: {type: number}
  items: {type: list}
steps:
  - id: t
    operation: data.keys
    arguments: {value: "${inputs.o}"}
  - id: ask
    model:
      prompt: "score ${inputs.o} and ${steps.t.output} and ${inputs.items}"
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("inputs.o") && e.contains("data.canonical_json")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.contains("steps.t.output") && e.contains("data.canonical_json")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.contains("inputs.items") && e.contains("data.canonical_json")),
            "{errs:?}"
        );
    }

    #[test]
    fn descend_into_null_is_error() {
        let v = json!({"inputs": {"o": null}});
        let path: Vec<String> = ["inputs", "o", "score"].iter().map(std::string::ToString::to_string).collect();
        let err = descend(v.clone(), &path, &path).unwrap_err();
        assert!(err.contains("inputs.o.score"), "{err}");
        assert!(err.contains("null"), "{err}");

        // Leaf null itself is still allowed.
        let leaf: Vec<String> = ["inputs", "o"].iter().map(std::string::ToString::to_string).collect();
        assert_eq!(descend(v, &leaf, &leaf).unwrap(), Value::Null);
    }

    #[test]
    fn equality_with_unknown_type_emits_compile_warning() {
        let def = parse_file(
            r#"
ritual: untyped-eq
inputs:
  raw: {type: string}
reagents:
  data: {select: [parse_json, select]}
steps:
  - id: p
    operation: data.parse_json
    arguments: {text: "${inputs.raw}"}
  - if: steps.p.output.x == 1
    then:
      - id: ok
        operation: data.select
        arguments: {condition: true, then: "yes", else: "no"}
  - if: steps.p.output.x == null
    then:
      - id: was_null
        operation: data.select
        arguments: {condition: true, then: "nil", else: "no"}
"#,
        )
        .unwrap();
        let (_, warnings) =
            validate_with_warnings(&def, &no_ritual, &crate::reagent::tool, 3).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("equality comparison has unknown static type"),
            "{warnings:?}"
        );
        // Runtime equality between mismatched types still evaluates to false.
        let e = E(json!({"steps": {"p": {"output": {"x": "1"}}}}));
        assert!(!eval_condition("steps.p.output.x == 1", &e).unwrap());
    }

    #[test]
    fn zero_request_budget_refuses_reachable_model_steps() {

        // 1. Direct model step refused.
        let errs = validate_yaml(
            r#"
ritual: zero-direct
model: mock/keyword
mana: {requests: 0}
steps:
  - id: ask
    model: {prompt: "hi"}
"#,
        ).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("step ask") && e.contains("mana.requests")),
            "{errs:?}"
        );

        // 2. Model step in a child ritual refused (names parent step and child path).
        let child = parse_file(
            r#"
ritual: child-ask
model: mock/keyword
mana: {requests: 1}
steps:
  - id: classify
    model: {prompt: "hi"}
return:
  out: "${steps.classify.output}"
"#,
        )
        .unwrap();
        let parent = parse_file(
            r#"
ritual: zero-parent
mana: {requests: 0}
steps:
  - id: call
    ritual: child-ask
    version: 1
return:
  out: "${steps.call.output.out}"
"#,
        )
        .unwrap();
        let resolve_child = |name: &str, ver: Option<u32>| {
            if name == "child-ask" && (ver.is_none() || ver == Some(1)) {
                Some((1, content_hash(&child), child.clone()))
            } else {
                None
            }
        };
        let errs = validate(&parent, &resolve_child, &crate::reagent::tool, 3).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("call > child-ask v1 / classify")
                && e.contains("mana.requests")),
            "{errs:?}"
        );

        // 3. Model step only in an `if` branch still refused (reachable).
        let errs = validate_yaml(
            r#"
ritual: zero-branch
model: mock/keyword
inputs:
  flag: {type: boolean}
mana: {requests: 0}
steps:
  - if: inputs.flag
    then:
      - id: maybe_ask
        model: {prompt: "hi"}
"#,
        ).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("maybe_ask") && e.contains("mana.requests")),
            "{errs:?}"
        );

        // 4. Pure ritual with `requests: 0` compiles.
        validate_yaml(
            r#"
ritual: zero-pure
reagents:
  data: {select: [trim]}
mana: {requests: 0}
steps:
  - id: t
    operation: data.trim
    arguments: {text: " ok "}
return:
  out: "${steps.t.output}"
"#,
        ).unwrap();
    }

    #[test]
    fn schema_subset() {
        let s = json!({"type": "object", "required": ["folder"], "properties": {"folder": {"type": "string", "enum": ["A", "B"]}}});
        assert!(check_schema(&s, &json!({"folder": "A"}), "").is_ok());
        assert!(check_schema(&s, &json!({"folder": "C"}), "").is_err());
        assert!(check_schema(&s, &json!({}), "").is_err());
        assert!(check_schema(&s, &json!("A"), "").is_err());
    }

    #[test]
    fn grants_cover_narrower_needs_only() {
        let g = |on: &[(&str, &str)], into: &[(&str, &str)]| Grant {
            reagent: "mail".into(),
            action: "move".into(),
            on: on
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            into: into
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        let need = g(&[("folder", "Inbox")], &[("folder", "Receipts")]);
        assert!(g(&[("folder", "Inbox")], &[("folder", "Receipts")]).covers(&need));
        assert!(g(&[], &[]).covers(&need), "an unscoped grant is broad");
        assert!(!g(&[("folder", "Inbox")], &[("folder", "Action")]).covers(&need));
        assert!(!g(&[("folder", "Archive")], &[]).covers(&need));
    }

    #[test]
    fn ritual_defs_reuse_across_model_and_output_schema() {
        let yaml = r##"
ritual: review
defs:
  verdict:
    type: string
    enum: [supported, contradicted, insufficient]
  assessment:
    type: object
    additionalProperties: false
    required: [verdict, quote]
    properties:
      verdict: {"$ref": "#/$defs/verdict"}
      quote: string
inputs:
  claim: string
model: mock/keyword
steps:
  - id: judge
    model:
      prompt: "${inputs.claim}"
      schema: {"$ref": "#/$defs/assessment"}
output_schema:
  type: object
  required: [review]
  properties:
    review: {"$ref": "#/$defs/assessment"}
return:
  review: "${steps.judge.output}"
"##;
        let mut def = parse_file(yaml).unwrap();
        prepare(&mut def, std::path::Path::new("."), &|_, _| None).unwrap();
        assert!(validate(&def, &|_, _| None, &no_tools, 3).is_ok());
        let model_schema = def.steps[0].model.as_ref().unwrap().schema.as_ref().unwrap();
        assert_eq!(model_schema["properties"]["verdict"]["enum"], json!(["supported", "contradicted", "insufficient"]));
        let out_schema = def.output_schema.as_ref().unwrap();
        assert_eq!(out_schema["properties"]["review"]["properties"]["verdict"]["type"], "string");
    }

    #[test]
    fn filter_predicate_refuses_text_substitution() {
        // A `${}` inside a quoted literal would be substituted as text and
        // then parsed, letting an input rewrite the predicate.
        let yaml = |pred: &str| {
            format!(
                "ritual: r\ninputs: {{team: string}}\nrequires: [{{reagent: data, action: filter}}]\nsteps:\n  - id: visible\n    operation: data.filter\n    arguments:\n      values: [{{team: red}}]\n      predicate: {pred:?}\nreturn: {{v: \"${{steps.visible.output}}\"}}\n"
            )
        };
        let check = |pred: &str| {
            let mut def = parse_file(&yaml(pred)).unwrap();
            prepare(&mut def, std::path::Path::new("."), &|_, _| None)?;
            validate_def(&def).map_err(|e| e.join("; "))
        };
        let e = check("item.team == '${inputs.team}'").unwrap_err();
        assert!(e.contains("predicate"), "{e}");
        assert!(check("item.team == 'red'").is_ok());
    }

    const CHILD: &str = r#"
ritual: child
inputs: {text: {type: string}}
model: mock/keyword
steps:
  - id: c
    model: {prompt: "${inputs.text}"}
return: {out: "${steps.c.output}"}
"#;

    fn no_tools(_: &str, _: &str) -> Option<&'static crate::reagent::ToolSpec> {
        None
    }

    #[test]
    fn validation_catches_bad_references_and_cycles() {
        let child = parse_file(CHILD).unwrap();
        let resolve =
            |n: &str, _: Option<u32>| (n == "child").then(|| (1, "h".to_string(), child.clone()));
        assert!(validate(&child, &resolve, &no_tools, 3).is_ok());

        let bad = parse_file(&CHILD.replace("inputs.text", "inputs.nope")).unwrap();
        let errs = validate(&bad, &resolve, &no_tools, 3).unwrap_err();
        assert!(errs[0].contains("undeclared input"), "{errs:?}");

        let parent = parse_file(
            "ritual: parent\nsteps:\n  - id: a\n    ritual: child\n    arguments: {text: hi}\n",
        )
        .unwrap();
        let effects = validate(&parent, &resolve, &no_tools, 3).unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(
            effects[0].determinism, "probabilistic",
            "contracts are transitive"
        );

        let missing = parse_file("ritual: parent\nsteps:\n  - id: a\n    ritual: child\n").unwrap();
        assert!(
            validate(&missing, &resolve, &no_tools, 3).unwrap_err()[0].contains("requires input")
        );

        let looped = parse_file(
            "ritual: child\nsteps:\n  - id: a\n    ritual: child\n    arguments: {text: x}\n",
        )
        .unwrap();
        let resolve_loop = |_: &str, _: Option<u32>| Some((1, "h".to_string(), looped.clone()));
        assert!(validate(&looped, &resolve_loop, &no_tools, 3).unwrap_err()[0].contains("cycle"));
    }

    #[test]
    fn inputs_are_typed_and_never_guessed() {
        let def = parse_file(
            "ritual: r\ninputs:\n  count: {type: integer, default: 10, max: 50}\n  apply: {type: boolean, default: false}\n  text: {type: string}\nsteps: []\n",
        )
        .unwrap();
        let m = |v: Value| v.as_object().unwrap().clone();
        let ok = resolve_inputs(&def, &m(json!({"count": "20", "text": "hi"}))).unwrap();
        assert_eq!(ok, json!({"apply": false, "count": 20, "text": "hi"}));
        assert!(
            resolve_inputs(&def, &m(json!({"count": "20"}))).is_err(),
            "required input missing"
        );
        assert!(
            resolve_inputs(&def, &m(json!({"count": "99", "text": "x"}))).is_err(),
            "above max"
        );
        assert!(
            resolve_inputs(&def, &m(json!({"text": "x", "extra": "1"}))).is_err(),
            "unknown input"
        );
        assert!(
            resolve_inputs(&def, &m(json!({"text": "x", "apply": "yes"}))).is_err(),
            "not a boolean"
        );

        let guarded = parse_file("ritual: r\ninputs:\n  hold: {type: boolean, default: true, user_only: true}\n  n: {type: integer, default: 1}\nsteps: []\n").unwrap();
        assert!(user_only_changes(&guarded, &m(json!({"n": 5}))).is_empty());
        assert!(
            user_only_changes(&guarded, &m(json!({"hold": true}))).is_empty(),
            "restating the default is harmless"
        );
        assert_eq!(
            user_only_changes(&guarded, &m(json!({"hold": "false"}))),
            vec!["hold"]
        );
    }
    #[test]
    fn modifiers_and_versions_fail_before_execution() {
        let s: Step =
            serde_json::from_value(json!({"id":"m","model":{"prompt":"x"},"hold":true})).unwrap();
        assert!(s.kind().is_err());
        let def=parse_file("language_version: 2\nritual: r\nmodel: mock/keyword\nsteps:\n  - id: x\n    model: {prompt: x}\n").unwrap();
        assert!(validate(&def, &|_, _| None, &no_tools, 3).is_err());
    }
    #[test]
    fn authority_intersection_only_narrows() {
        let broad: Grant =
            serde_json::from_value(json!({"reagent":"mail","action":"move","on":{},"into":{}}))
                .unwrap();
        let needs:Vec<Requirement>=serde_json::from_value(json!([{"reagent":"mail","action":"move","on":{"folder":"Inbox"},"into":{"folder":"Receipts"}}])).unwrap();
        let result = narrow_grants(std::slice::from_ref(&broad), &needs);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].into["folder"], "Receipts");
        let other:Grant=serde_json::from_value(json!({"reagent":"mail","action":"move","on":{"folder":"Inbox"},"into":{"folder":"Trash"}})).unwrap();
        assert!(intersect_grants(&result, &[other]).is_empty());
        assert!(!result[0].covers(&broad));
    }
}

#[cfg(test)]
mod model_site_tests {
    use super::*;
    use serde_json::{json, Value};

    fn def(v: Value) -> Ritual {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn model_sites_cover_steps_children_and_override() {
        let child = def(json!({"ritual":"child","model":"mock/c","steps":[{"id":"x","model":{"prompt":"p"}}]}));
        let parent = def(json!({"ritual":"parent","model":"mock/a","steps":[
            {"id":"one","model":{"prompt":"p"}},
            {"id":"two","model":{"name":"mock/p","prompt":"p"}},
            {"id":"kid","ritual":"child"}
        ]}));
        let resolve = |n: &str, _v: Option<u32>| (n == "child").then(|| (1, "h".to_string(), child.clone()));
        let sites = model_sites(&parent, &resolve, None);
        assert_eq!(sites.into_iter().collect::<Vec<_>>(), ["mock/a", "mock/c", "mock/p"]);
        let sites = model_sites(&parent, &resolve, Some("mock/o"));
        assert_eq!(sites.into_iter().collect::<Vec<_>>(), ["mock/o", "mock/p"]);
    }

    #[test]
    fn model_sites_look_inside_each_and_if() {
        let r = def(json!({"ritual":"r","model":"mock/a","inputs":{"n":{"type":"integer"}},"steps":[
            {"id":"loop","each":"${inputs.n}","steps":[{"id":"in","model":{"name":"mock/e","prompt":"p"}}]},
            {"if":"true","then":[{"id":"t","model":{"name":"mock/t","prompt":"p"}}],"else":[{"id":"f","model":{"name":"mock/f","prompt":"p"}}]}
        ]}));
        let sites = model_sites(&r, &no_ritual, None);
        assert_eq!(sites.into_iter().collect::<Vec<_>>(), ["mock/e", "mock/f", "mock/t"]);
    }
}

#[cfg(test)]
mod hold_dependency_tests {
    use super::*;

    const HEADER: &str = r#"
ritual: hold-review
model: mock/keyword
inputs:
  review: {type: boolean, default: true, user_only: true}
reagents:
  data: {select: [get]}
  mail: {select: [move]}
  cmd: {select: [read]}
requires:
  - {reagent: mail, action: move}
  - {reagent: cmd, action: read, on: {command: check}}
steps:
"#;

    const MODEL: &str = r#"
  - id: classify
    model:
      prompt: "Should this be reviewed?"
      schema:
        type: object
        properties:
          needs_review: {type: boolean}
          decisions: {type: array, items: {type: boolean}}
"#;

    fn write(hold: &str) -> String {
        format!(r#"
  - id: move
    operation: mail.move
    arguments: {{message: m1, folder: Receipts}}
    hold: "${{{hold}}}"
"#)
    }

    fn check(steps: &str, resolve: Resolver) -> Result<Vec<Effect>, Vec<String>> {
        let def = parse_file(&format!("{HEADER}{steps}")).unwrap();
        let cfg = serde_yaml::from_str(
            "commands:\n  check: {program: /usr/bin/true, cwd: /, effect: read}",
        )
        .unwrap();
        validate_with_cfg(&def, resolve, &cfg, 3)
    }

    fn refuses(steps: &str, resolve: Resolver, chain: &[&str]) {
        let errs = check(steps, resolve).expect_err("a model-derived hold must be refused");
        assert!(
            errs.iter().any(|e| e.contains("hold") && e.contains("model output")
                && chain.iter().all(|name| e.contains(name))),
            "{errs:?}"
        );
    }

    #[test]
    fn hold_from_model_field_refused() {
        refuses(
            &format!("{MODEL}{}", write("steps.classify.output.needs_review")),
            &|_, _| None,
            &["classify", "move"],
        );
    }

    #[test]
    fn hold_from_data_step_fed_by_model_refused() {
        let data = r#"
  - id: copy
    operation: data.get
    arguments: {value: {review: "${steps.classify.output.needs_review}"}, path: /review}
  - id: forward
    operation: data.get
    arguments: {value: "${steps.copy.output}", path: ""}
"#;
        refuses(
            &format!("{MODEL}{data}{}", write("steps.forward.output")),
            &|_, _| None,
            &["classify", "copy", "forward", "move"],
        );
    }

    #[test]
    fn hold_from_input_allowed() {
        check(&format!("{MODEL}{}", write("inputs.review")), &|_, _| None).unwrap();
    }

    #[test]
    fn hold_from_cmd_read_allowed() {
        let cmd = r#"
  - id: read
    operation: cmd.read
    arguments: {command: check}
"#;
        check(&format!("{MODEL}{cmd}{}", write("steps.read.output.passed")), &|_, _| None).unwrap();
    }

    #[test]
    fn hold_from_each_model_item_refused() {
        let loop_body = r#"
  - id: decisions
    each: item in steps.classify.output.decisions
    steps:
      - id: move
        operation: mail.move
        arguments: {message: m1, folder: Receipts}
        hold: "${item}"
"#;
        refuses(&format!("{MODEL}{loop_body}"), &|_, _| None, &["classify", "decisions", "move"]);
    }

    #[test]
    fn hold_from_each_model_result_refused() {
        let collect = format!(r#"
  - id: loop
    each: item in [1]
    steps:
{model}
  - id: first
    operation: data.get
    arguments: {{value: "${{steps.loop.output}}", path: /0/outputs/classify/needs_review}}
"#, model = MODEL.lines().map(|line| format!("    {line}\n")).collect::<String>());
        refuses(
            &format!("{collect}{}", write("steps.first.output")),
            &|_, _| None,
            &["classify", "loop", "first", "move"],
        );
    }

    #[test]
    fn hold_from_child_model_return_refused() {
        let child = parse_file(&format!(r#"
ritual: child
model: mock/keyword
steps:
{MODEL}
return:
  review: "${{steps.classify.output.needs_review}}"
"#)).unwrap();
        let call = "\n  - id: call\n    ritual: child\n";
        refuses(
            &format!("{call}{}", write("steps.call.output.review")),
            &|name, _| (name == "child").then(|| (1, String::new(), child.clone())),
            &["classify", "child", "call", "move"],
        );
    }

    #[test]
    fn hold_from_model_passed_as_child_input_refused() {
        let header = HEADER.replace("ritual: hold-review", "ritual: child")
            .replace("default: true, user_only: true", "default: true");
        let child = parse_file(&format!("{header}{}", write("inputs.review"))).unwrap();
        let call = r#"
  - id: call
    ritual: child
    arguments: {review: "${steps.classify.output.needs_review}"}
"#;
        refuses(
            &format!("{MODEL}{call}"),
            &|name, _| (name == "child").then(|| (1, String::new(), child.clone())),
            &["classify", "child", "call", "move"],
        );
    }

    #[test]
    fn hold_from_independent_child_return_allowed() {
        let child = parse_file(&format!(r#"
ritual: child
model: mock/keyword
steps:
{MODEL}
return:
  review: true
  decision: "${{steps.classify.output.needs_review}}"
"#)).unwrap();
        let call = "\n  - id: call\n    ritual: child\n";
        check(
            &format!("{call}{}", write("steps.call.output.review")),
            &|name, _| (name == "child").then(|| (1, String::new(), child.clone())),
        ).unwrap();
    }

    #[test]
    fn hold_from_model_derived_child_status_refused() {
        let child = parse_file(&format!(
            "ritual: child\nmodel: mock/keyword\nsteps:\n{MODEL}      abstain_if: output.needs_review\n"
        )).unwrap();
        let call = r#"
  - id: call
    ritual: child
  - id: choose
    operation: data.get
    arguments: {value: {returned: false}, path: "/${steps.call.status}", default: true}
"#;
        refuses(
            &format!("{call}{}", write("steps.choose.output")),
            &|name, _| (name == "child").then(|| (1, String::new(), child.clone())),
            &["classify", "call", "choose", "move"],
        );
    }

    #[test]
    fn hold_from_model_selected_data_step_refused() {
        let branch = r#"
  - if: steps.classify.output.needs_review
    then:
      - id: selected
        operation: data.get
        arguments: {value: true, path: ""}
  - id: choose
    operation: data.get
    arguments: {value: "${steps.selected.output}", path: "", default: false}
"#;
        refuses(
            &format!("{MODEL}{branch}{}", write("steps.choose.output")),
            &|_, _| None,
            &["classify", "selected", "choose", "move"],
        );
    }
}

mod type_checking_tests {
    use super::*;

    #[test]
    fn static_type_checker_catches_field_typos_and_scalar_indexing() {
        // 1. Typo on a model step's declared schema field
        let errs = validate_yaml(
            r#"
ritual: r
model: mock/keyword
steps:
  - id: classify
    model:
      prompt: "hi"
      schema:
        type: object
        required: [folder]
        properties:
          folder: {type: string}
return:
  out: "${steps.classify.output.foldr}"
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("has no field `foldr`")),
            "{errs:?}"
        );

        // 2. Indexing into an unstructured model output (which is a string)
        let errs = validate_yaml(
            r#"
ritual: r
model: mock/keyword
steps:
  - id: say
    model:
      prompt: "hi"
return:
  out: "${steps.say.output.field}"
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("cannot look inside string value")),
            "{errs:?}"
        );

        // 3. Typo on a loop item from mail.search
        let errs = validate_yaml(
            r#"
ritual: r
reagents:
  mail: {select: [search, read]}
requires:
  - {reagent: mail, action: search}
  - {reagent: mail, action: read}
steps:
  - id: select
    operation: mail.search
    arguments: {folder: Inbox}
  - id: loop
    each: msg in steps.select.output
    steps:
      - id: read
        operation: mail.read
        arguments: {message: "${msg.nonexistent}"}
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("has no field `nonexistent`")),
            "{errs:?}"
        );
    }

    #[test]
    fn coalesce_may_be_null_and_keep_names_only_recorded_steps() {
        // coalesce of an empty or all-null list is null, so its type is nullable.
        let args = std::collections::BTreeMap::from([(
            "values".to_string(),
            crate::ritual::Ty::List(Box::new(crate::ritual::Ty::Str)),
        )]);
        let ty = crate::reagent::output_type("data.coalesce", None, &args).unwrap_or(Ty::Any);
        assert_eq!(ty.label(), "nullable string");
        let errs = validate_yaml(
            r#"
ritual: r
steps:
  - id: loop
    each: x in [1]
    keep: [gate]
    steps:
      - id: gate
        if: "true"
        then:
          - id: inner
            operation: data.trim
            arguments: {text: " a "}
"#,
        ).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("`keep` names `gate`")), "{errs:?}");
        assert!(validate_yaml(
            r#"
ritual: r
steps:
  - id: loop
    each: x in [1]
    keep: [inner]
    steps:
      - if: "true"
        then:
          - id: inner
            operation: data.trim
            arguments: {text: " a "}
"#,
        ).is_ok());
    }

    #[test]
    fn each_keep_is_checked() {
        let src = |keep: &str, ret: &str| {
            format!(
                r#"
ritual: r
steps:
  - id: loop
    each: x in [1]
    keep: {keep}
    steps:
      - id: a
        operation: data.trim
        arguments: {{text: " a "}}
      - id: b
        operation: data.trim
        arguments: {{text: " b "}}
return:
  out: "${{steps.loop.output.0.outputs.{ret}}}"
"#
            )
        };
        assert!(validate_yaml(&src("[a]", "a")).is_ok());
        let errs = validate_yaml(&src("[nope]", "b")).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("`keep` names `nope`")), "{errs:?}");
        let errs = validate_yaml(&src("[a]", "b")).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("has no field `b`")), "{errs:?}");
        let not_each = parse_file(
            r#"
ritual: r
steps:
  - id: a
    operation: data.trim
    arguments: {text: " a "}
    keep: [a]
"#,
        )
        .unwrap();
        assert!(
            validate_def(&not_each).is_err(),
            "keep outside each must be rejected"
        );
    }

    #[test]
    fn static_types_for_gap_operations() {
        // range yields integers: looking inside a loop element is an error.
        let range = parse_file(
            r#"
ritual: r
steps:
  - id: starts
    operation: data.range
    arguments: {start: 0, end: 10, step: 5}
  - id: loop
    each: n in steps.starts.output
    steps:
      - id: one
        operation: data.trim
        arguments: {text: "${n.field}"}
"#,
        )
        .unwrap();
        let errs = validate_def(&range).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("cannot look inside")), "{errs:?}");
        // flatten keeps the inner element type; lines stays a list of strings.
        let errs = validate_yaml(
            r#"
ritual: r
steps:
  - id: ls
    operation: data.lines
    arguments: {text: "a", number_from: 1}
  - id: flat
    operation: data.flatten
    arguments: {values: ["${steps.ls.output}", ["b"]]}
  - id: loop
    each: line in steps.flat.output
    steps:
      - id: one
        operation: data.trim
        arguments: {text: "${line.field}"}
"#,
        ).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("cannot look inside")), "{errs:?}");
        // index_of is a nullable integer.
        let errs = validate_yaml(
            r#"
ritual: r
steps:
  - id: at
    operation: data.index_of
    arguments: {values: [a, b], needle: b}
return:
  bad: "${steps.at.output.field}"
"#,
        ).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("cannot look inside")), "{errs:?}");
    }

    #[test]
    fn static_type_checker_catches_argument_condition_and_return_type_mismatches() {
        // 1. Passing a string input to an integer tool argument, and an integer to `each` and `hold`
        let errs = validate_yaml(
            r#"
ritual: r
inputs:
  label: {type: string}
  num: {type: integer}
reagents:
  mail: {select: [search, move]}
requires:
  - {reagent: mail, action: search}
  - {reagent: mail, action: move}
steps:
  - id: s
    operation: mail.search
    arguments: {folder: Inbox, newest: "${inputs.label}"}
  - id: mv
    operation: mail.move
    arguments: {message: "m1", folder: "Receipts"}
    hold: "${inputs.num}"
  - id: iter
    each: x in inputs.num
    steps:
      - id: s2
        operation: mail.search
        arguments: {folder: Inbox}
"#,
        ).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("argument `newest` for `mail.search` has type string, expected integer")),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("hold: reference has type integer, expected boolean")),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("`each` source `inputs.num` has type integer, expected a list")),
            "{errs:?}"
        );

        // 2. Non-boolean condition and incompatible ordering comparison
        let errs = validate_yaml(
            r#"
ritual: r
inputs:
  count: {type: integer}
  name: {type: string}
reagents:
  data: {select: [assert]}
steps:
  - if: inputs.count
    then:
      - id: a
        operation: data.assert
        arguments: {condition: true}
  - if: inputs.name > inputs.count
    then:
      - id: b
        operation: data.assert
        arguments: {condition: true}
"#,
        ).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("condition has type integer, expected boolean")),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("ordering comparison requires two numbers or two strings")),
            "{errs:?}"
        );

        // 3. Return value violating output_schema
        let errs = validate_yaml(
            r#"
ritual: r
reagents:
  data: {select: [count]}
steps:
  - id: n
    operation: data.count
    arguments: {value: [1, 2]}
output_schema:
  type: object
  required: [total]
  additionalProperties: false
  properties:
    total: {type: string}
return:
  total: "${steps.n.output}"
"#,
        ).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("return `total`: has type integer, expected string")),
            "{errs:?}"
        );
    }

    #[test]
    fn static_type_checker_propagates_child_ritual_return_types() {
        let child = parse_file(
            r#"
ritual: child-typed
inputs:
  text: {type: string}
model: mock/keyword
steps:
  - id: c
    model:
      prompt: "${inputs.text}"
      schema:
        type: object
        required: [folder]
        properties:
          folder: {type: string}
return:
  folder: "${steps.c.output.folder}"
"#,
        )
        .unwrap();
        let resolve = |n: &str, _: Option<u32>| {
            (n == "child-typed").then(|| (1, "h".to_string(), child.clone()))
        };
        let parent_bad = parse_file(
            r#"
ritual: parent
inputs:
  count: {type: integer}
steps:
  - id: call_child
    ritual: child-typed
    arguments: {text: "${inputs.count}"}
return:
  result: "${steps.call_child.output.wrong_field}"
"#,
        )
        .unwrap();
        let errs = validate(&parent_bad, &resolve, &crate::reagent::tool, 3).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("argument `text` for `child-typed` has type integer, expected string")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.contains("has no field `wrong_field`")),
            "{errs:?}"
        );
    }

    #[test]
    fn array_input_and_inline_each_literal_validate_and_typecheck() {
        let def = parse_file(
            r#"
ritual: ergonomic-lists
inputs:
  nums:
    type: array
    schema: {type: array, items: {type: integer}}
reagents:
  data: {select: [arithmetic, sum_integers]}
steps:
  - id: summed
    operation: data.sum_integers
    arguments: {values: "${inputs.nums}"}
  - id: inline_loop
    each: x in [10, 20, 30]
    steps:
      - id: inc
        operation: data.arithmetic
        arguments: {left: "${x}", right: 1, operator: add}
return:
  total: "${steps.summed.output}"
"#,
        )
        .unwrap();
        validate_def(&def).unwrap();
        let bound = resolve_inputs(
            &def,
            &serde_json::from_str(r#"{"nums":"[1,2,3]"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(bound["nums"], serde_json::json!([1, 2, 3]));
    }
}

#[cfg(test)]
mod ergonomics_tests {
    use super::*;
    use serde_json::{json, Map, Value};

    #[test]
    fn compact_inputs_schemas_refs_assert_fail_and_auto_reagents_normalize_and_validate() {
        let def = parse_file(
            r#"
ritual: ergonomic-demo
inputs:
  text: string
  count: integer
  tags: {type: array, schema: list<string>}
requires:
  - {reagent: mail, action: search}
model: mock/keyword
steps:
  - assert: inputs.count > 0
    message: "count must be positive"
  - id: found
    operation: mail.search
    arguments: {folder: Inbox, newest: $inputs.count}
  - id: first
    each: msg in steps.found
    steps:
      - id: classify
        model:
          prompt: $inputs.text
          schema:
            folder: [Receipts, Newsletters, Action, abstain]
            note?: string
          abstain_if: output.folder == "abstain"
  - if: steps.found.status == "returned"
    then:
      - id: parsed
        operation: data.parse_json
        arguments:
          text: '{"items": [1, 2]}'
          schema:
            items: list<integer>
      - id: total
        operation: data.sum_integers
        arguments: {values: $steps.parsed.items}
    else:
      - fail: "search did not return"
output_schema:
  count: integer
  price_tag: string
return:
  count: $inputs.count
  price_tag: "$100"
"#,
        )
        .unwrap();

        assert_eq!(def.inputs["text"].ty, "string");
        assert_eq!(
            def.inputs["tags"].schema,
            Some(json!({"type": "array", "items": {"type": "string"}}))
        );
        assert_eq!(
            def.reagents["mail"].select,
            vec!["search".to_string()]
        );
        assert!(def.reagents["data"].select.contains(&"assert".to_string()));
        assert!(def.reagents["data"].select.contains(&"parse_json".to_string()));
        assert!(def.reagents["data"].select.contains(&"sum_integers".to_string()));
        assert_eq!(def.ret["count"], json!("${inputs.count}"));
        assert_eq!(def.ret["price_tag"], json!("$100"));
        assert_eq!(
            def.output_schema,
            Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["count", "price_tag"],
                "properties": {
                    "count": {"type": "integer"},
                    "price_tag": {"type": "string"}
                }
            }))
        );

        validate_def(&def).unwrap();
    }

    #[test]
    fn explicit_reagents_still_enforces_narrowing() {
        let errs = validate_yaml(
            r#"
ritual: explicit-narrow
reagents:
  data: {select: [sum_integers]}
steps:
  - id: p
    operation: data.parse_json
    arguments: {text: "{}"}
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("not selected from reagent `data`")),
            "{errs:?}"
        );
    }

    #[test]
    fn canonical_ritual_hashes_remain_identical_after_normalize() {
        let raw = r#"
ritual: canonical
inputs:
  text: {type: string}
reagents:
  data: {select: [sum_integers]}
steps:
  - id: s
    operation: data.sum_integers
    arguments: {values: [1, 2]}
output_schema:
  type: object
  required: [total]
  additionalProperties: false
  properties:
    total: {type: integer}
return:
  total: "${steps.s.output}"
"#;
        let parsed = parse_file(raw).unwrap();
        let direct: Ritual = serde_yaml::from_str(raw).unwrap();
        assert_eq!(content_hash(&parsed), content_hash(&direct));
    }

    const IMAGES_HASH_RITUAL: &str = r#"
ritual: canonical
inputs:
  text: {type: string}
model: mock/m
steps:
  - id: s
    model:
      prompt: "hi ${inputs.text}"
return:
  out: "${steps.s.output}"
"#;

    #[test]
    fn canonical_hashes_for_new_and_legacy_rituals_without_images() {
        let parsed = parse_file(IMAGES_HASH_RITUAL).unwrap();
        assert_eq!(super::legacy_content_hash(&parsed), "37b41b37668d5e7cd6ea75c7306647c43f8e38882342954a9ce4b3280f0c897c");
        assert_eq!(content_hash(&parsed), "6acc03380f6563ff69fcbf508f2f051538aa9cdcb9c2794db5f3d74f3735d26c");
    }

    fn images_ritual(images: &str) -> String {
        format!(
            r#"
ritual: img
model: mock/m
inputs:
  p: {{type: string}}
  hs: {{type: list}}
reagents:
  sight: {{select: [read_image]}}
  data: {{select: [trim]}}
requires:
  - {{reagent: sight, action: read_image, on: {{root: /scans}}}}
steps:
  - id: page
    operation: sight.read_image
    arguments: {{root: /scans, path: "${{inputs.p}}"}}
  - id: txt
    operation: data.trim
    arguments: {{text: "${{inputs.p}}"}}
  - id: read
    model:
      prompt: "go"
      images: {images}
return:
  out: "${{steps.read.output}}"
"#
        )
    }

    fn images_errors(images: &str) -> Result<(), Vec<String>> {
        validate_yaml(&images_ritual(images)).map(|_| ())
    }

    #[test]
    fn model_images_shorthand_expands() {
        let def = parse_file(&images_ritual("[$steps.page.output]")).unwrap();
        let m = def.steps.iter().find(|s| s.id.as_deref() == Some("read")).unwrap();
        match m.model.as_ref().unwrap().images.as_ref().unwrap() {
            Images::Many(v) => assert_eq!(v, &vec!["${steps.page.output}".to_string()]),
            other => panic!("{other:?}"),
        }
        images_errors("[$steps.page.output]").unwrap();
    }

    #[test]
    fn model_images_single_reference_to_list() {
        let def = parse_file(&images_ritual("\"${inputs.hs}\"")).unwrap();
        let m = def.steps.iter().find(|s| s.id.as_deref() == Some("read")).unwrap();
        assert!(matches!(
            m.model.as_ref().unwrap().images,
            Some(Images::One(ref r)) if r == "${inputs.hs}"
        ));
        images_errors("\"${inputs.hs}\"").unwrap();
    }

    #[test]
    fn model_images_literal_rejected() {
        let errs = images_errors("[\"hello\"]").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("images must be references")), "{errs:?}");
    }

    #[test]
    fn model_images_more_than_eight_rejected() {
        let nine = format!("[{}]", ["$steps.page.output"; 9].join(", "));
        let errs = images_errors(&nine).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("at most 8")), "{errs:?}");
        let eight = format!("[{}]", ["$steps.page.output"; 8].join(", "));
        images_errors(&eight).unwrap();
    }

    #[test]
    fn model_images_ref_to_non_image_rejected() {
        let errs = images_errors("[$steps.txt.output]").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("not an image handle")), "{errs:?}");
        let errs = images_errors("[$inputs.p]").unwrap_err();
        assert!(errs.iter().any(|e| e.contains("not an image handle")), "{errs:?}");
    }

    #[test]
    fn model_images_unknown_type_and_loop_var_pass() {
        // input of object type is untyped beyond "object": must pass
        let raw = r#"
ritual: img2
model: mock/m
inputs:
  h: {type: object}
  hs: {type: list}
reagents:
  sight: {select: [read_image]}
requires:
  - {reagent: sight, action: read_image, on: {root: /scans}}
steps:
  - id: page
    operation: sight.read_image
    arguments: {root: /scans, path: "x"}
  - id: loop
    each: img in ["${steps.page.output}"]
    steps:
      - id: read
        model:
          prompt: "go"
          images: [$img]
  - id: read2
    model:
      prompt: "go"
      images: [$inputs.h]
return:
  out: "${steps.read2.output}"
"#;
        validate_yaml(raw).unwrap();
    }

    #[test]
    fn did_you_mean_hints_on_input_step_and_field_typos() {
        let errs = validate_yaml(
            r#"
ritual: hints
inputs:
  message_text: string
  payload:
    type: object
    schema:
      folder: string
steps:
  - id: parsed
    operation: data.parse_json
    arguments:
      text: $inputs.mesage_text
      schema:
        folder: string
return:
  step_typo: $steps.parsd.folder
  field_typo: $inputs.payload.foldr
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("did you mean `message_text`?")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.contains("did you mean `parsed`?")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e.contains("did you mean `folder`?")),
            "{errs:?}"
        );
    }

    #[test]
    fn deeply_nested_schema_is_rejected() {
        let mut s = json!("string");
        for _ in 0..40 {
            s = json!({"a": s});
        }
        let err = expand_schema(s).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn nested_typed_input_schemas_parse_expand_and_validate() {
        let def = parse_file(
            r#"
ritual: nested-inputs
model: mock/keyword
inputs:
  user:
    name: string
    tags: [string]
  event:
    type: string
    payload: object
  secret_obj:
    user_only: true
    default:
      token: anon
    properties:
      token:
        type: string
  counts: array<integer>
  matrix: [[string]]
steps:
  - id: greet
    model:
      prompt: $inputs.user.name
return:
  name: $inputs.user.name
  tags: $inputs.user.tags
"#,
        )
        .unwrap();

        assert_eq!(def.inputs["user"].ty, "object");
        assert_eq!(
            def.inputs["user"].schema,
            Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["name", "tags"],
                "properties": {
                    "name": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "string"}}
                }
            }))
        );
        assert_eq!(def.inputs["counts"].ty, "array");
        assert_eq!(
            def.inputs["counts"].schema,
            Some(json!({"type": "array", "items": {"type": "integer"}}))
        );
        assert_eq!(def.inputs["matrix"].ty, "array");
        assert_eq!(
            def.inputs["matrix"].schema,
            Some(json!({"type": "array", "items": {"type": "array", "items": {"type": "string"}}}))
        );
        assert_eq!(def.inputs["event"].ty, "object");
        assert_eq!(
            def.inputs["event"].schema,
            Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["payload", "type"],
                "properties": {
                    "type": {"type": "string"},
                    "payload": {"type": "object"}
                }
            }))
        );
        assert_eq!(def.inputs["secret_obj"].ty, "object");
        assert!(def.inputs["secret_obj"].user_only);

        validate_def(&def).unwrap();

        let bad = serde_json::from_value::<Map<String, Value>>(json!({
            "user": {"name": "ada", "tags": [123]},
            "counts": [1, 2],
            "matrix": [["a"]]
        }))
        .unwrap();
        assert!(resolve_inputs(&def, &bad).is_err());

        let good = serde_json::from_value::<Map<String, Value>>(json!({
            "user": {"name": "ada", "tags": ["rust"]},
            "event": {"type": "ping", "payload": {}},
            "counts": [1, 2],
            "matrix": [["a"]]
        }))
        .unwrap();
        assert!(resolve_inputs(&def, &good).is_ok());
    }

    #[test]
    fn yaml_and_validation_diagnostics_include_location_and_field_paths() {
        let yaml_err = parse_file("ritual: bad\nsteps:\n  - [unclosed\n").unwrap_err();
        assert!(
            yaml_err.contains("line ") && yaml_err.contains("column "),
            "{yaml_err}"
        );

        let schema_err = parse_file(
            "ritual: bad-schema\ninputs:\n  user:\n    name: unknown_type\nsteps:\n  - id: a\n    model: {prompt: hi}\n",
        )
        .unwrap_err();
        assert!(schema_err.contains("inputs.user.schema:"), "{schema_err}");

        let errs = validate_yaml(
            "ritual: bad-input\ninputs:\n  flag: {type: boolean, user_only: true}\nsteps:\n  - id: a\n    model: {prompt: hi}\n",
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("inputs.flag.user_only:")),
            "{errs:?}"
        );
    }

    #[test]
    fn batch_d_language_fixes_hold() {
        // D1: `${...}` with compound expression in condition is rejected; exact
        // single-ref does not drop trailing text; `$${` escapes literal `${`.
        assert!(parse_file(
            "ritual: r\ninputs: {a: boolean, b: boolean}\nsteps:\n  - if: \"not ${inputs.a or inputs.b}\"\n    then: [{id: x, operation: data.trim, arguments: {text: ok}}]\n"
        ).is_err());
        struct MapEnv(Value);
        impl Env for MapEnv {
            fn lookup(&self, path: &[String]) -> Result<Value, String> {
                descend(self.0.clone(), path, path)
            }
        }
        let env = MapEnv(json!({"inputs": {"n": 7}}));
        assert_eq!(render_template("${inputs.n} items}", &env).unwrap(), json!("7 items}"));
        assert_eq!(render_template("literal $${HOME}", &env).unwrap(), json!("literal ${HOME}"));

        // D2: duplicate keys rejected in both YAML and JSON.
        assert!(parse_file("ritual: r\ninputs: {a: string, a: integer}\nsteps: [{id: x, model: {prompt: hi}}]\n").is_err());
        let dup_json = r#"{"ritual":"r","inputs":{"a":{"type":"string"},"a":{"type":"integer"}},"steps":[{"id":"x","model":{"prompt":"hi"}}]}"#;
        assert!(parse_definition(Path::new("dup.json"), dup_json).is_err());

        // D3: unknown field `description` on a scalar input errors instead of morphing to object.
        assert!(parse_file("ritual: r\ninputs:\n  name: {type: string, default: Bob, description: Who}\nsteps: [{id: x, model: {prompt: hi}}]\n").is_err());

        // D4: decimal input coerces integer default/arg to f64 consistently.
        let dec = parse_file("ritual: r\ninputs: {price: {type: decimal, default: 3}}\nsteps: [{id: x, model: {prompt: hi}}]\n").unwrap();
        let resolved = resolve_inputs(&dec, &Map::new()).unwrap();
        assert_eq!(resolved["price"], json!(3.0));
        assert!(eval_condition("inputs.price == 3", &MapEnv(json!({"inputs": resolved}))).unwrap());

        // D5: collection `index` is typed as Int and accepted; `counts` rejected on non-each.
        assert!(validate_yaml(
            "ritual: r\nreagents: {data: {select: [filter]}}\nsteps:\n  - id: f\n    operation: data.filter\n    arguments: {values: [1, 2, 3], predicate: \"index > 0\"}\nreturn: {v: \"${steps.f.output}\"}\n"
        ).is_ok());
        assert!(validate_yaml(
            "ritual: r\nreagents: {data: {select: [trim]}}\nsteps:\n  - id: t\n    operation: data.trim\n    arguments: {text: hi}\nreturn: {c: \"${steps.t.counts.returned}\"}\n"
        ).is_err());

        // D7: ambiguous `steps.<id>.status` when output also has field `status` is rejected.
        assert!(validate_yaml(
            "ritual: r\nsteps:\n  - id: ticket\n    model:\n      prompt: hi\n      schema: {status: [open, closed]}\n  - if: steps.ticket.status == 'open'\n    then: [{id: a, operation: data.trim, arguments: {text: ok}}]\n"
        ).is_err());

        // D8: exponential `$ref` expansion hits node budget quickly.
        let mut defs = Map::new();
        for i in 0..6 {
            let mut props = Map::new();
            for j in 0..10 {
                props.insert(format!("p{j}"), json!({"$ref": format!("#/$defs/d{}", i + 1)}));
            }
            defs.insert(format!("d{i}"), json!({"type": "object", "properties": props}));
        }
        defs.insert("d6".into(), json!({"type": "string"}));
        let bomb = json!({"$defs": defs, "$ref": "#/$defs/d0"});
        assert!(crate::schema::inline_refs(&bomb).unwrap_err().contains("exceeds"));

        // D10: `fail:` rejects `retry`/`fallback`; `assert:` works with explicit `reagents.data`;
        // bad input defaults fail validation.
        assert!(parse_file("ritual: r\nsteps:\n  - fail: stop\n    retry: 2\n").is_err());
        assert!(validate_yaml(
            "ritual: r\nreagents: {data: {select: [trim]}}\nsteps:\n  - id: t\n    operation: data.trim\n    arguments: {text: hi}\n  - assert: \"steps.t.output == 'hi'\"\nreturn: {v: \"${steps.t.output}\"}\n"
        ).is_ok());
        assert!(validate_yaml(
            "ritual: r\ninputs: {n: {type: integer, default: abc}}\nsteps: [{id: x, model: {prompt: hi}}]\n"
        ).is_err());
    }
}

#[cfg(test)]
mod contract_message_tests {
    use super::{no_ritual, prepare_and_validate_yaml, validate_def, validate_yaml};

    #[test]
    fn contract_error_names_the_first_problem() {
        let one = vec!["step a: `x` has no field `y`".to_string()];
        assert_eq!(
            crate::ritual::contract_message(&one),
            "definition does not satisfy its contract: step a: `x` has no field `y`"
        );
        let three = vec!["first".to_string(), "second".to_string(), "third".to_string()];
        assert_eq!(
            crate::ritual::contract_message(&three),
            "definition does not satisfy its contract: first (and 2 more in data.diagnostics)"
        );
    }

    const LOOP_THEN_FILTER: &str = r#"
ritual: r
inputs: {files: list}
steps:
  - id: tested
    each: f in inputs.files
    steps:
      - id: source
        operation: file.read_text
        arguments: {root: /tmp, path: "${f}"}
      - id: numbered
        operation: data.lines
        arguments: {text: "${steps.source.output.text}"}
      - id: verdict
        model: {prompt: "judge ${steps.numbered.output}"}
  - id: confirmed
    operation: data.filter
    arguments: {values: "${steps.tested.output}", predicate: "item.outputs.verdict == 'yes'"}
return: {n: "${steps.confirmed.output}"}
"#;

    #[test]
    fn a_large_loop_without_keep_feeding_a_data_op_warns_with_the_ids_to_keep() {
        let def = crate::ritual::parse_file(LOOP_THEN_FILTER).unwrap();
        let w = crate::ritual::lint(&def);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("each `tested` has no `keep:`"), "{}", w[0]);
        assert!(w[0].contains("`source` (file.read_text)"), "{}", w[0]);
        assert!(w[0].contains("step `confirmed` passes them to data.filter"), "{}", w[0]);
        assert!(w[0].contains("Add `keep: [verdict]` to `tested`"), "{}", w[0]);
    }

    #[test]
    fn loops_with_keep_small_steps_or_no_data_consumer_do_not_warn() {
        let kept = LOOP_THEN_FILTER.replace("    each: f in inputs.files\n", "    each: f in inputs.files\n    keep: [verdict]\n");
        assert!(crate::ritual::lint(&crate::ritual::parse_file(&kept).unwrap()).is_empty());
        let small = r#"
ritual: r
inputs: {xs: list}
steps:
  - id: loop
    each: x in inputs.xs
    steps:
      - {id: t, operation: data.trim, arguments: {text: "${x}"}}
  - {id: all, operation: data.count, arguments: {value: "${steps.loop.output}"}}
"#;
        assert!(crate::ritual::lint(&crate::ritual::parse_file(small).unwrap()).is_empty());
        let unread = LOOP_THEN_FILTER.replace("values: \"${steps.tested.output}\"", "values: []");
        assert!(crate::ritual::lint(&crate::ritual::parse_file(&unread).unwrap()).is_empty());
    }

    #[test]
    fn keep_suggestions_follow_fold_bodies_and_later_loops() {
        let fold = r#"
ritual: r
inputs: {xs: list}
steps:
  - id: loop
    each: x in inputs.xs
    steps:
      - {id: page, operation: file.read_text, arguments: {root: /tmp, path: "${x}"}}
      - {id: found, operation: data.count, arguments: {value: "${steps.page.output.text}"}}
  - id: total
    operation: data.fold
    arguments: {values: "${steps.loop.output}", initial: 0, operation: data.arithmetic,
                arguments: {left: "${acc}", right: "${item.outputs.found}", operator: add}}
  - id: again
    each: r in steps.loop.output
    steps:
      - {id: s, operation: data.trim, arguments: {text: "${r.outputs.page.text}"}}
"#;
        let w = crate::ritual::lint(&crate::ritual::parse_file(fold).unwrap());
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("Add `keep: [found, page]` to `loop`"), "{}", w[0]);
    }

    #[test]
    fn keep_suggestions_follow_items_through_a_filter() {
        // bughunt-test's shape: filter the loop's results, then fold the kept items.
        let text = LOOP_THEN_FILTER.replace(
            "return: {n: \"${steps.confirmed.output}\"}",
            "  - id: results\n    operation: data.fold\n    arguments: {values: \"${steps.confirmed.output}\", initial: [], operation: data.concat, arguments: {left: \"${acc}\", right: [\"${item.outputs.numbered}\"]}}\nreturn: {n: \"${steps.results.output}\"}",
        );
        let w = crate::ritual::lint(&crate::ritual::parse_file(&text).unwrap());
        assert!(w[0].contains("Add `keep: [numbered, verdict]` to `tested`"), "{w:?}");
    }

    #[test]
    fn filter_params_are_checked_statically() {
        validate_yaml(r#"
ritual: r
inputs: {floor: integer}
steps:
  - id: f
    operation: data.filter
    arguments: {values: [1, 2], predicate: "item >= params.floor", params: {floor: "${inputs.floor}"}}
"#).unwrap();
        let errs = validate_yaml(r#"
ritual: r
steps:
  - id: f
    operation: data.filter
    arguments: {values: [1, 2], predicate: "item >= params.floor"}
"#).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("params.floor")), "{errs:?}");
    }

    #[test]
    fn finally_steps_are_checked_see_the_main_steps_and_declare_their_effects() {
        let compile = |text: &str| {
            let mut def = crate::ritual::parse_file(text).map_err(|e| vec![e])?;
            crate::ritual::prepare(&mut def, std::path::Path::new("."), &no_ritual).map_err(|e| vec![e])?;
            validate_def(&def)
        };
        let good = r#"
ritual: r
inputs: {branch: string}
requires:
  - {reagent: git, action: worktree_add}
  - {reagent: git, action: remove_worktree}
steps:
  - {id: wt, operation: git.worktree_add, arguments: {repo: demo, branch: "${inputs.branch}"}}
  - {id: n, operation: data.trim, arguments: {text: " x "}}
finally:
  - if: steps.wt.status == "returned"
    then:
      - {id: remove, operation: git.remove_worktree, arguments: {repo: demo, path: "${steps.wt.output.path}"}}
return: {n: "${steps.n.output}"}
"#;
        let effects = compile(good).unwrap();
        assert!(effects.iter().any(|e| e.step == "finally/#1/remove" && e.what == "git.remove_worktree"), "{effects:?}");
        let undeclared = good.replace("  - {reagent: git, action: remove_worktree}\n", "");
        assert!(compile(&undeclared).unwrap_err().iter().any(|e| e.contains("remove_worktree")), "a finally effect needs a requirement too");
        let bad = |from: &str, to: &str, want: &str| {
            let text = good.replace(from, to);
            let errs = compile(&text).unwrap_err();
            assert!(errs.iter().any(|e| e.contains(want)), "`{want}` not in {errs:?}");
        };
        bad("return: {n: \"${steps.n.output}\"}", "return: {n: \"${steps.remove.output}\"}", "remove");
        bad("{id: remove,", "{id: n,", "already used");
        bad("{text: \" x \"}", "{text: \"${steps.remove.output}\"}", "remove");
        let mut nested = crate::ritual::parse_file(good).unwrap();
        crate::ritual::prepare(&mut nested, std::path::Path::new("."), &no_ritual).unwrap();
        assert_eq!(nested.finally.len(), 1);
        let plain = crate::ritual::parse_file("ritual: r\nsteps: [{id: a, operation: data.trim, arguments: {text: x}}]\n").unwrap();
        assert!(!serde_json::to_string(&plain).unwrap().contains("finally"), "rituals without finally keep their hash");
    }

    #[test]
    fn number_inputs_are_finite_bounded_decimals() {
        let mut def = crate::ritual::parse_file(r#"
ritual: r
inputs:
  floor: {type: number, min: 0, max: 1, default: 0.3}
steps:
  - id: kept
    operation: data.filter
    arguments: {values: [0.1, 0.5], predicate: "item >= params.floor", params: {floor: "${inputs.floor}"}}
return: {kept: "${steps.kept.output}"}
"#).unwrap();
        crate::ritual::prepare(&mut def, std::path::Path::new("."), &no_ritual).unwrap();
        validate_def(&def).unwrap();
        assert_eq!(def.inputs["floor"].ty, "decimal", "number is the same type as decimal");
        let mut short = crate::ritual::parse_file("ritual: r\ninputs: {floor: number}\nsteps: []\n").unwrap();
        crate::ritual::prepare(&mut short, std::path::Path::new("."), &no_ritual).unwrap();
        assert_eq!(short.inputs["floor"].ty, "decimal");
        let given = |v: serde_json::Value| crate::ritual::resolve_inputs(&def, serde_json::json!({"floor": v}).as_object().unwrap());
        assert_eq!(crate::ritual::resolve_inputs(&def, &serde_json::Map::new()).unwrap()["floor"], 0.3);
        assert_eq!(given(serde_json::json!("0.25")).unwrap()["floor"], 0.25, "a --arg string");
        for bad in [serde_json::json!("nan"), serde_json::json!("inf"), serde_json::json!("-Infinity"), serde_json::json!(1.5), serde_json::json!(-0.1), serde_json::json!("x")] {
            assert!(given(bad.clone()).is_err(), "{bad} should be refused");
        }
        for default in [".nan", ".inf", "2"] {
            let text = format!("ritual: r\ninputs:\n  floor: {{type: number, min: 0, max: 1, default: {default}}}\nsteps: []\n");
            let refused = crate::ritual::parse_file(&text).and_then(|mut d| {
                crate::ritual::prepare(&mut d, std::path::Path::new("."), &no_ritual)?;
                validate_def(&d).map_err(|e| e.join("; "))?;
                Ok(())
            });
            assert!(refused.is_err(), "default {default} should be refused");
        }
    }


    #[test]
    fn nullable_output_fields_can_be_null_but_required_fields_cannot_be_omitted() {
        use serde_json::json;

        let check = |row| {
            validate_yaml(&json!({
                "ritual": "nullable-shape",
                "reagents": {"data": {"select": ["get"]}},
                "steps": [{"id": "noop", "operation": "data.get",
                    "arguments": {"value": true, "path": ""}}],
                "output_schema": {
                    "type": ["object", "null"],
                    "required": ["row"],
                    "properties": {"row": {
                        "type": "object",
                        "required": ["branch"],
                        "additionalProperties": false,
                        "properties": {
                            "branch": {"type": ["string", "null"]},
                            "note": {"type": "string"}
                        }
                    }}
                },
                "return": {"row": row}
            }).to_string())
        };
        assert!(check(json!({"branch": null})).is_ok());
        let missing = check(json!({"note": "only optional"})).unwrap_err();
        assert!(missing.iter().any(|e| e.contains("row.branch: missing required field")), "{missing:?}");
        let extra = check(json!({"branch": null, "other": 1})).unwrap_err();
        assert!(extra.iter().any(|e| e.contains("row.other: field is not allowed")), "{extra:?}");
    }

    #[test]
    fn nullable_schemas_expand_type_check_and_pinpoint_nested_return_mismatches() {
        use crate::ritual::{expand_schema, parse_file, prepare, Ty};
        use serde_json::json;
        // Compact `[string, "null"]` expands to `{"type": ["string", "null"]}` and maps to `Ty::Nullable(Str)`.
        let expanded = expand_schema(json!({"branch": ["string", "null"]})).unwrap();
        assert_eq!(
            expanded["properties"]["branch"],
            json!({"type": ["string", "null"]})
        );
        assert_eq!(
            Ty::from_schema(&expanded["properties"]["branch"]),
            Ty::Nullable(Box::new(Ty::Str))
        );
        // Incompatible nullable types are caught (`Nullable(Int)` vs `Nullable(Str)`).
        assert!(!Ty::Nullable(Box::new(Ty::Int)).compatible_with(&Ty::Nullable(Box::new(Ty::Str))));

        // Full ritual with nullable output_schema and data.parse_json compiles cleanly.
        let mut def = parse_file(
            r#"
language_version: 1
ritual: nullable-out
inputs:
  text: string
steps:
  - id: p
    operation: data.parse_json
    arguments:
      text: "${inputs.text}"
      schema:
        type: object
        required: [name]
        additionalProperties: false
        properties:
          name: {type: [string, "null"]}
output_schema:
  type: object
  required: [name]
  additionalProperties: false
  properties:
    name: {type: [string, "null"]}
return:
  name: "${steps.p.output.name}"
"#,
        )
        .unwrap();
        prepare(&mut def, std::path::Path::new("."), &no_ritual).unwrap();
        validate_def(&def).unwrap();

        // Nested return mismatch names the first differing path and both leaf types.
        let mut bad = parse_file(
            r#"
language_version: 1
ritual: mismatch
inputs:
  n: integer
steps:
  - id: n
    operation: data.get
    arguments: {value: "${inputs.n}", path: ""}
output_schema:
  type: object
  required: [rows]
  properties:
    rows: {type: array, items: {type: object, required: [x], properties: {x: {type: string}}}}
return:
  rows: [{x: "${inputs.n}"}]
"#,
        )
        .unwrap();
        prepare(&mut bad, std::path::Path::new("."), &no_ritual).unwrap();
        let errs = validate_def(&bad).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e == "return rows[].x: has type integer, expected string from output_schema"),
            "{errs:?}"
        );
    }

    #[test]
    fn existing_ritual_hashes_are_pinned_and_unchanged() {
        use crate::ritual::{content_hash, parse_file, prepare};

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

        // classify-message.yaml (with its bound rules.md prepared)
        let mut classify = parse_file(include_str!(
            "../../../tests/fixtures/rituals/classify-message.yaml"
        ))
        .unwrap();
        prepare(
            &mut classify,
            &root.join("tests/fixtures/rituals"),
            &no_ritual,
        )
        .unwrap();
        assert_eq!(
            content_hash(&classify),
            "da91e8ffc068eba09e6170f382d7bff8917918b90876b2d0041beae99507f51e"
        );

        // total-receipt.yaml
        let total = parse_file(include_str!(
            "../../../tests/fixtures/rituals/total-receipt.yaml"
        ))
        .unwrap();
        assert_eq!(
            content_hash(&total),
            "800bae56f3c25e7ec7398004f80b5a598d503059f94f15b3bf1bbf1ab9c78866"
        );

        // triage-ticket.yaml lists `team` before `reason` (non-alphabetical) without schema_order
        let mut triage = parse_file(include_str!(
            "../../../examples/02-triage-ticket/triage-ticket.yaml"
        ))
        .unwrap();
        prepare(
            &mut triage,
            &root.join("examples/02-triage-ticket"),
            &no_ritual,
        )
        .unwrap();
        assert_eq!(
            content_hash(&triage),
            "ca265ad9645425c9ef461515d62a649695df7fafabb241be07e51d852e281951"
        );

        // label-review.yaml
        let label = parse_file(include_str!(
            "../../../examples/05-label-reviews/label-review.yaml"
        ))
        .unwrap();
        assert_eq!(
            content_hash(&label),
            "63716b9dda49959d383ef05ca19dfe7ba26c49f472ebef17b0fca5022a1d9f8b"
        );

        // Without opt-in, reordering YAML schema properties still hashes identically.
        let a = parse_file(
            r#"
ritual: unordered
model: ollama/qwen3:4b
steps:
  - id: s
    model:
      prompt: "hi"
      schema:
        reason: string
        category: [a, b]
"#,
        )
        .unwrap();
        let b = parse_file(
            r#"
ritual: unordered
model: ollama/qwen3:4b
steps:
  - id: s
    model:
      prompt: "hi"
      schema:
        category: [a, b]
        reason: string
"#,
        )
        .unwrap();
        let c = parse_file(
            r#"
ritual: unordered
model: ollama/qwen3:4b
steps:
  - id: s
    model:
      prompt: "hi"
      schema_order: false
      schema:
        reason: string
        category: [a, b]
"#,
        )
        .unwrap();
        assert_eq!(content_hash(&a), content_hash(&b));
        assert_eq!(content_hash(&a), content_hash(&c));
        assert!(a.steps[0].model.as_ref().unwrap().schema_order.is_none());
    }

    #[test]
    fn schema_order_binds_order_in_hash_handles_nesting_refs_and_round_trips() {
        use crate::ritual::{
            canonical_json, content_hash, decode_stored, parse_definition, parse_file,
        };
        use serde_json::json;
        let reason_first = r##"
ritual: ordered-classify
model: ollama/qwen3:4b
defs:
  Detail:
    why: string
    score: integer
steps:
  - id: decide
    model:
      prompt: "hi"
      schema_order: true
      schema:
        reason: string
        category: [a, b]
        detail: {"$ref": "#/$defs/Detail"}
        entries:
          - note: string
            code: integer
"##;
        let category_first = r##"
ritual: ordered-classify
model: ollama/qwen3:4b
defs:
  Detail:
    why: string
    score: integer
steps:
  - id: decide
    model:
      prompt: "hi"
      schema_order: true
      schema:
        category: [a, b]
        reason: string
        detail: {"$ref": "#/$defs/Detail"}
        entries:
          - note: string
            code: integer
"##;
        let nested_swapped = r##"
ritual: ordered-classify
model: ollama/qwen3:4b
defs:
  Detail:
    score: integer
    why: string
steps:
  - id: decide
    model:
      prompt: "hi"
      schema_order: true
      schema:
        reason: string
        category: [a, b]
        detail: {"$ref": "#/$defs/Detail"}
        entries:
          - note: string
            code: integer
"##;
        let themed_alias = reason_first.replace("schema_order: true", "inscribed_order: true");

        let d1 = parse_file(reason_first).unwrap();
        let d2 = parse_file(category_first).unwrap();
        let d3 = parse_file(nested_swapped).unwrap();
        let d_alias = parse_file(&themed_alias).unwrap();

        validate_def(&d1).unwrap();
        validate_def(&d2).unwrap();
        validate_def(&d3).unwrap();

        // Order is bound by the hash at both root and nested ($defs/$ref) levels.
        assert_ne!(content_hash(&d1), content_hash(&d2));
        assert_ne!(content_hash(&d1), content_hash(&d3));
        // Themed spelling (`inscribed_order`) normalizes identically to `schema_order`.
        assert_eq!(content_hash(&d1), content_hash(&d_alias));
        assert_eq!(canonical_json(&d1), canonical_json(&d_alias));

        let order = d1.steps[0]
            .model
            .as_ref()
            .unwrap()
            .schema_order
            .as_ref()
            .unwrap()
            .as_map()
            .unwrap();
        assert_eq!(order[""], vec!["reason", "category", "detail", "entries"]);
        assert_eq!(order["/properties/detail"], vec!["why", "score"]);
        assert_eq!(order["/properties/entries/items"], vec!["note", "code"]);

        // Compact schema `required` array follows the written order when schema_order is set.
        let req = d1.steps[0].model.as_ref().unwrap().schema.as_ref().unwrap()["required"]
            .as_array()
            .unwrap();
        assert_eq!(req, &[json!("reason"), json!("category"), json!("detail"), json!("entries")]);

        // Stored canonical JSON round-trips through decode_stored with identical hash and order.
        let stored = canonical_json(&d1);
        let decoded = decode_stored(&stored).unwrap();
        assert_eq!(content_hash(&decoded), content_hash(&d1));
        assert_eq!(
            decoded.steps[0].model.as_ref().unwrap().schema_order,
            d1.steps[0].model.as_ref().unwrap().schema_order
        );

        // Strict JSON definition preserves property order too.
        let json_text = r#"{
            "ritual": "json-ordered",
            "model": "ollama/qwen3:4b",
            "steps": [{
                "id": "s",
                "model": {
                    "prompt": "hi",
                    "schema_order": true,
                    "schema": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["reason", "category"],
                        "properties": {
                            "reason": {"type": "string"},
                            "category": {"type": "string", "enum": ["a", "b"]}
                        }
                    }
                }
            }]
        }"#;
        let dj = parse_definition(std::path::Path::new("r.json"), json_text).unwrap();
        validate_def(&dj).unwrap();
        let j_order = dj.steps[0]
            .model
            .as_ref()
            .unwrap()
            .schema_order
            .as_ref()
            .unwrap()
            .as_map()
            .unwrap();
        assert_eq!(j_order[""], vec!["reason", "category"]);

        // Validation refuses schema_order without schema or with mismatched keys.
        let errs = validate_yaml(
            r#"
ritual: bad-order
model: ollama/qwen3:4b
steps:
  - id: s
    model:
      prompt: "hi"
      schema_order: true
"#,
        ).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("requires `schema`")), "{errs:?}");

        let errs = validate_yaml(
            r#"
ritual: bad-map
model: ollama/qwen3:4b
steps:
  - id: s
    model:
      prompt: "hi"
      schema_order:
        "": [reason, missing_prop]
      schema:
        reason: string
        category: string
"#,
        ).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("unknown property")), "{errs:?}");
    }

    #[test]
    fn write_target_refuses_raw_model_output_and_allows_input_literal_and_payload() {
        let check = prepare_and_validate_yaml;

        // 1. Model-derived path is refused with chain; hold: true does not waive it.
        let bad = r#"
ritual: triage
model: mock/keyword
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "pick a filename and text"
      schema:
        type: object
        properties: {name: {type: string}, body: {type: string}}
        required: [name, body]
  - id: save
    operation: file.write_text
    hold: true
    arguments:
      root: /tmp/notes
      path: "${steps.ask.output.name}"
      text: "${steps.ask.output.body}"
"#;
        let errs = check(bad).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step save path: the write target depends on model output")
                && e.contains("triage / ask")),
            "{errs:?}"
        );

        // 2. Literal or input path with model payload (`text`) compiles.
        let good = r#"
ritual: triage
model: mock/keyword
inputs:
  dest: {type: string}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "write text"
      schema:
        type: object
        properties: {body: {type: string}}
        required: [body]
  - id: save_input
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${inputs.dest}", text: "${steps.ask.output.body}"}
  - id: save_lit
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "fixed.txt", text: "${steps.ask.output.body}"}
"#;
        check(good).unwrap();
    }

    #[test]
    fn write_target_refuses_model_output_through_each_child_ritual_and_branch() {
        use crate::ritual::{parse_file, prepare, validate, Resolver};
        let check = |src: &str, res: Resolver| {
            let mut def = parse_file(src).unwrap();
            prepare(&mut def, std::path::Path::new("."), res).unwrap();
            validate(&def, res, &crate::reagent::tool, 3)
        };

        // Through `each`:
        let via_each = r#"
ritual: r_each
model: mock/keyword
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: list
    model:
      prompt: "list files"
      schema:
        type: object
        properties: {files: {type: array, items: {type: string}}}
        required: [files]
  - id: write_all
    each: item in steps.list.output.files
    steps:
      - id: w
        operation: file.write_text
        arguments: {root: /tmp/notes, path: "${item}", text: "ok"}
"#;
        let errs = check(via_each, &no_ritual).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("the write target depends on model output") && e.contains("item item")),
            "{errs:?}"
        );

        // Through a branch condition:
        let via_branch = r#"
ritual: r_branch
model: mock/keyword
reagents:
  data: {select: [trim]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: decide
    model:
      prompt: "yes or no"
      schema:
        type: object
        properties: {flag: {type: boolean}}
        required: [flag]
  - if: steps.decide.output.flag == true
    then:
      - id: picked
        operation: data.trim
        arguments: {text: "a.txt"}
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.picked.output}", text: "ok"}
"#;
        let errs = check(via_branch, &no_ritual).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("the write target depends on model output") && e.contains("r_branch / decide")),
            "{errs:?}"
        );

        // Through a child ritual's input:
        let mut child = parse_file(r#"
ritual: writer_child
inputs:
  p: {type: string}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${inputs.p}", text: "ok"}
"#).unwrap();
        prepare(&mut child, std::path::Path::new("."), &no_ritual).unwrap();
        let resolve_child = |name: &str, _: Option<u32>| {
            (name == "writer_child").then(|| (1u32, "h".into(), child.clone()))
        };
        let parent = r#"
ritual: parent_r
model: mock/keyword
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "path"
      schema:
        type: object
        properties: {p: {type: string}}
        required: [p]
  - id: call_child
    ritual: writer_child
    arguments: {p: "${steps.ask.output.p}"}
"#;
        let errs = check(parent, &resolve_child).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("the write target depends on model output") && e.contains("writer_child input p")),
            "{errs:?}"
        );
    }

    #[test]
    fn write_target_allows_data_choose_enum_and_name_segment_but_not_hold() {
        let check = prepare_and_validate_yaml;

        // enum field, data.choose, and data.name_segment inside a literal template all compile as targets.
        let endorsed = r#"
ritual: endorsed_ok
model: mock/keyword
reagents:
  data: {select: [choose, name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "classify"
      schema:
        type: object
        properties:
          bucket: {type: string, enum: [receipts, archive]}
          raw_key: {type: string}
          slug: {type: string}
        required: [bucket, raw_key, slug]
  - id: picked
    operation: data.choose
    arguments:
      from: {a: "a.md", b: "b.md"}
      key: "${steps.ask.output.raw_key}"
  - id: seg
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.slug}"}
  - id: w_enum
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.ask.output.bucket}/log.md", text: "ok"}
  - id: w_choose
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.picked.output}", text: "ok"}
  - id: w_seg
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "drafts/${steps.seg.output}.md", text: "ok"}
"#;
        check(endorsed).unwrap();

        // data.choose STILL cannot drive `hold`.
        let hold_choose = r#"
ritual: hold_choose_bad
model: mock/keyword
reagents:
  data: {select: [choose]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "hold?"
      schema:
        type: object
        properties: {k: {type: string}}
        required: [k]
  - id: picked
    operation: data.choose
    arguments: {from: {yes: true, no: false}, key: "${steps.ask.output.k}"}
  - id: w
    operation: file.write_text
    hold: "${steps.picked.output}"
    arguments: {root: /tmp/notes, path: "fixed.md", text: "ok"}
"#;
        let errs = check(hold_choose).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step w hold: depends on model output")),
            "{errs:?}"
        );
    }

    #[test]
    fn mcp_write_without_targets_refuses_model_args_and_declared_targets_fixes_it() {
        use crate::ritual::{parse_file, prepare, validate_with_cfg};
        let src = r#"
ritual: mcp_writer
model: mock/keyword
reagents:
  ext: {select: [post_note]}
requires:
  - {reagent: ext, action: post_note}
steps:
  - id: ask
    model:
      prompt: "write note"
      schema:
        type: object
        properties: {body: {type: string}}
        required: [body]
  - id: send
    operation: ext.post_note
    arguments: {channel: "general", body: "${steps.ask.output.body}"}
"#;
        let mut def = parse_file(src).unwrap();
        prepare(&mut def, std::path::Path::new("."), &no_ritual).unwrap();

        // Undeclared targets -> every argument is a target -> refused.
        let mut cfg: crate::util::Config = serde_yaml::from_str(
            "mcp_reagents:\n  ext:\n    command: ['true']\n    tools:\n      post_note: {effect: write}\n",
        )
        .unwrap();
        let errs = validate_with_cfg(&def, &no_ritual, &cfg, 3).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step send body: the write target depends on model output")
                && e.contains("targets: [...]")),
            "{errs:?}"
        );

        // Declaring `targets: ["channel"]` marks `body` as payload -> compiles.
        cfg.mcp_reagents.get_mut("ext").unwrap().tools.get_mut("post_note").unwrap().targets =
            Some(vec!["channel".into()]);
        validate_with_cfg(&def, &no_ritual, &cfg, 3).unwrap();
    }

    #[test]
    fn data_choose_verify_dependencies_cannot_hide_model_from_hold_or_targets() {
        let check = prepare_and_validate_yaml;

        // Finding 1: literal key + verify.expect referencing model output + fallback literal false
        // must NOT hide model dependency from `hold`.
        let hold_bypass = r#"
ritual: verify_hold
model: mock/keyword
reagents:
  data: {select: [choose]}
  file: {select: [stat, write_text]}
requires:
  - {reagent: file, action: stat, on: {root: /tmp/notes}}
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "guess"
      schema:
        type: object
        properties: {want: {type: boolean}}
        required: [want]
  - id: gate
    operation: data.choose
    arguments: {from: [true], key: true}
    verify:
      observe: file.stat
      arguments: {root: /tmp/notes, path: "flag"}
      expect: {exists: "${steps.ask.output.want}"}
    fallback:
      - id: fb
        operation: data.choose
        arguments: {from: [false], key: false}
  - id: save
    operation: file.write_text
    hold: "${steps.gate.output}"
    arguments: {root: /tmp/notes, path: "out.txt", text: "ok"}
"#;
        let errs = check(hold_bypass).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step save hold: depends on model output")),
            "{errs:?}"
        );

        // Raw verify dependency on data.choose also makes the result raw for write targets.
        let target_bypass = r#"
ritual: verify_target
model: mock/keyword
reagents:
  data: {select: [choose]}
  file: {select: [stat, write_text]}
requires:
  - {reagent: file, action: stat, on: {root: /tmp/notes}}
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "guess"
      schema:
        type: object
        properties: {want: {type: boolean}}
        required: [want]
  - id: pick
    operation: data.choose
    arguments: {from: ["a.txt"], key: "a.txt"}
    verify:
      observe: file.stat
      arguments: {root: /tmp/notes, path: "flag"}
      expect: {exists: "${steps.ask.output.want}"}
  - id: save
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.pick.output}", text: "ok"}
"#;
        let errs2 = check(target_bypass).unwrap_err();
        assert!(
            errs2.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs2:?}"
        );
    }

    #[test]
    fn fallback_model_only_keeps_endorsement_with_matching_enforced_enum() {
        let check = prepare_and_validate_yaml;

        let template = |fb_schema: &str| format!(r#"
ritual: fb_enum
model: mock/keyword
reagents:
  file: {{select: [write_text]}}
requires:
  - {{reagent: file, action: write_text, on: {{root: /tmp/notes}}}}
steps:
  - id: ask
    model:
      prompt: "pick"
      schema:
        type: object
        properties: {{path: {{type: string, enum: [a.md, b.md]}}}}
        required: [path]
    fallback:
      - id: fb_ask
        model:
          prompt: "pick again"
          schema: {fb_schema}
  - id: save
    operation: file.write_text
    arguments: {{root: /tmp/notes, path: "${{steps.ask.output.path}}", text: "ok"}}
"#);

        // Unrestricted fallback string -> refused.
        let errs = check(&template(
            r#"{type: object, properties: {path: {type: string}}, required: [path]}"#,
        ))
        .unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs:?}"
        );

        // Different enum in fallback -> refused.
        let errs2 = check(&template(
            r#"{type: object, properties: {path: {type: string, enum: [a.md, c.md]}}, required: [path]}"#,
        ))
        .unwrap_err();
        assert!(
            errs2.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs2:?}"
        );

        // Exact same enforced enum in fallback -> compiles.
        check(&template(
            r#"{type: object, properties: {path: {type: string, enum: [a.md, b.md]}}, required: [path]}"#,
        ))
        .unwrap();
    }

    #[test]
    fn property_enum_endorses_only_when_schema_requires_object() {
        let check = prepare_and_validate_yaml;

        // Finding 3: array schema with a `"0"` property enum must NOT endorse `output.0`.
        let array_trick = r#"
ritual: arr_trick
model: mock/keyword
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "list"
      schema:
        type: array
        items: {type: string}
        properties:
          "0": {type: string, enum: [a.md, b.md]}
  - id: save
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.ask.output.0}", text: "ok"}
"#;
        let errs = check(array_trick).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs:?}"
        );

        // Nullable object schema (`type: [object, "null"]`) does not strictly require object -> refused.
        let nullable_obj = r#"
ritual: null_obj
model: mock/keyword
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model:
      prompt: "pick"
      schema:
        type: [object, "null"]
        properties:
          p: {type: string, enum: [a.md]}
  - id: save
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.ask.output.p}", text: "ok"}
"#;
        let errs2 = check(nullable_obj).unwrap_err();
        assert!(
            errs2.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs2:?}"
        );
    }

    #[test]
    fn name_segment_endorses_only_single_path_segment_in_literal_template() {
        let check = prepare_and_validate_yaml;

        // 1. Whole command name -> refused.
        let cmd_bad = r#"
ritual: seg_cmd
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  cmd: {select: [write]}
requires:
  - {reagent: cmd, action: write}
steps:
  - id: ask
    model: {prompt: "cmd", schema: {type: object, properties: {c: {type: string}}, required: [c]}}
  - id: seg
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.c}"}
  - id: run
    operation: cmd.write
    arguments: {command: "${steps.seg.output}"}
"#;
        assert!(
            check(cmd_bad).unwrap_err().iter().any(|e| e.contains("data.name_segment")),
            "cmd.write.command must refuse name_segment"
        );

        // 2. HTTP URL -> refused.
        let url_bad = r#"
ritual: seg_url
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  http: {select: [post]}
requires:
  - {reagent: http, action: post, on: {origin: "https://api.example.com"}}
steps:
  - id: ask
    model: {prompt: "ep", schema: {type: object, properties: {ep: {type: string}}, required: [ep]}}
  - id: seg
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.ep}"}
  - id: send
    operation: http.post
    arguments: {url: "https://api.example.com/${steps.seg.output}"}
"#;
        assert!(
            check(url_bad).unwrap_err().iter().any(|e| e.contains("data.name_segment")),
            "http.post.url must refuse name_segment"
        );

        // 3. Git branch -> refused.
        let branch_bad = r#"
ritual: seg_branch
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  git: {select: [push]}
requires:
  - {reagent: git, action: push}
steps:
  - id: ask
    model: {prompt: "b", schema: {type: object, properties: {b: {type: string}}, required: [b]}}
  - id: seg
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.b}"}
  - id: p
    operation: git.push
    arguments: {repo: demo, branch: "feat/${steps.seg.output}"}
"#;
        assert!(
            check(branch_bad).unwrap_err().iter().any(|e| e.contains("data.name_segment")),
            "git.push.branch must refuse name_segment"
        );

        // 4. Multiple segments in one path -> refused.
        let multi_seg = r#"
ritual: seg_multi
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {a: {type: string}, b: {type: string}}, required: [a, b]}}
  - id: s1
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.a}"}
  - id: s2
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.b}"}
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.s1.output}/${steps.s2.output}.md", text: "ok"}
"#;
        assert!(
            check(multi_seg).unwrap_err().iter().any(|e| e.contains("data.name_segment")),
            "multiple name_segment refs in one path must be refused"
        );

        // 5. Bare segment with no literal template -> refused.
        let bare_seg = r#"
ritual: seg_bare
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {a: {type: string}}, required: [a]}}
  - id: s1
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.a}"}
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.s1.output}", text: "ok"}
"#;
        assert!(
            check(bare_seg).unwrap_err().iter().any(|e| e.contains("data.name_segment")),
            "bare name_segment without literal template must be refused"
        );

        // 6. Single segment inside a literal path template -> compiles.
        let ok_seg = bare_seg.replace(r#"path: "${steps.s1.output}""#, r#"path: "drafts/${steps.s1.output}.md""#);
        check(&ok_seg).unwrap();
    }

    #[test]
    fn git_apply_patch_and_http_auth_headers_are_warded_targets() {
        let check = prepare_and_validate_yaml;

        // git.apply_patch with raw model patch -> refused unless open_target: true.
        let patch_bad = r#"
ritual: patch_r
model: mock/keyword
reagents:
  git: {select: [apply_patch]}
requires:
  - {reagent: git, action: apply_patch}
steps:
  - id: ask
    model: {prompt: "diff", schema: {type: object, properties: {diff: {type: string}}, required: [diff]}}
  - id: apply
    operation: git.apply_patch
    arguments: {repo: demo, branch: feat, patch: "${steps.ask.output.diff}"}
"#;
        let errs = check(patch_bad).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step apply patch: the write target depends on model output")),
            "{errs:?}"
        );
        let patch_open = patch_bad.replace("operation: git.apply_patch", "operation: git.apply_patch\n    open_target: true");
        check(&patch_open).unwrap();

        // http.post with raw model `auth` -> refused.
        let http_auth = r#"
ritual: http_auth_r
model: mock/keyword
reagents:
  http: {select: [post]}
requires:
  - {reagent: http, action: post, on: {origin: "https://api.example.com"}}
steps:
  - id: ask
    model: {prompt: "x", schema: {type: object, properties: {acct: {type: string}, hdr: {type: string}, payload: {type: string}}, required: [acct, hdr, payload]}}
  - id: send
    operation: http.post
    arguments: {url: "https://api.example.com/items", auth: "${steps.ask.output.acct}", body: "${steps.ask.output.payload}"}
"#;
        assert!(
            check(http_auth).unwrap_err().iter().any(|e| e.contains("step send auth: the write target depends on model output")),
            "http.post auth must be warded"
        );

        // http.post with raw model `headers` -> refused.
        let http_headers = http_auth.replace(
            r#"auth: "${steps.ask.output.acct}""#,
            r#"headers: {"X-Target": "${steps.ask.output.hdr}"}"#,
        );
        assert!(
            check(&http_headers).unwrap_err().iter().any(|e| e.contains("step send headers: the write target depends on model output")),
            "http.post headers must be warded"
        );

        // http.post with literal url/auth/headers and model body -> compiles.
        let http_ok = http_auth.replace(r#"auth: "${steps.ask.output.acct}""#, r#"auth: "acct_a""#);
        check(&http_ok).unwrap();
    }

    #[test]
    fn nested_object_enum_endorses_leaf_when_every_level_is_object() {
        let check = prepare_and_validate_yaml;

        let nested_ok = r#"
ritual: nested_enum
model: mock/keyword
reagents:
  mail: {select: [move]}
requires:
  - {reagent: mail, action: move, on: {folder: Inbox}, into: {folder: Receipts}}
steps:
  - id: ask
    model:
      prompt: "route"
      schema:
        type: object
        properties:
          destination:
            type: object
            properties:
              folder: {type: string, enum: [Receipts, Archive]}
              note: {type: string}
            required: [folder, note]
        required: [destination]
  - id: mv
    operation: mail.move
    arguments: {message: "m1", folder: "${steps.ask.output.destination.folder}"}
"#;
        check(nested_ok).unwrap();

        // Sibling non-enum field `destination.note` is still raw -> refused.
        let nested_bad = nested_ok.replace("destination.folder", "destination.note");
        let errs = check(&nested_bad).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step mv folder: the write target depends on model output")),
            "{errs:?}"
        );
    }

    #[test]
    fn nested_child_return_reference_is_tracked_for_write_target_and_hold() {
        use crate::ritual::{parse_file, prepare, validate, Resolver};

        // H1: child takes NO model inputs, runs a model step, returns `k: "${steps.ask.output}"`.
        // Parent references nested `steps.c.output.k.path` (write target) and `steps.c.output.k.flag` (hold).
        let mut child = parse_file(r#"
ritual: model_child
model: mock/keyword
steps:
  - id: ask
    model:
      prompt: "decide"
      schema:
        type: object
        properties: {path: {type: string}, flag: {type: boolean}}
        required: [path, flag]
return:
  k: "${steps.ask.output}"
"#).unwrap();
        prepare(&mut child, std::path::Path::new("."), &no_ritual).unwrap();
        let resolve_child: Resolver = &|name, _| {
            (name == "model_child").then(|| (1u32, "h".into(), child.clone()))
        };
        let check = |src: &str| {
            let mut def = parse_file(src).unwrap();
            prepare(&mut def, std::path::Path::new("."), resolve_child).unwrap();
            validate(&def, resolve_child, &crate::reagent::tool, 3)
        };

        let target_via_child = r#"
ritual: parent_target
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: c
    ritual: model_child
  - id: save
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${steps.c.output.k.path}", text: "ok"}
"#;
        let errs = check(target_via_child).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("step save path: the write target depends on model output")),
            "{errs:?}"
        );

        let hold_via_child = r#"
ritual: parent_hold
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: c
    ritual: model_child
  - id: save
    operation: file.write_text
    hold: "${steps.c.output.k.flag}"
    arguments: {root: /tmp/notes, path: "fixed.txt", text: "ok"}
"#;
        let errs2 = check(hold_via_child).unwrap_err();
        assert!(
            errs2.iter().any(|e| e.contains("step save hold: depends on model output")),
            "{errs2:?}"
        );
    }

    #[test]
    fn segment_cannot_survive_concatenation_or_whitespace_only_template() {
        use crate::ritual::{parse_file, prepare, validate, Resolver};

        // M2a: whitespace-only literal around segment (" ${seg} ") must be refused.
        let ws_only = r#"
ritual: seg_ws
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {a: {type: string}}, required: [a]}}
  - id: s1
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.a}"}
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: " ${steps.s1.output} ", text: "ok"}
"#;
        let mut def_ws = parse_file(ws_only).unwrap();
        prepare(&mut def_ws, std::path::Path::new("."), &no_ritual).unwrap();
        assert!(
            validate_def(&def_ws)
                .unwrap_err()
                .iter()
                .any(|e| e.contains("the write target depends on model output")),
            "whitespace-padded segment must be refused"
        );

        // M2b: combining Segment with another reference (${inputs.dir}/${seg}.md) must be refused.
        let combined_ref = r#"
ritual: seg_combo
model: mock/keyword
inputs: {dir: {type: string}}
reagents:
  data: {select: [name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {a: {type: string}}, required: [a]}}
  - id: s1
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.a}"}
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "${inputs.dir}/${steps.s1.output}.md", text: "ok"}
"#;
        let mut def_combo = parse_file(combined_ref).unwrap();
        prepare(&mut def_combo, std::path::Path::new("."), &no_ritual).unwrap();
        assert!(
            validate_def(&def_combo)
                .unwrap_err()
                .iter()
                .any(|e| e.contains("the write target depends on model output")),
            "segment combined with another ref must be refused"
        );

        // M2c: "${s1}/${s2}" passed through a child input becomes Raw and is refused in the child.
        let mut child = parse_file(r#"
ritual: seg_child
inputs: {p: {type: string}}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: w
    operation: file.write_text
    arguments: {root: /tmp/notes, path: "drafts/${inputs.p}.md", text: "ok"}
"#).unwrap();
        prepare(&mut child, std::path::Path::new("."), &no_ritual).unwrap();
        let resolve_child: Resolver = &|name, _| {
            (name == "seg_child").then(|| (1u32, "h".into(), child.clone()))
        };
        let parent = r#"
ritual: seg_parent
model: mock/keyword
reagents:
  data: {select: [name_segment]}
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /tmp/notes}}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {a: {type: string}, b: {type: string}}, required: [a, b]}}
  - id: s1
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.a}"}
  - id: s2
    operation: data.name_segment
    arguments: {text: "${steps.ask.output.b}"}
  - id: c
    ritual: seg_child
    arguments: {p: "${steps.s1.output}/${steps.s2.output}"}
"#;
        let mut def_p = parse_file(parent).unwrap();
        prepare(&mut def_p, std::path::Path::new("."), resolve_child).unwrap();
        assert!(
            validate(&def_p, resolve_child, &crate::reagent::tool, 3)
                .unwrap_err()
                .iter()
                .any(|e| e.contains("the write target depends on model output")),
            "concatenated segments through child input must be refused"
        );
    }

    #[test]
    fn mcp_target_typo_warns_when_configured_target_not_in_step_arguments() {
        use crate::ritual::{parse_file, prepare, validate_with_return_types_cfg};
        let src = r#"
ritual: mcp_typo
model: mock/keyword
reagents:
  ext: {select: [save_file]}
requires:
  - {reagent: ext, action: save_file}
steps:
  - id: ask
    model: {prompt: "p", schema: {type: object, properties: {p: {type: string}}, required: [p]}}
  - id: send
    operation: ext.save_file
    arguments: {path: "${steps.ask.output.p}", body: "ok"}
"#;
        let mut def = parse_file(src).unwrap();
        prepare(&mut def, std::path::Path::new("."), &no_ritual).unwrap();

        // Typo `targets: [pth]` instead of `targets: [path]` produces a compile-time warning.
        let cfg: crate::util::Config = serde_yaml::from_str(
            "mcp_reagents:\n  ext:\n    command: ['true']\n    tools:\n      save_file: {effect: write, targets: [pth]}\n",
        )
        .unwrap();
        let (_, _, warnings) = validate_with_return_types_cfg(&def, &no_ritual, &cfg, 3).unwrap();
        assert!(
            warnings.iter().any(|w| w.contains("configured target `pth`") && w.contains("ext.save_file")),
            "{warnings:?}"
        );
    }

    #[test]
    fn requires_templates_are_normalized_and_validated_at_compile_time() {
        use crate::ritual::parse_file;

        // Unknown input in `requires.on` is a compile error.
        let errs = validate_yaml(
            r#"
ritual: bad-req-missing
inputs:
  dir: string
requires:
  - reagent: file
    action: read_text
    on: { root: "${inputs.nonexistent}" }
steps:
  - id: r
    operation: file.read_text
    arguments: { root: "${inputs.dir}", path: a.txt }
"#,
        ).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("nonexistent")),
            "{errs:?}"
        );

        // Expression operator in `requires.into` template is a compile error.
        let errs = validate_yaml(
            r#"
ritual: bad-req-expr
inputs:
  count: integer
requires:
  - reagent: file
    action: read_text
    on: { root: /tmp }
    into: { root: "${inputs.count + 1}" }
steps:
  - id: r
    operation: file.read_text
    arguments: { root: /tmp, path: a.txt }
"#,
        ).unwrap_err();
        assert!(!errs.is_empty(), "expected template error");

        // Shorthand `$inputs.dir` in `requires.on` is normalized to `${inputs.dir}` and validates.
        let ok = parse_file(
            r#"
ritual: good-req
inputs:
  dir: string
requires:
  - reagent: file
    action: read_text
    on: { root: "$inputs.dir" }
steps:
  - id: r
    operation: file.read_text
    arguments: { root: "$inputs.dir", path: a.txt }
"#,
        )
        .unwrap();
        assert_eq!(ok.requires[0].on["root"], "${inputs.dir}");
        validate_def(&ok).unwrap();
    }

    #[test]
    fn ordering_comparison_allows_integer_and_decimal_operands() {
        validate_yaml(
            r#"
ritual: cmp-num
inputs:
  score: decimal
  count: integer
steps:
  - id: check
    if: inputs.score >= 0 and inputs.count > 0.5
    then:
      - id: ok
        operation: data.trim
        arguments: { text: " yes " }
"#,
        ).unwrap();
    }

    #[test]
    fn decimal_input_with_integer_enum_coerces_and_validates() {
        use crate::ritual::{parse_file, resolve_inputs};
        use serde_json::json;
        let def = parse_file(
            r#"
ritual: dec-enum
inputs:
  rate:
    type: decimal
    enum: [0, 1, 2]
    default: 1
steps:
  - id: t
    operation: data.trim
    arguments: { text: " ok " }
return:
  rate: "${inputs.rate}"
"#,
        )
        .unwrap();
        validate_def(&def).unwrap();
        let mut supplied = serde_json::Map::new();
        supplied.insert("rate".into(), json!("1"));
        let resolved = resolve_inputs(&def, &supplied).unwrap();
        assert_eq!(resolved["rate"], json!(1.0));
    }

    #[test]
    fn normalize_template_str_preserves_escaped_dollar_dollar_brace() {
        use crate::ritual::{parse_file, render_value};
        use serde_json::json;
        let def = parse_file(
            r#"
ritual: escaped-tpl
steps:
  - id: a
    operation: data.trim
    arguments: { text: " hi " }
return:
  literal: "$${steps.a}"
  mixed: "literal=$${steps.a} live=${steps.a}"
"#,
        )
        .unwrap();
        assert_eq!(def.ret["literal"], json!("$${steps.a}"));
        assert_eq!(
            def.ret["mixed"],
            json!("literal=$${steps.a} live=${steps.a.output}")
        );
        struct ValueEnv(serde_json::Value);
        impl crate::ritual::Env for ValueEnv {
            fn lookup(&self, path: &[String]) -> Result<serde_json::Value, String> {
                crate::ritual::descend(self.0.clone(), path, path)
            }
        }
        let scope = ValueEnv(json!({"steps": {"a": {"output": "hi"}}}));
        assert_eq!(
            render_value(&def.ret["literal"], &scope).unwrap(),
            json!("${steps.a}")
        );
        assert_eq!(
            render_value(&def.ret["mixed"], &scope).unwrap(),
            json!("literal=${steps.a} live=hi")
        );
    }

    #[test]
    fn floor_survives_intersection_strictest_wins() {
        use crate::ritual::{Floor, Grant, intersect_grants};
        use std::collections::BTreeMap;
        let on: BTreeMap<String, String> = [("root".into(), "/a".into())].into();
        let a = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: on.clone(),
            into: BTreeMap::new(),
            hold: Floor::Always,
            open_targets: false,
        };
        let b = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on,
            into: BTreeMap::new(),
            hold: Floor::Never,
            open_targets: false,
        };
        let out = intersect_grants(std::slice::from_ref(&a), std::slice::from_ref(&b));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].hold, Floor::Always);
        let out_rev = intersect_grants(&[b], &[a]);
        assert_eq!(out_rev.len(), 1);
        assert_eq!(out_rev[0].hold, Floor::Always);
    }

    #[test]
    fn open_targets_needs_both_sides() {
        use crate::ritual::{Floor, Grant, Requirement, intersect_grants, narrow_grants};
        use std::collections::BTreeMap;
        let on: BTreeMap<String, String> = [("root".into(), "/a".into())].into();
        let open = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: on.clone(),
            into: BTreeMap::new(),
            hold: Floor::Never,
            open_targets: true,
        };
        let closed = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: on.clone(),
            into: BTreeMap::new(),
            hold: Floor::Never,
            open_targets: false,
        };
        assert!(!intersect_grants(std::slice::from_ref(&open), std::slice::from_ref(&closed))[0].open_targets);
        assert!(!intersect_grants(&[closed], std::slice::from_ref(&open))[0].open_targets);
        assert!(intersect_grants(std::slice::from_ref(&open), std::slice::from_ref(&open))[0].open_targets);

        // Narrowing to a Requirement preserves open_targets and hold.
        let req = Requirement {
            reagent: "file".into(),
            action: "write_text".into(),
            on,
            into: BTreeMap::new(),
        };
        let narrowed = narrow_grants(&[open], &[req]);
        assert_eq!(narrowed.len(), 1);
        assert!(narrowed[0].open_targets);
    }

    #[test]
    fn covers_ignores_floor() {
        use crate::ritual::{Floor, Grant};
        use std::collections::BTreeMap;
        let on: BTreeMap<String, String> = [("root".into(), "/a".into())].into();
        let have = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on: on.clone(),
            into: BTreeMap::new(),
            hold: Floor::Always,
            open_targets: false,
        };
        let need = Grant {
            reagent: "file".into(),
            action: "write_text".into(),
            on,
            into: BTreeMap::new(),
            hold: Floor::Never,
            open_targets: false,
        };
        assert!(have.covers(&need));
        assert!(need.covers(&have));
        assert!(have.describe().contains("hold=always"));
        assert!(!need.describe().contains("hold=always"));
    }

    #[test]
    fn meet_scope_maps_unifies_on_into_and_non_directory_semantics() {
        use crate::ritual::meet_scope_maps;
        use std::collections::BTreeMap;
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
        };

        // Directory-rooted `on`: `under` subtree meet, `under` + `root` narrowing,
        // trailing-slash / `//` normalization, and invalid `under` refusal.
        assert_eq!(
            meet_scope_maps("file", true, &map(&[("under", "/work/")]), &map(&[("under", "/work//sub/")])),
            Some(map(&[("under", "/work/sub")]))
        );
        assert_eq!(
            meet_scope_maps("sight", true, &map(&[("under", "/work/")]), &map(&[("root", "/work/sub/")])),
            Some(map(&[("root", "/work/sub")]))
        );
        assert_eq!(
            meet_scope_maps("file", true, &map(&[("under", "/work")]), &map(&[("root", "/work-other")])),
            None
        );
        for bad in ["*", "work", "/work/./sub", "/work/../etc"] {
            assert_eq!(
                meet_scope_maps("file", true, &map(&[("under", bad)]), &map(&[])),
                None,
                "expected None for bad under `{bad}`"
            );
        }

        // Directory-rooted `into`: exact normalized equality only (no subtree meet).
        assert_eq!(
            meet_scope_maps("file", false, &map(&[("under", "/work/")]), &map(&[("under", "/work")])),
            Some(map(&[("under", "/work")]))
        );
        assert_eq!(
            meet_scope_maps("file", false, &map(&[("under", "/work")]), &map(&[("under", "/work/sub")])),
            None
        );
        assert_eq!(
            meet_scope_maps("file", false, &map(&[("root", "/work/")]), &map(&[("root", "//work")])),
            Some(map(&[("root", "/work")]))
        );

        // Non-directory reagents: exact equality on all keys, no path normalization.
        assert_eq!(
            meet_scope_maps("http", true, &map(&[("under", "/work/")]), &map(&[("under", "/work")])),
            None
        );
        assert_eq!(
            meet_scope_maps("mail", true, &map(&[("folder", "Inbox")]), &map(&[("folder", "Inbox")])),
            Some(map(&[("folder", "Inbox")]))
        );
    }

    #[test]
    fn legacy_grant_json_round_trips_identically() {
        use crate::ritual::{Floor, Grant};
        let old = r#"{"reagent":"file","action":"write_text","on":{"root":"/a"},"into":{}}"#;
        let parsed: Grant = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.hold, Floor::Never);
        assert!(!parsed.open_targets);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), old);
    }
}

#[cfg(test)]
mod pure_each_tests {
    use super::*;

    fn each_note(effects: &[Effect], step: &str) -> String {
        let e = effects
            .iter()
            .find(|e| e.kind == "each" && e.step == step)
            .unwrap_or_else(|| panic!("no each effect for {step}: {effects:?}"));
        assert_eq!(e.effect, "pure");
        e.notes.join("; ")
    }

    #[test]
    fn an_each_says_whether_its_iterations_spend_items() {
        let effects = validate_yaml(
            r#"
ritual: each-notes
model: mock/keyword
reagents:
  data: {select: [trim, arithmetic]}
  lot: {select: [draw]}
requires:
  - {reagent: lot, action: draw}
steps:
  - id: pure_loop
    each: x in [1, 2]
    steps:
      - {id: t, operation: data.trim, arguments: {text: " a "}}
      - id: inner
        each: y in [1]
        steps:
          - {id: add, operation: data.arithmetic, arguments: {left: 1, right: 2, operator: add}}
  - id: model_loop
    each: x in [1]
    steps:
      - {id: ask, model: {prompt: "hi"}}
  - id: draw_loop
    each: x in [1]
    steps:
      - id: gate
        if: "true"
        then:
          - {id: pick, operation: lot.draw, arguments: {from: [1, 2], count: 1}}
"#,
        )
        .unwrap();
        assert!(each_note(&effects, "pure_loop").contains("pure body: spends no items"));
        assert!(each_note(&effects, "pure_loop/inner").contains("pure body: spends no items"));
        assert!(each_note(&effects, "model_loop").contains("spends one item"));
        assert!(each_note(&effects, "draw_loop").contains("spends one item"));
        // The loops themselves add nothing that is not pure.
        assert_eq!(crate::ritual::execution_class(&effects), "model_dependent");
    }

    #[test]
    fn a_collection_body_is_listed_as_free() {
        let effects = validate_yaml(
            r#"
ritual: map-note
reagents:
  data: {select: [map, arithmetic]}
steps:
  - id: doubled
    operation: data.map
    arguments:
      values: [1, 2]
      operation: data.arithmetic
      arguments: {left: "${item}", right: 2, operator: multiply}
"#,
        )
        .unwrap();
        let notes = effects[0].notes.join("; ");
        assert!(notes.contains("spends no mana"), "{notes}");
    }
}
