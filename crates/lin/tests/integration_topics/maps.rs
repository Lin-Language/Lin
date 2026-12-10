//! Maps and map-valued fields.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_map_literal_and_built_keys_agree_at_every_hash_length() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val z = toString(7)
val m: { String: Int32 } = {
  "7": 1, "ab7": 2, "abcdef7": 3, "abcdefg7": 4, "abcdefgh7": 5,
  "abcdefghijklmno7": 6, "abcdefghijklmnop7": 7, "héllo7": 8,
  "abcdefghijklmnopqrstuvwxyz012345678907": 9
}
var bad = 0
bad = bad + (m["${z}"] ?? 100) - 1
bad = bad + (m["ab${z}"] ?? 100) - 2
bad = bad + (m["abcdef${z}"] ?? 100) - 3
bad = bad + (m["abcdefg${z}"] ?? 100) - 4
bad = bad + (m["abcdefgh${z}"] ?? 100) - 5
bad = bad + (m["abcdefghijklmno${z}"] ?? 100) - 6
bad = bad + (m["abcdefghijklmnop${z}"] ?? 100) - 7
bad = bad + (m["héllo${z}"] ?? 100) - 8
bad = bad + (m["abcdefghijklmnopqrstuvwxyz01234567890${z}"] ?? 100) - 9

var rev: { String: Int32 } = {}
rev["${z}"] = 1
rev["ab${z}"] = 2
rev["abcdefg${z}"] = 4
rev["abcdefghijklmnop${z}"] = 7
var bad2 = 0
bad2 = bad2 + (rev["7"] ?? 100) - 1
bad2 = bad2 + (rev["ab7"] ?? 100) - 2
bad2 = bad2 + (rev["abcdefg7"] ?? 100) - 4
bad2 = bad2 + (rev["abcdefghijklmnop7"] ?? 100) - 7
bad2 = bad2 + (rev["abcdefghijklmnop8"] ?? 0)
print(toString(bad))
print(toString(bad2))
"#);
    assert_eq!(output, vec!["0", "0"]);
}
