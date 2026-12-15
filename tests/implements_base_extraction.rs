mod common;

use common::{stderr, Repo};
use serde_json::{json, Value};
use std::process::Output;

fn output_json(out: &Output) -> Value {
  assert!(out.status.success(), "{}", stderr(out));
  serde_json::from_slice(&out.stdout).unwrap()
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
     class Qualified extends ns.Box /* argument */ <number> implements /* interface */ Gate<number> {}\n",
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
        Some("Simple" | "Nested" | "Qualified")
      )
    })
    .map(|row| (&row["name"], &row["bases"]))
    .collect();
  assert_eq!(
    rows,
    [
      (&json!("Simple"), &json!(["Box<number>"])),
      (&json!("Nested"), &json!(["Box<ReadonlyArray<number>>"])),
      (
        &json!("Qualified"),
        &json!(["ns.Box<number>", "Gate<number>"])
      ),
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
fn implements_byte_does_not_match_an_enum_with_byte_storage() {
  let repo = Repo::new();
  repo.write("Enums.cs", "namespace P { enum Small : byte { A } }");

  let out = repo.run(&["implements", "byte", "Enums.cs", "--json"]);
  assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn implements_long_does_not_match_an_enum_with_long_storage() {
  let repo = Repo::new();
  repo.write("Enums.cs", "namespace P { enum Big : long { A } }");

  let out = repo.run(&["implements", "long", "Enums.cs", "--json"]);
  assert_eq!(out.status.code(), Some(2), "{out:?}");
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
