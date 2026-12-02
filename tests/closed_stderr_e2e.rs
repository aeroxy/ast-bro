//! A stderr whose reader has gone does not kill the process (#114). Notes
//! and hints go to stderr, and std's `eprintln!` panics when that write
//! fails, so `2>&1 | head -1` turned a finished answer into exit 101, outside
//! the 0/1/2/3 contract, and `search` lost the index build it interrupted.

mod common;

use common::bin;
use std::process::{Command, Stdio};

#[test]
fn a_closed_stderr_drops_the_note_and_keeps_the_answer() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("a.py"),
    "def d():\n    return 1\n\ndef c():\n    return d()\n\ndef b():\n    return c()\n\ndef a():\n    return b()\n",
  )
  .unwrap();
  // The reader is gone before the child starts, so the `--depth` note it
  // writes first can only fail.
  let (reader, writer) = std::io::pipe().expect("pipe");
  drop(reader);
  let child = Command::new(bin())
    .args(["callees", "a", ".", "--depth", "2"])
    .current_dir(dir.path())
    .env("NO_COLOR", "1")
    .stdout(Stdio::piped())
    .stderr(writer)
    .spawn()
    .expect("spawn");
  let out = child.wait_with_output().expect("wait");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  assert_eq!(out.status.code(), Some(0), "stdout: {stdout}");
  for callee in ["a.py::b", "a.py::c"] {
    assert!(stdout.contains(callee), "{callee}: {stdout}");
  }
}
