//! `lin-runtime-shared` compiles the same sources under a second manifest; its dependency table must
//! not drift from `lin-runtime`'s.

use std::fs;
use std::path::Path;

fn deps(krate: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(krate).join("Cargo.toml");
    let s = fs::read_to_string(path).unwrap();
    let i = s.find("[dependencies]").expect("[dependencies]");
    s[i..].to_string()
}

#[test]
fn shared_runtime_manifest_has_the_same_dependencies() {
    assert_eq!(deps("lin-runtime"), deps("lin-runtime-shared"));
}
