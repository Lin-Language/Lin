//! What each standard-library function does with the arrays and maps passed to it.
//!
//! `container_safety` and `anon_safety` decide whether a looser view of a caller's array or map may
//! be handed to a library function. A function is looked up by module and name, so a user function
//! called `push` is not the library's. A function that is not listed is treated as one that may
//! write, so a new export fails safe; `every_stdlib_export_that_takes_a_container_is_classified`
//! requires a new export that takes an array, a map or a generic value to be listed here.
//!
//! - `writes`: argument positions the function writes through (an element, or the whole array).
//! - `keeps`: argument positions whose value the function stores or returns, so the view stays reachable.
//! - every other position is only read.

use crate::anon_safety::Callee;

struct Effect {
    module: &'static str,
    name: &'static str,
    writes: &'static [usize],
    keeps: &'static [usize],
}

const fn e(module: &'static str, name: &'static str, writes: &'static [usize], keeps: &'static [usize]) -> Effect {
    Effect { module, name, writes, keeps }
}

/// Functions that write through or keep an argument.
const EFFECTS: &[Effect] = &[
    e("std/array", "push", &[0], &[1]),
    e("std/array", "set", &[0], &[2]),
    e("std/array", "arrayAllocateFilled", &[], &[1]),
    e("std/array", "append", &[], &[1]),
    e("std/array", "prepend", &[], &[1]),
    e("std/array", "insertSorted", &[], &[1]),
    e("std/array", "at", &[], &[2]),
    e("std/array", "scan", &[], &[1]),
    e("std/async", "async", &[], &[0]),
    e("std/async", "await", &[], &[0]),
    e("std/async", "timeout", &[], &[0]),
    e("std/async", "retry", &[], &[0]),
    e("std/async", "poolAsync", &[], &[1]),
    e("std/async", "worker", &[], &[0, 1]),
    e("std/async", "request", &[], &[1]),
    e("std/async", "message", &[], &[1]),
    e("std/async", "shared", &[], &[0]),
    e("std/async", "get", &[], &[0]),
    e("std/async", "set", &[], &[0, 1]),
    e("std/async", "withLock", &[], &[0]),
    e("std/async", "frozen", &[], &[0]),
    e("std/event", "emitter", &[], &[0, 1, 2]),
    e("std/event", "send", &[], &[1]),
    e("std/event", "request", &[], &[1]),
    e("std/event", "drain", &[], &[1]),
    e("std/event", "bus", &[], &[0]),
    e("std/event", "on", &[], &[0, 1]),
    e("std/event", "once", &[], &[0, 1]),
    e("std/event", "emit", &[], &[0, 1]),
    e("std/iter", "iterOf", &[], &[0]),
    e("std/iter", "iter", &[], &[0, 1, 2, 3]),
    e("std/iter", "reduce", &[], &[1]),
    e("std/iter", "intersperse", &[], &[1]),
    e("std/iter", "repeat", &[], &[0]),
    e("std/iter", "cycle", &[], &[0]),
    e("std/net", "tcpRecv", &[1], &[]),
    e("std/net", "udpRecv", &[1], &[]),
    e("std/net", "udpRecvFrom", &[1], &[]),
    e("std/process", "readStdout", &[1], &[]),
    e("std/object", "get", &[], &[2]),
    e("std/object", "unwrapOr", &[], &[0, 1]),
    e("std/random", "shuffleInPlace", &[1], &[]),
    e("std/test", "expect", &[], &[0]),
    e("std/test", "toBe", &[], &[0, 1]),
    e("std/test", "withFixture", &[], &[0, 1, 2]),
];

/// Functions that only read every argument they take.
const READS: &[(&str, &[&str])] = &[
    ("std/archive", &["untar", "manifest", "files", "entries"]),
    ("std/array", &["slice", "length", "indexOf", "reverse", "partition", "zip", "unique", "chunk", "compact", "sort", "sortBy", "lowerBound", "upperBound", "bisectLeft", "bisectRight", "binarySearch", "searchBy", "countInRange", "sum", "product", "min", "max", "minBy", "maxBy", "groupBy", "countBy", "findIndex", "findLast", "findLastIndex", "dedupBy"]),
    ("std/async", &["parallel", "race", "close"]),
    ("std/bytes", &["slice", "u16FromBe", "u32FromBe", "u64FromBe", "u16FromLe", "u32FromLe", "u64FromLe", "f32FromBe", "f64FromBe", "f32FromLe", "f64FromLe"]),
    ("std/compress", &["gunzip", "gzip", "inflate", "deflate"]),
    ("std/crypto", &["sha256", "sha256Hex", "sha512", "sha512Hex", "sha1", "sha1Hex", "md5", "md5Hex", "hmacSha256", "hmacSha256Hex", "constantTimeEqual", "toHex", "update"]),
    ("std/csv", &["parse", "parseWithHeader", "stringify", "stringifyRecords", "rows", "recordRows"]),
    ("std/encoding", &["base64Encode", "base64UrlEncode", "hexEncode", "buildQuery", "hash"]),
    ("std/event", &["stop", "off", "listenerCount"]),
    ("std/ffi", &["withCstr"]),
    ("std/fs", &["writeJson", "writeFileBytes", "writeLines", "withTempFile", "withTempDir", "readChunk", "closeStream"]),
    ("std/http", &["postJson", "json", "parseBody"]),
    ("std/io", &["print", "printErr"]),
    ("std/iter", &["for", "while", "concat", "map", "filter", "find", "some", "every", "findMap", "flatMap", "take", "drop", "takeWhile", "dropWhile", "flatten", "sliding", "pairwise", "zipWith", "dedup"]),
    ("std/jq", &["jq", "jqFirst"]),
    ("std/json", &["fromJson", "toJson"]),
    ("std/net", &["udpSendTo", "tcpSend"]),
    ("std/object", &["keys", "values", "entries", "fromEntries", "invert", "merge", "pick", "omit", "mapValues", "isEmpty", "isError", "isOk", "isNull"]),
    ("std/path", &["join"]),
    ("std/process", &["exec", "spawn"]),
    ("std/random", &["choice", "shuffle", "sample", "pick", "shuffled"]),
    ("std/stream", &["lines", "linesMax", "chunks", "writeStream", "writeLines", "drain", "collect", "readText", "close", "promise"]),
    ("std/string", &["join", "fromCodePoints", "fromUtf8", "toString"]),
    ("std/template", &["renderWith", "render"]),
    ("std/test", &["toBeNull", "toSatisfy", "toSucceed", "toFail", "toFailWith", "test", "suite", "report", "run"]),
    ("std/yaml", &["stringify", "stringifyAll"]),
];

/// `(writes, keeps)` for the library function `name` of module `path` (`std/array`), or `None` when it is not classified.
pub fn lookup(path: &str, name: &str) -> Option<(&'static [usize], &'static [usize])> {
    if let Some(x) = EFFECTS.iter().find(|x| x.module == path && x.name == name) {
        return Some((x.writes, x.keeps));
    }
    READS.iter().find(|(m, names)| *m == path && names.contains(&name)).map(|_| (&[][..], &[][..]))
}

/// Classify a call to the library function `name` of module `path`. A function that is not listed may
/// write, which is the safe reading for a looser view of an array or map.
pub fn callee(path: &str, name: &str) -> Callee {
    match lookup(path, name) {
        Some((w, k)) if w.is_empty() && k.is_empty() => Callee::ReadOnly,
        Some((writes, keeps)) => Callee::Library { name: name.to_string(), writes, keeps },
        None => Callee::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// The text between the parentheses that open at `start` (just after the `(`).
    fn paren_body(src: &str, start: usize) -> &str {
        let mut depth = 1;
        for (i, c) in src[start..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return &src[start..start + i];
                    }
                }
                _ => {}
            }
        }
        &src[start..]
    }

    fn top_level_split(s: &str) -> Vec<&str> {
        let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
        for (i, c) in s.char_indices() {
            match c {
                '(' | '[' | '{' | '<' => depth += 1,
                ')' | ']' | '}' | '>' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&s[from..i]);
                    from = i + 1;
                }
                _ => {}
            }
        }
        out.push(&s[from..]);
        out
    }

    fn has_word(text: &str, word: &str) -> bool {
        text.match_indices(word).any(|(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + word.len()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_') && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    }

    /// `(module, name)` of every export of the standard library with a parameter that can hold an array
    /// or a map: an array, map or record type, `AnyVal`, an iterator, stream or shared box, or a type
    /// parameter of the function.
    fn exports_taking_containers() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../stdlib");
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let file = path.file_name().unwrap().to_str().unwrap().to_string();
            if !file.ends_with(".lin") || file.ends_with(".test.lin") {
                continue;
            }
            let module = format!("std/{}", file.trim_end_matches(".lin"));
            let src = std::fs::read_to_string(&path).unwrap();
            for line in src.lines().filter(|l| l.starts_with("export val ")) {
                let rest = &line["export val ".len()..];
                let Some((name, rest)) = rest.split_once(" = ") else { continue };
                let (generics, rest) = match rest.strip_prefix('<') {
                    Some(r) => {
                        let (g, after) = r.split_once('>').unwrap_or((r, ""));
                        (g.split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>(), after)
                    }
                    None => (Vec::new(), rest),
                };
                let Some(rest) = rest.strip_prefix('(') else { continue };
                let params = paren_body(rest, 0);
                let holds = top_level_split(params).iter().any(|p| {
                    let Some((_, ty)) = p.split_once(':') else { return false };
                    ty.contains('[')
                        || ty.contains('{')
                        || ["AnyVal", "Iterator", "Stream", "Shared"].iter().any(|w| ty.contains(w))
                        || generics.iter().any(|g| has_word(ty, g))
                });
                if holds {
                    out.push((module.clone(), name.to_string()));
                }
            }
        }
        out
    }

    #[test]
    fn every_stdlib_export_that_takes_a_container_is_classified() {
        assert!(exports_taking_containers().len() > 150, "the scan of the standard library found too few exports");
        let missing: Vec<String> = exports_taking_containers()
            .into_iter()
            .filter(|(m, n)| lookup(m, n).is_none())
            .map(|(m, n)| format!("{m}::{n}"))
            .collect();
        assert!(missing.is_empty(), "classify these in stdlib_effects.rs as reading, writing or keeping: {missing:?}");
    }

    #[test]
    fn every_classified_function_is_a_stdlib_export() {
        let exports: HashSet<(String, String)> = exports_taking_containers().into_iter().collect();
        let stale: Vec<String> = EFFECTS
            .iter()
            .map(|x| (x.module, x.name))
            .chain(READS.iter().flat_map(|(m, ns)| ns.iter().map(move |n| (*m, *n))))
            .filter(|(m, n)| !exports.contains(&(m.to_string(), n.to_string())))
            .map(|(m, n)| format!("{m}::{n}"))
            .collect();
        assert!(stale.is_empty(), "not exports that take a container: {stale:?}");
    }

    #[test]
    fn the_writers_are_the_library_ones_and_unlisted_names_may_write() {
        assert!(matches!(callee("std/array", "push"), Callee::Library { writes: [0], .. }));
        assert!(matches!(callee("std/array", "length"), Callee::ReadOnly));
        assert!(matches!(callee("std/net", "tcpRecv"), Callee::Library { writes: [1], .. }));
        assert!(matches!(callee("std/async", "shared"), Callee::Library { keeps: [0], .. }));
        assert!(matches!(callee("./mine", "push"), Callee::Unknown));
        assert!(matches!(callee("std/array", "brandNew"), Callee::Unknown));
    }
}
