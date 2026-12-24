use std::collections::{BTreeMap, HashMap};
use crate::types::Type;
use crate::typed_ir::{TypedExpr, TypedModule, TypedStmt};

/// One exported member of a function overload set (ADR-014 cross-module). `ty` is the function
/// type used for call-site resolution; `symbol` is the exact mangled function name the exporting
/// module emitted (`TypedExpr::Function.name`), so a dependent can form the same `{module_key}_…`
/// `Named` call target without recomputing the mangling.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OverloadExport {
    pub ty: Type,
    pub symbol: String,
}

/// Writes a map in name order, so that equal signatures serialize to equal bytes: `content_hash`
/// is part of each dependent's cache key.
fn sorted_by_name<S: serde::Serializer, V: serde::Serialize>(
    map: &HashMap<String, V>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(map.iter().collect::<BTreeMap<_, _>>())
}

/// The public interface of a compiled Lin module — just the exported name→type map.
/// Dependents only need this, not the full TypedModule, to type-check imports.
/// If the signature is unchanged, dependents do not need to re-check even if the
/// implementation changed (analogous to Haskell .hi files or rustc crate metadata).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModuleSignature {
    /// Exported (or top-level visible) name → type pairs. For an overloaded name this holds the
    /// PRIMARY (first) overload; the full set lives in `overloads`.
    #[serde(serialize_with = "sorted_by_name")]
    pub exports: HashMap<String, Type>,
    /// Exported `type` decls: name → (type params, resolved body). Lets dependents resolve an
    /// imported type name used in a type annotation. Empty for modules with no exported types.
    #[serde(default, serialize_with = "sorted_by_name")]
    pub type_exports: HashMap<String, (Vec<String>, Type)>,
    /// Exported function overload sets (ADR-014), name → all members (primary first). Only present
    /// for names with ≥2 exported function definitions; absent (empty) for ordinary single exports.
    #[serde(default, serialize_with = "sorted_by_name")]
    pub overloads: HashMap<String, Vec<OverloadExport>>,
    /// The module's identity tag (see `TypedModule::module_tag`): importers rebuild the declaration
    /// id of an imported type as `Name@<tag>`.
    #[serde(default)]
    pub module_tag: String,
    /// Exported names bound by a top-level `val` whose value is not a function literal (a value,
    /// possibly of function type). Importers read these through the module global rather than
    /// calling a function symbol.
    #[serde(default)]
    pub value_exports: std::collections::BTreeSet<String>,
    /// The value exports that only name a function, with the bindings behind each.
    #[serde(default)]
    pub fn_aliases: BTreeMap<String, Vec<crate::fn_alias::Hop>>,
    /// Exported names that reach this module's shared mutable state (`TypedModule::shared_state_exports`).
    /// Part of the content hash, so a dependent's cached check is invalidated when it changes.
    #[serde(default)]
    pub shared_state_exports: std::collections::BTreeSet<String>,
    /// Bounds of the hidden record type parameters in the exported function types. Part of the content
    /// hash: a changed declared field changes how dependents check their calls.
    #[serde(default)]
    pub record_bounds: Vec<(u32, indexmap::IndexMap<String, Type>)>,
    /// Type parameters in the exported function types that no function may be passed for. Part of the
    /// content hash for the same reason.
    #[serde(default)]
    pub any_widened: Vec<u32>,
}

impl ModuleSignature {
    /// Register the opaque type ids this signature mentions with the diagnostic display registry (see
    /// `Type::register_opaque_ids_in`, #466).
    pub fn register_opaque_ids(&self) {
        for t in self.exports.values() {
            t.register_opaque_ids_in();
        }
        for (_, body) in self.type_exports.values() {
            body.register_opaque_ids_in();
        }
        for members in self.overloads.values() {
            for m in members {
                m.ty.register_opaque_ids_in();
            }
        }
    }

    /// Extract the signature from a fully type-checked module.
    pub fn from_module(module: &TypedModule) -> Self {
        let mut exports = HashMap::new();
        // Group exported function definitions by source name to recover overload sets. The mangled
        // emitted symbol lives in the Val's `TypedExpr::Function.name` (ADR-014); the source name is
        // `TypedStmt::Val.name`.
        let mut grouped: HashMap<String, Vec<OverloadExport>> = HashMap::new();
        let mut value_exports = std::collections::BTreeSet::new();
        let aliases = crate::fn_alias::function_aliases(module);
        let mut fn_aliases = BTreeMap::new();
        for stmt in &module.statements {
            if let TypedStmt::Val { slot, name: Some(n), ty, value, .. } = stmt {
                match aliases.get(slot) {
                    Some(alias) => fn_aliases.insert(n.clone(), alias.hops.clone()),
                    None => fn_aliases.remove(n),
                };
                exports.insert(n.clone(), ty.clone());
                // Only FUNCTION definitions form overload sets (matching the env's rule). A repeated
                // non-function name is ordinary shadowing — last wins, recorded only in `exports`.
                if !matches!(value, TypedExpr::Function { .. }) {
                    value_exports.insert(n.clone());
                } else {
                    value_exports.remove(n);
                }
                if let TypedExpr::Function { name, .. } = value {
                    let symbol = name.clone().unwrap_or_else(|| n.clone());
                    grouped
                        .entry(n.clone())
                        .or_default()
                        .push(OverloadExport { ty: ty.clone(), symbol });
                }
            }
        }
        // The HashMap insert above keeps only the LAST definition per name; for overloaded names the
        // primary must be the FIRST, so override `exports` from the grouped order.
        let overloads: HashMap<String, Vec<OverloadExport>> =
            grouped.into_iter().filter(|(_, v)| v.len() > 1).collect();
        for (name, members) in &overloads {
            exports.insert(name.clone(), members[0].ty.clone());
        }
        Self { exports, type_exports: module.exported_types.clone(), overloads, module_tag: module.module_tag.clone(), value_exports, fn_aliases, shared_state_exports: module.shared_state_exports.clone(), record_bounds: module.record_bounds.clone(), any_widened: module.any_widened.clone() }
    }

    /// Serialize to bytes (for caching).
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        bincode::serialize(self).ok()
    }

    /// Deserialize from bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bincode::deserialize(bytes).ok()
    }

    /// Stable content hash of the signature (SHA-256 of serialized form).
    /// Two signatures with the same public interface have the same hash,
    /// even if they came from different source files.
    pub fn content_hash(&self) -> String {
        use sha2::{Sha256, Digest};
        if let Some(bytes) = self.to_bytes() {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())
        } else {
            // Fallback: hash each export name+type display string.
            let mut entries: Vec<String> = self.exports.iter()
                .map(|(k, v)| format!("{}:{}", k, v))
                .collect();
            entries.sort();
            let combined = entries.join(";");
            let mut hasher = Sha256::new();
            hasher.update(combined.as_bytes());
            format!("{:x}", hasher.finalize())
        }
    }
}
