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
     \x20   int Run3(Svc s) { return s?.Inner?.Compute() ?? 0; }\n}\n",
  );
  let callees = ok(r.run(&["callees", "Use.Run", "."]));
  assert!(callees.contains("Null.cs::Svc::Compute"), "{callees}");
  assert!(!callees.contains("s?.Compute"), "{callees}");
  let callers = ok(r.run(&["callers", "Compute", "."]));
  for caller in ["Use::Run ", "Use::Run2", "Use::Run3"] {
    assert!(callers.contains(caller), "{caller}: {callers}");
  }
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
