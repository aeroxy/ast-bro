//! Inputs that used to hang ast-bro, crash it or blow up its memory. Each run
//! is bounded by a deadline, and each test checks the answer still comes back
//! right.

mod common;

use common::{bin, output_within, stderr, stdout};
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

/// Far above any of these runs on a debug build; reaching it means a hang.
const LIMIT: Duration = Duration::from_secs(60);

/// A fixture directory holding `files`, with an empty `.git` so the project
/// root, and the cache, stop at it.
fn fixture(files: &[(&str, String)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().expect("tempdir");
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  for (name, text) in files {
    let path = dir.path().join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
  }
  dir
}

fn run(dir: &Path, args: &[&str]) -> Output {
  output_within(
    Command::new(bin())
      .args(args)
      .current_dir(dir)
      .env("NO_COLOR", "1"),
    b"",
    LIMIT,
  )
}

#[test]
fn a_long_method_chain_keeps_the_graph_cache_small() {
  // Every call in `b.step().step()…` kept the whole chain before it as its
  // receiver, so 2,000 links wrote a 28 MB graph.bin (#165).
  let chain = ".step()".repeat(2000);
  let dir = fixture(&[(
    "Chain.java",
    format!(
      "class B {{ B step() {{ return this; }} }}\nclass Deep {{ static Object run(B b) {{ return b{chain}; }} }}\n"
    ),
  )]);
  let out = run(dir.path(), &["callers", "B.step", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(
    stdout(&out).contains("Chain.java::Deep::run"),
    "{}",
    stdout(&out)
  );
  let size = std::fs::metadata(dir.path().join(".ast-bro/deps/graph.bin"))
    .expect("graph.bin")
    .len();
  assert!(size < 4 << 20, "graph.bin is {size} bytes");
}
