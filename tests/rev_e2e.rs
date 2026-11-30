//! `--rev` on `map`, `digest` and `show`: the answer as of a commit, read out
//! of the object store, must be the answer the same command gives in a
//! checkout of that commit.

mod common;

use common::{bin, isolated, mcp_call, stderr, stdout, tool_text, Repo};
use std::process::Command;

/// A history where, after the first commit, one file changes, one is
/// renamed and one is deleted — and a committed file the `.gitignore`
/// covers, which a walk skips in a checkout and must skip at a revision.
fn history() -> (Repo, String) {
  let r = Repo::new();
  r.write(".gitignore", "gen/\n");
  r.write("src/changed.rs", "pub fn before() {}\n");
  r.write("src/renamed.rs", "pub fn moved() {}\n");
  r.write("src/deleted.rs", "/// Gone later.\npub fn gone() {}\n");
  r.write("src/nested/deep.rs", "pub struct Deep;\n");
  r.write("src/gen/skipped.rs", "pub fn generated() {}\n");
  r.git(&["add", "-A"]);
  r.git(&["add", "-f", "src/gen/skipped.rs"]);
  r.git(&["commit", "-q", "-m", "one"]);
  let first = r.git(&["rev-parse", "HEAD"]);
  r.write("src/changed.rs", "pub fn after() {}\n");
  r.git(&["mv", "src/renamed.rs", "src/new_name.rs"]);
  r.git(&["rm", "-q", "src/deleted.rs"]);
  r.commit("two");
  (r, first)
}

/// Everything after the `# at …` header line.
fn body(s: &str) -> &str {
  assert!(s.starts_with("# at "), "missing the revision header:\n{s}");
  &s[s.find('\n').unwrap() + 1..]
}

#[test]
fn map_and_digest_at_a_revision_match_a_checkout_of_it() {
  let (r, first) = history();
  let wt = tempfile::tempdir().unwrap();
  let checkout = wt.path().join("old");
  r.git(&[
    "worktree",
    "add",
    "-q",
    "--detach",
    checkout.to_str().unwrap(),
    &first,
  ]);

  for args in [
    vec!["map", "src"],
    vec!["digest", "src"],
    vec!["map", "src", "--detail", "signatures"],
  ] {
    let mut at = args.clone();
    at.extend(["--rev", first.as_str()]);
    let got = r.run(&at);
    assert!(got.status.success(), "{args:?}: {}", stderr(&got));
    let want = r.run_in(&checkout, &args);
    assert_eq!(body(&stdout(&got)), stdout(&want), "{args:?}");
  }

  let got = stdout(&r.run(&["map", "src", "--rev", &first]));
  #[cfg(windows)]
  let got = got.replace('\\', "/");
  assert!(
    got.contains("gone()"),
    "a file deleted since is read:\n{got}"
  );
  assert!(got.contains("src/renamed.rs"), "{got}");
  assert!(
    !got.contains("new_name"),
    "a file added since is not:\n{got}"
  );
  assert!(!got.contains("generated"), "the ignore rules apply:\n{got}");
  r.assert_no_mirror_left();
}

#[test]
fn map_json_at_a_revision_names_it() {
  let (r, first) = history();
  let o = r.run(&["map", "src/changed.rs", "--rev", "HEAD~1", "--json"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(v["rev"]["name"], "HEAD~1");
  assert_eq!(v["rev"]["commit"], first.as_str());
  assert_eq!(v["files"][0]["path"], "src/changed.rs");
  assert_eq!(v["files"][0]["declarations"][0]["name"], "before");
}

#[test]
fn show_reads_a_symbol_deleted_since() {
  let (r, first) = history();
  let o = r.run(&["show", "--rev", &first, "src/deleted.rs", "gone"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.starts_with(&format!("# at {}\n", &first[..7])), "{s}");
  assert!(s.contains("# src/deleted.rs:2-2 gone (function)"), "{s}");
  assert!(s.contains("pub fn gone() {}"), "{s}");

  // A directory and a glob are read at the revision as well.
  let o = r.run(&["show", "--rev", &first, "src", "moved"]);
  let walked = stdout(&o);
  #[cfg(windows)]
  let walked = walked.replace('\\', "/");
  assert!(walked.contains("src/renamed.rs"), "{walked}");
  let o = r.run(&["show", "--rev", &first, "src/*.rs", "before"]);
  assert!(stdout(&o).contains("pub fn before()"), "{}", stdout(&o));
  r.assert_no_mirror_left();
}

#[test]
fn a_path_missing_at_the_revision_is_missing_even_if_it_exists_now() {
  let (r, first) = history();
  // `src/new_name.rs` exists in the working tree only: answering from it
  // would answer for the wrong commit.
  let o = r.run(&["show", "--rev", &first, "src/new_name.rs", "moved"]);
  assert_eq!(o.status.code(), Some(2), "{}", stdout(&o));
  assert!(stdout(&o).is_empty());
  let e = stderr(&o);
  assert!(e.contains("path not found at"), "{e}");
  assert!(e.contains("exists in the working tree"), "{e}");

  let o = r.run(&["map", "--rev", &first, "src/new_name.rs", "--json"]);
  assert_eq!(o.status.code(), Some(2));
  let e = stderr(&o);
  let envelope = e.lines().find(|l| l.starts_with('{')).expect(&e);
  let v: serde_json::Value = serde_json::from_str(envelope).unwrap();
  assert_eq!(v["kind"], "path_not_found");

  // One of two paths missing there is a note, not a rejection.
  let o = r.run(&["map", "--rev", &first, "src/new_name.rs", "src/changed.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    stderr(&o).contains("# note: path not found at"),
    "{}",
    stderr(&o)
  );
  r.assert_no_mirror_left();
}

#[test]
fn an_unknown_revision_is_a_bad_argument() {
  let (r, _) = history();
  let o = r.run(&["map", "src", "--rev", "no-such-branch", "--json"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(stdout(&o).is_empty());
  let e = stderr(&o);
  assert!(e.contains("unknown revision: no-such-branch"), "{e}");
  assert!(e.contains("\"kind\":\"bad_argument\""), "{e}");
}

#[test]
fn a_relative_path_is_read_from_the_current_directory() {
  let (r, first) = history();
  let o = r.run_in(
    &r.path().join("src"),
    &["show", "--rev", &first, "deleted.rs", "gone"],
  );
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    stdout(&o).contains("# deleted.rs:2-2 gone (function)"),
    "{}",
    stdout(&o)
  );
}

#[test]
fn outside_a_repository_is_a_bad_argument() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
  // Discovery stops at the directory itself, so a temporary directory that
  // happens to sit inside some repository cannot change the answer.
  let o = isolated(&mut Command::new(bin()))
    .current_dir(dir.path())
    .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
    .args(["map", "a.rs", "--rev", "HEAD"])
    .output()
    .unwrap();
  assert_eq!(o.status.code(), Some(2));
  assert!(
    stderr(&o).contains("not inside a git repository"),
    "{}",
    stderr(&o)
  );
}

#[test]
fn mcp_map_digest_and_show_take_a_revision() {
  let (r, first) = history();
  let (err, text) = tool_text(&mcp_call(
    &r,
    "show",
    serde_json::json!({"path": "src/deleted.rs", "symbols": ["gone"], "rev": first}),
  ));
  assert!(!err, "{text}");
  assert!(text.starts_with("# at "), "{text}");
  assert!(text.contains("pub fn gone() {}"), "{text}");

  let (err, text) = tool_text(&mcp_call(
    &r,
    "map",
    serde_json::json!({"paths": ["src"], "rev": first, "json": true}),
  ));
  assert!(!err, "{text}");
  let v: serde_json::Value = serde_json::from_str(&text).unwrap();
  assert_eq!(v["rev"]["commit"], first.as_str());

  let (err, text) = tool_text(&mcp_call(
    &r,
    "digest",
    serde_json::json!({"paths": ["src"], "rev": first}),
  ));
  assert!(!err, "{text}");
  assert!(text.contains("gone()"), "{text}");

  let (err, text) = tool_text(&mcp_call(
    &r,
    "show",
    serde_json::json!({"path": "src/new_name.rs", "symbols": ["moved"], "rev": first}),
  ));
  assert!(err, "{text}");
  assert!(text.contains("path not found at"), "{text}");
  r.assert_no_mirror_left();
}

#[test]
fn a_glob_that_leaves_the_repository_is_missing_not_widened() {
  let (r, first) = history();
  // A literal prefix outside the repository used to read as its top level,
  // and a `..` after the wildcard could expand above the mirror.
  for pattern in ["../*.rs", "src/*/../../../*.rs"] {
    let o = r.run(&["map", "--rev", &first, pattern]);
    assert_eq!(o.status.code(), Some(2), "{pattern}: {}", stdout(&o));
    assert!(stdout(&o).is_empty(), "{pattern}");
    assert!(
      stderr(&o).contains("resolved 0 of 1 path(s)"),
      "{}",
      stderr(&o)
    );
  }
  let o = r.run(&["show", "--rev", &first, "src/nothing-*.rs", "gone"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(stderr(&o).contains("path not found at"), "{}", stderr(&o));
  r.assert_no_mirror_left();
}

#[cfg(unix)]
#[test]
fn a_directory_holding_only_a_symlink_is_still_a_directory() {
  let r = Repo::new();
  r.write("a.rs", "pub fn a() {}\n");
  std::fs::create_dir_all(r.path().join("links")).unwrap();
  std::os::unix::fs::symlink("../a.rs", r.path().join("links/a.rs")).unwrap();
  r.commit("one");
  let o = r.run(&["map", "--rev", "HEAD", "links"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(!stderr(&o).contains("not found"), "{}", stderr(&o));
  assert!(stdout(&o).contains("0 parseable file(s)"), "{}", stdout(&o));
  r.assert_no_mirror_left();
}

#[test]
fn show_at_a_revision_tells_an_unsupported_file_from_a_missing_path() {
  let r = Repo::new();
  r.write("src/a.rs", "pub fn a() {}\n");
  r.write("data.bin", "x");
  r.commit("one");
  // There at the revision, just not a language: no working-tree hint.
  let o = r.run(&["show", "--rev", "HEAD", "data.bin", "a"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(
    stderr(&o).contains("unsupported file type"),
    "{}",
    stderr(&o)
  );
  assert!(!stderr(&o).contains("working tree"), "{}", stderr(&o));
  // A glob that matched nothing there is a path, as it is without --rev.
  let o = r.run(&["show", "--rev", "HEAD", "src/a.rs", "src/nope-*.rs"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(stderr(&o).contains("path not found at"), "{}", stderr(&o));
  r.assert_no_mirror_left();
}
