//! A FIFO named on the command line, in a tool call or by convention
//! (`Cargo.toml`, `composer.json`) is refused, not opened: opening a FIFO for
//! reading waits for a writer that never comes (#163). Unix only, since that
//! is where `mkfifo` makes one.
#![cfg(unix)]

mod common;

use common::{bin, output_within, stderr, stdout};
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

/// Far above any of these runs; reaching it means the command blocked.
const LIMIT: Duration = Duration::from_secs(20);

fn mkfifo(path: &Path) {
  let status = Command::new("mkfifo")
    .arg(path)
    .status()
    .expect("run mkfifo");
  assert!(status.success(), "mkfifo {}", path.display());
}

/// A project with one function `ok` and its one caller `use`.
fn project() -> tempfile::TempDir {
  let dir = tempfile::tempdir().expect("tempdir");
  std::fs::write(
    dir.path().join("ok.ts"),
    "export function ok(): number { return 1; }\nexport function use(): number { return ok(); }\n",
  )
  .unwrap();
  dir
}

fn run(dir: &Path, args: &[&str], input: &[u8]) -> Output {
  output_within(
    Command::new(bin())
      .args(args)
      .current_dir(dir)
      .env("NO_COLOR", "1"),
    input,
    LIMIT,
  )
}

#[test]
fn show_refuses_a_fifo_named_on_the_command_line() {
  let dir = project();
  mkfifo(&dir.path().join("x.ts"));
  let out = run(dir.path(), &["show", "x.ts", "ok"], b"");
  assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
}

#[test]
fn an_extensionless_fifo_is_not_probed_for_a_shebang() {
  let dir = project();
  mkfifo(&dir.path().join("tool"));
  let out = run(dir.path(), &["show", "tool", "ok"], b"");
  assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
}

#[test]
fn squeeze_refuses_a_fifo_as_a_wrong_argument() {
  let dir = project();
  mkfifo(&dir.path().join("x.log"));
  let out = run(dir.path(), &["squeeze", "x.log"], b"");
  assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
  assert!(
    stderr(&out).contains("regular file"),
    "stderr: {}",
    stderr(&out)
  );
}

#[test]
fn a_fifo_named_like_a_manifest_leaves_the_call_graph_alone() {
  for manifest in ["Cargo.toml", "composer.json", "go.mod", "package.json"] {
    let dir = project();
    mkfifo(&dir.path().join(manifest));
    let out = run(dir.path(), &["callers", "ok", "."], b"");
    assert!(out.status.success(), "{manifest}: stderr: {}", stderr(&out));
    assert!(
      stdout(&out).contains("ok.ts::use"),
      "{manifest}: {}",
      stdout(&out)
    );
  }
}

#[test]
fn a_fifo_for_gits_commondir_leaves_the_walk_answering() {
  // A walk reads git's metadata to find the repository's linked worktrees
  // (#187), and a FIFO standing as `commondir` held that read before the walk
  // began.
  let dir = project();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  mkfifo(&dir.path().join(".git/commondir"));
  let out = run(dir.path(), &["callers", "ok", "."], b"");
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("ok.ts::use"), "{}", stdout(&out));
}

#[test]
fn a_fifo_called_git_leaves_the_read_hook_answering() {
  // The hook looks for a linked worktree, whose `.git` is a file (#54).
  let dir = project();
  let (file, sub) = (dir.path().join("ok.ts"), dir.path().join("sub"));
  std::fs::create_dir(&sub).unwrap();
  mkfifo(&sub.join(".git"));
  let event = serde_json::json!({
    "hook_event_name": "PreToolUse", "session_id": "s", "cwd": sub,
    "tool_name": "Read", "tool_input": {"file_path": file}
  });
  let args = ["hook", "--protocol", "claude-code", "--min-lines", "1"];
  let out = output_within(
    Command::new(bin())
      .args(args)
      .env("CLAUDE_PROJECT_DIR", dir.path()),
    event.to_string().as_bytes(),
    LIMIT,
  );
  assert!(stdout(&out).contains("function ok"), "{}", stdout(&out));
}

#[test]
fn mcp_squeeze_of_a_fifo_answers_with_an_error() {
  let dir = project();
  mkfifo(&dir.path().join("x.log"));
  let req = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"squeeze","arguments":{"path":"x.log"}}}
"#;
  let out = run(dir.path(), &["mcp"], req);
  let line = stdout(&out);
  let resp: serde_json::Value =
    serde_json::from_str(line.lines().next().unwrap_or("")).expect("one JSON-RPC response");
  assert_eq!(resp["result"]["isError"], true, "{resp}");
  let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
  assert!(text.contains("not a regular file"), "{text}");
}

#[test]
fn a_fifo_in_the_graph_cache_leaves_the_query_answering() {
  // A FIFO standing as the cache's lock or its temporary file held the
  // save's open for writing until a reader came.
  for name in ["lock", "graph.bin.tmp"] {
    let dir = project();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let cache = dir.path().join(".ast-bro/deps");
    std::fs::create_dir_all(&cache).unwrap();
    mkfifo(&cache.join(name));
    let out = run(dir.path(), &["callers", "ok", "."], b"");
    assert!(out.status.success(), "{name}: {}", stderr(&out));
    assert!(
      stdout(&out).contains("ok.ts::use"),
      "{name}: {}",
      stdout(&out)
    );
  }
}
