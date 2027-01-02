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
  // Its report walks the type, `--kind type` or not: the methods it declares,
  // then the functions that build it.
  for args in [
    &["context", "Foo", "--json", "."][..],
    &["context", "Foo", "--kind", "type", "--json", "."],
  ] {
    let doc = json_of(&r, args);
    assert!(doc.get("candidates").is_none(), "{doc}");
    assert_eq!(target_kind(&doc), "class", "{doc}");
    let entries = doc["report"]["entries"].as_array().unwrap();
    let rows: Vec<(&str, &str)> = entries
      .iter()
      .map(|e| (e["label"].as_str().unwrap(), e["qn"].as_str().unwrap()))
      .collect();
    assert_eq!(
      rows,
      [
        ("target", "model.ts::Foo"),
        ("method (body)", "model.ts::Foo::run"),
        ("dependent (signature)", "app.ts::make"),
      ]
    );
  }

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
fn context_shows_a_class_that_is_built_like_any_other() {
  // The functions that build it used to take the place of its subclasses and
  // methods.
  let r = Repo::new();
  r.write(
    "m.py",
    "class Tax:\n    def pay(self):\n        return 1\n\n\nclass Vat(Tax):\n    pass\n\n\n\
     def make():\n    return Tax()\n\n\ndef owed(t: Tax):\n    return t.pay()\n",
  );
  let out = r.run(&["context", "Tax", "."]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let out = stdout(&out);
  let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("no {s}: {out}"));
  assert!(at("class Vat (m.py:6") < at("method pay (m.py:2"), "{out}");
  assert!(
    at("method pay (m.py:2") < at("dependent (signature)"),
    "{out}"
  );
  assert!(
    at("function make (m.py:10") < at("function owed (m.py:14"),
    "{out}"
  );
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

/// The functions that build a class or call a function are listed up to 50, and a cut
/// is said.
#[test]
fn many_callers_are_listed_or_said_to_be_cut() {
  for (count, listed) in [(25, 25), (60, 50)] {
    let r = Repo::new();
    let make = |i| format!("\n\ndef make{i}():\n    return rate(Tax({i}))\n");
    let makers: String = (0..count).map(make).collect();
    let declared = "class Tax:\n    pass\n\n\ndef rate(tax):\n    return tax\n";
    r.write("m.py", &format!("{declared}{makers}"));
    for (name, label) in [
      ("Tax", "dependent (signature)"),
      ("rate", "direct dependent (signature)"),
    ] {
      let doc = json_of(&r, &["context", name, "--json", "."]);
      let entries = doc["report"]["entries"].as_array().unwrap();
      let callers = entries.iter().filter(|e| e["label"] == label);
      assert_eq!(callers.count(), listed, "{doc}");
      assert_eq!(doc["report"]["truncated"], listed < count, "{doc}");
      let text = stdout(&r.run(&["context", name, "."]));
      let is_said = text.contains("a limit on callers");
      assert_eq!(is_said, listed < count, "{text}");
    }
  }
}
