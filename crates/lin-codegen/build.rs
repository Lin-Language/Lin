//! Collects the names of the runtime functions declared `extern "C-unwind"`. `lin-runtime`'s `unwind_abi`
//! test guarantees that every exported function that can reach `runtime_fault` has that ABI, so the list is
//! exactly the set of runtime calls that can unwind through a Lin frame and so need an `invoke`.

use std::collections::BTreeSet;
use std::path::Path;

fn scan(dir: &Path, out: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            let marker = "extern \"C-unwind\" fn ";
            let mut rest = text.as_str();
            while let Some(p) = rest.find(marker) {
                rest = &rest[p + marker.len()..];
                let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if name.starts_with("lin_") {
                    out.insert(name);
                }
            }
        }
    }
}

fn main() {
    let runtime = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../lin-runtime/src");
    println!("cargo:rerun-if-changed={}", runtime.display());
    let mut names = BTreeSet::new();
    scan(&runtime, &mut names);
    let body: String = names.iter().map(|n| format!("    {n:?},\n")).collect();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("unwinding_runtime_fns.rs");
    std::fs::write(out, format!("pub static UNWINDING_RUNTIME_FNS: &[&str] = &[\n{body}];\n")).unwrap();
}
