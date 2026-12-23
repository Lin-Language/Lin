//! `std/jq` runtime support: run a jq filter program against an AnyVal value using the
//! pure-Rust `jaq` engine. Outputs are collected into an AnyVal array.

use crate::fs::{make_error_tagged, resolve_lin_str};
use crate::json::{json_to_tagged, tagged_to_json};

use jaq_core::load::{Arena, File, Loader};
use jaq_core::{data, unwrap_valr, Compiler, Ctx, Vars};
use jaq_json::Val;

/// Run a jq filter (`filter`) over an AnyVal input (`input`).
///
/// Returns a tagged AnyVal *array* of all output values produced by the filter, or the canonical
/// `{ "type": "error", "message": ... }` value on a compile/parse/runtime error.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_jq_query(input: *const u8, filter: *const u8) -> *mut u8 {
    let filter_src = match resolve_lin_str(filter) {
        Some(s) => s,
        None => return make_error_tagged("invalid jq filter string"),
    };

    // Convert the input tagged value to serde_json, then to a jaq `Val` via its JSON reader.
    let input_json = tagged_to_json(input);
    let input_bytes = match serde_json::to_vec(&input_json) {
        Ok(b) => b,
        Err(e) => return make_error_tagged(&format!("jq: cannot serialise input: {e}")),
    };
    let input_val = match jaq_json::read::parse_single(&input_bytes) {
        Ok(v) => v,
        Err(e) => return make_error_tagged(&format!("jq: cannot read input: {e}")),
    };

    let filter = match COMPILED.with(|cache| cache.get(&filter_src, || {
        // A filter carries the jq standard library, and grows with its source.
        let charge = (256 << 10) + 512 * filter_src.len();
        compile(&filter_src).map(|f| (std::rc::Rc::new(f), charge))
    })) {
        Ok(f) => f,
        Err(message) => return make_error_tagged(&message),
    };

    let ctx = Ctx::<data::JustLut<Val>>::new(&filter.lut, Vars::new([]));
    let mut outputs: Vec<serde_json::Value> = Vec::new();
    for res in filter.id.run((ctx, input_val)).map(unwrap_valr) {
        match res {
            Ok(v) => {
                // jaq `Val`'s Display is compact JSON; round-trip it back through serde_json.
                let s = v.to_string();
                match serde_json::from_str::<serde_json::Value>(&s) {
                    Ok(j) => outputs.push(j),
                    Err(e) => return make_error_tagged(&format!("jq: cannot read output: {e}")),
                }
            }
            Err(e) => return make_error_tagged(&format!("jq: {e}")),
        }
    }

    json_to_tagged(&serde_json::Value::Array(outputs))
}

type Filter = jaq_core::Filter<data::JustLut<Val>>;

thread_local! {
    static COMPILED: crate::compiled_cache::Cache<std::rc::Rc<Filter>> = const { crate::compiled_cache::Cache::new() };
}

fn compile(filter_src: &str) -> Result<Filter, String> {
    // Assemble the jq standard library (core + std + json builtins).
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs());
    let funs = jaq_core::funs()
        .chain(jaq_std::funs())
        .chain(jaq_json::funs());

    let arena = Arena::default();
    let loader = Loader::new(defs);
    let program = File {
        code: filter_src,
        path: (),
    };

    let modules = match loader.load(&arena, program) {
        Ok(m) => m,
        Err(errs) => return Err(format!("jq: parse error: {errs:?}")),
    };

    Compiler::default().with_funs(funs).compile(modules).map_err(|errs| format!("jq: compile error: {errs:?}"))
}
