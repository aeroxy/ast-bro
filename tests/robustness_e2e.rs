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

/// 16 bytes of a half-typed JSX attribute that loop the TSX grammar's error
/// recovery: the parse never ended, and neither did anything that read the
/// file (#160).
const HALF_TYPED_TSX: &str = "<a {{b:>c:d(e f)";

const OK_TS: &str =
  "export function ok(): number { return 1; }\nexport function use(): number { return ok(); }\n";

#[test]
fn a_parse_that_never_ends_is_given_up_and_the_file_left_out() {
  let dir = fixture(&[
    ("ok.ts", OK_TS.to_string()),
    ("tiny.tsx", HALF_TYPED_TSX.to_string()),
  ]);
  let out = run(dir.path(), &["map", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("ok.ts"), "{}", stdout(&out));
  assert!(
    stderr(&out).contains("tiny.tsx") && stderr(&out).contains("given up"),
    "the note names the file: {}",
    stderr(&out)
  );
  let out = run(dir.path(), &["callers", "ok", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("ok.ts::use"), "{}", stdout(&out));
}

#[test]
fn the_read_hook_lets_the_read_through_after_a_parse_that_never_ends() {
  let page: String = (0..300)
    .map(|i| format!("export const C{i} = () => <b>{i}</b>;\n"))
    .collect::<String>()
    + HALF_TYPED_TSX;
  let dir = fixture(&[("Page.tsx", page)]);
  let event = serde_json::json!({
    "hook_event_name": "PreToolUse",
    "tool_name": "Read",
    "tool_input": {"file_path": dir.path().join("Page.tsx")},
  });
  let out = output_within(
    Command::new(bin())
      .args(["hook", "--protocol", "claude-code"])
      .current_dir(dir.path()),
    event.to_string().as_bytes(),
    LIMIT,
  );
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(
    !stdout(&out).contains("\"block\"") && !stdout(&out).contains("\"deny\""),
    "a file with no outline must not be refused: {}",
    stdout(&out)
  );
}

#[test]
fn mcp_answers_after_a_parse_that_never_ends() {
  let dir = fixture(&[("tiny.tsx", HALF_TYPED_TSX.to_string())]);
  let input = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"map","arguments":{"paths":["tiny.tsx"]}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    "\n",
  );
  let out = output_within(
    Command::new(bin()).arg("mcp").current_dir(dir.path()),
    input.as_bytes(),
    LIMIT,
  );
  let answered: Vec<serde_json::Value> = stdout(&out)
    .lines()
    .filter_map(|l| serde_json::from_str(l).ok())
    .collect();
  assert!(
    answered.iter().any(|v| v["id"] == 2),
    "no answer to the ping: {}",
    stdout(&out)
  );
}
