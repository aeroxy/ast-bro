//! `diff`: the declarations a change touched, and which part of each.

mod common;

use common::{mcp_call, stderr, stdout, tool_text, Repo};

/// The one row naming `name` in `diff`'s text output.
fn row<'a>(out: &'a str, name: &str) -> &'a str {
  out
    .lines()
    .map(str::trim_start)
    .find(|l| {
      l.chars().next().is_some_and(|c| "+-~>".contains(c))
        && l.split_whitespace().nth(2) == Some(name)
    })
    .unwrap_or_else(|| panic!("no row for {name}:\n{out}"))
}

fn base() -> Repo {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "use std::fmt;\n\n\
     pub const VERSION: &str = \"1.0\";\n\n\
     pub struct Config {\n  pub name: String,\n}\n\n\
     pub fn parse(input: &str) -> Config {\n  Config { name: input.to_string() }\n}\n\n\
     pub fn helper(a: u32) -> u32 {\n  let b = a * 2;\n  b + 1\n}\n\n\
     fn tidy(x: u32) -> u32 {\n  x + 1\n}\n\n\
     fn doomed() {}\n\n\
     #[cfg(test)]\nmod tests {\n  #[test]\n  fn parses() {}\n}\n",
  );
  r.write(
    "src/other.rs",
    "pub fn wanderer(a: u32, b: u32) -> u32 {\n  let c = a + b;\n  c * c\n}\n",
  );
  r.write("README.md", "# Title\n\n## Usage\n\nRun it.\n");
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"1.0.0\"\n",
  );
  r.commit("one");
  r
}

/// A second commit that touches every kind of row once.
fn change(r: &Repo) {
  r.write(
    "src/lib.rs",
    "use std::fmt;\nuse std::io;\n\n\
     pub const VERSION: &str = \"1.1\";\n\n\
     pub struct Config {\n  pub name: String,\n  pub verbose: bool,\n}\n\n\
     pub fn parse(input: &str, verbose: bool) -> Config {\n  Config { name: input.to_string(), verbose }\n}\n\n\
     pub fn renamed_helper(a: u32) -> u32 {\n  let b = a * 2;\n  b + 1\n}\n\n\
     fn tidy(x: u32) -> u32 {\n        x   +   1\n}\n\n\
     pub fn wanderer(a: u32, b: u32) -> u32 {\n  let c = a + b;\n  c * c\n}\n\n\
     #[cfg(test)]\nmod tests {\n  #[test]\n  fn parses() {}\n  #[test]\n  fn parses_verbose() {}\n}\n",
  );
  r.write("src/other.rs", "");
  r.write("README.md", "# Title\n\n## Usage\n\nRun it twice.\n");
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"1.1.0\"\n",
  );
}

#[test]
fn a_range_names_each_declaration_and_what_changed_about_it() {
  let r = base();
  change(&r);
  r.commit("two");
  let o = r.run(&["diff", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.starts_with("# diff HEAD~1..HEAD ("), "{s}");

  let parse = row(&s, "parse");
  assert!(
    parse.starts_with("~ function parse") && parse.contains("sig"),
    "{parse}"
  );
  assert!(
    s.contains("      - pub fn parse(input: &str) -> Config")
      && s.contains("      + pub fn parse(input: &str, verbose: bool) -> Config"),
    "both signatures in full:\n{s}"
  );
  assert!(
    row(&s, "VERSION").ends_with("value"),
    "a bump is a value:\n{s}"
  );
  assert!(row(&s, "Config.verbose").starts_with("+ field"), "{s}");
  assert!(
    !s.contains("~ struct Config"),
    "a new member is the member's row, not the type's:\n{s}"
  );
  // Formatting alone is counted, not listed, so a reformat sweep cannot
  // crowd out real changes; JSON keeps the row.
  assert!(!s.contains("function tidy"), "{s}");
  assert!(
    s.contains("  · 1 more reformatted only (whitespace or comments)\n"),
    "{s}"
  );
  assert!(row(&s, "doomed").starts_with("- function doomed"), "{s}");

  let renamed = row(&s, "renamed_helper");
  assert!(
    renamed.starts_with('>') && renamed.contains("(was helper"),
    "{renamed}"
  );
  let moved = row(&s, "wanderer");
  assert!(
    moved.starts_with('>') && moved.contains("from src/other.rs"),
    "{moved}"
  );

  // Inline tests are tests; prose is docs; a manifest is another file.
  let tests_at = s.find("## tests").expect("a tests section");
  assert!(s[tests_at..].contains("tests.parses_verbose"), "{s}");
  let docs_at = s.find("## docs").expect("a docs section");
  assert!(s[docs_at..].contains("~ heading Title.Usage"), "{s}");
  assert!(s.contains("## other files: 1\nCargo.toml  +1 -1"), "{s}");
  // An import is a change outside every declaration; it is not dropped.
  assert!(s.contains("· outside any declaration: L2"), "{s}");
}

#[test]
fn json_carries_the_rows_and_the_section_totals() {
  let r = base();
  change(&r);
  r.commit("two");
  let o = r.run(&["diff", "HEAD^!", "--json"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(v["schema"], "ast-bro.diff.v1");
  assert!(v["base"]["commit"].is_string() && v["head"]["commit"].is_string());
  let lib = v["files"]
    .as_array()
    .unwrap()
    .iter()
    .find(|f| f["path"] == "src/lib.rs")
    .unwrap();
  let parse = lib["changes"]
    .as_array()
    .unwrap()
    .iter()
    .find(|c| c["name"] == "parse")
    .unwrap();
  assert_eq!(parse["parts"], serde_json::json!(["sig", "body"]));
  let tidy = lib["changes"]
    .as_array()
    .unwrap()
    .iter()
    .find(|c| c["name"] == "tidy")
    .unwrap();
  assert_eq!(tidy["parts"], serde_json::json!(["format"]));
  assert_eq!(v["summary"]["formatting_only"], 1);
  assert_eq!(
    parse["signature"]["after"],
    "pub fn parse(input: &str, verbose: bool) -> Config"
  );
  assert_eq!(v["sections"]["code"]["truncated"], false);
}

#[test]
fn no_range_reads_the_working_tree_untracked_files_included() {
  let r = base();
  r.write("src/fresh.rs", "pub fn fresh() {}\n");
  r.write(
    "src/lib.rs",
    &std::fs::read_to_string(r.path().join("src/lib.rs"))
      .unwrap()
      .replace("fn doomed() {}\n", ""),
  );
  let s = stdout(&r.run(&["diff"]));
  assert!(s.contains("→ the working tree"), "{s}");
  assert!(row(&s, "fresh").starts_with("+ function"), "{s}");
  assert!(s.contains("src/fresh.rs  +1 -0 (new file)"), "{s}");
  assert!(row(&s, "doomed").starts_with('-'), "{s}");

  // Staged: only what is in the index.
  r.git(&["add", "src/fresh.rs"]);
  let s = stdout(&r.run(&["diff", "--staged"]));
  assert!(s.contains("→ the index"), "{s}");
  assert!(s.contains("fresh"), "{s}");
  assert!(
    !s.contains("doomed"),
    "an unstaged edit is not staged:\n{s}"
  );
}

#[test]
fn one_ref_means_what_the_branch_changed_since_it_left() {
  let r = base();
  r.git(&["checkout", "-q", "-b", "topic"]);
  change(&r);
  r.commit("topic work");
  r.git(&["checkout", "-q", "main"]);
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"9.9.9\"\n",
  );
  r.commit("main moves on");
  r.git(&["checkout", "-q", "topic"]);
  let base = r.git(&["merge-base", "main", "topic"]);
  let head = r.git(&["rev-parse", "topic"]);
  let s = stdout(&r.run(&["diff", "main"]));
  assert!(
    s.starts_with(&format!("# diff main ({}..{})", &base[..7], &head[..7])),
    "from the merge base to HEAD:\n{s}"
  );
  assert!(s.contains("parse"), "{s}");
  // `main...HEAD` starts at the merge base, so main's own commit is not in it.
  assert!(
    !s.contains("9.9.9") && s.contains("## other files: 1"),
    "{s}"
  );
}

#[test]
fn paths_narrow_the_comparison_and_a_path_that_is_nowhere_is_rejected() {
  let r = base();
  change(&r);
  r.commit("two");
  let s = stdout(&r.run(&["diff", "HEAD~1..HEAD", "src/other.rs"]));
  assert!(s.contains("\nsrc/other.rs  +0 -4\n"), "{s}");
  assert!(!s.contains("README") && !s.contains("src/lib.rs"), "{s}");
  let s = stdout(&r.run(&["diff", "HEAD~1..HEAD", "--", "README.md"]));
  assert!(s.contains("Usage") && !s.contains("parse"), "{s}");

  let o = r.run(&["diff", "HEAD~1..HEAD", "nowhere.rs", "--json"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(stdout(&o).is_empty());
  assert!(
    stderr(&o).contains("\"kind\":\"path_not_found\""),
    "{}",
    stderr(&o)
  );
}

#[test]
fn a_bad_range_is_a_bad_argument_and_no_change_is_an_honest_empty_answer() {
  let r = base();
  let o = r.run(&["diff", "nope..HEAD"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(
    stderr(&o).contains("unknown revision: nope"),
    "{}",
    stderr(&o)
  );
  let o = r.run(&["diff", "neither-a-rev-nor-a-path"]);
  assert_eq!(o.status.code(), Some(2));
  assert!(
    stderr(&o).contains("neither a revision nor a path"),
    "{}",
    stderr(&o)
  );

  let o = r.run(&["diff"]);
  assert!(o.status.success());
  assert!(stdout(&o).ends_with(": no changes\n"), "{}", stdout(&o));
}

#[test]
fn paths_read_from_a_subdirectory_are_spelled_from_there() {
  let r = base();
  change(&r);
  r.commit("two");
  let o = r.run_in(&r.path().join("src"), &["diff", "HEAD~1..HEAD"]);
  let s = stdout(&o);
  assert!(s.contains("\nlib.rs  +"), "{s}");
  assert!(s.contains("\n../Cargo.toml  +1 -1"), "{s}");

  // `..` as a path component is a path, not range syntax.
  r.write(
    "Cargo.toml",
    "[package]\nname = \"x\"\nversion = \"1.2.0\"\n",
  );
  let o = r.run_in(&r.path().join("src"), &["diff", "../Cargo.toml"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    stdout(&o).contains("\n../Cargo.toml  +1 -1"),
    "{}",
    stdout(&o)
  );
}

#[test]
fn mcp_diff_answers_the_same() {
  let r = base();
  change(&r);
  r.commit("two");
  let cli = stdout(&r.run(&["diff", "HEAD~1..HEAD"]));
  let (err, text) = tool_text(&mcp_call(
    &r,
    "diff",
    serde_json::json!({"range": "HEAD~1..HEAD"}),
  ));
  assert!(!err, "{text}");
  assert_eq!(text, cli);
  let (err, text) = tool_text(&mcp_call(
    &r,
    "diff",
    serde_json::json!({"range": "nope..HEAD"}),
  ));
  assert!(err && text.contains("unknown revision"), "{text}");
}

#[test]
fn a_deleted_file_the_top_level_and_a_staged_only_file_are_paths() {
  let r = base();
  // Gone from the working tree, still in HEAD.
  std::fs::remove_file(r.path().join("src/other.rs")).unwrap();
  let o = r.run(&["diff", "src/other.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    row(&stdout(&o), "wanderer").starts_with('-'),
    "{}",
    stdout(&o)
  );
  // The top level is every file, not an empty pathspec.
  let o = r.run(&["diff", "."]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(stdout(&o).contains("src/other.rs"), "{}", stdout(&o));
  // In the index only.
  r.write("src/staged.rs", "pub fn staged() {}\n");
  r.git(&["add", "src/staged.rs"]);
  std::fs::remove_file(r.path().join("src/staged.rs")).unwrap();
  let o = r.run(&["diff", "--staged", "--", "src/staged.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    row(&stdout(&o), "staged").starts_with('+'),
    "{}",
    stdout(&o)
  );
}

#[cfg(unix)]
#[test]
fn a_symlink_is_never_followed() {
  let r = base();
  let outside = tempfile::tempdir().unwrap();
  std::fs::write(outside.path().join("secret.rs"), "pub fn secret() {}\n").unwrap();
  std::os::unix::fs::symlink(
    outside.path().join("secret.rs"),
    r.path().join("src/link.rs"),
  )
  .unwrap();
  let s = stdout(&r.run(&["diff"]));
  assert!(
    !s.contains("secret"),
    "a symlink's target is not read:\n{s}"
  );
  assert!(s.contains("src/link.rs"), "{s}");
  assert!(s.contains("(symlink, not read)"), "{s}");

  // A file that becomes a symlink loses its declarations; the link's
  // target is still not read.
  std::fs::remove_file(r.path().join("src/other.rs")).unwrap();
  std::os::unix::fs::symlink(
    outside.path().join("secret.rs"),
    r.path().join("src/other.rs"),
  )
  .unwrap();
  r.git(&["add", "-A"]);
  let s = stdout(&r.run(&["diff", "--staged"]));
  assert!(row(&s, "wanderer").starts_with('-'), "{s}");
  assert!(s.contains("(now a symlink)"), "{s}");
  assert!(!s.contains("secret"), "{s}");
}

#[test]
fn a_moved_declaration_that_was_also_reformatted_stays_listed() {
  let r = base();
  r.write("src/other.rs", "");
  r.write(
    "src/third.rs",
    "pub fn wanderer(a: u32, b: u32) -> u32 {\n      let c = a + b;\n      c * c\n}\n",
  );
  r.commit("move and reindent");
  let s = stdout(&r.run(&["diff", "HEAD^!"]));
  let moved = row(&s, "wanderer");
  assert!(
    moved.starts_with('>') && moved.contains("from src/other.rs"),
    "{s}"
  );
  assert!(!s.contains("reformatted only"), "{s}");
}

#[test]
fn a_blob_git_cannot_read_fails_the_diff() {
  let r = base();
  change(&r);
  r.commit("two");
  let oid = r.git(&["rev-parse", "HEAD:src/lib.rs"]);
  let loose = r
    .path()
    .join(".git/objects")
    .join(&oid[..2])
    .join(&oid[2..]);
  std::fs::remove_file(loose).unwrap();
  // Never a success that reads the file as removed: git's own listing
  // fails on it first, or the read after it does.
  let o = r.run(&["diff", "HEAD~1..HEAD"]);
  assert!(!o.status.success(), "{}", stdout(&o));
  assert!(stdout(&o).is_empty(), "{}", stdout(&o));
  assert!(stderr(&o).contains(&oid), "{}", stderr(&o));
}

#[test]
fn a_file_named_like_a_range_is_a_path() {
  let r = base();
  r.write("src/config..old.rs", "pub fn legacy() -> u32 {\n  1\n}\n");
  r.commit("two");
  r.write("src/config..old.rs", "pub fn legacy() -> u32 {\n  2\n}\n");
  let o = r.run(&["diff", "src/config..old.rs"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    row(&stdout(&o), "legacy").starts_with('~'),
    "{}",
    stdout(&o)
  );
  // A range that names no file is still a range.
  let o = r.run(&["diff", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(stdout(&o).contains("src/config..old.rs"), "{}", stdout(&o));
}

#[test]
fn a_side_whose_parse_gave_up_is_left_out_not_read_as_removed() {
  // These 16 bytes loop the TSX grammar's error recovery (#160). A head
  // whose parse gave up read as a file with no declarations, so every
  // declaration of the base read as removed.
  let r = Repo::new();
  r.write("ui.tsx", "export function kept(): number { return 1; }\n");
  r.commit("one");
  r.write(
    "ui.tsx",
    "export function kept(): number { return 1; }\n<a {{b:>c:d(e f)\n",
  );
  let o = r.run(&["diff"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    !stdout(&o).contains("kept"),
    "read as removed:\n{}",
    stdout(&o)
  );
  assert!(stdout(&o).contains("ui.tsx"), "not listed:\n{}", stdout(&o));
  assert!(stderr(&o).contains("given up"), "{}", stderr(&o));
}

/// Only the doc comment was named where a getter changed with it, so `review` took the
/// change for one of documentation (#365).
#[test]
fn a_getter_that_changes_with_its_doc_comment_is_named() {
  let r = Repo::new();
  let source = |doc: &str, n: u32| {
    format!(
      "class Order\n{{\n    /// <summary>{doc}</summary>\n    public int Total {{ get {{ return {n}; }} }}\n    \
       /// <summary>{doc}</summary>\n    public int this[int i] {{ get {{ return {n}; }} }}\n}}\n"
    )
  };
  let parts = |doc: &str, n: u32| {
    r.write("Order.cs", &source(doc, n));
    let diff = stdout(&r.run(&["diff"]));
    ["Order.Total", "Order.this"].map(|name| {
      let parts = row(&diff, name).split_whitespace().last();
      parts.unwrap_or_default().to_string()
    })
  };
  r.write("Order.cs", &source("One.", 1));
  r.commit("one");
  assert_eq!(parts("Two.", 2), ["docs,value", "docs,value"]);
  assert_eq!(parts("Two.", 1), ["docs", "docs"]);
  assert_eq!(parts("One.", 2), ["value", "value"]);
}

/// A docstring is a string and not a comment, and so is Elixir's `@doc`. A change to
/// its text read as one of the code (#367).
#[test]
fn a_docstring_is_no_part_of_the_code() {
  let r = Repo::new();
  let parts = |doc: &str, n: u32| {
    let python = format!(
      "def total():\n    \"\"\"{doc}\n    \"\"\"\n    return {n}\n\n\nclass Cart:\n    @property\n    \
       def size(self):\n        \"\"\"{doc}\n        \"\"\"\n        return {n}\n"
    );
    r.write("cart.py", &python);
    let elixir =
      format!("defmodule Shop do\n  @doc \"\"\"\n  {doc}\n  \"\"\"\n  def count, do: {n}\nend\n");
    r.write("shop.ex", &elixir);
    let diff = stdout(&r.run(&["diff"]));
    ["total", "Cart.size", "Shop.count"].map(|name| {
      let changed = diff
        .lines()
        .any(|l| l.split_whitespace().nth(2) == Some(name));
      let parts = changed.then(|| row(&diff, name).split_whitespace().last());
      parts.flatten().unwrap_or_default().to_string()
    })
  };
  parts("One.", 1);
  r.commit("one");
  assert_eq!(parts("One.\n\n    More.", 1), ["docs", "docs", "docs"]);
  // An ideographic space indents the second line.
  assert_eq!(
    parts("Two.\n\n    \u{3000}More.", 1),
    ["docs", "docs", "docs"]
  );
  assert_eq!(parts("One.", 2), ["body", "value", "body"]);
  assert_eq!(
    parts("One.\n\n    More.", 2),
    ["docs,body", "docs,value", "docs,body"]
  );
}
