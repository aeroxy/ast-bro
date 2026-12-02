//! The search index across processes. These build a real index, which needs
//! the embedding model, so they are network-gated like the index's own
//! end-to-end test: `cargo test -- --ignored` runs them.

mod common;

use common::bin;
use std::process::{Command, Stdio};

/// Searches started together on a tree with no index build it once: the
/// others wait for the lock and load what the first wrote (#200).
#[test]
#[ignore]
fn network_first_searches_started_together_build_the_index_once() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::create_dir(dir.path().join("src")).unwrap();
  for i in 0..400 {
    std::fs::write(
      dir.path().join(format!("src/m{i}.py")),
      format!(
        "def handler_{i}(request):\n    \"\"\"Answer request {i}, with a retry and a backoff.\"\"\"\n    return request.get(\"key_{i}\")\n"
      ),
    )
    .unwrap();
  }
  let searches: Vec<_> = (0..3)
    .map(|_| {
      Command::new(bin())
        .args(["search", "retry with backoff", ".", "-k", "1"])
        .current_dir(dir.path())
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
    })
    .collect();
  let mut builds = 0;
  for search in searches {
    let out = search.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("result(s)"));
    builds += stderr.matches("building index").count();
  }
  assert_eq!(builds, 1);
}
