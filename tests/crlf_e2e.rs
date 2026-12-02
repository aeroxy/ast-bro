//! Saving a file with CRLF line endings changes no code, and `diff` says so
//! (#189): doc comments kept their `\r`, so every documented declaration
//! read as a changed doc comment, a Python docstring read as a changed body,
//! and the `\r` reached `--json`.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

const FILES: &[(&str, &str)] = &[
  (
    "a.go",
    "package p\n\n// A does a\nfunc A() int { return B() }\n\nfunc B() int { return 1 }\n",
  ),
  (
    "a.rs",
    "/// doc a\npub fn a() -> i64 { b() }\npub fn b() -> i64 { 1 }\n",
  ),
  (
    "a.ts",
    "/**\n * Adds.\n * Twice.\n */\nexport function a(): number { return 1; }\n",
  ),
  (
    "A.java",
    "class A {\n  /**\n   * Adds.\n   * Twice.\n   */\n  int a() { return 1; }\n}\n",
  ),
  (
    "a.py",
    "def a():\n    \"\"\"Adds.\n\n    Twice.\n    \"\"\"\n    return 1\n",
  ),
  // No syntax tree to compare tokens on: its own text is compared.
  (
    "q.sql",
    "CREATE TABLE users (\n  id INT,\n  name TEXT\n);\n",
  ),
];

#[test]
fn a_line_ending_conversion_changes_no_declaration() {
  let r = Repo::new();
  for (path, text) in FILES {
    r.write(path, text);
  }
  r.commit("lf");
  for (path, text) in FILES {
    r.write(path, &text.replace('\n', "\r\n"));
  }
  let diff = ok(r.run(&["diff"]));
  // The diff saw every file change, and found no declaration changed.
  assert!(
    diff.contains("6 file(s), 0 declaration(s) changed"),
    "{diff}"
  );
  for part in ["  docs", "  body", "  sig"] {
    assert!(!diff.contains(part), "{part}: {diff}");
  }
  let json = ok(r.run(&["map", "a.go", "--json"]));
  assert!(json.contains("\"// A does a\""), "{json}");
  assert!(!json.contains("\\r"), "{json}");
}

/// A carriage return that is not a line ending is part of a string's value,
/// so adding one to a literal is an edit, not formatting.
#[test]
fn a_lone_carriage_return_in_a_string_is_an_edit() {
  let r = Repo::new();
  r.write("s.py", "def a():\n    return \"ab\"\n");
  r.commit("plain");
  std::fs::write(r.path().join("s.py"), b"def a():\n    return \"a\rb\"\n").unwrap();
  let diff = ok(r.run(&["diff"]));
  assert!(diff.contains("function a"), "{diff}");
  assert!(diff.contains("body"), "{diff}");
}
