//! `log` and `blame`: a declaration's history by syntax tree.

mod common;

use common::{mcp_call, stderr, stdout, tool_text, Repo};

/// One function through six commits: added, edited, reformatted, given a
/// new parameter, renamed, then moved to another file.
fn story() -> (Repo, Vec<String>) {
  let r = Repo::new();
  let mut shas = Vec::new();
  r.write("src/a.rs", "pub fn other() -> u32 {\n  0\n}\n");
  shas.push(r.commit("start"));
  r.write(
    "src/a.rs",
    "pub fn other() -> u32 {\n  0\n}\n\npub fn total(xs: &[u32]) -> u32 {\n  let mut t = 0;\n  for x in xs {\n    t += x;\n  }\n  t\n}\n",
  );
  shas.push(r.commit("add total"));
  r.write(
    "src/a.rs",
    "pub fn other() -> u32 {\n  0\n}\n\npub fn total(xs: &[u32]) -> u32 {\n  let mut t = 1;\n  for x in xs {\n    t += x;\n  }\n  t\n}\n",
  );
  shas.push(r.commit("start the total at one"));
  r.write(
    "src/a.rs",
    "pub fn other() -> u32 {\n  0\n}\n\npub fn total(xs: &[u32]) -> u32 {\n    let mut t = 1;\n    for x in xs {\n        t += x;\n    }\n    t\n}\n",
  );
  shas.push(r.commit("reformat"));
  r.write(
    "src/a.rs",
    "pub fn other() -> u32 {\n  0\n}\n\npub fn total(xs: &[u32], start: u32) -> u32 {\n    let mut t = start;\n    for x in xs {\n        t += x;\n    }\n    t\n}\n",
  );
  shas.push(r.commit("take the start"));
  r.write(
    "src/a.rs",
    "pub fn other() -> u32 {\n  0\n}\n\npub fn sum_from(xs: &[u32], start: u32) -> u32 {\n    let mut t = start;\n    for x in xs {\n        t += x;\n    }\n    t\n}\n",
  );
  shas.push(r.commit("rename total"));
  r.write("src/a.rs", "pub fn other() -> u32 {\n  0\n}\n");
  r.write(
    "src/b.rs",
    "pub fn sum_from(xs: &[u32], start: u32) -> u32 {\n    let mut t = start;\n    for x in xs {\n        t += x;\n    }\n    t\n}\n",
  );
  shas.push(r.commit("move it to b"));
  (r, shas)
}

#[test]
fn log_follows_a_declaration_through_renames_and_moves() {
  let (r, shas) = story();
  let o = r.run(&["log", "sum_from"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  let rows: Vec<&str> = s.lines().skip(1).collect();
  let short = |i: usize| shas[i][..7].to_string();
  assert_eq!(rows.len(), 6, "{s}");
  assert!(
    rows[0].starts_with(&short(6))
      && rows[0].contains("moved")
      && rows[0].contains("(from src/a.rs)"),
    "{s}"
  );
  assert!(
    rows[1].starts_with(&short(5))
      && rows[1].contains("renamed")
      && rows[1].contains("(was total)"),
    "{s}"
  );
  assert!(
    rows[2].starts_with(&short(4)) && rows[2].contains("  sig,body  "),
    "{s}"
  );
  assert!(
    rows[3].starts_with(&short(3)) && rows[3].contains("  format  "),
    "{s}"
  );
  assert!(
    rows[4].starts_with(&short(2)) && rows[4].contains("  body  "),
    "{s}"
  );
  assert!(
    rows[5].starts_with(&short(1)) && rows[5].contains("  added  "),
    "{s}"
  );
  assert!(
    !s.contains(&short(0)),
    "the commit before it existed is not part of its history:\n{s}"
  );
}

#[test]
fn log_patch_shows_the_declarations_own_hunk_on_file_lines() {
  let (r, shas) = story();
  let o = r.run(&["log", "total", "src/a.rs", "--rev", &shas[3], "-p"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("@@ -5,7 +5,7 @@\n"),
    "file lines, not the function's own:\n{s}"
  );
  assert!(s.contains("-  let mut t = 0;\n+  let mut t = 1;\n"), "{s}");
}

#[test]
fn log_refuses_a_name_it_cannot_pin_down() {
  let r = Repo::new();
  r.write("src/a.rs", "pub fn run() {}\n");
  r.write("src/b.rs", "pub fn run() {}\n");
  r.commit("one");
  let o = r.run(&["log", "run"]);
  assert_eq!(o.status.code(), Some(2));
  let e = stderr(&o);
  assert!(e.contains("2 declarations match 'run'"), "{e}");
  assert!(
    e.contains("src/a.rs:1 run") && e.contains("src/b.rs:1 run"),
    "{e}"
  );
  let o = r.run(&["log", "run", "src/b.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));

  let o = r.run(&["log", "nothing_by_this_name", "--json"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(
    stderr(&o).contains("\"kind\":\"symbol_not_found\""),
    "{}",
    stderr(&o)
  );
}

#[test]
fn blame_passes_over_formatting_only_commits() {
  let (r, shas) = story();
  let o = r.run(&["blame", "src/a.rs", "--rev", &shas[3]]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  // `reformat` only re-indented `total`: the edit before it keeps the credit.
  let total = s.lines().find(|l| l.contains(" total ")).expect(&s);
  assert!(total.contains(&shas[2][..7]), "{s}");
  assert!(s.starts_with("# blame src/a.rs at "), "{s}");
  assert!(
    s.lines()
      .next()
      .unwrap()
      .contains("passed over 1 formatting-only commit(s)"),
    "{s}"
  );
  let other = s.lines().find(|l| l.contains(" other ")).expect(&s);
  assert!(
    other.contains(&shas[0][..7]) && other.contains("(added)"),
    "{s}"
  );
}

#[test]
fn blame_passes_over_the_commits_the_repository_lists() {
  let (r, shas) = story();
  // Listing the edit makes `blame` look past it to the commit that added
  // the function.
  r.write(
    ".git-blame-ignore-revs",
    &format!("# a sweep\n{}\n", shas[2]),
  );
  let s = stdout(&r.run(&["blame", "src/a.rs", "--rev", &shas[3]]));
  let total = s.lines().find(|l| l.contains(" total ")).expect(&s);
  assert!(total.contains(&shas[1][..7]), "{s}");
  assert!(
    s.lines()
      .next()
      .unwrap()
      .contains("1 listed in .git-blame-ignore-revs"),
    "{s}"
  );
}

#[test]
fn mcp_log_and_blame_answer_the_same() {
  let (r, _) = story();
  let cli = stdout(&r.run(&["log", "sum_from"]));
  let (err, text) = tool_text(&mcp_call(
    &r,
    "log",
    serde_json::json!({"symbol": "sum_from"}),
  ));
  assert!(!err, "{text}");
  assert_eq!(text, cli);
  let cli = stdout(&r.run(&["blame", "src/b.rs"]));
  let (err, text) = tool_text(&mcp_call(
    &r,
    "blame",
    serde_json::json!({"path": "src/b.rs"}),
  ));
  assert!(!err, "{text}");
  assert_eq!(text, cli);
  let (err, text) = tool_text(&mcp_call(
    &r,
    "log",
    serde_json::json!({"symbol": "nothing_here"}),
  ));
  assert!(err && text.contains("no symbol matching"), "{text}");
}

#[test]
fn log_follows_a_move_into_a_file_git_does_not_see_as_renamed() {
  let r = Repo::new();
  let body = "pub fn mover(a: u32, b: u32) -> u32 {\n  let c = a * b;\n  c + a + b\n}\n";
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{body}"));
  let filler: String = (0..30)
    .map(|i| format!("pub fn f{i}() -> u32 {{\n  {i}\n}}\n\n"))
    .collect();
  r.write("src/b.rs", &filler);
  let added = r.commit("one");
  r.write("src/a.rs", "pub fn stays() {}\n");
  r.write("src/b.rs", &format!("{filler}{body}"));
  let moved = r.commit("move mover into b");
  let o = r.run(&["log", "mover"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  let rows: Vec<&str> = s.lines().skip(1).collect();
  assert_eq!(rows.len(), 2, "{s}");
  assert!(
    rows[0].starts_with(&moved[..7]) && rows[0].contains("moved (from src/a.rs)"),
    "{s}"
  );
  assert!(
    rows[1].starts_with(&added[..7]) && rows[1].contains("added  src/a.rs:"),
    "{s}"
  );
}
