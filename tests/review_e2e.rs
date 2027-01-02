//! `review`: what a change touches beyond the lines it edits.

mod common;

use common::{mcp_call, stderr, stdout, tool_text, Repo};

/// A repository whose second commit changes a signature and adds a field,
/// updating one caller and one construction of each and leaving the others.
fn half_updated() -> Repo {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub struct Config {\n  pub name: String,\n}\n\n\
     pub fn build(name: &str) -> Config {\n  Config { name: name.to_string() }\n}\n\n\
     pub fn load(path: &str) -> String {\n  path.to_string()\n}\n\n\
     pub fn obsolete() -> u32 {\n  1\n}\n",
  );
  r.write(
    "src/app.rs",
    "use crate::{build, load, obsolete, Config};\n\n\
     pub fn updated_caller() -> String {\n  load(\"a\")\n}\n\n\
     pub fn stale_caller() -> String {\n  load(\"b\")\n}\n\n\
     pub fn stale_builder() -> Config {\n  Config { name: String::new() }\n}\n\n\
     pub fn uses_obsolete() -> u32 {\n  obsolete()\n}\n",
  );
  r.write(
    "tests/lib_test.rs",
    "#[test]\nfn loads() {\n  let _ = ast::app::updated_caller();\n}\n",
  );
  r.commit("one");
  r.write(
    "src/lib.rs",
    "pub struct Config {\n  pub name: String,\n  pub strict: bool,\n}\n\n\
     pub fn build(name: &str) -> Config {\n  Config { name: name.to_string(), strict: false }\n}\n\n\
     pub fn load(path: &str, strict: bool) -> String {\n  if strict { path.trim().to_string() } else { path.to_string() }\n}\n",
  );
  r.write(
    "src/app.rs",
    "use crate::{build, load, obsolete, Config};\n\n\
     pub fn updated_caller() -> String {\n  load(\"a\", true)\n}\n\n\
     pub fn stale_caller() -> String {\n  load(\"b\")\n}\n\n\
     pub fn stale_builder() -> Config {\n  Config { name: String::new() }\n}\n\n\
     pub fn uses_obsolete() -> u32 {\n  obsolete()\n}\n",
  );
  r.commit("two");
  r
}

#[test]
fn the_brief_names_the_call_sites_and_constructions_a_change_left_behind() {
  let r = half_updated();
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.starts_with("# review HEAD~1..HEAD ("), "{s}");

  // The signature change, both versions, and its two callers: one updated,
  // one not.
  let api = s
    .split("## signature and visibility changes: 1\n")
    .nth(1)
    .expect(&s);
  assert!(
    api.starts_with("~ function load  src/lib.rs:10  sig,body\n"),
    "{api}"
  );
  assert!(
    api.contains("    - pub fn load(path: &str) -> String\n"),
    "{api}"
  );
  assert!(
    api.contains("callers at the head: 2 (1 in declarations this change did not touch)"),
    "{api}"
  );
  assert!(
    api.contains("src/app.rs:8  stale_caller  (unchanged)"),
    "{api}"
  );
  assert!(api.contains("src/app.rs:4  updated_caller\n"), "{api}");

  // The new field, and the construction nobody updated.
  let members = s
    .split("## types whose members changed: 1\n")
    .nth(1)
    .expect(&s);
  assert!(
    members.starts_with("~ struct Config  src/lib.rs:1  +strict\n"),
    "{members}"
  );
  assert!(
    members.contains("constructions at the head: 2 (1 in declarations this change did not touch)"),
    "{members}"
  );
  assert!(
    members.contains("src/app.rs:12  stale_builder  (unchanged)"),
    "{members}"
  );

  // A removed function something still calls.
  let gone = s
    .split("## still called by a name that is gone: 1\n")
    .nth(1)
    .expect(&s);
  assert!(
    gone.starts_with("- function obsolete  (was src/lib.rs:13)"),
    "{gone}"
  );
  assert!(gone.contains("src/app.rs:16  uses_obsolete"), "{gone}");
}

#[test]
fn json_keeps_every_count() {
  let r = half_updated();
  let o = r.run(&["review", "HEAD^!", "--json"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(v["schema"], "ast-bro.review.v1");
  let load = &v["api"]["items"][0];
  assert_eq!(load["name"], "load");
  assert_eq!(load["sites"]["total"], 2);
  assert_eq!(load["sites"]["unchanged"], 1);
  assert_eq!(
    v["members"]["items"][0]["added"],
    serde_json::json!(["strict"])
  );
  assert_eq!(v["still_named"]["total"], 1);
  assert!(v["tests"]["depth"].is_number());
}

#[test]
fn a_change_with_nothing_to_flag_leaves_its_sections_out() {
  let r = Repo::new();
  r.write("src/lib.rs", "pub fn f() -> u32 {\n  1\n}\n");
  r.commit("one");
  r.write("src/lib.rs", "pub fn f() -> u32 {\n  2\n}\n");
  let o = r.run(&["review"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.contains("→ the working tree"), "{s}");
  assert!(s.contains("call graph of the working tree"), "{s}");
  for absent in ["## signature", "## removed", "## types", "## calls"] {
    assert!(!s.contains(absent), "an empty section is left out:\n{s}");
  }
  assert!(s.contains("no static test path within depth 2: 1"), "{s}");
}

#[test]
fn a_visibility_change_alone_is_listed_with_its_callers() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "fn helper() -> u32 {\n  1\n}\n\npub fn api() -> u32 {\n  helper()\n}\n",
  );
  r.commit("one");
  r.write(
    "src/lib.rs",
    "pub fn helper() -> u32 {\n  1\n}\n\npub fn api() -> u32 {\n  helper()\n}\n",
  );
  r.commit("two");
  let s = stdout(&r.run(&["review", "HEAD^!"]));
  assert!(s.contains("~ function helper  src/lib.rs:1  vis\n"), "{s}");
  assert!(
    s.contains("callers at the head: 1 (1 in declarations this change did not touch)"),
    "{s}"
  );
}

#[test]
fn a_field_that_changes_type_is_a_member_change() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub struct P {\n  pub x: u32,\n}\n\npub fn make() -> P {\n  P { x: 1 }\n}\n",
  );
  r.commit("one");
  r.write(
    "src/lib.rs",
    "pub struct P {\n  pub x: u64,\n}\n\npub fn make() -> P {\n  P { x: 1 }\n}\n",
  );
  r.commit("two");
  let s = stdout(&r.run(&["review", "HEAD^!"]));
  assert!(s.contains("~ struct P  src/lib.rs:1  ~x\n"), "{s}");
  assert!(s.contains("src/lib.rs:6  make  (unchanged)"), "{s}");
}

#[test]
fn mcp_review_answers_the_same() {
  let r = half_updated();
  let cli = stdout(&r.run(&["review", "HEAD~1..HEAD"]));
  let (err, text) = tool_text(&mcp_call(
    &r,
    "review",
    serde_json::json!({"range": "HEAD~1..HEAD"}),
  ));
  assert!(!err, "{text}");
  assert_eq!(text, cli);
}

#[test]
fn a_rename_lists_the_call_sites_that_still_use_the_old_name() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub struct Opts {\n  pub depth: u32,\n}\n\n\
     impl Opts {\n  pub fn level(&self) -> u32 {\n    let x = 2;\n    x * 3 + 1\n  }\n}\n\n\
     pub fn load(path: &str) -> String {\n  let p = path.trim();\n  p.to_string()\n}\n\n\
     pub fn caller() -> String {\n  load(\"a\")\n}\n\n\
     pub fn build() -> Opts {\n  Opts { depth: 1 }\n}\n",
  );
  r.commit("one");
  r.write(
    "src/lib.rs",
    "pub struct Opts {\n  pub max_depth: u32,\n}\n\n\
     impl Opts {\n  pub fn total_level(&self) -> u32 {\n    let x = 2;\n    x * 3 + 1\n  }\n}\n\n\
     pub fn read_path(path: &str) -> String {\n  let p = path.trim();\n  p.to_string()\n}\n\n\
     pub fn caller() -> String {\n  load(\"a\")\n}\n\n\
     pub fn build() -> Opts {\n  Opts { depth: 1 }\n}\n",
  );
  r.commit("two");
  let s = stdout(&r.run(&["review", "HEAD^!"]));
  // The function's new name leaves a caller on the old one.
  let gone = s
    .split("## still called by a name that is gone: 1\n")
    .nth(1)
    .expect(&s);
  assert!(
    gone.starts_with("> function load  (now read_path at src/lib.rs:12)"),
    "{gone}"
  );
  assert!(gone.contains("src/lib.rs:18  caller"), "{gone}");
  // A renamed method is a member change. A field is never paired by its
  // text (a field is mostly a type), so a renamed one is an addition and a
  // removal, with the construction that still spells the old one.
  assert!(
    s.contains("~ struct Opts  src/lib.rs:1  +max_depth -depth ~level→total_level\n"),
    "{s}"
  );
  assert!(s.contains("src/lib.rs:22  build  (unchanged)"), "{s}");
}

#[test]
fn a_function_named_test_is_not_a_test_and_an_external_call_is_not_a_reference() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub fn f() -> u32 {\n  1\n}\n\npub fn test() -> u32 {\n  f()\n}\n\npub fn from_str() -> u32 {\n  2\n}\n\npub fn parse(s: &str) -> u32 {\n  serde_json::from_str(s).unwrap()\n}\n",
  );
  r.commit("one");
  r.write(
    "src/lib.rs",
    "pub fn f() -> u32 {\n  3\n}\n\npub fn test() -> u32 {\n  f()\n}\n\npub fn parse(s: &str) -> u32 {\n  serde_json::from_str(s).unwrap()\n}\n",
  );
  r.commit("two");
  let s = stdout(&r.run(&["review", "HEAD^!"]));
  assert!(s.contains("no static test path within depth 2: 1"), "{s}");
  assert!(
    !s.contains("## still called by a name that is gone"),
    "`serde_json::from_str` does not call the removed project `from_str`:\n{s}"
  );
}

#[test]
fn a_caller_inside_an_added_type_is_part_of_the_change() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub fn load(path: &str) -> String {\n  path.to_string()\n}\n",
  );
  r.commit("one");
  // The new type is listed once; the method inside it is new as well.
  r.write(
    "src/lib.rs",
    "pub fn load(path: &str, strict: bool) -> String {\n  if strict { path.trim().to_string() } else { path.to_string() }\n}\n\n\
     pub struct Loader;\n\n\
     impl Loader {\n  pub fn run(&self) -> String {\n    load(\"a\", true)\n  }\n}\n",
  );
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("callers at the head: 1 (all in declarations this change touched)"),
    "{s}"
  );
  assert!(s.contains("src/lib.rs:9  Loader::run\n"), "{s}");
}

#[test]
fn a_function_removed_from_a_mod_rs_is_still_called_through_its_directory() {
  let r = Repo::new();
  r.write("src/lib.rs", "pub mod app;\npub mod config;\n");
  r.write(
    "src/config/mod.rs",
    "pub fn load(p: &str) -> String {\n  p.to_string()\n}\n\npub fn keep() -> u32 {\n  1\n}\n",
  );
  r.write(
    "src/app.rs",
    "use crate::config;\n\npub fn run() -> String {\n  config::load(\"x\")\n}\n",
  );
  r.commit("one");
  r.write("src/config/mod.rs", "pub fn keep() -> u32 {\n  1\n}\n");
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/app.rs:4  run"), "{s}");
}

#[test]
fn a_call_into_a_removed_module_is_still_called_by_its_old_path() {
  let r = Repo::new();
  let app = "pub fn run() {\n  utilities::read();\n}\n\n\
             pub fn other(p: &str) -> usize {\n  std::fs::read(p).map(|b| b.len()).unwrap_or(0)\n}\n";
  r.write("src/lib.rs", &format!("mod utilities;\n\n{app}"));
  r.write("src/utilities.rs", "pub fn read() {}\n");
  r.commit("one");
  // The module goes, its caller stays: `utilities::read()` now starts at
  // no project module, and is still a call to the removed `read`.
  std::fs::remove_file(r.path().join("src/utilities.rs")).unwrap();
  r.write("src/lib.rs", app);
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/lib.rs:2  run"), "{s}");
  assert!(!s.contains("other"), "{s}");
}

#[test]
fn a_call_into_a_removed_nested_module_is_still_called_by_its_old_path() {
  let r = Repo::new();
  let app = "pub fn run() {\n  a::b::read();\n}\n";
  r.write("src/lib.rs", &format!("mod a;\n\n{app}"));
  r.write("src/a.rs", "pub mod b;\n");
  r.write("src/a/b.rs", "pub fn read() {}\n");
  r.commit("one");
  // `read` lived in `src/a/b.rs`; the call names it by its whole module
  // path, which now starts at no project module.
  std::fs::remove_file(r.path().join("src/a/b.rs")).unwrap();
  std::fs::remove_file(r.path().join("src/a.rs")).unwrap();
  r.write("src/lib.rs", app);
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/lib.rs:2  run"), "{s}");
}

#[test]
fn a_removed_module_named_like_a_std_module_is_not_called_by_std_paths() {
  let r = Repo::new();
  let app =
    "pub fn other(p: &str) -> usize {\n  std::fs::read(p).map(|b| b.len()).unwrap_or(0)\n}\n";
  r.write("src/lib.rs", &format!("mod fs;\n\n{app}"));
  r.write("src/fs.rs", "pub fn read() {}\n");
  r.commit("one");
  // `std::fs::read` ends in the removed module's name, and is still std's.
  std::fs::remove_file(r.path().join("src/fs.rs")).unwrap();
  r.write("src/lib.rs", app);
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(!s.contains("still called by a name that is gone"), "{s}");
}

#[test]
fn a_std_module_reached_by_a_use_is_no_removed_module() {
  let r = Repo::new();
  let b = "use std::fs;\n\npub fn load() {\n  let _ = fs::read(\"file\");\n}\n";
  r.write("src/lib.rs", "mod fs;\nmod b;\n");
  r.write("src/fs.rs", "pub fn read() {}\n");
  r.write("src/b.rs", b);
  r.commit("one");
  // `fs` in `src/b.rs` is `std::fs` by its `use`, not the removed module.
  std::fs::remove_file(r.path().join("src/fs.rs")).unwrap();
  r.write("src/lib.rs", "mod b;\n");
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(!s.contains("still called by a name that is gone"), "{s}");
}

#[test]
fn a_removed_module_reached_by_a_renaming_use_is_still_called_by_it() {
  let r = Repo::new();
  let user = "use a as renamed;\n\npub fn caller() {\n  renamed::b::read();\n}\n";
  r.write("src/lib.rs", "mod a;\nmod user;\n");
  r.write("src/a.rs", "pub mod b;\n");
  r.write("src/a/b.rs", "pub fn read() {}\n");
  r.write("src/user.rs", user);
  r.commit("one");
  // `renamed::b` is `a::b`, the removed `src/a/b.rs`, by its `use`.
  std::fs::remove_file(r.path().join("src/a/b.rs")).unwrap();
  std::fs::remove_file(r.path().join("src/a.rs")).unwrap();
  r.write("src/lib.rs", "mod user;\n");
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/user.rs:4  caller"), "{s}");
}

#[test]
fn a_path_from_a_leading_double_colon_is_still_a_call_into_a_removed_module() {
  let r = Repo::new();
  let user = "pub fn caller() {\n  ::a::b::read();\n}\n";
  r.write("src/lib.rs", "mod a;\nmod user;\n");
  r.write("src/a.rs", "pub mod b;\n");
  r.write("src/a/b.rs", "pub fn read() {}\n");
  r.write("src/user.rs", user);
  r.commit("one");
  // `::a::b` is reported as main reports it, as the removed `src/a/b.rs`.
  std::fs::remove_file(r.path().join("src/a/b.rs")).unwrap();
  std::fs::remove_file(r.path().join("src/a.rs")).unwrap();
  r.write("src/lib.rs", "mod user;\n");
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/user.rs:2  caller"), "{s}");
}

#[test]
fn a_removed_module_reached_by_a_use_is_still_called_by_it() {
  let r = Repo::new();
  let app = "use a::b;\n\npub fn run() {\n  b::read();\n}\n";
  r.write("src/lib.rs", &format!("mod a;\n\n{app}"));
  r.write("src/a.rs", "pub mod b;\n");
  r.write("src/a/b.rs", "pub fn read() {}\n");
  r.commit("one");
  // `b` is the removed `src/a/b.rs` by its `use`.
  std::fs::remove_file(r.path().join("src/a/b.rs")).unwrap();
  std::fs::remove_file(r.path().join("src/a.rs")).unwrap();
  r.write("src/lib.rs", app);
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/lib.rs:4  run"), "{s}");
}

#[test]
fn a_call_through_another_crates_path_is_not_a_project_call() {
  let r = Repo::new();
  let lib = |work: &str| {
    format!(
      "pub struct Config;\n\nimpl Config {{\n  pub fn new() -> Config {{\n    Config\n  }}\n}}\n\n\
       pub fn read(p: &str) -> String {{\n  p.to_string()\n}}\n\n\
       pub fn work(p: &str) -> usize {{\n{work}}}\n"
    )
  };
  r.write("src/lib.rs", &lib("  p.len()\n"));
  r.commit("one");
  // `std::fs::read` ends in a name the project declares, and is still not
  // the project's `read`.
  r.write(
    "src/lib.rs",
    &lib("  let _c = Config::new();\n  let extra = std::fs::read(p).map(|b| b.len()).unwrap_or(0);\n  p.len() + extra\n"),
  );
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("~ function work  src/lib.rs:13  + Config::new\n"),
    "{s}"
  );
  assert!(!s.contains("std::fs::read"), "{s}");
}

/// A getter or an initializer that changes is a `value`, and calls too (#369).
#[test]
fn a_changed_getter_or_initializer_shows_its_calls() {
  let r = Repo::new();
  let write = |cs: &str, rs: &str, go: &str| {
    r.write(
      "Cart.cs",
      &format!(
        "class Cart\n{{\n  public int Total {{ get {{ return {cs}(); }} }}\n  \
         public int Left = 1;\n  public static int First() {{ return 1; }}\n  \
         public static int Second() {{ return 2; }}\n}}\n"
      ),
    );
    r.write(
      "src/lib.rs",
      &format!("const fn one() -> u8 {{ 1 }}\nconst fn two() -> u8 {{ 2 }}\npub const LIMIT: u8 = {rs}();\n"),
    );
    r.write(
      "main.go",
      &format!("package main\n\nfunc low() int {{ return 1 }}\nfunc high() int {{ return 2 }}\n\nvar level = {go}()\n"),
    );
  };
  write("First", "one", "low");
  r.commit("one");
  write("Second", "two", "high");
  let o = r.run(&["review"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.contains("## calls added or dropped: 3\n"), "{s}");
  for row in [
    "Cart.Total  Cart.cs:3  + Second  - First\n",
    "LIMIT  src/lib.rs:3  + two  - one\n",
    "level  main.go:6  + high  - low\n",
  ] {
    assert!(s.contains(row), "{row}: {s}");
  }

  // With another type, the change is one of the signature.
  r.commit("two");
  let cart = std::fs::read_to_string(r.path().join("Cart.cs")).unwrap();
  let typed = cart.replace("int Total", "long Total");
  r.write(
    "Cart.cs",
    &typed.replace("return Second();", "return First();"),
  );
  let s = stdout(&r.run(&["review"]));
  assert!(s.contains("+ First  - Second\n"), "{s}");

  // A comment in a path is a matter of format, and a path that is cut over two lines
  // beside another change is the same call.
  let written = |path: &str, more: &str| {
    format!(
      "mod store;\npub fn run() -> u8 {{\n  {path}get(){more}\n}}\n\
       pub const TOP: u8 = {path}get(){more};\n"
    )
  };
  r.write("src/store.rs", "pub const fn get() -> u8 { 1 }\n");
  r.write("src/lib.rs", &written("crate::store::", ""));
  r.commit("three");
  for (path, more) in [
    ("crate::/* here */store::", ""),
    ("crate::\n    store::", " + 1"),
  ] {
    r.write("src/lib.rs", &written(path, more));
    let o = r.run(&["review"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let s = stdout(&o);
    assert!(s.contains("2 declaration(s) changed"), "{s}");
    assert!(!s.contains("calls added or dropped"), "{s}");
  }
}

#[test]
fn a_test_in_a_test_module_of_any_name_reaches_what_it_calls() {
  let r = Repo::new();
  let lib = |body: &str| {
    format!(
      "pub fn work(p: &str) -> usize {{\n{body}}}\n\n\
       #[cfg(not(test))]\npub fn prod() -> usize {{\n  work(\"x\")\n}}\n\n\
       #[cfg(test)]\nmod checks {{\n  #[test]\n  fn work_counts() {{\n    let n = super::work(\"ab\");\n    assert_eq!(n, 2);\n  }}\n}}\n"
    )
  };
  r.write("src/lib.rs", &lib("  p.len()\n"));
  r.commit("one");
  r.write("src/lib.rs", &lib("  let n = p.len();\n  n\n"));
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("reached statically within depth 2: 1 of 1 changed function(s)"),
    "{s}"
  );
  assert!(s.contains("<- src/lib.rs::checks::work_counts\n"), "{s}");
  // `cfg(not(test))` is production code, whatever word it holds.
  assert!(!s.contains("::prod"), "{s}");
}

#[test]
fn a_type_imported_under_another_name_is_still_a_project_call() {
  let r = Repo::new();
  r.write("src/lib.rs", "pub mod app;\npub mod config;\n");
  r.write(
    "src/config.rs",
    "pub struct Config;\n\nimpl Config {\n  pub fn new() -> Config {\n    Config\n  }\n}\n",
  );
  let app = |body: &str| {
    format!("use crate::config::Config as Settings;\n\npub fn work() -> usize {{\n{body}  1\n}}\n")
  };
  r.write("src/app.rs", &app(""));
  r.commit("one");
  r.write("src/app.rs", &app("  let _s = Settings::new();\n"));
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("~ function work  src/app.rs:3  + Settings::new\n"),
    "{s}"
  );
}

#[test]
fn a_checkout_git_looks_away_from_is_not_the_commit() {
  let r = half_updated();
  // Status stays empty, and the file on disk is not the commit's.
  r.git(&["update-index", "--skip-worktree", "src/app.rs"]);
  r.write("src/app.rs", "pub fn unrelated() {}\n");
  assert_eq!(r.git(&["status", "--porcelain"]), "");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.contains("(built for this review)"), "{s}");
  assert!(s.contains("src/app.rs:8  stale_caller  (unchanged)"), "{s}");
}

#[test]
fn a_function_moved_and_renamed_is_still_called_through_its_old_module() {
  let r = Repo::new();
  r.write(
    "src/lib.rs",
    "pub mod app;\npub mod config;\npub mod settings;\n",
  );
  let body = "(p: &str) -> String {\n  p.trim().to_string()\n}\n";
  r.write(
    "src/config.rs",
    &format!("pub fn load{body}\npub fn keep() -> u32 {{\n  1\n}}\n"),
  );
  r.write("src/settings.rs", "pub fn other() -> u32 {\n  2\n}\n");
  r.write(
    "src/app.rs",
    "use crate::config;\n\npub fn run() -> String {\n  config::load(\"x\")\n}\n",
  );
  r.commit("one");
  r.write("src/config.rs", "pub fn keep() -> u32 {\n  1\n}\n");
  r.write(
    "src/settings.rs",
    &format!("pub fn other() -> u32 {{\n  2\n}}\n\npub fn read_path{body}"),
  );
  r.commit("two");
  let o = r.run(&["review", "HEAD~1..HEAD"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(
    s.contains("## still called by a name that is gone: 1\n"),
    "{s}"
  );
  assert!(s.contains("src/app.rs:4  run"), "{s}");
}

#[test]
fn a_kotlin_class_whose_header_changes_names_the_calls_that_build_it() {
  // Kotlin builds a class by a plain call, and its header is its constructor.
  let r = Repo::new();
  r.write("Tax.kt", "package p\n\nclass Tax(val rate: Int)\n");
  r.write("Near.kt", "package p\n\nfun near() = Tax(1)\n");
  r.write("Far.kt", "package q\n\nfun far() = Tax(1)\n");
  r.commit("one");
  r.write(
    "Tax.kt",
    "package p\n\nclass Tax(val rate: Int, val kind: Int)\n",
  );
  let o = r.run(&["review"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.contains("~ class p.Tax  Tax.kt:3"), "{s}");
  assert!(s.contains("Near.kt:3  p::near  (unchanged)"), "{s}");
  // Nothing says which `Tax` this one means.
  let possible = s
    .split("possible: 1 unresolved call site(s) name `Tax`\n")
    .nth(1)
    .unwrap_or_else(|| panic!("{s}"));
  assert!(possible.contains("Far.kt:3  q::far"), "{s}");
}

#[test]
fn an_unresolved_new_is_a_construction_and_no_possible_call_too() {
  let r = Repo::new();
  r.write("Tax.scala", "class Tax(rate: Int)\n");
  r.write("Use.scala", "object Use { def go() = new Tax(1) }\n");
  r.commit("one");
  r.write("Tax.scala", "class Tax(rate: Int, kind: Int)\n");
  let o = r.run(&["review"]);
  assert!(o.status.success(), "{}", stderr(&o));
  let s = stdout(&o);
  assert!(s.contains("constructions at the head: 1"), "{s}");
  assert!(s.contains("Use.scala:1  Use::go"), "{s}");
  assert!(!s.contains("possible"), "{s}");
}
