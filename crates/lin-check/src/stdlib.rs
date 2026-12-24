//! The embedded stdlib sources, and an index of what their modules export.

use std::collections::HashMap;
use std::sync::OnceLock;

use lin_parse::ast::{Expr, Pattern, Stmt, TypeExpr};

/// Every built-in module path with its source.
pub const MODULES: &[(&str, &str)] = &[
    ("std/io",       include_str!("../../../stdlib/io.lin")),
    ("std/json",     include_str!("../../../stdlib/json.lin")),
    ("std/string",   include_str!("../../../stdlib/string.lin")),
    ("std/number",   include_str!("../../../stdlib/number.lin")),
    ("std/array",    include_str!("../../../stdlib/array.lin")),
    ("std/iter",     include_str!("../../../stdlib/iter.lin")),
    ("std/fs",       include_str!("../../../stdlib/fs.lin")),
    ("std/ffi",      include_str!("../../../stdlib/ffi.lin")),
    ("std/http",     include_str!("../../../stdlib/http.lin")),
    ("std/object",   include_str!("../../../stdlib/object.lin")),
    ("std/template", include_str!("../../../stdlib/template.lin")),
    ("std/async",    include_str!("../../../stdlib/async.lin")),
    ("std/env",      include_str!("../../../stdlib/env.lin")),
    ("std/test",     include_str!("../../../stdlib/test.lin")),
    ("std/time",     include_str!("../../../stdlib/time.lin")),
    ("std/datetime", include_str!("../../../stdlib/datetime.lin")),
    ("std/path",     include_str!("../../../stdlib/path.lin")),
    ("std/math",     include_str!("../../../stdlib/math.lin")),
    ("std/bytes",    include_str!("../../../stdlib/bytes.lin")),
    ("std/regex",    include_str!("../../../stdlib/regex.lin")),
    ("std/crypto",   include_str!("../../../stdlib/crypto.lin")),
    ("std/csv",      include_str!("../../../stdlib/csv.lin")),
    ("std/encoding", include_str!("../../../stdlib/encoding.lin")),
    ("std/random",   include_str!("../../../stdlib/random.lin")),
    ("std/bignum",   include_str!("../../../stdlib/bignum.lin")),
    ("std/decimal",  include_str!("../../../stdlib/decimal.lin")),
    ("std/net",      include_str!("../../../stdlib/net.lin")),
    ("std/process",  include_str!("../../../stdlib/process.lin")),
    ("std/tty",      include_str!("../../../stdlib/tty.lin")),
    ("std/signal",   include_str!("../../../stdlib/signal.lin")),
    ("std/yaml",     include_str!("../../../stdlib/yaml.lin")),
    ("std/jq",       include_str!("../../../stdlib/jq.lin")),
    ("std/stream",   include_str!("../../../stdlib/stream.lin")),
    ("std/compress", include_str!("../../../stdlib/compress.lin")),
    ("std/archive",  include_str!("../../../stdlib/archive.lin")),
    ("std/event",    include_str!("../../../stdlib/event.lin")),
];

/// The source of `path`, if it names a built-in module.
pub fn source(path: &str) -> Option<&'static str> {
    MODULES.iter().find(|(name, _)| *name == path).map(|(_, src)| *src)
}

/// One exported value of a module; overloads are one `Export` each.
pub struct Export {
    pub module: &'static str,
    pub type_params: Vec<String>,
    /// Empty when the export is not written as a function.
    pub params: Vec<(String, Option<TypeExpr>)>,
}

/// The stdlib exports of the value `name`, in module order.
pub fn exports(name: &str) -> &'static [Export] {
    static INDEX: OnceLock<HashMap<String, Vec<Export>>> = OnceLock::new();
    INDEX.get_or_init(index).get(name).map_or(&[], Vec::as_slice)
}

fn index() -> HashMap<String, Vec<Export>> {
    let mut index: HashMap<String, Vec<Export>> = HashMap::new();
    for &(module, source) in MODULES {
        let tokens = lin_lex::Lexer::new(source, 0).tokenize();
        for stmt in lin_parse::Parser::new(tokens).parse_module().statements {
            let Stmt::Val { pattern: Pattern::Ident(name, _), value, exported: true, .. } = stmt else {
                continue;
            };
            let (type_params, params) = match value {
                Expr::Function { type_params, params, .. } => {
                    let params = params
                        .into_iter()
                        .map(|p| match p.pattern {
                            Pattern::Ident(n, _) => (n, p.type_ann),
                            _ => ("_".to_string(), p.type_ann),
                        })
                        .collect();
                    (type_params, params)
                }
                _ => (Vec::new(), Vec::new()),
            };
            index.entry(name).or_default().push(Export { module, type_params, params });
        }
    }
    index
}
