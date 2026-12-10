//! Host wrappers around `summonr_ritual::ritual`: filesystem document binding
//! (`prepare`) and built-in reagent + `Config` validation (`BuiltinCatalog`).

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use summonr_proto::tool::ToolMeta;

pub use summonr_ritual::ritual::*;

/// Embed bound documents from `base` and pin child rituals, so the saved
/// definition no longer depends on files or on later versions of anything it calls.
pub fn prepare(def: &mut Ritual, base: &Path, resolve: Resolver) -> Result<(), String> {
    prepare_with_reader(def, resolve, &|rel| {
        let path = base.join(rel);
        std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    })
}

/// Host `ToolCatalog` backed by the built-in reagents and optional runtime `Config`.
pub struct BuiltinCatalog<'a>(pub Option<&'a crate::util::Config>);

impl ToolCatalog for BuiltinCatalog<'_> {
    fn tool_meta(&self, reagent: &str, tool: &str) -> Option<ToolMeta> {
        crate::reagent::tool_meta(self.0, reagent, tool)
    }

    fn input_schema(&self, op: &str) -> Option<Value> {
        crate::reagent::input_schema(op)
    }

    fn validate_arguments(&self, op: &str, args: &Value, rendered: bool) -> Result<(), String> {
        crate::reagent::validate_arguments(op, args, rendered)
    }

    fn output_type(
        &self,
        op: &str,
        args: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        crate::reagent::output_type(op, args, arg_types)
    }

    fn is_segment_target(&self, op: &str, arg_name: &str) -> bool {
        crate::reagent::is_segment_target(op, arg_name)
    }

    fn write_target_values<'a>(
        &self,
        op: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        crate::reagent::write_target_values(self.0, op, spec, args)
    }

    fn can_bind(&self, op: &str, args: &Value) -> bool {
        crate::reagent::can_bind(self.0, op, args)
    }

    fn is_external_reagent(&self, reagent: &str) -> bool {
        self.0.is_some_and(|c| {
            c.mcp_reagents.contains_key(reagent) || c.wasm_reagents.contains_key(reagent)
        })
    }

    fn petition_ttl_ms(&self) -> Result<Option<u64>, String> {
        self.0
            .map(crate::util::Config::petition_ttl_ms)
            .transpose()
            .map(Option::flatten)
    }

    fn petition_ttl_raw(&self) -> Option<&str> {
        self.0.and_then(|c| c.petition_ttl.as_deref())
    }
}

/// Validate the complete definition before anything runs, returning every
/// declared effect (including those of rituals it calls), any compile warnings,
/// and statically inferred type labels for each field under `return:`.
pub fn validate_ritual(
    def: &Ritual,
    resolve: Resolver,
    cfg: Option<&crate::util::Config>,
    max_depth: u32,
) -> Result<ValidationReport, Vec<String>> {
    validate_with_catalog(def, resolve, &BuiltinCatalog(cfg), max_depth)
}

#[cfg(test)]
struct LookupCatalog<'a>(&'a ToolLookup);

#[cfg(test)]
impl ToolCatalog for LookupCatalog<'_> {
    fn tool_meta(&self, reagent: &str, tool: &str) -> Option<ToolMeta> {
        (self.0)(reagent, tool).map(ToolMeta::from)
    }

    fn input_schema(&self, op: &str) -> Option<Value> {
        crate::reagent::input_schema(op)
    }

    fn validate_arguments(&self, op: &str, args: &Value, rendered: bool) -> Result<(), String> {
        crate::reagent::validate_arguments(op, args, rendered)
    }

    fn output_type(
        &self,
        op: &str,
        args: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        crate::reagent::output_type(op, args, arg_types)
    }

    fn is_segment_target(&self, op: &str, arg_name: &str) -> bool {
        crate::reagent::is_segment_target(op, arg_name)
    }

    fn write_target_values<'a>(
        &self,
        op: &str,
        spec: &ToolMeta,
        args: &'a Value,
    ) -> Vec<(String, &'a Value, bool)> {
        crate::reagent::write_target_values(None, op, spec, args)
    }

    fn can_bind(&self, op: &str, args: &Value) -> bool {
        crate::reagent::can_bind(None, op, args)
    }
}

#[cfg(test)]
pub fn validate(
    def: &Ritual,
    resolve: Resolver,
    tools: &ToolLookup,
    max_depth: u32,
) -> Result<Vec<Effect>, Vec<String>> {
    validate_with_catalog(def, resolve, &LookupCatalog(tools), max_depth)
        .map(|report| report.effects)
}

#[cfg(test)]
pub fn validate_with_warnings(
    def: &Ritual,
    resolve: Resolver,
    tools: &ToolLookup,
    max_depth: u32,
) -> Result<(Vec<Effect>, Vec<String>), Vec<String>> {
    validate_with_catalog(def, resolve, &LookupCatalog(tools), max_depth)
        .map(|report| (report.effects, report.warnings))
}

#[cfg(test)]
pub fn validate_with_cfg(
    def: &Ritual,
    resolve: Resolver,
    cfg: &crate::util::Config,
    max_depth: u32,
) -> Result<Vec<Effect>, Vec<String>> {
    validate_ritual(def, resolve, Some(cfg), max_depth).map(|report| report.effects)
}

#[cfg(test)]
pub type ValidatedWithTypes = (Vec<Effect>, BTreeMap<String, String>, Vec<String>);

#[cfg(test)]
pub fn validate_with_return_types_cfg(
    def: &Ritual,
    resolve: Resolver,
    cfg: &crate::util::Config,
    max_depth: u32,
) -> Result<ValidatedWithTypes, Vec<String>> {
    validate_ritual(def, resolve, Some(cfg), max_depth)
        .map(|report| (report.effects, report.return_types, report.warnings))
}

#[cfg(test)]
#[path = "ritual_tests.rs"]
mod tests;
