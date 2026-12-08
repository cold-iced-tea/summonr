use super::*;


// ----------------------------------------------------------------- validation

#[derive(Serialize, Clone, Debug)]
pub struct Effect {
    pub step: String,
    pub kind: String,
    pub what: String,
    pub effect: String,
    pub determinism: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unbound: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub open_target: bool,
    /// How the effect is verified and whether it may be held for approval.
    pub notes: Vec<String>,
}

/// Static type inferred for inputs, step outputs, loop variables, and expressions.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Any,
    Null,
    Bool,
    Int,
    Num,
    Str,
    List(Box<Ty>),
    Obj {
        fields: BTreeMap<String, Ty>,
        closed: bool,
    },
    Nullable(Box<Ty>),
}

pub(super) fn closed_obj<const N: usize>(entries: [(&str, Ty); N]) -> Ty {
    Ty::Obj {
        fields: entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        closed: true,
    }
}

/// The handle `sight.read_image` returns.
pub(super) fn image_handle_type() -> Ty {
    closed_obj([
        ("kind", Ty::Str),
        ("root", Ty::Str),
        ("path", Ty::Str),
        ("sha256", Ty::Str),
        ("mime", Ty::Str),
        ("bytes", Ty::Int),
        ("width", Ty::Int),
        ("height", Ty::Int),
    ])
}

pub(super) fn nullable(ty: Ty) -> Ty {
    match ty {
        Ty::Any | Ty::Null | Ty::Nullable(_) => ty,
        other => Ty::Nullable(Box::new(other)),
    }
}

impl Ty {
    pub fn label(&self) -> String {
        match self {
            Ty::Any => "any".into(),
            Ty::Null => "null".into(),
            Ty::Bool => "boolean".into(),
            Ty::Int => "integer".into(),
            Ty::Num => "decimal".into(),
            Ty::Str => "string".into(),
            Ty::List(elem) => {
                if **elem == Ty::Any {
                    "list".into()
                } else {
                    format!("list of {}", elem.label())
                }
            }
            Ty::Obj { .. } => "object".into(),
            Ty::Nullable(inner) => format!("nullable {}", inner.label()),
        }
    }

    /// The static type of a declared input; an `object` or `list`/`array` with
    /// a schema is typed from that schema.
    pub fn from_decl(decl: &InputDecl) -> Ty {
        match (decl.ty.as_str(), &decl.schema) {
            ("object" | "list" | "array", Some(schema)) => Ty::from_schema(schema),
            (ty, _) => Ty::from_input(ty),
        }
    }

    pub fn from_input(ty: &str) -> Ty {
        match ty {
            "integer" => Ty::Int,
            "decimal" => Ty::Num,
            "boolean" => Ty::Bool,
            "string" => Ty::Str,
            "list" | "array" => Ty::List(Box::new(Ty::Any)),
            _ => Ty::Any,
        }
    }

    pub fn from_schema(s: &Value) -> Ty {
        let parsed = s.get("type").and_then(|v| crate::schema::parse_type(v).ok());
        let base = match parsed.map(|(t, _)| t) {
            Some("integer") => Ty::Int,
            Some("number") => Ty::Num,
            Some("boolean") => Ty::Bool,
            Some("string") => Ty::Str,
            Some("null") => Ty::Null,
            Some("array") => {
                let elem = s.get("items").map(Ty::from_schema).unwrap_or(Ty::Any);
                Ty::List(Box::new(elem))
            }
            Some("object") => match s.get("properties").and_then(Value::as_object) {
                Some(props) => {
                    let fields = props
                        .iter()
                        .map(|(k, v)| (k.clone(), Ty::from_schema(v)))
                        .collect();
                    let closed = if props.is_empty() {
                        s.get("additionalProperties") == Some(&Value::Bool(false))
                    } else {
                        s.get("additionalProperties") != Some(&Value::Bool(true))
                    };
                    Ty::Obj { fields, closed }
                }
                None => Ty::Obj {
                    fields: BTreeMap::new(),
                    closed: s.get("additionalProperties") == Some(&Value::Bool(false)),
                },
            },
            _ => {
                if let Some(arr) = s.get("enum").and_then(Value::as_array) {
                    if !arr.is_empty() {
                        if arr.iter().all(Value::is_string) {
                            return Ty::Str;
                        }
                        if arr.iter().all(|v| v.is_i64() || v.is_u64()) {
                            return Ty::Int;
                        }
                        if arr.iter().all(Value::is_boolean) {
                            return Ty::Bool;
                        }
                    }
                }
                Ty::Any
            }
        };
        if parsed.is_some_and(|(_, is_nullable)| is_nullable) {
            nullable(base)
        } else {
            base
        }
    }

    pub fn compatible_with(&self, expected: &Ty) -> bool {
        self.first_mismatch(expected, "", None).is_none()
    }

    /// Return `(path, detail)` for the first leaf where `self` disagrees with
    /// `expected`, or `None` if compatible.
    pub fn first_mismatch(
        &self,
        expected: &Ty,
        path: &str,
        schema: Option<&Value>,
    ) -> Option<(String, String)> {
        match (self, expected) {
            (Ty::Any, _)
            | (_, Ty::Any)
            | (Ty::Int, Ty::Int | Ty::Num)
            | (Ty::Num, Ty::Num)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Str, Ty::Str)
            | (Ty::Null, Ty::Null) => None,
            (Ty::Nullable(a), Ty::Nullable(b)) => a.first_mismatch(b, path, schema),
            (Ty::Nullable(a), b) => {
                if matches!(b, Ty::Null) {
                    None
                } else {
                    a.first_mismatch(b, path, schema)
                }
            }
            (a, Ty::Nullable(b)) => {
                if *a == Ty::Null {
                    None
                } else {
                    let (mismatch_path, detail) = a.first_mismatch(b, path, schema)?;
                    if mismatch_path == path &&
                        !matches!((a, b.as_ref()), (Ty::Obj { .. }, Ty::Obj { .. }))
                    {
                        Some((mismatch_path, format!("has type {}, expected {}", a.label(), expected.label())))
                    } else {
                        Some((mismatch_path, detail))
                    }
                }
            }
            (Ty::List(a), Ty::List(b)) => {
                let elem_path = format!("{path}[]");
                a.first_mismatch(b, &elem_path, schema.and_then(|s| s.get("items")))
            }
            (
                Ty::Obj {
                    fields: a,
                    closed: a_closed,
                },
                Ty::Obj { fields: b, .. },
            ) => {
                let field_path = |k: &str| {
                    if path.is_empty() { k.to_owned() } else { format!("{path}.{k}") }
                };
                if let Some(schema) = schema {
                    if schema["additionalProperties"] == false && *a_closed {
                        if let Some(k) = a.keys().find(|k| !b.contains_key(*k)) {
                            return Some((field_path(k), "field is not allowed".into()));
                        }
                    }
                    if *a_closed {
                        if let Some(k) = schema["required"].as_array().into_iter().flatten()
                            .filter_map(Value::as_str).find(|k| !a.contains_key(*k))
                        {
                            return Some((field_path(k), "missing required field".into()));
                        }
                    }
                }
                for (k, b_ty) in b {
                    let field_schema = schema.and_then(|s| s["properties"].get(k));
                    if let Some(a_ty) = a.get(k) {
                        if let Some(m) = a_ty.first_mismatch(b_ty, &field_path(k), field_schema) {
                            return Some(m);
                        }
                    } else if schema.is_none() && *a_closed && !matches!(b_ty, Ty::Nullable(_)) {
                        return Some((
                            field_path(k),
                            format!("missing field, expected {}", b_ty.label()),
                        ));
                    }
                }
                None
            }
            _ => Some((
                path.to_string(),
                format!("has type {}, expected {}", self.label(), expected.label()),
            )),
        }
    }
}

/// The type of `data.coalesce` over a literal list whose elements have
/// `elems` types. Only the elements up to the first one that cannot be null
/// can be chosen. If there is such an element the result is not nullable,
/// and it has the chosen elements' common type (`any` when they disagree).
/// Otherwise the result is nullable.
pub(super) fn coalesce_type(elems: &[Ty]) -> Ty {
    let certain = elems
        .iter()
        .position(|t| !matches!(t, Ty::Any | Ty::Null | Ty::Nullable(_)));
    let reachable = &elems[..certain.map_or(elems.len(), |i| i + 1)];
    let mut common: Option<Ty> = None;
    for t in reachable {
        let t = match t {
            Ty::Null => continue,
            Ty::Nullable(inner) => (**inner).clone(),
            other => other.clone(),
        };
        common = Some(match common {
            None => t,
            Some(prev) if prev == t => prev,
            Some(_) => Ty::Any,
        });
    }
    match (certain, common) {
        (Some(_), Some(t)) => t,
        (None, Some(t)) => nullable(t),
        (_, None) if elems.is_empty() => Ty::Any,
        (_, None) => Ty::Null,
    }
}

/// The type of a list with elements of `elems` types: their common type, or
/// `any` when they disagree.
pub(super) fn list_of(elems: impl IntoIterator<Item = Ty>) -> Ty {
    let mut elem: Option<Ty> = None;
    for t in elems {
        elem = Some(match elem {
            None => t,
            Some(prev) if prev == t => prev,
            Some(_) => Ty::Any,
        });
    }
    Ty::List(Box::new(elem.unwrap_or(Ty::Any)))
}

pub(super) fn operation_output_type(
    op: &str,
    args: Option<&BTreeMap<String, Value>>,
    arg_types: &BTreeMap<String, Ty>,
) -> Ty {
    match op {
        "sight.read_image" => image_handle_type(),
        "data.arithmetic" | "data.count" | "data.sum_integers" | "data.clamp" | "data.abs" => Ty::Int,
        "data.compare"
        | "data.all"
        | "data.any"
        | "data.logic"
        | "data.contains"
        | "data.starts_with"
        | "data.ends_with" => Ty::Bool,
        "data.assert" => closed_obj([("passed", Ty::Bool)]),
        "data.trim"
        | "data.join"
        | "data.replace"
        | "data.sha256"
        | "data.canonical_json"
        | "data.case"
        | "data.name_segment" => Ty::Str,
        "data.choose" => match args.and_then(|a| a.get("from")) {
            Some(Value::Array(items)) if !items.is_empty() => {
                if items.iter().all(Value::is_string) {
                    Ty::Str
                } else if items.iter().all(|v| v.is_i64() || v.is_u64()) {
                    Ty::Int
                } else if items.iter().all(Value::is_boolean) {
                    Ty::Bool
                } else {
                    Ty::Any
                }
            }
            Some(Value::Object(map)) if !map.is_empty() => {
                if map.values().all(Value::is_string) {
                    Ty::Str
                } else if map.values().all(|v| v.is_i64() || v.is_u64()) {
                    Ty::Int
                } else if map.values().all(Value::is_boolean) {
                    Ty::Bool
                } else {
                    Ty::Any
                }
            }
            _ => Ty::Any,
        },
        "data.keys" | "data.split" | "data.lines" | "data.paths_outside" | "git.repos" => Ty::List(Box::new(Ty::Str)),
        "data.decode_result" => closed_obj([
            ("found", Ty::Bool),
            ("valid", Ty::Bool),
            ("error", nullable(Ty::Str)),
            ("value", Ty::Any),
            ("patch", Ty::Str),
            ("has_patch", Ty::Bool),
            ("report", Ty::Any),
            ("report_status", nullable(Ty::Str)),
            ("model", nullable(Ty::Str)),
            ("agent", nullable(Ty::Str)),
            ("gpu", nullable(Ty::Str)),
            ("seconds", nullable(Ty::Num)),
        ]),
        "data.inspect_patch" => closed_obj([
            ("safe", Ty::Bool),
            ("files", Ty::List(Box::new(Ty::Str))),
            ("reason", nullable(Ty::Str)),
        ]),
        "data.flag_diff_claims" => closed_obj([
            ("patch", Ty::Str),
            ("flagged_count", Ty::Int),
            ("flagged_lines", Ty::List(Box::new(Ty::Str))),
        ]),
        "data.range" => Ty::List(Box::new(Ty::Int)),
        "data.index_of" => nullable(Ty::Int),
        // An empty or all-null list gives null.
        "data.coalesce" => match arg_types.get("values") {
            Some(Ty::List(elem)) => nullable((**elem).clone()),
            _ => Ty::Any,
        },
        "data.flatten" => match arg_types.get("values") {
            Some(Ty::List(elem)) => match &**elem {
                Ty::List(inner) => Ty::List(inner.clone()),
                _ => Ty::List(Box::new(Ty::Any)),
            },
            _ => Ty::List(Box::new(Ty::Any)),
        },
        "data.min" | "data.max" => match arg_types.get("values") {
            Some(Ty::List(elem)) => (**elem).clone(),
            _ => Ty::Any,
        },
        "data.select" => match (arg_types.get("then"), arg_types.get("else")) {
            (Some(a), Some(b)) if a == b => a.clone(),
            (Some(Ty::Null), Some(b)) => nullable(b.clone()),
            (Some(a), Some(Ty::Null)) => nullable(a.clone()),
            _ => Ty::Any,
        },
        "data.slice" | "data.sort" | "data.unique" | "data.unique_by" | "data.filter" => match arg_types.get("values")
        {
            Some(Ty::List(elem)) => Ty::List(elem.clone()),
            _ => Ty::List(Box::new(Ty::Any)),
        },
        "data.concat" => match (arg_types.get("left"), arg_types.get("right")) {
            (Some(Ty::List(a)), Some(Ty::List(b))) if a == b => Ty::List(a.clone()),
            _ => Ty::List(Box::new(Ty::Any)),
        },
        "data.map" => {
            let elem = args
                .and_then(|m| m.get("operation"))
                .and_then(Value::as_str)
                .map(|inner| operation_output_type(inner, None, &BTreeMap::new()))
                .unwrap_or(Ty::Any);
            Ty::List(Box::new(elem))
        }
        "data.fold" => args
            .and_then(|m| m.get("operation"))
            .and_then(Value::as_str)
            .map(|inner| operation_output_type(inner, None, &BTreeMap::new()))
            .unwrap_or(Ty::Any),
        "data.parse_json" => args
            .and_then(|m| m.get("schema"))
            .map(Ty::from_schema)
            .unwrap_or(Ty::Any),
        "data.project" => match args
            .and_then(|m| m.get("fields"))
            .and_then(Value::as_array)
        {
            Some(arr) if arr.iter().all(Value::is_string) => {
                let src = arg_types.get("value");
                let mut fields = BTreeMap::new();
                for f in arr {
                    let name = f.as_str().unwrap().to_string();
                    let f_ty = match src {
                        Some(Ty::Obj { fields: sf, .. }) => sf.get(&name).cloned().unwrap_or(Ty::Any),
                        _ => Ty::Any,
                    };
                    fields.insert(name, f_ty);
                }
                Ty::Obj {
                    fields,
                    closed: true,
                }
            }
            _ => Ty::Obj {
                fields: BTreeMap::new(),
                closed: false,
            },
        },
        "data.merge" => match (arg_types.get("left"), arg_types.get("right")) {
            (
                Some(Ty::Obj {
                    fields: lf,
                    closed: lc,
                }),
                Some(Ty::Obj {
                    fields: rf,
                    closed: rc,
                }),
            ) => {
                let mut fields = lf.clone();
                let policy = args
                    .and_then(|m| m.get("conflict"))
                    .and_then(Value::as_str)
                    .unwrap_or("right");
                for (k, v) in rf {
                    if !fields.contains_key(k) || policy != "left" {
                        fields.insert(k.clone(), v.clone());
                    }
                }
                Ty::Obj {
                    fields,
                    closed: *lc && *rc,
                }
            }
            _ => Ty::Obj {
                fields: BTreeMap::new(),
                closed: false,
            },
        },
        "data.set" => match (
            arg_types.get("value"),
            args.and_then(|m| m.get("field")).and_then(Value::as_str),
        ) {
            (
                Some(Ty::Obj {
                    fields: vf,
                    closed,
                }),
                Some(field),
            ) if !field.contains("${") => {
                let mut fields = vf.clone();
                let item_ty = arg_types.get("item").cloned().unwrap_or(Ty::Any);
                fields.insert(field.to_string(), item_ty);
                Ty::Obj {
                    fields,
                    closed: *closed,
                }
            }
            _ => Ty::Obj {
                fields: BTreeMap::new(),
                closed: false,
            },
        },
        "data.omit" => match (
            arg_types.get("value"),
            args.and_then(|m| m.get("fields")).and_then(Value::as_array),
        ) {
            (
                Some(Ty::Obj {
                    fields: vf,
                    closed,
                }),
                Some(arr),
            ) if arr.iter().all(|v| v.as_str().is_some_and(|s| !s.contains("${"))) => {
                let mut fields = vf.clone();
                for f in arr {
                    if let Some(name) = f.as_str() {
                        fields.remove(name);
                    }
                }
                Ty::Obj {
                    fields,
                    closed: *closed,
                }
            }
            _ => Ty::Obj {
                fields: BTreeMap::new(),
                closed: false,
            },
        },
        "data.entries" => Ty::List(Box::new(closed_obj([("key", Ty::Str), ("value", Ty::Any)]))),
        "data.from_entries" => Ty::Obj {
            fields: BTreeMap::new(),
            closed: false,
        },
        "mail.search" => Ty::List(Box::new(closed_obj([
            ("id", Ty::Str),
            ("from", Ty::Str),
            ("subject", Ty::Str),
            ("date", Ty::Str),
        ]))),
        "mail.read" => closed_obj([
            ("id", Ty::Str),
            ("folder", Ty::Str),
            ("from", Ty::Str),
            ("subject", Ty::Str),
            ("text", Ty::Str),
            ("truncated", Ty::Bool),
        ]),
        "mail.locate" => closed_obj([
            ("id", Ty::Str),
            ("folder", nullable(Ty::Str)),
            ("exists", Ty::Bool),
        ]),
        "mail.move" => closed_obj([
            ("id", Ty::Str),
            ("from", Ty::Str),
            ("to", Ty::Str),
            ("moved", Ty::Bool),
            ("already_there", nullable(Ty::Bool)),
            ("held", nullable(Ty::Bool)),
            ("petition", nullable(Ty::Str)),
        ]),
        "file.read_text" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            ("text", Ty::Str),
            ("bytes", Ty::Int),
            ("sha256", Ty::Str),
        ]),
        "file.read_json" => {
            let val_ty = args
                .and_then(|m| m.get("schema"))
                .map(Ty::from_schema)
                .unwrap_or(Ty::Any);
            closed_obj([
                ("root", Ty::Str),
                ("path", Ty::Str),
                ("value", val_ty),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
            ])
        }
        "file.stat" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            ("exists", Ty::Bool),
            ("kind", nullable(Ty::Str)),
            ("bytes", nullable(Ty::Int)),
            ("sha256", nullable(Ty::Str)),
        ]),
        "file.walk" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            ("paths", Ty::List(Box::new(Ty::Str))),
            ("truncated", Ty::Bool),
        ]),
        "file.list" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            (
                "entries",
                Ty::List(Box::new(closed_obj([("name", Ty::Str), ("kind", Ty::Str)]))),
            ),
        ]),
        "file.write_text" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            ("bytes", Ty::Int),
            ("sha256", Ty::Str),
            ("held", nullable(Ty::Bool)),
            ("petition", nullable(Ty::Str)),
        ]),
        "file.append_jsonl" => closed_obj([
            ("root", Ty::Str),
            ("path", Ty::Str),
            ("bytes_appended", Ty::Int),
            ("record_sha256", Ty::Str),
            ("sha256", Ty::Str),
            ("held", nullable(Ty::Bool)),
            ("petition", nullable(Ty::Str)),
        ]),
        "http.get_text" => closed_obj([
            ("url", Ty::Str),
            ("status", Ty::Int),
            ("content_type", Ty::Str),
            ("text", Ty::Str),
            ("bytes", Ty::Int),
            ("sha256", Ty::Str),
        ]),
        "http.get_json" => {
            let val_ty = args
                .and_then(|m| m.get("schema"))
                .map(Ty::from_schema)
                .unwrap_or(Ty::Any);
            closed_obj([
                ("url", Ty::Str),
                ("status", Ty::Int),
                ("content_type", Ty::Str),
                ("value", val_ty),
                ("bytes", Ty::Int),
                ("sha256", Ty::Str),
            ])
        }
        "trial.run" => closed_obj([
            ("passed", Ty::Bool),
            ("code", nullable(Ty::Int)),
            ("tail", Ty::Str),
        ]),
        "lot.draw" => {
            let drawn_ty = match arg_types.get("from") {
                Some(Ty::List(elem)) => Ty::List(elem.clone()),
                _ => Ty::List(Box::new(Ty::Any)),
            };
            closed_obj([
                ("drawn", drawn_ty),
                ("seed", Ty::Str),
                ("sources", Ty::List(Box::new(Ty::Str))),
            ])
        }
        "cmd.list" => Ty::List(Box::new(closed_obj([
            ("command", Ty::Str),
            ("effect", Ty::Str),
            ("params", Ty::List(Box::new(Ty::Str))),
        ]))),
        "cmd.read" | "cmd.write" => closed_obj([
            ("command", Ty::Str),
            ("passed", Ty::Bool),
            ("code", Ty::Int),
            ("stdout", Ty::Str),
            ("stderr", Ty::Str),
            ("tail", Ty::Str),
            ("json", Ty::Any),
            ("duration_ms", Ty::Int),
            ("held", nullable(Ty::Bool)),
            ("petition", nullable(Ty::Str)),
        ]),
        "git.log" => Ty::List(Box::new(closed_obj([
            ("id", Ty::Str),
            ("author", Ty::Str),
            ("subject", Ty::Str),
            ("kind", Ty::Str),
            ("files", Ty::List(Box::new(Ty::Str))),
        ]))),
        "git.status" => closed_obj([
            ("branch", nullable(Ty::Str)),
            ("clean", Ty::Bool),
            ("summary", Ty::Str),
            ("changed", Ty::List(Box::new(Ty::Str))),
        ]),
        "git.ahead_behind" => closed_obj([("ahead", Ty::Int), ("behind", Ty::Int)]),
        "git.merged" => closed_obj([("merged", Ty::Bool)]),
        "git.head" => closed_obj([("commit", Ty::Str)]),
        "git.remote_head" => closed_obj([("commit", nullable(Ty::Str))]),
        "git.worktrees" => Ty::List(Box::new(closed_obj([
            ("path", Ty::Str),
            ("branch", nullable(Ty::Str)),
            ("head", Ty::Str),
            ("clean", nullable(Ty::Bool)),
            ("main", Ty::Bool),
            ("prunable", Ty::Bool),
            ("locked", Ty::Bool),
        ]))),
        "git.branches" => Ty::List(Box::new(closed_obj([
            ("name", Ty::Str),
            ("merged", Ty::Bool),
            ("current", Ty::Bool),
        ]))),
        "git.info" => closed_obj([("trunk", Ty::Str), ("remote", Ty::Str)]),
        "git.worktree_for" => closed_obj([
            ("path", nullable(Ty::Str)),
            ("clean", nullable(Ty::Bool)),
            ("summary", Ty::Str),
            ("changed", Ty::List(Box::new(Ty::Str))),
        ]),
        "git.branch_exists" => closed_obj([("exists", Ty::Bool)]),
        "git.cleanup_plan" => closed_obj([
            (
                "worktrees",
                Ty::List(Box::new(closed_obj([
                    ("path", Ty::Str),
                    ("branch", nullable(Ty::Str)),
                    ("action", Ty::Str),
                    ("reason", Ty::Str),
                ]))),
            ),
            (
                "branches",
                Ty::List(Box::new(closed_obj([
                    ("name", Ty::Str),
                    ("action", Ty::Str),
                    ("reason", Ty::Str),
                ]))),
            ),
        ]),
        "git.fetch" => closed_obj([("fetched", Ty::Bool)]),
        "git.merge_ff" => closed_obj([("trunk", Ty::Str), ("commit", Ty::Str)]),
        "git.push" => closed_obj([("branch", Ty::Str), ("commit", Ty::Str)]),
        "git.delete_branch" => closed_obj([("deleted", Ty::Str)]),
        "git.delete_remote_branch" => closed_obj([
            ("deleted", Ty::Str),
            ("remote", Ty::Str),
            ("existed", Ty::Bool),
        ]),
        "git.remove_worktree" => closed_obj([("removed", Ty::Str)]),
        "git.worktree_add" => closed_obj([
            ("path", Ty::Str),
            ("branch", Ty::Str),
            ("commit", Ty::Str),
        ]),
        "git.commit" => closed_obj([
            ("commit", Ty::Str),
            ("files", Ty::List(Box::new(Ty::Str))),
        ]),
        "git.hash_paths" => closed_obj([
            ("hashes", Ty::Obj { fields: BTreeMap::new(), closed: false }),
            ("digest", Ty::Str),
        ]),
        "git.diff" => closed_obj([
            ("base_sha", Ty::Str),
            ("head_sha", Ty::Str),
            ("patch", Ty::Str),
            ("files", Ty::List(Box::new(Ty::Str))),
        ]),
        "git.apply_patch" => closed_obj([
            ("applied", Ty::Bool),
            ("already_applied", Ty::Bool),
            ("files", Ty::List(Box::new(Ty::Str))),
            ("reason", nullable(Ty::Str)),
        ]),
        "gh.pr_for" | "gh.pr_create" => closed_obj([("url", nullable(Ty::Str))]),
        "gh.pr_checks" => closed_obj([
            ("head", Ty::Str),
            (
                "checks",
                Ty::List(Box::new(closed_obj([
                    ("name", Ty::Str),
                    ("status", Ty::Str),
                    ("conclusion", nullable(Ty::Str)),
                ]))),
            ),
            ("complete", Ty::Bool),
            ("passed", Ty::Bool),
        ]),
        "gh.pr_checks_wait" => closed_obj([
            ("state", Ty::Str),
            ("head", Ty::Str),
            (
                "checks",
                Ty::List(Box::new(closed_obj([
                    ("name", Ty::Str),
                    ("status", Ty::Str),
                    ("conclusion", nullable(Ty::Str)),
                ]))),
            ),
            ("complete", Ty::Bool),
            ("passed", Ty::Bool),
        ]),
        "gh.pr_open" => closed_obj([("url", Ty::Str), ("existing", Ty::Bool)]),
        "gh.pr_merge" => closed_obj([("url", Ty::Str), ("number", Ty::Int), ("head", Ty::Str)]),
        "colab.list_runtimes" => closed_obj([(
            "runtimes",
            Ty::List(Box::new(closed_obj([
                ("name", Ty::Str),
                ("accelerator", Ty::Str),
                ("state", Ty::Str),
            ]))),
        )]),
        "colab.acquire_runtime" => closed_obj([
            ("state", Ty::Str),
            ("runtime", nullable(Ty::Str)),
            ("accelerator", nullable(Ty::Str)),
            ("attempts", Ty::Int),
        ]),
        "colab.upload" => closed_obj([
            ("remote_path", Ty::Str),
            ("bytes", Ty::Int),
            ("sha256", Ty::Str),
        ]),
        "colab.download" => closed_obj([
            ("local_path", Ty::Str),
            ("bytes", Ty::Int),
            ("sha256", nullable(Ty::Str)),
            ("found", Ty::Bool),
        ]),
        "colab.execute_wait" => closed_obj([
            ("state", Ty::Str),
            ("output", Ty::Str),
            ("truncated", Ty::Bool),
            ("duration_ms", Ty::Int),
            ("attempts", Ty::Int),
        ]),
        _ => Ty::Any,
    }
}

