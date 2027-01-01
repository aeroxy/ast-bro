//! C# shapes the call graph and `implements` read wrong (#185): a call
//! through `?.` and a base written with constructor arguments.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// `s?.Compute()` is a call to `Compute` on `s`, not to something named
/// `s?.Compute`, and a chain of them reads as the member chain it is.
#[test]
fn a_null_conditional_call_names_its_member() {
  let r = Repo::new();
  r.write(
    "Null.cs",
    "class Svc { public Svc Inner; public int Compute() { return 1; } }\nclass Use {\n\
     \x20   int Run(Svc s) { return s?.Compute() ?? 0; }\n\
     \x20   int Run2(Svc s) { return s!.Compute(); }\n\
     \x20   int Run3(Svc s) { return s?.Inner?.Compute() ?? 0; }\n\
     \x20   int Run4() { return Get(\"a?.b\")?.Compute() ?? 0; }\n\
     \x20   int Run5(System.Func<int>[] actions) { return actions?[0]() ?? 0; }\n\
     \x20   Svc Get(string k) { return null; }\n}\n",
  );
  let callees = ok(r.run(&["callees", "Use.Run", "."]));
  assert!(callees.contains("Null.cs::Svc::Compute"), "{callees}");
  assert!(!callees.contains("s?.Compute"), "{callees}");
  let callers = ok(r.run(&["callers", "Compute", "."]));
  for caller in ["Use::Run ", "Use::Run2", "Use::Run3", "Use::Run4"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
  // A `?.` inside a string literal stays as written in the receiver, and a
  // call through an element binding is still a call site.
  let json: serde_json::Value =
    serde_json::from_str(&ok(r.run(&["map", "Null.cs", "--json"]))).unwrap();
  let calls_of = |name: &str| {
    json["files"][0]["declarations"][1]["children"]
      .as_array()
      .unwrap()
      .iter()
      .find(|d| d["name"] == name)
      .unwrap()["calls"]
      .as_array()
      .cloned()
      .unwrap_or_default()
  };
  let run4 = calls_of("Run4");
  assert!(
    run4.iter().any(|c| c["receiver"] == "Get(\"a?.b\")"),
    "{run4:?}"
  );
  let run5 = calls_of("Run5");
  assert!(run5.iter().any(|c| c["name"] == "actions?[0]"), "{run5:?}");
}

/// A base written with constructor arguments, by a record or a class with a
/// primary constructor, is the type alone.
#[test]
fn a_base_with_constructor_arguments_is_the_type() {
  let r = Repo::new();
  r.write(
    "Types.cs",
    "public class Base(string n) { }\npublic record Person(string Name) : Base(Name);\n\
     public class Worker(int id) : Base(id.ToString()) { }\n",
  );
  let implementors = ok(r.run(&["implements", "Base", "."]));
  assert!(
    implementors.contains("record Person") && implementors.contains("class Worker"),
    "{implementors}"
  );
  let ancestors = ok(r.run(&["callees", "Worker", "."]));
  assert!(ancestors.contains("class Base"), "{ancestors}");
  assert!(!ancestors.contains("external"), "{ancestors}");
}

/// The outline shortens a long arrow body, and a character may stand where the
/// cut would be (#353).
#[test]
fn a_long_arrow_body_is_cut_after_a_whole_character() {
  let r = Repo::new();
  let units = ["é", "漢", "ab漢", "😀", "a😀"];
  let property =
    |(i, unit): (usize, &&str)| format!("    public string P{i} => \"{}\";\n", unit.repeat(40));
  let properties: String = units.iter().enumerate().map(property).collect();
  r.write("G.cs", &format!("class G {{\n{properties}}}\n"));
  let map = ok(r.run(&["map", "G.cs", "--no-lines"]));
  assert_eq!(map.matches("...").count(), units.len(), "{map}");
  ok(r.run(&["callers", "G", "."]));
}
