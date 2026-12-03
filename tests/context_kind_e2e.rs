//! `context --kind callable|type` (#192). A function and a type can share
//! one qualified name, which no suffix tells apart: Kotlin's `fun Job()`
//! beside `interface Job`, a TS interface merged with a function, C++'s
//! `struct stat` beside `stat()`. `--kind` picks one, and the note says so.
//! A class reached through its constructions is one definition, not two.

mod common;

use common::{stderr, stdout, Repo};

fn json_of(r: &Repo, args: &[&str]) -> serde_json::Value {
  let out = r.run(args);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  serde_json::from_str(&stdout(&out)).expect("JSON payload")
}

/// The entry for the declaration the report is about.
fn target(doc: &serde_json::Value) -> &serde_json::Value {
  doc["report"]["entries"]
    .as_array()
    .unwrap()
    .iter()
    .find(|e| e["label"] == "target")
    .unwrap_or_else(|| panic!("no target entry: {doc}"))
}

/// The kind of the declaration the report is about.
fn target_kind(doc: &serde_json::Value) -> String {
  target(doc)["kind"].as_str().unwrap_or_default().to_string()
}

/// Kotlin's factory-function idiom: `fun Job()` builds the `interface Job`
/// it shares a file, a package and so a qualified name with.
fn kotlin_pair() -> Repo {
  let r = Repo::new();
  r.write(
    "Job.kt",
    "package app\n\ninterface Job {\n    fun cancel()\n}\n\n\
     fun Job(): Job = object : Job {\n    override fun cancel() {}\n}\n",
  );
  r.write("Main.kt", "package app\n\nfun start(): Job = Job()\n");
  r
}

#[test]
fn a_shared_qualified_name_points_at_kind_not_a_suffix() {
  let r = kotlin_pair();
  let out = r.run(&["context", "Job", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let err = stderr(&out);
  assert!(
    err.contains("# note: 'Job' matched 2 symbols; showing 'Job.kt::app::Job' (callable)."),
    "{err}"
  );
  assert!(err.contains("pass --kind type to see it."), "{err}");
  // No suffix can reach the other one, so the note must not suggest it.
  assert!(!err.contains("more specific suffix"), "{err}");

  let doc = json_of(&r, &["context", "Job", "--json", "."]);
  assert_eq!(
    doc["candidates"],
    serde_json::json!([
      {"qualified_name": "Job.kt::app::Job", "kind": "callable"},
      {"qualified_name": "Job.kt::app::Job", "kind": "type"},
    ]),
    "{doc}"
  );
  assert_eq!(target_kind(&doc), "function", "{doc}");
}

#[test]
fn kind_picks_either_half_of_the_pair() {
  let r = kotlin_pair();
  let out = r.run(&["context", "Job", "--kind", "type", "--json", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(!stderr(&out).contains("# note"), "{}", stderr(&out));
  let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
  assert_eq!(target_kind(&doc), "interface", "{doc}");
  assert!(doc.get("candidates").is_none(), "{doc}");
  // The interface's own declaration, not the function sharing its qn.
  assert_eq!(target(&doc)["line"], 3, "{doc}");
  assert!(
    target(&doc)["body"]
      .as_str()
      .is_some_and(|b| b.starts_with("interface Job")),
    "{doc}"
  );

  let doc = json_of(&r, &["context", "Job", "--kind", "callable", "--json", "."]);
  assert_eq!(target_kind(&doc), "function", "{doc}");
  assert!(doc.get("candidates").is_none(), "{doc}");
  assert_eq!(target(&doc)["line"], 7, "{doc}");
  assert!(
    target(&doc)["body"]
      .as_str()
      .is_some_and(|b| b.starts_with("fun Job()")),
    "{doc}"
  );
}

#[test]
fn a_plain_class_is_one_definition() {
  // `new Foo()` targets the class's qn, so `Foo` also matches on the
  // function side; that is the class itself, not a second candidate.
  let r = Repo::new();
  r.write(
    "model.ts",
    "export class Foo {\n  run(): number { return 1; }\n}\n",
  );
  r.write(
    "app.ts",
    "import { Foo } from './model';\nexport function make(): Foo { return new Foo(); }\n",
  );
  let out = r.run(&["context", "Foo", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(!stderr(&out).contains("# note"), "{}", stderr(&out));
  let doc = json_of(&r, &["context", "Foo", "--json", "."]);
  assert!(doc.get("candidates").is_none(), "{doc}");

  // `--kind type` walks the type, its methods included.
  let doc = json_of(&r, &["context", "Foo", "--kind", "type", "--json", "."]);
  assert_eq!(target_kind(&doc), "class", "{doc}");
  assert!(
    doc["report"]["entries"]
      .as_array()
      .unwrap()
      .iter()
      .any(|e| e["label"].as_str().is_some_and(|l| l.starts_with("method"))),
    "{doc}"
  );

  // No function is declared under that name.
  let out = r.run(&["context", "Foo", "--kind", "callable", "."]);
  assert_eq!(out.status.code(), Some(2), "stdout: {}", stdout(&out));
  assert!(stdout(&out).is_empty(), "{}", stdout(&out));
  let err = stderr(&out);
  assert!(
    err.contains("no callable matches 'Foo'; it names a type here"),
    "{err}"
  );
  assert!(err.contains("--kind type"), "{err}");
}

#[test]
fn different_qualified_names_still_point_at_a_suffix() {
  let r = Repo::new();
  r.write("a.py", "def run():\n    return 1\n");
  r.write("b.py", "def run():\n    return 2\n");
  let out = r.run(&["context", "run", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  assert!(
    stderr(&out).contains(
      "# note: 'run' matched 2 symbols; showing 'a.py::run'. Use a more specific suffix (e.g. 'Type.method') to pick another."
    ),
    "{}",
    stderr(&out)
  );

  // A rejected `--kind` owes the error envelope like any other rejection.
  let out = r.run(&["context", "run", "--kind", "type", "--json", "."]);
  assert_eq!(out.status.code(), Some(2), "stdout: {}", stdout(&out));
  assert!(stdout(&out).is_empty(), "{}", stdout(&out));
  let envelope = stderr(&out)
    .lines()
    .find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .unwrap_or_else(|| panic!("no error envelope: {}", stderr(&out)));
  assert_eq!(envelope["kind"], "symbol_not_found", "{envelope}");
  assert_eq!(
    envelope["detail"], "no type matches 'run'; it names a callable here",
    "{envelope}"
  );
}

#[test]
fn an_unknown_kind_is_rejected() {
  let r = kotlin_pair();
  let out = r.run(&["context", "Job", "--kind", "banana", "."]);
  assert_eq!(out.status.code(), Some(2), "stdout: {}", stdout(&out));
  assert!(stdout(&out).is_empty(), "{}", stdout(&out));
  assert!(
    stderr(&out).contains("possible values: callable, type"),
    "{}",
    stderr(&out)
  );
}
