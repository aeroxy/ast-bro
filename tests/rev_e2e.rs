//! `--rev` on `map`, `digest` and `show`: the answer as of a commit, read out
//! of the object store, must be the answer the same command gives in a
//! checkout of that commit.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

/// A repository with a fixed author and clock and no user configuration.
struct Repo {
  dir: tempfile::TempDir,
  /// Where `--rev` runs put their mirrors, so a test can see none is left.
  tmp: tempfile::TempDir,
}

impl Repo {
  fn new() -> Self {
    let r = Repo {
      dir: tempfile::tempdir().unwrap(),
      tmp: tempfile::tempdir().unwrap(),
    };
    r.git(&["init", "-q", "-b", "main"]);
    r
  }

  fn path(&self) -> &Path {
    self.dir.path()
  }

  fn git(&self, args: &[&str]) -> String {
    let out = Command::new("git")
      .current_dir(self.path())
      .args(args)
      .env("GIT_CONFIG_NOSYSTEM", "1")
      .env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
      )
      .env("GIT_AUTHOR_NAME", "Ada")
      .env("GIT_AUTHOR_EMAIL", "ada@example.com")
      .env("GIT_COMMITTER_NAME", "Ada")
      .env("GIT_COMMITTER_EMAIL", "ada@example.com")
      .env("GIT_AUTHOR_DATE", "1700000000 +0000")
      .env("GIT_COMMITTER_DATE", "1700000000 +0000")
      .output()
      .unwrap();
    assert!(
      out.status.success(),
      "git {args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
  }

  fn write(&self, rel: &str, text: &str) {
    let p = self.path().join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
  }

  fn commit(&self, message: &str) -> String {
    self.git(&["add", "-A"]);
    self.git(&["commit", "-q", "-m", message]);
    self.git(&["rev-parse", "HEAD"])
  }

  fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
      .current_dir(dir)
      .args(args)
      .env("NO_COLOR", "1")
      .env("TMPDIR", self.tmp.path())
      .env("TMP", self.tmp.path())
      .env("TEMP", self.tmp.path())
      .output()
      .unwrap()
  }

  fn run(&self, args: &[&str]) -> Output {
    self.run_in(self.path(), args)
  }

  /// No mirror outlives the command that made it.
  fn assert_no_mirror_left(&self) {
    let left: Vec<_> = std::fs::read_dir(self.tmp.path())
      .unwrap()
      .filter_map(Result::ok)
      .filter(|e| e.file_name().to_string_lossy().starts_with("ast-bro-rev-"))
      .collect();
    assert!(left.is_empty(), "mirror left behind: {left:?}");
  }
}

fn stdout(o: &Output) -> String {
  String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
  String::from_utf8_lossy(&o.stderr).into_owned()
}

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
  assert!(stdout(&o).contains("src/renamed.rs"), "{}", stdout(&o));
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
  let o = Command::new(bin())
    .current_dir(dir.path())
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

/// One `tools/call` through `ast-bro mcp`, run in the repository.
fn mcp_call(r: &Repo, tool: &str, args: serde_json::Value) -> serde_json::Value {
  use std::io::Write;
  let mut child = Command::new(bin())
    .current_dir(r.path())
    .env("TMPDIR", r.tmp.path())
    .env("TMP", r.tmp.path())
    .env("TEMP", r.tmp.path())
    .arg("mcp")
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .spawn()
    .unwrap();
  let mut stdin = child.stdin.take().unwrap();
  for msg in [
    serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
  ] {
    writeln!(stdin, "{msg}").unwrap();
  }
  drop(stdin);
  let out = child.wait_with_output().unwrap();
  String::from_utf8_lossy(&out.stdout)
    .lines()
    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .find(|v| v["id"] == 2)
    .expect("no tools/call response")
}

fn tool_text(resp: &serde_json::Value) -> (bool, String) {
  let r = &resp["result"];
  (
    r["isError"].as_bool().unwrap_or(false),
    r["content"][0]["text"]
      .as_str()
      .unwrap_or_default()
      .to_string(),
  )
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
