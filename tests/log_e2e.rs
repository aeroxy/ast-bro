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

#[test]
fn a_merge_that_resolves_a_conflict_is_part_of_the_history() {
  let r = Repo::new();
  let f =
    |n: u32| format!("pub fn pick(a: u32) -> u32 {{\n  let base = a * 2;\n  base + {n}\n}}\n");
  r.write("src/a.rs", &f(1));
  r.commit("one");
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &f(2));
  r.commit("side edit");
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &f(3));
  r.commit("main edit");
  // The merge conflicts; its resolution is a third body.
  let o = r.git_unchecked(&["merge", "-q", "side"]);
  assert!(!o.status.success(), "the merge was meant to conflict");
  assert!(
    !r.git(&["ls-files", "-u"]).is_empty(),
    "no conflict recorded"
  );
  r.write("src/a.rs", &f(4));
  let merge = r.commit("merge side, keeping neither");
  let parents = r.git(&["rev-list", "--parents", "-n", "1", "HEAD"]);
  assert_eq!(
    parents.split_whitespace().count(),
    3,
    "not a merge: {parents}"
  );
  let s = stdout(&r.run(&["log", "pick"]));
  let first = s.lines().nth(1).unwrap_or_default();
  assert!(
    first.starts_with(&merge[..7]) && first.contains("  body  "),
    "{s}"
  );
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  assert!(
    b.contains(&merge[..7]),
    "the resolution gets the blame:\n{b}"
  );
}

#[test]
fn overloads_are_followed_apart() {
  let r = Repo::new();
  r.write(
    "A.java",
    "class A {\n  int f(int a) {\n    return a + 1;\n  }\n  int f(String s) {\n    return s.length();\n  }\n}\n",
  );
  let one = r.commit("one");
  r.write(
    "A.java",
    "class A {\n  int f(int a) {\n    return a + 1;\n  }\n  int f(String s) {\n    return s.length() + 1;\n  }\n}\n",
  );
  let two = r.commit("two");
  let b = stdout(&r.run(&["blame", "A.java"]));
  let rows: Vec<&str> = b.lines().filter(|l| l.contains(" A.f ")).collect();
  assert_eq!(rows.len(), 2, "{b}");
  assert!(rows[0].contains(&one[..7]), "f(int) was never edited:\n{b}");
  assert!(rows[1].contains(&two[..7]), "f(String) was:\n{b}");
}

#[test]
fn a_zero_limit_lists_nothing() {
  let (r, _) = story();
  let s = stdout(&r.run(&["log", "sum_from", "--limit", "0"]));
  assert_eq!(s.lines().count(), 1, "{s}");
  assert!(s.contains("0 commit(s) (stopped at --limit"), "{s}");
}

#[test]
fn a_method_keeps_its_history_when_its_class_moves() {
  let r = Repo::new();
  let method = "  pub fn speak(&self) -> u32 {\n    let n = 3;\n    n * 2 + 1\n  }\n";
  r.write(
    "src/a.rs",
    &format!("pub struct Dog;\n\nimpl Dog {{\n{method}}}\n\npub struct Cat;\n"),
  );
  let added = r.commit("one");
  // To another parent in the same file.
  r.write(
    "src/a.rs",
    &format!("pub struct Dog;\n\npub struct Cat;\n\nimpl Cat {{\n{method}}}\n"),
  );
  let within = r.commit("cats speak now");
  // Then, with its class, to another file that git does not see as a rename.
  let filler: String = (0..30)
    .map(|i| format!("pub fn f{i}() -> u32 {{\n  {i}\n}}\n\n"))
    .collect();
  r.write("src/a.rs", "pub struct Dog;\n");
  r.write(
    "src/b.rs",
    &format!("{filler}pub struct Cat;\n\nimpl Cat {{\n{method}}}\n"),
  );
  let across = r.commit("cats live in b");
  let s = stdout(&r.run(&["log", "Cat.speak"]));
  let rows: Vec<&str> = s.lines().skip(1).collect();
  assert_eq!(rows.len(), 3, "{s}");
  assert!(
    rows[0].starts_with(&across[..7]) && rows[0].contains("moved"),
    "{s}"
  );
  assert!(
    rows[1].starts_with(&within[..7]) && rows[1].contains("moved (was Dog.speak)"),
    "{s}"
  );
  assert!(
    rows[2].starts_with(&added[..7]) && rows[2].contains("added"),
    "{s}"
  );
}

#[test]
fn a_section_under_a_heading_with_a_dot_has_a_history() {
  // `Release 1.2.Notes` does not split back into its two segments.
  let r = Repo::new();
  r.write("CHANGELOG.md", "# Release 1.2\n\n## Notes\n\nFirst cut.\n");
  let added = r.commit("add notes");
  r.write(
    "CHANGELOG.md",
    "# Release 1.2\n\n## Notes\n\nFirst cut, with fixes.\n",
  );
  let edited = r.commit("edit notes");
  let o = r.run(&["log", "Notes", "CHANGELOG.md"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert_eq!(rows.len(), 2, "{s}");
  assert!(rows[0].starts_with(&edited[..7]), "{s}");
  assert!(
    rows[1].starts_with(&added[..7]) && rows[1].contains("added"),
    "{s}"
  );
}

#[test]
fn blame_credits_a_file_git_followed_through_a_rename_to_the_rename() {
  let r = Repo::new();
  r.write(
    "src/a.rs",
    "pub fn kept(a: u32) -> u32 {\n  let b = a * 2;\n  b + 1\n}\n",
  );
  r.commit("add");
  r.git(&["mv", "src/a.rs", "src/b.rs"]);
  let moved = r.commit("rename the file");
  let s = stdout(&r.run(&["blame", "src/b.rs"]));
  let kept = s.lines().find(|l| l.contains(" kept ")).expect(&s);
  assert!(kept.contains(&moved[..7]) && kept.contains("moved"), "{s}");
}

#[test]
fn a_clean_merge_is_not_credited_with_what_one_side_changed() {
  let r = Repo::new();
  let file = |a: u32, b: u32| {
    format!(
      "pub fn a(x: u32) -> u32 {{\n  let y = x * {a};\n  y + 1\n}}\n\n\
       pub fn s1() {{}}\npub fn s2() {{}}\npub fn s3() {{}}\npub fn s4() {{}}\n\n\
       pub fn b(x: u32) -> u32 {{\n  let y = x * {b};\n  y + 1\n}}\n"
    )
  };
  r.write("src/a.rs", &file(2, 3));
  r.commit("one");
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &file(20, 3));
  let side = r.commit("side edits a");
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &file(2, 30));
  let main = r.commit("main edits b");
  // Edits to two functions merge cleanly; the merge changes neither.
  r.git(&["merge", "-q", "--no-edit", "side"]);
  let merge = r.git(&["rev-parse", "HEAD"]);
  let s = stdout(&r.run(&["log", "a", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(!rows.iter().any(|l| l.starts_with(&merge[..7])), "{s}");
  assert!(rows[0].starts_with(&side[..7]), "{s}");
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let line = |name: &str| {
    b.lines()
      .find(|l| l.contains(&format!(" {name} ")))
      .unwrap_or_default()
      .to_string()
  };
  assert!(line("a").contains(&side[..7]), "{b}");
  assert!(line("b").contains(&main[..7]), "{b}");
}

#[test]
fn an_overload_keeps_its_place_when_its_class_moves() {
  let r = Repo::new();
  // Mostly other code, so git sees B.java as new rather than A.java renamed.
  let methods: String = (0..10)
    .map(|i| format!("  int stay{i}(int x) {{\n    int y = x * {i};\n    return y - {i};\n  }}\n"))
    .collect();
  let other = format!("class Other {{\n{methods}}}\n");
  let other = other.as_str();
  let class = |s_body: &str, with_int: bool| {
    let int = if with_int {
      "  int f(int x) {\n    int y = x * 2;\n    return y + 1;\n  }\n"
    } else {
      ""
    };
    format!("class C {{\n{int}  int f(String s) {{\n    {s_body}\n  }}\n}}\n")
  };
  r.write(
    "A.java",
    &format!("{other}\n{}", class("return s.length();", true)),
  );
  r.commit("add");
  r.write(
    "A.java",
    &format!("{other}\n{}", class("return s.length() + 1;", true)),
  );
  let edited = r.commit("edit f(String)");
  // C moves to a new file; A.java keeps Other, so git sees no rename.
  r.write("A.java", other);
  r.write("B.java", &class("return s.length() + 1;", true));
  let moved = r.commit("move C");
  r.write("B.java", &class("return s.length() + 1;", false));
  r.commit("drop f(int)");
  let s = stdout(&r.run(&["log", "C.f", "B.java"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(rows.iter().any(|l| l.starts_with(&moved[..7])), "{s}");
  // Past the move it is still f(String): the edit belongs to it.
  assert!(
    rows
      .iter()
      .any(|l| l.starts_with(&edited[..7]) && l.contains("body")),
    "{s}"
  );
}

#[test]
fn blame_follows_a_move_the_repository_lists() {
  let r = Repo::new();
  let mover = |n: u32| format!("pub fn mover(a: u32) -> u32 {{\n  let c = a * {n};\n  c + a\n}}\n");
  let filler: String = (0..6)
    .map(|i| format!("pub fn f{i}() -> u32 {{\n  {i}\n}}\n\n"))
    .collect();
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{}", mover(2)));
  r.write("src/b.rs", &filler);
  r.commit("add");
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{}", mover(3)));
  let edited = r.commit("edit mover");
  r.write("src/a.rs", "pub fn stays() {}\n");
  r.write("src/b.rs", &format!("{filler}{}", mover(3)));
  let moved = r.commit("move mover into b");
  r.write(".git-blame-ignore-revs", &format!("{moved}\n"));
  let s = stdout(&r.run(&["blame", "src/b.rs"]));
  let row = s.lines().find(|l| l.contains(" mover ")).expect(&s);
  assert!(row.contains(&edited[..7]), "{s}");
  assert!(
    s.lines()
      .next()
      .unwrap()
      .contains("1 listed in .git-blame-ignore-revs"),
    "{s}"
  );
}

#[test]
fn a_version_git_cannot_read_fails_the_history() {
  let r = Repo::new();
  r.write("src/a.rs", "pub fn f(a: u32) -> u32 {\n  a + 1\n}\n");
  let one = r.commit("one");
  r.write("src/a.rs", "pub fn f(a: u32) -> u32 {\n  a + 2\n}\n");
  r.commit("two");
  let oid = r.git(&["rev-parse", &format!("{one}:src/a.rs")]);
  let loose = r
    .path()
    .join(".git/objects")
    .join(&oid[..2])
    .join(&oid[2..]);
  std::fs::remove_file(loose).unwrap();
  // Read as absent, the first version would make `two` the one that added it.
  let o = r.run(&["log", "f", "src/a.rs"]);
  assert!(!o.status.success(), "{}", stdout(&o));
  assert!(
    stderr(&o).contains("git cannot read src/a.rs"),
    "{}",
    stderr(&o)
  );
}

/// `f` and `g` with numbers that mark each version, spacers between.
fn two_fns(f: u32, g: u32) -> String {
  format!(
    "pub fn f(x: u32) -> u32 {{\n  let y = x * {f};\n  y + 1\n}}\n\n\
     pub fn s1() {{}}\npub fn s2() {{}}\npub fn s3() {{}}\npub fn s4() {{}}\n\n\
     pub fn g(x: u32) -> u32 {{\n  let y = x * {g};\n  y + 1\n}}\n"
  )
}

#[test]
fn a_change_a_merge_did_not_keep_gets_no_credit_kept_from_the_side() {
  let r = Repo::new();
  r.write("src/a.rs", &two_fns(2, 3));
  r.commit_at("one", 1_700_000_000);
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &two_fns(20, 3));
  let side = r.commit_at("side edits f", 1_700_000_100);
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &two_fns(200, 3));
  let main_f = r.commit_at("main edits f", 1_700_000_200);
  r.write("src/a.rs", &two_fns(200, 30));
  r.commit_at("main edits g", 1_700_000_300);
  // `f` conflicts; the merge keeps the side's `f` and main's `g`.
  let o = r.git_at(&["merge", "-q", "side"], 1_700_000_400);
  assert!(!o.status.success(), "the merge was meant to conflict");
  r.write("src/a.rs", &two_fns(20, 30));
  r.commit_at("merge side, keeping its f", 1_700_000_400);
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let f = b.lines().find(|l| l.contains(" f ")).expect(&b);
  assert!(f.contains(&side[..7]), "{b}");
  let s = stdout(&r.run(&["log", "f", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(!rows.iter().any(|l| l.starts_with(&main_f[..7])), "{s}");
  assert!(rows[0].starts_with(&side[..7]), "{s}");
}

#[test]
fn a_change_a_merge_did_not_keep_gets_no_credit_kept_from_main() {
  let r = Repo::new();
  r.write("src/a.rs", &two_fns(2, 3));
  r.commit_at("one", 1_700_000_000);
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &two_fns(20, 3));
  let side_f = r.commit_at("side edits f", 1_700_000_200);
  r.write("src/a.rs", &two_fns(20, 30));
  r.commit_at("side edits g", 1_700_000_300);
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &two_fns(200, 3));
  let main_f = r.commit_at("main edits f", 1_700_000_100);
  // `f` conflicts; the merge keeps main's `f` and the side's `g`.
  let o = r.git_at(&["merge", "-q", "side"], 1_700_000_400);
  assert!(!o.status.success(), "the merge was meant to conflict");
  r.write("src/a.rs", &two_fns(200, 30));
  r.commit_at("merge side, keeping main's f", 1_700_000_400);
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let f = b.lines().find(|l| l.contains(" f ")).expect(&b);
  assert!(f.contains(&main_f[..7]), "{b}");
  let s = stdout(&r.run(&["log", "f", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(!rows.iter().any(|l| l.starts_with(&side_f[..7])), "{s}");
  assert!(rows[0].starts_with(&main_f[..7]), "{s}");
}

#[test]
fn a_declaration_a_side_branch_added_is_credited_to_its_commit() {
  let r = Repo::new();
  let file = |f: u32, with_g: bool| {
    let g = if with_g {
      "\npub fn g(x: u32) -> u32 {\n  let y = x * 7;\n  y - 1\n}\n"
    } else {
      ""
    };
    format!(
      "pub fn f(x: u32) -> u32 {{\n  let y = x * {f};\n  y + 1\n}}\n\n\
       pub fn s1() {{}}\npub fn s2() {{}}\npub fn s3() {{}}\npub fn s4() {{}}\n{g}"
    )
  };
  r.write("src/a.rs", &file(2, false));
  r.commit_at("one", 1_700_000_000);
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &file(2, true));
  let added = r.commit_at("side adds g", 1_700_000_100);
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &file(3, false));
  r.commit_at("main edits f", 1_700_000_200);
  let o = r.git_at(&["merge", "-q", "--no-edit", "side"], 1_700_000_300);
  assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let g = b.lines().find(|l| l.contains(" g ")).expect(&b);
  assert!(g.contains(&added[..7]) && g.contains("(added)"), "{b}");
  let s = stdout(&r.run(&["log", "g", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert_eq!(rows.len(), 1, "{s}");
  assert!(rows[0].starts_with(&added[..7]), "{s}");
}

#[test]
fn a_declaration_copied_into_two_files_did_not_move() {
  let r = Repo::new();
  let mover = "pub fn mover(a: u32, b: u32) -> u32 {\n  let c = a * b;\n  c + a + b\n}\n";
  let filler = |p: &str| {
    (0..6)
      .map(|i| format!("pub fn {p}{i}() -> u32 {{\n  {i}\n}}\n\n"))
      .collect::<String>()
  };
  r.write("src/old.rs", &format!("pub fn stays() {{}}\n\n{mover}"));
  r.write("src/a.rs", &filler("a"));
  r.write("src/b.rs", &filler("b"));
  r.commit("one");
  // Two copies: no one of them is where the removed function went.
  r.write("src/old.rs", "pub fn stays() {}\n");
  r.write("src/a.rs", &format!("{}{mover}", filler("a")));
  r.write("src/b.rs", &format!("{}{mover}", filler("b")));
  let copied = r.commit("copy mover into a and b");
  let s = stdout(&r.run(&["log", "mover", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert_eq!(rows.len(), 1, "{s}");
  assert!(
    rows[0].starts_with(&copied[..7]) && rows[0].contains("added"),
    "{s}"
  );
}

#[test]
fn a_merge_that_kept_one_parents_file_cuts_off_the_other_sides_edits() {
  let r = Repo::new();
  let f = |n: u32| format!("pub fn f() -> u32 {{\n  {n}\n}}\n");
  r.write("src/a.rs", &f(1));
  r.commit_at("one", 1_700_000_000);
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &f(3));
  let side = r.commit_at("side sets 3", 1_700_000_200);
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &f(2));
  let main = r.commit_at("main sets 2", 1_700_000_100);
  // The merge keeps main's file whole, so git lists it with no file row.
  let o = r.git_at(&["merge", "-q", "side"], 1_700_000_300);
  assert!(!o.status.success(), "the merge was meant to conflict");
  r.write("src/a.rs", &f(2));
  r.commit_at("merge keeping main", 1_700_000_300);
  let s = stdout(&r.run(&["log", "f", "src/a.rs"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(!rows.iter().any(|l| l.starts_with(&side[..7])), "{s}");
  assert!(rows[0].starts_with(&main[..7]), "{s}");
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let row = b.lines().find(|l| l.contains(" f ")).expect(&b);
  assert!(row.contains(&main[..7]), "{b}");
}

#[test]
fn a_merge_is_read_before_the_commits_it_did_not_keep_whatever_their_dates() {
  let r = Repo::new();
  r.write("src/a.rs", &two_fns(1, 1));
  r.commit_at("one", 1_700_000_000);
  r.git(&["checkout", "-q", "-b", "side"]);
  r.write("src/a.rs", &two_fns(3, 1));
  // Dated after the merge that drops its change.
  r.commit_at("side sets f", 1_700_000_500);
  r.git(&["checkout", "-q", "main"]);
  r.write("src/a.rs", &two_fns(2, 1));
  let kept = r.commit_at("main sets f", 1_700_000_100);
  let o = r.git_at(&["merge", "-q", "side"], 1_700_000_200);
  assert!(!o.status.success(), "the merge was meant to conflict");
  r.write("src/a.rs", &two_fns(2, 1));
  r.commit_at("merge keeping main's f", 1_700_000_200);
  r.git(&["checkout", "-q", "side"]);
  r.write("src/a.rs", &two_fns(3, 5));
  r.commit_at("side sets g", 1_700_000_600);
  r.git(&["checkout", "-q", "main"]);
  let o = r.git_at(&["merge", "-q", "--no-edit", "side"], 1_700_000_700);
  assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
  let b = stdout(&r.run(&["blame", "src/a.rs"]));
  let row = b.lines().find(|l| l.contains(" f ")).expect(&b);
  assert!(row.contains(&kept[..7]), "{b}");
}

#[test]
fn an_overload_added_beside_a_moved_one_is_an_addition() {
  let r = Repo::new();
  let methods: String = (0..10)
    .map(|i| format!("  int stay{i}(int x) {{\n    int y = x * {i};\n    return y - {i};\n  }}\n"))
    .collect();
  let other = format!("class Other {{\n{methods}}}\n");
  let int_f = "  int f(int x) {\n    int y = x * 2;\n    return y + 1;\n  }\n";
  let string_f = "  int f(String s) {\n    return s.length() * 3;\n  }\n";
  let keep = "  int keep() {\n    return 1;\n  }\n";
  r.write("A.java", &format!("{other}\nclass Old {{\n{int_f}}}\n"));
  r.write("B.java", &format!("class C {{\n{keep}}}\n"));
  r.commit("one");
  // f(int) moves from Old into C, and f(String) is new beside it.
  r.write("A.java", &format!("{other}\nclass Old {{\n}}\n"));
  r.write(
    "B.java",
    &format!("class C {{\n{keep}{int_f}{string_f}}}\n"),
  );
  let two = r.commit("move f(int) into C, add f(String)");
  r.write("B.java", &format!("class C {{\n{keep}{string_f}}}\n"));
  r.commit("drop f(int)");
  let s = stdout(&r.run(&["log", "C.f", "B.java"]));
  let rows: Vec<&str> = s.lines().filter(|l| !l.starts_with('#')).collect();
  assert!(!rows.iter().any(|l| l.contains("moved")), "{s}");
  let last = rows.last().expect(&s);
  assert!(last.starts_with(&two[..7]) && last.contains("added"), "{s}");
}

#[test]
fn blame_behind_a_listed_move_reads_no_further_than_its_credit() {
  let r = Repo::new();
  let mover = |n: u32| format!("pub fn mover(a: u32) -> u32 {{\n  let c = a * {n};\n  c + a\n}}\n");
  let filler: String = (0..6)
    .map(|i| format!("pub fn f{i}() -> u32 {{\n  {i}\n}}\n\n"))
    .collect();
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{}", mover(2)));
  r.write("src/b.rs", &filler);
  let first = r.commit("add");
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{}", mover(3)));
  r.commit("edit mover");
  r.write("src/a.rs", &format!("pub fn stays() {{}}\n\n{}", mover(4)));
  let credited = r.commit("edit mover again");
  r.write("src/a.rs", "pub fn stays() {}\n");
  r.write("src/b.rs", &format!("{filler}{}", mover(4)));
  let moved = r.commit("move mover into b");
  r.write(".git-blame-ignore-revs", &format!("{moved}\n"));
  // The first version is gone from the object store; nothing past the
  // credit needs it.
  let oid = r.git(&["rev-parse", &format!("{first}:src/a.rs")]);
  let loose = r
    .path()
    .join(".git/objects")
    .join(&oid[..2])
    .join(&oid[2..]);
  std::fs::remove_file(loose).unwrap();
  let o = r.run(&["blame", "src/b.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  let row = s.lines().find(|l| l.contains(" mover ")).expect(&s);
  assert!(row.contains(&credited[..7]), "{s}");
}

#[test]
fn log_without_a_path_searches_the_whole_repository() {
  // A root a glob reading would take apart is still the root.
  let r = Repo::named("proj[1]");
  r.write("src/a/lib.rs", "pub fn far(a: u32) -> u32 {\n  a + 1\n}\n");
  r.write("src/b/lib.rs", "pub fn near() {}\n");
  let added = r.commit("one");
  // Run from a sibling directory: the declaration is not under it.
  let o = r.run_in(&r.path().join("src/b"), &["log", "far"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.lines()
      .nth(1)
      .unwrap_or_default()
      .starts_with(&added[..7]),
    "{s}"
  );
}

fn php_symbol_history() -> (Repo, String) {
  let repo = Repo::new();
  repo.write(
    "account.php",
    include_str!("fixtures/php_adapter/sample.php"),
  );
  let sha = repo.commit("add PHP account");
  (repo, sha)
}

fn assert_php_log(repo: &Repo, query: &str, qualified: &str, sha: &str) {
  let log = repo.run(&["log", query, "account.php", "--json"]);
  assert_eq!(log.status.code(), Some(0), "{query}: {}", stderr(&log));
  let document: serde_json::Value = serde_json::from_str(&stdout(&log)).unwrap();
  assert_eq!(document["symbol"], qualified, "{document}");
  assert_eq!(document["events"][0]["what"], "added", "{document}");
  assert_eq!(document["events"][0]["commit"], sha, "{document}");
}

#[test]
fn a_php_class_in_a_multi_segment_namespace_has_history() {
  let (repo, sha) = php_symbol_history();
  assert_php_log(&repo, "Account", "App.Billing.Account", &sha);
}

#[test]
fn a_php_method_in_a_multi_segment_namespace_has_history() {
  let (repo, sha) = php_symbol_history();
  assert_php_log(&repo, "Account.bump", "App.Billing.Account.bump", &sha);
}

fn assert_php_show_round_trip(query: &str, expected: &str) {
  let (repo, sha) = php_symbol_history();
  let shown = repo.run(&["show", "account.php", query, "--json"]);
  assert_eq!(shown.status.code(), Some(0), "{}", stderr(&shown));
  let show: serde_json::Value = serde_json::from_str(&stdout(&shown)).unwrap();
  let matched = &show["files"][0]["matches"][0];
  let qualified = matched["qualified_name"].as_str().unwrap();
  assert_eq!(qualified, expected);

  let blamed = repo.run(&["blame", "account.php", "--json"]);
  assert_eq!(blamed.status.code(), Some(0), "{}", stderr(&blamed));
  let blame: serde_json::Value = serde_json::from_str(&stdout(&blamed)).unwrap();
  let declaration = blame["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .find(|row| row["kind"] == matched["kind"] && row["lines"][0] == matched["start_line"])
    .unwrap();
  assert_eq!(declaration["qualified_name"], qualified, "{blame}");
  assert_php_log(&repo, qualified, expected, &sha);
}

#[test]
fn a_php_class_name_from_show_round_trips_to_log_and_blame() {
  assert_php_show_round_trip("Account", "App.Billing.Account");
}

#[test]
fn a_php_method_name_from_show_round_trips_to_log_and_blame() {
  assert_php_show_round_trip("Account.bump", "App.Billing.Account.bump");
}

#[test]
fn a_php_method_in_a_braced_namespace_has_history() {
  let repo = Repo::new();
  repo.write(
    "account.php",
    r"<?php namespace App\Billing { class Account { function bump() {} } }",
  );
  let sha = repo.commit("add PHP account");
  assert_php_log(&repo, "Account.bump", "App.Billing.Account.bump", &sha);
}

#[test]
fn a_php_global_name_selects_a_symbol_at_a_revision() {
  let (repo, _) = php_symbol_history();
  let shown = repo.run(&[
    "show",
    "--rev",
    "HEAD",
    "account.php",
    r"\App\Billing\Account",
    "--json",
  ]);
  assert_eq!(shown.status.code(), Some(0), "{}", stderr(&shown));
  let show: serde_json::Value = serde_json::from_str(&stdout(&shown)).unwrap();
  assert_eq!(
    show["files"][0]["matches"][0]["qualified_name"], "App.Billing.Account",
    "{show}"
  );
}
