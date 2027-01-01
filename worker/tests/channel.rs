//! How the worker ends when nobody gave it a channel.

use std::process::Command;

#[test]
fn ends_with_an_error_without_a_channel() {
    let out = Command::new("sh")
        .args([
            "-c",
            "exec \"$0\" 3>&-",
            env!("CARGO_BIN_EXE_zeno-wasm-worker"),
        ])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("descriptor 3 is no channel"), "{said}");
    assert!(!said.contains("fatal"), "{said}");
}
