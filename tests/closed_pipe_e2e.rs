//! A pipe whose reader has gone does not kill the process (#114). std's print
//! macros panic when the write fails, so `2>&1 | head -1` or `| head -1`
//! turned a run into exit 101, outside the 0/1/2/3 contract, and `search`
//! lost the index build it interrupted.

mod common;

use common::{bin, isolated};
use std::process::{Command, Stdio};

/// `a` calls `b` calls `c` calls `d`, so `callees a --depth 2` writes a
/// `--depth` note to stderr before its answer.
fn chain() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("a.py"),
    "def d():\n    return 1\n\ndef c():\n    return d()\n\ndef b():\n    return c()\n\ndef a():\n    return b()\n",
  )
  .unwrap();
  dir
}

/// A pipe whose read end is already closed, so every write to it fails.
fn closed_pipe() -> std::io::PipeWriter {
  let (reader, writer) = std::io::pipe().expect("pipe");
  drop(reader);
  writer
}

#[test]
fn a_closed_stderr_drops_the_note_and_keeps_the_answer() {
  let dir = chain();
  let mut cmd = Command::new(bin());
  isolated(&mut cmd)
    .args(["callees", "a", ".", "--depth", "2"])
    .current_dir(dir.path())
    .env("NO_COLOR", "1")
    .stdout(Stdio::piped())
    .stderr(closed_pipe());
  let out = cmd
    .spawn()
    .expect("spawn")
    .wait_with_output()
    .expect("wait");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  assert_eq!(out.status.code(), Some(0), "stdout: {stdout}");
  for callee in ["a.py::b", "a.py::c"] {
    assert!(stdout.contains(callee), "{callee}: {stdout}");
  }
}

#[test]
fn a_closed_stdout_ends_the_run_quietly() {
  // The reader stopped reading (`| head -1`): nothing failed, so the run
  // finishes with exit 0 instead of a panic.
  let dir = chain();
  let mut cmd = Command::new(bin());
  isolated(&mut cmd)
    .args(["callees", "a", ".", "--depth", "2"])
    .current_dir(dir.path())
    .env("NO_COLOR", "1")
    .stdout(closed_pipe())
    .stderr(Stdio::piped());
  let out = cmd
    .spawn()
    .expect("spawn")
    .wait_with_output()
    .expect("wait");
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
  assert!(!stderr.contains("panicked"), "{stderr}");
}
