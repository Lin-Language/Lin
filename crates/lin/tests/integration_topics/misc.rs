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

#[test]
fn test_no_avx512_knob_builds_and_runs_a_correct_binary() {
    // `LIN_NO_AVX512=1` retargets the build to x86-64-v3 (see `strip_avx512` for the feature filter); the binary
    // must still build and compute the right answer.
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_noavx_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_noavx_{id}"));
    fs::write(
        &src_path,
        r#"import { print } from "std/io"
import { range, reduce } from "std/iter"
print(range(0, 100000).reduce(0i64, (acc, i) => acc + i * 3))
"#,
    )
    .unwrap();
    let compile = lin_cmd()
        .env("LIN_NO_AVX512", "1")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "14999850000");
    let _ = fs::remove_file(&bin_path);
}
