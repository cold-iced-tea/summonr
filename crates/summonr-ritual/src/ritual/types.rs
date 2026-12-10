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

pub fn closed_obj<const N: usize>(entries: [(&str, Ty); N]) -> Ty {
    Ty::Obj {
        fields: entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        closed: true,
    }
}

/// The handle `sight.read_image` returns.
pub fn image_handle_type() -> Ty {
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

pub fn nullable(ty: Ty) -> Ty {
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

    /// Convert this static type to a compact JSON Schema representation for CLI/tool introspection.
    pub fn to_json_schema(&self) -> Value {
        match self {
            Ty::Any => json!({}),
            Ty::Null => json!({"type": "null"}),
            Ty::Bool => json!({"type": "boolean"}),
            Ty::Int => json!({"type": "integer"}),
            Ty::Num => json!({"type": "number"}),
            Ty::Str => json!({"type": "string"}),
            Ty::List(elem) => json!({
                "type": "array",
                "items": elem.to_json_schema(),
            }),
            Ty::Obj { fields, closed } => {
                let mut props = serde_json::Map::new();
                for (k, v) in fields {
                    props.insert(k.clone(), v.to_json_schema());
                }
                let mut obj = json!({
                    "type": "object",
                    "properties": props,
                });
                if *closed {
                    obj["additionalProperties"] = json!(false);
                }
                obj
            }
            Ty::Nullable(inner) => json!({
                "anyOf": [inner.to_json_schema(), {"type": "null"}],
            }),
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
        let parsed = s
            .get("type")
            .and_then(|v| summonr_proto::schema::parse_type(v).ok());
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

