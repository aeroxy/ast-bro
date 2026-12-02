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
  assert!(!stdout(&out).contains("tiny.tsx"), "{}", stdout(&out));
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
fn a_long_run_of_comments_above_a_declaration_costs_its_length() {
  // Stepping back through a run of comments one `prev_sibling` at a time
  // rescanned the run on every step: 26,000 lines took 12 s to `map` in a
  // release build (#196).
  let n = 20_000;
  let comments = |prefix: &str, suffix: &str| -> String {
    (0..n)
      .map(|i| format!("{prefix} comment line {i}{suffix}\n"))
      .collect()
  };
  let dir = fixture(&[
    (
      "big.rs",
      comments("//", "") + "pub fn target() -> i64 { 1 }\n",
    ),
    (
      "big.ts",
      comments("//", "") + "export function target(): number { return 1; }\n",
    ),
    (
      "big.go",
      "package p\n".to_string() + &comments("//", "") + "func target() int { return 1 }\n",
    ),
    (
      "Big.cs",
      "public class A {\n".to_string()
        + &comments("  ///", "")
        + "  public int Target() { return 1; } }\n",
    ),
    (
      "Big.java",
      "class A {\n".to_string() + &comments("  /**", " */") + "  int target() { return 1; } }\n",
    ),
  ]);
  let started = std::time::Instant::now();
  let out = run(dir.path(), &["map", "."]);
  let took = started.elapsed();
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert_eq!(
    stdout(&out).to_lowercase().matches("target()").count(),
    5,
    "{}",
    stdout(&out)
  );
  // Well under a second here; the walk it replaces took 59 s in a debug build.
  assert!(took < Duration::from_secs(30), "took {took:?}");
}

#[test]
fn surface_gives_up_on_a_file_once_however_many_re_exports_name_it() {
  // Each named re-export loads its file again, and a parse that never ends
  // cost its deadline every time: ten of them took half a minute (#160).
  let reexports: String = (0..10)
    .map(|i| format!("export {{ n{i} }} from \"./tiny\";\n"))
    .collect();
  let dir = fixture(&[
    (
      "package.json",
      r#"{ "name": "pkg", "main": "index.ts" }"#.to_string(),
    ),
    ("index.ts", reexports + "export const kept = 1;\n"),
    ("tiny.tsx", HALF_TYPED_TSX.to_string()),
  ]);
  let started = std::time::Instant::now();
  let out = run(dir.path(), &["surface", "."]);
  let took = started.elapsed();
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("pkg.kept"), "{}", stdout(&out));
  assert!(took < Duration::from_secs(15), "took {took:?}");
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

/// Expressions nested deeper than a walker thread's stack held when walks
/// recursed, a frame per syntax level: the process aborted (#161).
fn deep_fixture() -> tempfile::TempDir {
  let depth = 20_000;
  fixture(&[
    (
      "concat.ts",
      format!(
        "export function concat() {{ return {}; }}\n",
        vec!["\"x\""; depth].join(" + ")
      ),
    ),
    (
      "Nest.kt",
      format!(
        "fun wrap(x: Int): Int = x\nfun nest(): Int = {}1{}\n",
        "wrap(".repeat(depth),
        ")".repeat(depth)
      ),
    ),
    (
      "nest.php",
      format!(
        "<?php\nfunction f($x) {{ return $x; }}\nfunction nest_php() {{ return {}1{}; }}\n",
        "f(".repeat(depth),
        ")".repeat(depth)
      ),
    ),
    ("ok.ts", OK_TS.to_string()),
  ])
}

#[test]
fn deeply_nested_expressions_are_walked_without_overflowing_the_stack() {
  let dir = deep_fixture();
  let out = run(dir.path(), &["map", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  for name in ["concat", "nest", "nest_php", "ok"] {
    assert!(
      stdout(&out).contains(&format!("{name}(")),
      "{name} missing:\n{}",
      stdout(&out)
    );
  }
  let out = run(dir.path(), &["callers", "wrap", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("Nest.kt::nest"), "{}", stdout(&out));
  let out = run(dir.path(), &["deps", "nest.php"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
}

#[test]
fn mcp_answers_after_a_deeply_nested_file() {
  let dir = deep_fixture();
  let input = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"map","arguments":{"paths":["Nest.kt"]}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    "\n",
  );
  let out = output_within(
    Command::new(bin()).arg("mcp").current_dir(dir.path()),
    input.as_bytes(),
    LIMIT,
  );
  assert!(
    stdout(&out).contains(r#""id":2"#),
    "no answer to the ping: {}",
    stdout(&out)
  );
}

#[test]
fn markdown_nested_past_what_its_grammar_can_parse_is_left_out() {
  // tree-sitter-md's scanner asserts, aborting the process, once 255
  // blocks are open (#161). In `fenced.md` the backticks sit in an HTML
  // block, so they open no code block and the quotes after it are real.
  // `rule.md` ends without a line ending, where its last line is no rule
  // but 300 nested list items.
  let dir = fixture(&[
    ("deep.md", "> ".repeat(400) + "quote\n"),
    (
      "fenced.md",
      format!("<div>\n```\n</div>\n\n{} quote\n```\n", ">".repeat(300)),
    ),
    ("rule.md", "# Rule\n\n".to_string() + &"* ".repeat(300)),
    ("ok.md", "# Title\n\nSome text.\n".to_string()),
  ]);
  let out = run(dir.path(), &["map", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(stdout(&out).contains("Title"), "{}", stdout(&out));
  for left_out in ["deep.md", "fenced.md", "rule.md"] {
    assert!(!stdout(&out).contains(left_out), "{}", stdout(&out));
    assert!(
      stderr(&out).contains(left_out) && stderr(&out).contains("nest"),
      "the note names the file: {}",
      stderr(&out)
    );
  }
}
