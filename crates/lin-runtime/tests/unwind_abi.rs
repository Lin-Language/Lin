//! Inside an async boundary `runtime_fault` unwinds with a panic. Any exported runtime function
//! that can reach it must therefore be `extern "C-unwind"`: an `extern "C"` frame turns the
//! unwind into a process abort ("panic in a function that cannot unwind").
//!
//! Function-pointer types (`extern "C" fn(..)`) are checked too: a callee reached through one can
//! fault, and the unwind would cross a non-unwinding call.
//!
//! The check is a name-based call graph over the runtime sources: a function is fault-reachable
//! if its body mentions `runtime_fault` or calls a fault-reachable function by name.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

struct Func {
    file: String,
    line: usize,
    plain_c_abi: bool,
    body: String,
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().map_or(false, |e| e == "rs") {
            out.push(path);
        }
    }
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn identifiers(text: &str) -> Vec<(&str, usize)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if is_ident(b[i]) && !b[i].is_ascii_digit() {
            let s = i;
            while i < b.len() && is_ident(b[i]) {
                i += 1;
            }
            out.push((&text[s..i], i));
        } else {
            i += 1;
        }
    }
    out
}

fn strip_line_comments(text: &str) -> String {
    text.lines()
        .map(|l| l.find("//").map_or(l, |p| &l[..p]))
        .collect::<Vec<_>>()
        .join("\n")
}

fn collect(text: &str, file: &str, funcs: &mut HashMap<String, Vec<Func>>) {
    for (word, end) in identifiers(text) {
        if word != "fn" {
            continue;
        }
        let rest = &text[end..];
        let name: String = rest.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect();
        if name.is_empty() {
            continue;
        }
        let name_pos = end + (rest.len() - rest.trim_start().len());
        let brace = match text[name_pos..].find(|c| c == '{' || c == ';') {
            Some(p) if text.as_bytes()[name_pos + p] == b'{' => name_pos + p,
            _ => continue,
        };
        let mut depth = 0usize;
        let mut close = brace;
        for (k, c) in text[brace..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = brace + k;
                        break;
                    }
                }
                _ => {}
            }
        }
        let line_start = text[..end - 2].rfind('\n').map_or(0, |p| p + 1);
        let prefix = &text[line_start..end - 2];
        funcs.entry(name).or_default().push(Func {
            file: file.to_string(),
            line: text[..end].matches('\n').count() + 1,
            plain_c_abi: prefix.contains("extern \"C\""),
            body: text[brace..close].to_string(),
        });
    }
}

#[test]
fn fault_reachable_exported_functions_are_c_unwind() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();

    let mut funcs: HashMap<String, Vec<Func>> = HashMap::new();
    for f in &files {
        let text = strip_line_comments(&std::fs::read_to_string(f).unwrap());
        let rel = f.strip_prefix(&src).unwrap().display().to_string();
        collect(&text, &rel, &mut funcs);
    }
    assert!(funcs.contains_key("$get") && funcs.contains_key("$set"), "scanner failed to see macro-generated functions");
    assert!(funcs.contains_key("runtime_fault"), "scanner failed to find runtime_fault");

    let mut calls: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut fault: HashSet<&str> = HashSet::new();
    for (name, defs) in &funcs {
        let entry = calls.entry(name.as_str()).or_default();
        for d in defs {
            if d.body.contains("runtime_fault") {
                fault.insert(name.as_str());
            }
            for (id, end) in identifiers(&d.body) {
                if d.body[end..].trim_start().starts_with('(') && id != name {
                    if let Some((k, _)) = funcs.get_key_value(id) {
                        entry.insert(k.as_str());
                    }
                }
            }
        }
    }
    loop {
        let before = fault.len();
        for (name, callees) in &calls {
            if !fault.contains(name) && callees.iter().any(|c| fault.contains(c)) {
                fault.insert(name);
            }
        }
        if fault.len() == before {
            break;
        }
    }

    let mut ptr_types = Vec::new();
    for f in &files {
        let text = strip_line_comments(&std::fs::read_to_string(f).unwrap());
        for (n, l) in text.lines().enumerate() {
            if l.contains("extern \"C\" fn(") || l.contains("extern \"C\" fn (") {
                ptr_types.push(format!("{}:{}", f.strip_prefix(&src).unwrap().display(), n + 1));
            }
        }
    }
    assert!(
        ptr_types.is_empty(),
        "function-pointer types must be `extern \"C-unwind\" fn(..)`: a callee that faults inside an async \
         boundary unwinds across the call:\n{}",
        ptr_types.join("\n")
    );

    let offenders: BTreeSet<String> = fault
        .iter()
        .flat_map(|n| funcs[*n].iter().filter(|d| d.plain_c_abi).map(move |d| format!("{}:{} {}", d.file, d.line, n)))
        .collect();
    assert!(
        offenders.is_empty(),
        "these `extern \"C\"` runtime functions can reach `runtime_fault`, which unwinds inside an async \
         boundary; declare them `extern \"C-unwind\"`:\n{}",
        offenders.into_iter().collect::<Vec<_>>().join("\n")
    );
}
