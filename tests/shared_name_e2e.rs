//! A name several definitions share is answered one section per definition
//! (#192): `callees` no longer files one function's callees under another,
//! `callers` says which definition each caller reaches, and the JSON names
//! each row's `definition` and lists the `definitions`. A name one symbol
//! declares prints as it did, a plain class included.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn json_of(r: &Repo, args: &[&str]) -> serde_json::Value {
  serde_json::from_str(&ok(r.run(args))).expect("JSON payload")
}

fn matches(doc: &serde_json::Value) -> &Vec<serde_json::Value> {
  doc["matches"].as_array().expect("matches")
}

/// `json::parse` and `toml::parse` share a name, each calling a helper that
/// calls a leaf. `app` reaches each through its own loader, and a unit test
/// calls `json::parse` directly.
fn two_parsers() -> Repo {
  let r = Repo::new();
  r.write(
    "Cargo.toml",
    "[package]\nname = \"p\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
  );
  r.write(
    "src/lib.rs",
    "pub mod json;\npub mod toml;\n\
     pub fn load_json() -> i32 { json::parse() }\n\
     pub fn load_toml() -> i32 { toml::parse() }\n\
     pub fn app() -> i32 { load_json() + load_toml() }\n",
  );
  r.write(
    "src/json.rs",
    "pub fn parse() -> i32 { j_helper() }\nfn j_helper() -> i32 { j_leaf() }\nfn j_leaf() -> i32 { 1 }\n\n\
     #[cfg(test)]\nmod tests {\n    #[test]\n    fn parses() {\n        super::parse();\n    }\n}\n",
  );
  r.write(
    "src/toml.rs",
    "pub fn parse() -> i32 { t_helper() }\nfn t_helper() -> i32 { t_leaf() }\nfn t_leaf() -> i32 { 2 }\n",
  );
  r
}

/// One section of a text answer: its header line through the line before
/// the next blank one.
fn section<'a>(out: &'a str, header: &str) -> &'a str {
  let start = out
    .find(header)
    .unwrap_or_else(|| panic!("no '{header}' in:\n{out}"));
  let rest = &out[start..];
  &rest[..rest.find("\n\n").unwrap_or(rest.len())]
}

#[test]
fn callees_of_a_shared_name_keep_each_definition_apart() {
  let r = two_parsers();
  let out = ok(r.run(&["callees", "parse", "."]));
  // Under the name as typed: the header used to name `src/json.rs::parse`
  // above `t_helper`, a function it never calls.
  assert!(
    out.starts_with("# 2 callee(s) for 'parse' across 2 definitions:\n"),
    "{out}"
  );
  let json = section(&out, "## 1 callee(s) of src/json.rs::parse:");
  assert!(
    json.contains("src/json.rs::j_helper") && !json.contains("t_helper"),
    "{out}"
  );
  let toml = section(&out, "## 1 callee(s) of src/toml.rs::parse:");
  assert!(
    toml.contains("src/toml.rs::t_helper") && !toml.contains("j_helper"),
    "{out}"
  );
}

#[test]
fn callees_at_depth_two_file_each_hop_under_its_definition() {
  // At depth 2 a row's `source` is the helper in between, so only the
  // section, and the JSON's `definition`, say which `parse` it leads from.
  let r = two_parsers();
  let out = ok(r.run(&["callees", "parse", "--depth", "2", "."]));
  let json = section(&out, "## 2 callee(s) of src/json.rs::parse:");
  assert!(
    json.contains("j_helper") && json.contains("j_leaf") && !json.contains("t_"),
    "{out}"
  );
  let toml = section(&out, "## 2 callee(s) of src/toml.rs::parse:");
  assert!(
    toml.contains("t_helper") && toml.contains("t_leaf") && !toml.contains("j_"),
    "{out}"
  );

  let doc = json_of(&r, &["callees", "parse", "--depth", "2", "--json", "."]);
  let rows = matches(&doc);
  assert_eq!(rows.len(), 4, "{doc}");
  let definition_of = |source: &str| {
    rows
      .iter()
      .find(|m| m["source"] == source)
      .map(|m| m["definition"].clone())
      .unwrap_or_else(|| panic!("no row from {source}: {doc}"))
  };
  assert_eq!(definition_of("src/json.rs::j_helper"), "src/json.rs::parse");
  assert_eq!(definition_of("src/toml.rs::t_helper"), "src/toml.rs::parse");
}

#[test]
fn callers_of_a_shared_name_say_which_definition_each_reaches() {
  let r = two_parsers();
  let out = ok(r.run(&["callers", "parse", "--depth", "2", "."]));
  assert!(
    out.starts_with("# 5 caller(s) for 'parse' across 2 definitions:\n"),
    "{out}"
  );
  let json = section(&out, "## 3 caller(s) of src/json.rs::parse:");
  for caller in ["load_json", "app", "tests::parses"] {
    assert!(json.contains(caller), "{caller} under json: {out}");
  }
  assert!(!json.contains("load_toml"), "{out}");
  let toml = section(&out, "## 2 caller(s) of src/toml.rs::parse:");
  for caller in ["load_toml", "app"] {
    assert!(toml.contains(caller), "{caller} under toml: {out}");
  }
  assert!(!toml.contains("load_json"), "{out}");
}

#[test]
fn the_limit_is_one_budget_across_definitions_production_first() {
  // Three callers: `load_json` and the unit test reach json's `parse`,
  // `load_toml` toml's. Two slots go to the production callers of both
  // definitions, not to json's two callers in a row (#191 across sections).
  let r = two_parsers();
  let out = ok(r.run(&["callers", "parse", "--limit", "2", "."]));
  assert!(
    out.starts_with(
      "# 3 caller(s) for 'parse' across 2 definitions (showing 2; raise --limit to see the rest):\n"
    ),
    "{out}"
  );
  let json = section(
    &out,
    "## 2 caller(s) of src/json.rs::parse (showing 1; raise --limit to see the rest):",
  );
  assert!(json.contains("load_json"), "{out}");
  assert!(!out.contains("tests::parses"), "{out}");
  assert!(
    section(&out, "## 1 caller(s) of src/toml.rs::parse:").contains("load_toml"),
    "{out}"
  );

  let doc = json_of(&r, &["callers", "parse", "--limit", "2", "--json", "."]);
  assert_eq!(doc["total"], 3, "{doc}");
  assert_eq!(doc["truncated"], true, "{doc}");
  assert_eq!(matches(&doc).len(), 2, "{doc}");
  assert_eq!(doc["definitions"][0]["total"], 2, "{doc}");
}

#[test]
fn callers_json_names_each_rows_definition_at_any_depth() {
  let r = two_parsers();
  let doc = json_of(&r, &["callers", "parse", "--depth", "2", "--json", "."]);
  assert_eq!(
    doc["definitions"],
    serde_json::json!([
      {"qn": "src/json.rs::parse", "kind": "callable", "total": 3},
      {"qn": "src/toml.rs::parse", "kind": "callable", "total": 2},
    ]),
    "{doc}"
  );
  assert_eq!(matches(&doc).len(), 5, "{doc}");
  // A depth-2 row names the function in between as its `target`, so only
  // `definition` says which `parse` it leads to.
  let definition_of = |source: &str, target: &str| {
    matches(&doc)
      .iter()
      .find(|m| m["source"] == source && m["target"] == target)
      .map(|m| m["definition"].clone())
      .unwrap_or_else(|| panic!("no row {source} -> {target}: {doc}"))
  };
  assert_eq!(
    definition_of("src/lib.rs::app", "src/lib.rs::load_json"),
    "src/json.rs::parse"
  );
  assert_eq!(
    definition_of("src/lib.rs::app", "src/lib.rs::load_toml"),
    "src/toml.rs::parse"
  );
  // The fields that were there keep their meaning.
  assert_eq!(doc["target"], "parse", "{doc}");
  assert_eq!(doc["total"], 5, "{doc}");
}

#[test]
fn callees_json_names_each_rows_definition_and_keeps_its_target() {
  let r = two_parsers();
  let doc = json_of(&r, &["callees", "parse", "--json", "."]);
  // `target` stays the first matched qn, as `ast-bro.callees.v1` had it.
  assert_eq!(doc["target"], "src/json.rs::parse", "{doc}");
  assert_eq!(
    doc["definitions"].as_array().map(Vec::len),
    Some(2),
    "{doc}"
  );
  assert_eq!(matches(&doc).len(), 2, "{doc}");
  for m in matches(&doc) {
    let helper = m["target"].as_str().unwrap();
    let expected = if helper.contains("j_helper") {
      "src/json.rs::parse"
    } else {
      "src/toml.rs::parse"
    };
    assert_eq!(m["definition"], expected, "{doc}");
  }
}

#[test]
fn a_name_one_symbol_declares_prints_as_before() {
  let r = two_parsers();
  for (command, row) in [
    ("callers", "src/json.rs::parse"),
    ("callees", "src/json.rs::j_leaf"),
  ] {
    let out = ok(r.run(&[command, "j_helper", "."]));
    assert!(out.contains(row), "{command}: {out}");
    assert!(!out.contains("across"), "{command}: {out}");
    assert!(!out.contains("##"), "{command}: {out}");
    let doc = json_of(&r, &[command, "j_helper", "--json", "."]);
    assert!(doc.get("definitions").is_none(), "{command}: {doc}");
    assert_eq!(matches(&doc).len(), 1, "{command}: {doc}");
    assert!(
      matches(&doc)[0].get("definition").is_none(),
      "{command}: {doc}"
    );
  }
}

#[test]
fn a_plain_class_is_one_definition() {
  // A construction targets the class's qn, so `Foo` matches on the function
  // side as well as the type side. Those are one class, not two
  // definitions: the answer reads as it did before sections existed.
  for (file, class, user) in [
    (
      "model.ts",
      "export class Foo {\n  run(): number { return 1; }\n}\n",
      (
        "app.ts",
        "import { Foo } from './model';\nexport function make(): Foo { return new Foo(); }\n",
      ),
    ),
    (
      "model.py",
      "class Foo:\n    def run(self):\n        return 1\n",
      (
        "app.py",
        "from model import Foo\n\ndef make():\n    return Foo()\n",
      ),
    ),
    (
      "src/p/Foo.java",
      "package p;\npublic class Foo {\n  public int run() { return 1; }\n}\n",
      (
        "src/p/App.java",
        "package p;\npublic class App {\n  public Foo make() { return new Foo(); }\n}\n",
      ),
    ),
  ] {
    let r = Repo::new();
    r.write(file, class);
    r.write(user.0, user.1);
    let out = ok(r.run(&["callers", "Foo", "."]));
    // Python records `Foo()` as a call, TS and Java `new Foo()` as a
    // construction: either way `make` is listed, and no header counts two
    // definitions.
    assert!(out.contains("make"), "{file}: {out}");
    assert!(!out.contains("across"), "{file}: {out}");
    let doc = json_of(&r, &["callers", "Foo", "--json", "."]);
    assert!(doc.get("definitions").is_none(), "{file}: {doc}");
    assert!(
      matches(&doc).iter().all(|m| m.get("definition").is_none()),
      "{file}: {doc}"
    );
    let callees = ok(r.run(&["callees", "Foo", "."]));
    assert!(
      callees.starts_with("# 0 ancestor(s) for '"),
      "{file}: {callees}"
    );
    assert!(!callees.contains("across"), "{file}: {callees}");
  }
}

#[test]
fn two_classes_sharing_a_name_are_two_definitions() {
  // Each type section names its class by qn, and the class nothing builds
  // still gets a line: the header counts it.
  let r = Repo::new();
  r.write(
    "a.ts",
    "export class Foo {\n  run(): number { return 1; }\n}\n",
  );
  r.write(
    "b.ts",
    "export class Foo {\n  stop(): number { return 2; }\n}\n",
  );
  r.write(
    "app.ts",
    "import { Foo } from './a';\nexport function make(): Foo { return new Foo(); }\n",
  );
  let out = ok(r.run(&["callers", "Foo", "."]));
  // One construction, counted once (#252).
  assert!(
    out.starts_with("# 1 caller(s) for 'Foo' across 2 definitions:\n"),
    "{out}"
  );
  assert!(
    section(&out, "## 1 construction(s) of class a.ts::Foo:").contains("app.ts::make"),
    "{out}"
  );
  assert!(
    out.contains("## class b.ts::Foo has no implementations or constructions."),
    "{out}"
  );
  let doc = json_of(&r, &["callers", "Foo", "--json", "."]);
  assert_eq!(
    doc["definitions"],
    serde_json::json!([
      {"qn": "a.ts::Foo", "kind": "type", "total": 1},
      {"qn": "b.ts::Foo", "kind": "type", "total": 0},
    ]),
    "{doc}"
  );
  let callees = ok(r.run(&["callees", "Foo", "."]));
  assert!(
    callees.starts_with("# 0 ancestor(s) for 'Foo' across 2 definitions:\n"),
    "{callees}"
  );
  assert!(!callees.contains("callee(s) of"), "{callees}");
}

#[test]
fn a_function_and_a_class_sharing_a_name_get_a_section_each() {
  // PHP lets `function Foo` and `class Foo` share the qn `a.php::Foo`, so
  // `kind` is what tells the two `definitions` apart.
  let r = Repo::new();
  r.write(
    "a.php",
    "<?php\nfunction Foo() { return 1; }\nclass Foo { }\n\
     function useBoth() { $x = new Foo(); return Foo(); }\n",
  );
  let out = ok(r.run(&["callers", "Foo", "."]));
  assert!(
    out.starts_with("# 2 caller(s) for 'Foo' across 2 definitions:\n"),
    "{out}"
  );
  assert!(
    section(&out, "## 1 caller(s) of a.php::Foo:").contains("a.php::useBoth"),
    "{out}"
  );
  assert!(out.contains("construction(s) of class a.php::Foo"), "{out}");
  let doc = json_of(&r, &["callers", "Foo", "--json", "."]);
  assert_eq!(
    doc["definitions"],
    serde_json::json!([
      {"qn": "a.php::Foo", "kind": "callable", "total": 1},
      {"qn": "a.php::Foo", "kind": "type", "total": 1},
    ]),
    "{doc}"
  );
  // A type's callees are its ancestors; with a function in the answer the
  // header counts callees.
  let callees = ok(r.run(&["callees", "Foo", "."]));
  assert!(
    callees.starts_with("# 0 callee(s) for 'Foo' across 2 definitions:\n"),
    "{callees}"
  );
}
