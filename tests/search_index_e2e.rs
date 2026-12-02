//! The search index across processes. These build a real index, which needs
//! the embedding model, so they are network-gated like the index's own
//! end-to-end test: `cargo test -- --ignored` runs them.

mod common;

use common::bin;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A tree with no index: `n` small Python files under each of `dirs`.
fn tree(dirs: &[&str], n: usize) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  for d in dirs {
    std::fs::create_dir_all(dir.path().join(d)).unwrap();
    for i in 0..n {
      let name = format!("{}_{i}", d.replace('/', "_"));
      std::fs::write(
        dir.path().join(format!("{d}/m{i}.py")),
        format!("def handler_{name}(request):\n    \"\"\"Answer {name}, with a retry and a backoff.\"\"\"\n    return request.get(\"key\")\n"),
      )
      .unwrap();
    }
  }
  dir
}

fn search(root: &Path, query: &str, path: &str) -> Child {
  Command::new(bin())
    .args(["search", query, path, "-k", "1"])
    .current_dir(root)
    .env("NO_COLOR", "1")
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap()
}

/// Run `searches` while this test holds the index lock, so each one finds no
/// index and waits for the lock before any of them can build, then release
/// it. Returns each search's stdout, and how many builds they reported.
fn started_together(root: &Path, searches: Vec<(&str, &str)>) -> (Vec<String>, usize) {
  let index_dir = root.join(".ast-bro/index");
  std::fs::create_dir_all(&index_dir).unwrap();
  let lock = std::fs::OpenOptions::new()
    .create(true)
    .read(true)
    .write(true)
    .truncate(false)
    .open(index_dir.join("lock"))
    .unwrap();
  fs2::FileExt::lock_exclusive(&lock).unwrap();
  let children: Vec<Child> = searches
    .iter()
    .map(|(query, path)| search(root, query, path))
    .collect();
  // Long enough for every search to reach the lock.
  std::thread::sleep(Duration::from_secs(3));
  fs2::FileExt::unlock(&lock).unwrap();
  let mut outs = Vec::new();
  let mut builds = 0;
  for child in children {
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{stderr}");
    builds += stderr.matches("building index").count();
    outs.push(String::from_utf8_lossy(&out.stdout).to_string());
  }
  (outs, builds)
}

/// Searches started together on a tree with no index build it once: the
/// others wait for the lock and load what the first wrote (#200).
#[test]
#[ignore]
fn network_first_searches_started_together_build_the_index_once() {
  let dir = tree(&["src"], 200);
  let (outs, builds) = started_together(dir.path(), vec![("retry with backoff", "."); 3]);
  for out in &outs {
    assert!(out.contains("# 1 result(s)"), "{out}");
  }
  assert_eq!(builds, 1);
}

/// Searches for two directories started together leave an index that holds
/// both, and each finds its own file: the second widens the first one's
/// index rather than reusing it as it is.
#[test]
#[ignore]
fn network_first_searches_for_two_directories_each_find_theirs() {
  let dir = tree(&["pkg/a", "pkg/b"], 50);
  let (outs, _) = started_together(
    dir.path(),
    vec![("handler_pkg_a_7", "pkg/a"), ("handler_pkg_b_7", "pkg/b")],
  );
  assert!(outs[0].contains("pkg/a/m7.py"), "{}", outs[0]);
  assert!(outs[1].contains("pkg/b/m7.py"), "{}", outs[1]);
}
