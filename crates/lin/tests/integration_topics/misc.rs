//! Tests that fit no other topic.

#[allow(unused_imports)]
use super::*;

#[test]
fn topic_module_hello_world_prints() {
    let output = run(r#"import { print } from "std/io"
print("hello")
"#);
    assert_eq!(output, vec!["hello".to_string()]);
}
