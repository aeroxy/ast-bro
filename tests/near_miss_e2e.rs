//! A name or a path that almost resolves names what does (#297), and `show`
//! leaves unparsed the files whose text cannot declare the name (#298).
//!
//! A near miss never turns into an answer: the call is still rejected, and
//! the names ride on its hint, its JSON envelope, or its MCP error text.

mod common;

use common::{mcp_call, stderr, stdout, tool_text, Repo};

fn project() -> Repo {
  let r = Repo::new();
  r.write(
    "src/main_helpers.rs",
    "pub fn run_impact() {}\n\npub fn render_text() -> u32 {\n  0\n}\n\npub fn now() {}\n",
  );
  r.write(
    "src/player.rs",
    "use crate::main_helpers::run_impact;\n\npub struct Player;\n\nimpl Player {\n  pub fn take_damage(&self) {\n    run_impact();\n  }\n}\n",
  );
  r.write(
    "src/shapes.rs",
    "pub trait LanguageAdapter {\n  fn parse(&self);\n}\n\npub struct Rust;\n\nimpl LanguageAdapter for Rust {\n  fn parse(&self) {}\n}\n",
  );
  r.write("src/other.py", "def unrelated():\n    pass\n");
  r.commit("start");
  r
}

/// The hint of a rejected call, which must leave stdout empty and exit 2.
fn rejected(r: &Repo, args: &[&str]) -> String {
  let o = r.run(args);
  assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
  assert!(stdout(&o).is_empty(), "{args:?}: {}", stdout(&o));
  stderr(&o)
}

/// The `ast-bro.error.v1` envelope a rejected `--json` call prints last.
fn envelope(r: &Repo, args: &[&str]) -> serde_json::Value {
  let err = rejected(r, args);
  serde_json::from_str(err.lines().last().unwrap()).unwrap()
}

#[test]
fn show_names_the_symbol_a_typo_meant() {
  let r = project();
  let err = rejected(&r, &["show", "src", "run_impcat"]);
  assert!(err.contains("Did you mean `run_impact`?"), "{err}");
}

#[test]
fn show_sets_case_and_separators_aside() {
  let r = project();
  for typed in ["RunImpact", "Run_Impact", "run-impact"] {
    let err = rejected(&r, &["show", "src", typed]);
    assert!(err.contains("Did you mean `run_impact`?"), "{typed}: {err}");
  }
}

#[test]
fn show_lists_where_a_name_on_the_wrong_type_is_declared() {
  let r = project();
  let err = rejected(&r, &["show", "src", "Enemy.take_damage"]);
  assert!(
    err.contains("`take_damage` is declared as `Player.take_damage`"),
    "{err}"
  );
}

#[test]
fn show_carries_the_names_in_its_json_envelope() {
  let r = project();
  let v = envelope(&r, &["show", "src", "run_impcat", "--json"]);
  assert_eq!(v["kind"], "symbol_not_found");
  assert_eq!(v["suggestions"], serde_json::json!(["run_impact"]));
}

#[test]
fn an_unrelated_name_gets_no_suggestion() {
  let r = project();
  let err = rejected(&r, &["show", "src", "parse_config_file"]);
  assert!(!err.contains("Did you mean"), "{err}");
  let v = envelope(&r, &["show", "src", "parse_config_file", "--json"]);
  assert!(v.get("suggestions").is_none(), "{v}");
}

#[test]
fn a_partial_miss_puts_the_suggestion_on_its_note() {
  let r = project();
  let o = r.run(&["show", "src", "run_impact", "rendr_text"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(stdout(&o).contains("pub fn run_impact"), "{}", stdout(&o));
  let err = stderr(&o);
  assert!(
    err.contains("no symbol matching 'rendr_text'") && err.contains("Did you mean `render_text`?"),
    "{err}"
  );
}

#[test]
fn files_left_unparsed_still_count_as_searched() {
  let r = project();
  let o = r.run(&["show", "src", "take_damage"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(
    stdout(&o).starts_with("# 1 match(es) for 'take_damage' in 1 of 4 file(s) searched"),
    "{}",
    stdout(&o)
  );
}

#[test]
fn an_explicit_file_without_the_name_is_a_missing_symbol_not_an_unparseable_file() {
  let r = project();
  let err = rejected(&r, &["show", "src/shapes.rs", "run_impact"]);
  assert!(
    err.contains("no symbol matching 'run_impact' in 1 file(s) searched"),
    "{err}"
  );
}

#[test]
fn log_names_the_symbol_a_typo_meant() {
  let r = project();
  let err = rejected(&r, &["log", "run_impcat"]);
  assert!(err.contains("Did you mean `run_impact`?"), "{err}");
  let v = envelope(&r, &["log", "run_impcat", "--json"]);
  assert_eq!(v["suggestions"], serde_json::json!(["run_impact"]));
}

#[test]
fn callers_names_the_symbol_a_typo_meant() {
  let r = project();
  let err = rejected(&r, &["callers", "run_impcat"]);
  assert!(err.contains("Did you mean `run_impact`?"), "{err}");
  let v = envelope(&r, &["callers", "run_impcat", "--json"]);
  assert_eq!(v["suggestions"], serde_json::json!(["run_impact"]));
}

#[test]
fn a_file_filter_stays_on_the_suggestion() {
  let r = project();
  let err = rejected(&r, &["callers", "src/main_helpers.rs:run_impcat"]);
  assert!(
    err.contains("Did you mean `src/main_helpers.rs:run_impact`?"),
    "{err}"
  );
  // And the suggestion resolves.
  let o = r.run(&["callers", "src/main_helpers.rs:run_impact"]);
  assert!(o.status.success(), "{}", stderr(&o));
  assert!(stdout(&o).contains("take_damage"), "{}", stdout(&o));
}

#[test]
fn a_scoped_miss_stays_in_its_file() {
  let r = project();
  // `run_impact` exists, but not in `shapes.rs`: no suggestion from elsewhere.
  let err = rejected(&r, &["callers", "src/shapes.rs:Foo.run_impact"]);
  assert!(!err.contains("run_impact` is declared"), "{err}");
  assert!(!err.contains("Did you mean"), "{err}");
}

#[test]
fn a_scoped_qualified_name_stays_in_its_file_too() {
  let r = project();
  // `take_damage` is `Player`'s in `player.rs`, not in `shapes.rs`.
  let err = rejected(&r, &["callers", "src/shapes.rs:Player::take_damage"]);
  assert!(!err.contains("Did you mean"), "{err}");
  // A file the graph holds nothing for is still a file, not free text.
  r.write("src/empty.rs", "\n");
  let err = rejected(&r, &["callers", "src/empty.rs:Foo.run_impact"]);
  assert!(
    !err.contains("declared as") && !err.contains("Did you mean"),
    "{err}"
  );
}

#[test]
fn a_qualified_name_with_one_colon_slipped_finds_the_full_name() {
  let r = project();
  let err = rejected(&r, &["callers", "src/player.rs:Player::take_damage"]);
  assert!(
    err.contains("Did you mean `src/player.rs::Player::take_damage`?"),
    "{err}"
  );
}

#[test]
fn a_file_scoped_qualified_name_names_the_whole_qn() {
  let r = project();
  // The lookup takes a qualified name only whole; this one names it by a
  // trailing path, which is the `file:` form, so the qn itself is suggested.
  let err = rejected(&r, &["callers", "player.rs:Player::take_damge"]);
  assert!(
    err.contains("Did you mean `src/player.rs::Player::take_damage`?"),
    "{err}"
  );
  assert!(!err.contains("player.rs:src/"), "{err}");
}

#[test]
fn a_bare_file_part_stays_scoped() {
  let r = project();
  let err = rejected(&r, &["callers", "missing:Foo.run_impact"]);
  assert!(
    !err.contains("declared as") && !err.contains("Did you mean"),
    "{err}"
  );
  // A path with a space is still a path, not a free-text name.
  let err = rejected(&r, &["callers", "src/my dir/gone.rs:Foo.run_impact"]);
  assert!(
    !err.contains("declared as") && !err.contains("Did you mean"),
    "{err}"
  );
}

#[test]
fn a_qualified_name_keeps_the_short_name_rule() {
  let r = project();
  // `new` and `now` are one edit apart, which says nothing at three letters,
  // however long the path in front of them.
  let err = rejected(&r, &["callers", "src/main_helpers.rs::new"]);
  assert!(!err.contains("Did you mean"), "{err}");
}

#[test]
fn every_command_suggests_only_what_it_can_resolve() {
  let r = project();
  // `callers` takes a type, so a misspelled type is suggested...
  let err = rejected(&r, &["callers", "Playr"]);
  assert!(err.contains("Did you mean `Player`?"), "{err}");
  // ...but a `trace` endpoint is a callable, so it is not.
  let err = rejected(&r, &["trace", "take_damage", "Playr"]);
  assert!(!err.contains("Did you mean"), "{err}");
  let err = rejected(&r, &["trace", "take_damage", "run_impcat"]);
  assert!(err.contains("Did you mean `run_impact`?"), "{err}");
  for cmd in ["callees", "impact", "context"] {
    let err = rejected(&r, &[cmd, "run_impcat"]);
    assert!(err.contains("Did you mean `run_impact`?"), "{cmd}: {err}");
  }
}

#[test]
fn context_suggests_only_the_kind_it_was_asked_for() {
  let r = project();
  let err = rejected(&r, &["context", "Playr", "--kind", "type"]);
  assert!(err.contains("Did you mean `Player`?"), "{err}");
  // `run_impact` is a function: `--kind type` would refuse it on retry.
  let err = rejected(&r, &["context", "run_impcat", "--kind", "type"]);
  assert!(!err.contains("Did you mean"), "{err}");
  let err = rejected(&r, &["context", "run_impcat", "--kind", "callable"]);
  assert!(err.contains("Did you mean `run_impact`?"), "{err}");
}

#[test]
fn implements_names_the_type_a_typo_meant() {
  let r = project();
  let err = rejected(&r, &["implements", "LanguageAdaptor", "src"]);
  assert!(err.contains("Did you mean `LanguageAdapter`?"), "{err}");
  // A function is no type `implements` can take.
  let err = rejected(&r, &["implements", "run_impcat", "src"]);
  assert!(!err.contains("Did you mean"), "{err}");
}

#[test]
fn a_path_spelled_with_the_other_separator_is_repaired() {
  let r = project();
  let err = rejected(&r, &["map", "src/main-helpers.rs"]);
  assert!(
    err.contains("found a file named like it, case or `-`/`_` aside, at: src/main_helpers.rs"),
    "{err}"
  );
}

#[test]
fn a_path_in_the_wrong_case_is_repaired_where_case_matters() {
  let r = project();
  // On a file system that ignores case the path simply resolves, and there
  // is nothing to repair.
  if r.path().join("SRC/MAIN_HELPERS.RS").exists() {
    return;
  }
  let err = rejected(&r, &["map", "src/Main_Helpers.rs"]);
  assert!(err.contains("at: src/main_helpers.rs"), "{err}");
}

#[test]
fn mcp_carries_the_same_suggestions() {
  let r = project();
  let (is_error, text) = tool_text(&mcp_call(
    &r,
    "show",
    serde_json::json!({"path": "src", "symbols": ["run_impcat"]}),
  ));
  assert!(
    is_error && text.contains("Did you mean `run_impact`?"),
    "{text}"
  );

  let (is_error, text) = tool_text(&mcp_call(
    &r,
    "callers",
    serde_json::json!({"target": "run_impcat"}),
  ));
  assert!(
    is_error && text.contains("Did you mean `run_impact`?"),
    "{text}"
  );

  let (is_error, text) = tool_text(&mcp_call(
    &r,
    "implements",
    serde_json::json!({"target": "LanguageAdaptor", "paths": ["src"]}),
  ));
  assert!(
    is_error && text.contains("Did you mean `LanguageAdapter`?"),
    "{text}"
  );

  let (is_error, text) = tool_text(&mcp_call(
    &r,
    "show",
    serde_json::json!({"path": "src", "symbols": ["run_impact", "rendr_text"]}),
  ));
  assert!(
    !is_error && text.contains("Did you mean `render_text`?"),
    "{text}"
  );
}

#[test]
fn a_name_nothing_is_like_points_at_a_listing() {
  // No suffix narrows an empty list (#68).
  let r = project();
  let (that, any) = (
    "`ast-bro map src/player.rs` lists what that file declares",
    "`ast-bro map <file>` lists what a file declares",
  );
  for cmd in ["callers", "callees", "impact", "context", "trace"] {
    let (args, target) = match cmd {
      "trace" => (
        vec![cmd, "take_damage", "zzz_nope"],
        serde_json::json!({"from": "take_damage", "to": "zzz_nope"}),
      ),
      _ => (
        vec![cmd, "zzz_nope"],
        serde_json::json!({"target": "zzz_nope"}),
      ),
    };
    let err = rejected(&r, &args);
    assert!(err.contains(any), "{cmd}: {err}");
    let err = rejected(&r, &[args.as_slice(), &["src/player.rs"]].concat());
    assert!(err.contains(that), "{cmd}: {err}");
    assert!(!err.contains("suffix"), "{cmd}: {err}");

    let (is_error, text) = tool_text(&mcp_call(&r, cmd, target));
    assert!(
      is_error && text.contains("`map` lists what a file declares"),
      "{cmd}: {text}"
    );
  }
  // The hint can be pasted.
  r.write("my dir/m.py", "def a():\n    pass\n");
  let err = rejected(&r, &["callers", "zzz_nope", "my dir/m.py"]);
  assert!(err.contains("`ast-bro map 'my dir/m.py'`"), "{err}");
  r.write("-my dir/m.py", "def a():\n    pass\n");
  let err = rejected(&r, &["callers", "zzz_nope", "--", "-my dir/m.py"]);
  assert!(err.contains("`ast-bro map './-my dir/m.py'`"), "{err}");
}

#[test]
fn a_mistyped_file_of_a_graph_query_is_repaired() {
  // `deps` and the queries of a symbol said only that the file is missing
  // (#300).
  let r = project();
  let repair = "found the same file name at: src/main_helpers.rs";
  let file = "main_helpers.rs";
  for args in [
    vec!["deps", file],
    vec!["reverse-deps", file],
    vec!["callers", "run_impact", file],
  ] {
    let err = rejected(&r, &args);
    assert!(err.contains(repair), "{args:?}: {err}");
  }
  let doc = envelope(&r, &["deps", file, "--json"]);
  assert_eq!(doc["hint"], repair, "{doc}");
  for (tool, args) in [
    ("deps", serde_json::json!({"file": file})),
    ("reverse_deps", serde_json::json!({"file": file})),
    (
      "callers",
      serde_json::json!({"target": "run_impact", "path": file}),
    ),
  ] {
    let (is_error, text) = tool_text(&mcp_call(&r, tool, args));
    assert!(is_error && text.contains(repair), "{tool}: {text}");
  }
}
