//! The MCP tool list.

use super::*;

impl Core {
    pub(super) fn tools_list(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Tools = decode(p)?;
        let include_schemas = p.schemas || p.filter.is_some();
        let mut out: Vec<Value> = reagent::all_tools()
            .map(|t| {
                let mut entry = json!({
                    "reagent": t.reagent,
                    "tool": t.name,
                    "effect": t.effect,
                    "determinism": t.determinism,
                    "description": t.description,
                    "provenance": "built-in implementation",
                });
                if include_schemas {
                    let op = format!("{}.{}", t.reagent, t.name);
                    entry["input_schema"] = reagent::input_schema(&op).unwrap_or_else(|| json!({}));
                    entry["output_schema"] = reagent::output_schema(&op);
                }
                entry
            })
            .collect();
        for (rname, mcp) in &self.cfg.mcp_reagents {
            for (tname, t) in &mcp.tools {
                let effect = if t.effect == "read" { "read" } else { "write" };
                let mut entry = json!({
                    "reagent": rname,
                    "tool": tname,
                    "effect": effect,
                    "determinism": "external",
                    "description": t.description.as_deref().unwrap_or(""),
                    "provenance": "configured mcp reagent",
                });
                if include_schemas {
                    entry["input_schema"] = json!({});
                    entry["output_schema"] = json!({});
                }
                out.push(entry);
            }
        }
        for (rname, wasm) in &self.cfg.wasm_reagents {
            for (tname, t) in &wasm.tools {
                let (effect, determinism) = match t.effect.as_str() {
                    "pure" => ("pure", "deterministic"),
                    "read" => ("read", "deterministic over live state"),
                    _ => ("write", "external"),
                };
                let mut entry = json!({
                    "reagent": rname,
                    "tool": tname,
                    "effect": effect,
                    "determinism": determinism,
                    "description": t.description,
                    "provenance": "configured wasm reagent",
                });
                if include_schemas {
                    entry["input_schema"] = json!({});
                    entry["output_schema"] = json!({});
                }
                out.push(entry);
            }
        }
        if let Some(filter) = p.filter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let filtered: Vec<Value> = if let Some((r, t)) = filter.split_once('.') {
                out.iter()
                    .filter(|v| v["reagent"] == r && v["tool"] == t)
                    .cloned()
                    .collect()
            } else {
                out.iter()
                    .filter(|v| v["reagent"] == filter)
                    .cloned()
                    .collect()
            };
            if filtered.is_empty() {
                let mut reagents: Vec<String> = out
                    .iter()
                    .filter_map(|v| v["reagent"].as_str().map(String::from))
                    .collect();
                reagents.sort();
                reagents.dedup();
                let msg = if let Some((r, t)) = filter.split_once('.') {
                    let tools: Vec<&str> = out
                        .iter()
                        .filter(|v| v["reagent"] == r)
                        .filter_map(|v| v["tool"].as_str())
                        .collect();
                    if tools.is_empty() {
                        format!("unknown reagent `{r}`; available reagents: {}", reagents.join(", "))
                    } else {
                        format!("reagent `{r}` has no tool `{t}`; available: {}", tools.join(", "))
                    }
                } else {
                    format!("unknown reagent `{filter}`; available reagents: {}", reagents.join(", "))
                };
                return Err(RpcErr::not_found(msg));
            }
            return Ok(Value::Array(filtered));
        }
        Ok(Value::Array(out))
    }
}
