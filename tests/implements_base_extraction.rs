//! Adapter supertype extraction regressions for TypeScript generics, C# enum
//! storage types, and PHP/Ruby heritage clauses.

mod common;

use common::{stderr, stdout, Repo};
use serde_json::{json, Value};
use std::process::Output;

fn output_json(out: &Output) -> Value {
  assert!(
    out.status.success(),
    "exit {:?}\nstderr: {}",
    out.status.code(),
    stderr(out)
  );
  serde_json::from_str(&stdout(out)).expect("valid json")
}

fn match_names(out: &Output) -> Vec<String> {
  let mut names: Vec<_> = output_json(out)["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort();
  names
}

fn superclass_change(before: &str, after: &str) -> Value {
  let repo = Repo::new();
  let source =
    |argument: &str| format!("class Box<T> {{}}\nclass Child extends Box<{argument}> {{}}\n");
  repo.write("app.ts", &source(before));
  repo.commit("before");
  repo.write("app.ts", &source(after));
  let out = repo.run(&["diff", "--json"]);
  output_json(&out)["files"][0]["changes"][0]["parts"].clone()
}

#[test]
fn diff_marks_a_changed_superclass_type_argument() {
  assert_eq!(
    superclass_change("string", "number"),
    json!(["sig", "bases"])
  );
}

#[test]
fn diff_marks_a_changed_nested_superclass_type_argument() {
  assert_eq!(
    superclass_change("ReadonlyArray<string>", "ReadonlyArray<number>"),
    json!(["sig", "bases"])
  );
}

#[test]
fn map_records_each_complete_typescript_base_once() {
  let repo = Repo::new();
  repo.write(
    "app.ts",
    "declare namespace ns { class Box<T> {} }\n\
     interface Gate<T> {}\n\
     class Box<T> {}\n\
     class Simple extends Box<number> {}\n\
     class Nested extends Box<ReadonlyArray<number>> {}\n\
     class Qualified extends ns./* owner */ Box /* argument */ <number> implements /* interface */ Gate<number> {}\n\
     class Parenthesized extends (Box)<number> {}\n\
     class Empty extends null {}\n",
  );

  let out = repo.run(&["map", "app.ts", "--json"]);
  let doc = output_json(&out);
  let rows: Vec<_> = doc["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|row| {
      matches!(
        row["name"].as_str(),
        Some("Simple" | "Nested" | "Qualified" | "Parenthesized" | "Empty")
      )
    })
    .map(|row| (&row["name"], row.get("bases")))
    .collect();
  assert_eq!(
    rows,
    [
      (&json!("Simple"), Some(&json!(["Box<number>"]))),
      (
        &json!("Nested"),
        Some(&json!(["Box<ReadonlyArray<number>>"]))
      ),
      (
        &json!("Qualified"),
        Some(&json!(["ns.Box<number>", "Gate<number>"]))
      ),
      (&json!("Parenthesized"), Some(&json!(["Box<number>"]))),
      (&json!("Empty"), None),
    ]
  );
}

#[test]
fn generic_typescript_subclasses_match_the_unparameterized_query() {
  let repo = Repo::new();
  repo.write(
    "app.ts",
    "class Box<T> {}\n\
     class Simple extends Box<number> {}\n\
     class Nested extends Box<ReadonlyArray<number>> {}\n",
  );

  let out = repo.run(&["implements", "Box", "app.ts", "--json"]);
  assert_eq!(match_names(&out), ["Nested", "Simple"]);
}

#[test]
fn csharp_enum_storage_type_is_not_an_implementation_in_call_graph() {
  let repo = Repo::new();
  repo.write(
    "Types.cs",
    "namespace P {\n\
       public class Byte {}\n\
       public enum Small : Byte { A }\n\
       public class RealSub : Byte {}\n\
     }\n",
  );

  let out = repo.run(&["callers", "Byte", ".", "--rebuild"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let text = stdout(&out);
  assert!(text.contains("RealSub"), "expected RealSub:\n{text}");
  assert!(
    !text.contains("Small"),
    "enum storage type must not appear as an implementation:\n{text}"
  );
}

#[test]
fn csharp_enum_storage_type_stays_in_the_signature() {
  let repo = Repo::new();
  repo.write("Enums.cs", "enum Small : byte { A }");

  let out = repo.run(&["map", "Enums.cs", "--json"]);
  let doc = output_json(&out);
  let decl = &doc["files"][0]["declarations"][0];
  assert_eq!(
    (&decl["signature"], decl.get("bases")),
    (&json!("enum Small : byte"), None)
  );
}

#[test]
fn php_clauses_record_extends_and_implements_and_skip_comments() {
  let repo = Repo::new();
  repo.write(
    "types.php",
    "<?php\n\
     interface Root {}\n\
     interface Other {}\n\
     interface Sub extends /* note */ Root, Other {}\n\
     class Leaf implements /* note */ Root {}\n\
     class Hard extends /* base */ Leaf implements Other {}\n",
  );

  let out = repo.run(&["map", "types.php", "--json"]);
  let doc = output_json(&out);
  let rows: Vec<_> = doc["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|row| matches!(row["name"].as_str(), Some("Sub" | "Leaf" | "Hard")))
    .map(|row| (&row["name"], &row["bases"]))
    .collect();
  assert_eq!(
    rows,
    [
      (&json!("Sub"), &json!(["Root", "Other"])),
      (&json!("Leaf"), &json!(["Root"])),
      (&json!("Hard"), &json!(["Leaf", "Other"])),
    ]
  );
}

#[test]
fn php_and_ruby_bases_reach_the_call_graph() {
  let repo = Repo::new();
  repo.write(
    "shapes.php",
    "<?php\ninterface PhpRoot {}\nclass PhpChild implements PhpRoot {}\n",
  );
  repo.write(
    "shapes.rb",
    "class RubyRoot\nend\nclass RubyChild < RubyRoot\nend\n",
  );

  let php_callers = repo.run(&["callers", "PhpRoot", ".", "--rebuild"]);
  assert!(
    php_callers.status.success(),
    "stderr: {}",
    stderr(&php_callers)
  );
  assert!(
    stdout(&php_callers).contains("PhpChild"),
    "expected PhpChild in callers PhpRoot:\n{}",
    stdout(&php_callers)
  );

  let php_callees = repo.run(&["callees", "PhpChild", "."]);
  assert!(
    php_callees.status.success(),
    "stderr: {}",
    stderr(&php_callees)
  );
  assert!(
    stdout(&php_callees).contains("PhpRoot"),
    "expected PhpRoot in callees PhpChild:\n{}",
    stdout(&php_callees)
  );

  let ruby_callers = repo.run(&["callers", "RubyRoot", "."]);
  assert!(
    ruby_callers.status.success(),
    "stderr: {}",
    stderr(&ruby_callers)
  );
  assert!(
    stdout(&ruby_callers).contains("RubyChild"),
    "expected RubyChild in callers RubyRoot:\n{}",
    stdout(&ruby_callers)
  );

  let ruby_callees = repo.run(&["callees", "RubyChild", "."]);
  assert!(
    ruby_callees.status.success(),
    "stderr: {}",
    stderr(&ruby_callees)
  );
  assert!(
    stdout(&ruby_callees).contains("RubyRoot"),
    "expected RubyRoot in callees RubyChild:\n{}",
    stdout(&ruby_callees)
  );
}

#[test]
fn typescript_generic_superclass_resolves_inherited_receiver_call_exact() {
  let repo = Repo::new();
  repo.write("base.ts", "export class Box<T> {\n  save() {}\n}\n");
  repo.write(
    "child.ts",
    "import { Box } from './base';\n\
     export class Child extends Box<string> {}\n\
     export function run(c: Child) {\n\
       c.save();\n\
     }\n",
  );

  let out = repo.run(&["callees", "run", ".", "--json", "--rebuild"]);
  let doc = output_json(&out);
  let matches = doc["matches"].as_array().expect("matches array");
  let save = matches
    .iter()
    .find(|c| {
      c["target"]
        .as_str()
        .is_some_and(|target| target.ends_with("::Box::save"))
    })
    .unwrap_or_else(|| panic!("missing save callee: {doc}"));
  assert_eq!(save["confidence"], "Exact", "{doc}");
}

/// An enum is a type like the others (#346): Rust's error types are mostly enums.
#[test]
fn an_enum_implements_too() {
  let repo = Repo::new();
  repo.write(
    "shape.rs",
    "pub trait Shape {}\npub struct Dot;\nimpl Shape for Dot {}\npub enum Solid { Cube(f64) }\nimpl Shape for Solid {}\n",
  );
  repo.write(
    "Suit.java",
    "interface HasLabel {}\nenum Suit implements HasLabel { HEARTS }\nclass Tag implements HasLabel {}\n",
  );
  // Traits of their names have heirs, and a struct and an enum have none.
  repo.write(
    "solid.rs",
    "pub trait Solid {}\npub trait Dot {}\npub struct Ice;\nimpl Solid for Ice {}\nimpl Dot for Ice {}\n",
  );
  repo.write("Kind.kt", "enum class Kind : HasLabel { A }\n");
  let names = |target: &str| match_names(&repo.run(&["implements", target, ".", "--json"]));
  assert_eq!(names("Shape"), ["Dot", "Solid"]);
  assert_eq!(names("HasLabel"), ["Kind", "Suit", "Tag"]);
}

#[test]
fn a_declared_csharp_enum_is_a_valid_query_target() {
  let repo = Repo::new();
  repo.write("Enums.cs", "namespace P { enum Small : byte { A } }");

  let out = repo.run(&["implements", "P.Small", "Enums.cs", "--json"]);
  assert_eq!(match_names(&out), Vec::<String>::new());
}

#[test]
fn java_enum_is_a_subtype_of_an_interface_it_implements() {
  let repo = Repo::new();
  repo.write(
    "Choice.java",
    "package p; interface Root {} enum Choice implements Root { FIRST }",
  );

  let out = repo.run(&["implements", "p.Root", "Choice.java", "--json"]);
  assert_eq!(match_names(&out), ["Choice"]);
}

#[test]
fn a_generic_superclass_can_come_from_an_object_property() {
  let repo = Repo::new();
  repo.write("a.ts", "export class Box<T> {}");
  repo.write("b.ts", "export class Box<T> {}");
  repo.write(
    "app.ts",
    "import { Box } from './a';\n\
     import { Box as Other } from './b';\n\
     const ns = { Base: Other };\n\
     class ThroughObject extends ns.Base<number> {}\n\
     class Plain extends Box<number> {}\n",
  );

  let local = repo.run(&["implements", "a.Box", ".", "--json"]);
  let aliased = repo.run(&["implements", "b.Box", ".", "--json"]);
  assert_eq!(
    (match_names(&local), match_names(&aliased)),
    (
      vec![String::from("Plain")],
      vec![String::from("ThroughObject")]
    )
  );
}
