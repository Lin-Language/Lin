//! Collects the names of the runtime functions declared `extern "C-unwind"`. `lin-runtime`'s `unwind_abi`
//! test guarantees that every exported function that can reach `runtime_fault` has that ABI, so the list is
//! exactly the set of runtime calls that can unwind through a Lin frame and so need an `invoke`.
//!
//! Functions a `macro_rules!` generates (`flat_small_int!`, `flat_set_slice!`, ...) are named by the macro's
//! invocation arguments: a macro parameter used as `extern "C-unwind" fn $param` makes the matching argument of
//! each invocation a C-unwind function.

use std::collections::BTreeSet;
use std::path::Path;

fn rust_files(dir: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(std::fs::read_to_string(&path).unwrap());
        }
    }
}

/// The text between the delimiter that opens at `open` (a byte index of `(`, `[` or `{`) and its match.
fn balanced(text: &str, open: usize) -> Option<&str> {
    let b = text.as_bytes();
    let mut depth = 0usize;
    for (i, c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[open + 1..i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level(args: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in args.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(args[start..].trim());
    parts
}

fn ident_after<'a>(text: &'a str, marker: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(p) = rest.find(marker) {
        rest = &rest[p + marker.len()..];
        let n = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
        found.push(&rest[..n]);
    }
    found
}

fn main() {
    let runtime = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../lin-runtime/src");
    println!("cargo:rerun-if-changed={}", runtime.display());
    let mut sources = Vec::new();
    rust_files(&runtime, &mut sources);

    let marker = "extern \"C-unwind\" fn ";
    let mut names = BTreeSet::new();
    // macro name -> argument positions that are C-unwind function names
    let mut macros: Vec<(String, Vec<usize>)> = Vec::new();
    for text in &sources {
        for n in ident_after(text, marker) {
            if n.starts_with("lin_") {
                names.insert(n.to_string());
            }
        }
        for (p, _) in text.match_indices("macro_rules! ") {
            let rest = &text[p + "macro_rules! ".len()..];
            let name_end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
            let name = &rest[..name_end];
            let Some(body_open) = rest.find('{') else { continue };
            let Some(body) = balanced(rest, body_open) else { continue };
            let Some(matcher_open) = body.find('(') else { continue };
            let Some(matcher) = balanced(body, matcher_open) else { continue };
            let params: Vec<&str> = split_top_level(matcher).iter().map(|p| p.split(':').next().unwrap_or("").trim()).collect();
            let unwinding: Vec<&str> = ident_after(body, marker);
            let positions: Vec<usize> = params.iter().enumerate().filter(|(_, p)| unwinding.contains(p)).map(|(i, _)| i).collect();
            if !positions.is_empty() {
                macros.push((name.to_string(), positions));
            }
        }
    }
    for text in &sources {
        for (name, positions) in &macros {
            let call = format!("{name}!");
            for (p, _) in text.match_indices(&call) {
                let after = text[p + call.len()..].trim_start();
                let offset = text.len() - after.len();
                if !after.starts_with('(') {
                    continue;
                }
                if let Some(args) = balanced(text, offset) {
                    let parts = split_top_level(args);
                    for i in positions {
                        if let Some(a) = parts.get(*i) {
                            if a.starts_with("lin_") {
                                names.insert(a.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    let body: String = names.iter().map(|n| format!("    {n:?},\n")).collect();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("unwinding_runtime_fns.rs");
    std::fs::write(out, format!("pub static UNWINDING_RUNTIME_FNS: &[&str] = &[\n{body}];\n")).unwrap();
}
