use std::fs;
use std::path::Path;
use std::process::Command;

fn assert_subtypes(dir: &Path, target: &str, expected: &[&str]) {
  let out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", target, "--json"])
    .arg(dir)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "{target}: {}",
    String::from_utf8_lossy(&out.stderr)
  );
  let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
  let mut names: Vec<_> = report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  assert_eq!(names, expected, "{target}: {report}");
}

#[test]
fn a_base_reference_selects_the_csharp_declaration_with_the_written_arity() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Model.cs"), "namespace p { public class Marker {} public class Base : Marker {} public class Base<T> {} public class Base<T,U> {} public class Leaf : Base {} public class Generic : Base<int> {} public class Pair : Base<int[,], (int, int)> {} }").unwrap();
  assert_subtypes(dir.path(), "p.Marker", &["Base", "Leaf"]);
  assert_subtypes(dir.path(), "p.Base<int>", &["Generic"]);
  assert_subtypes(dir.path(), "p.Base<int,int>", &["Pair"]);
  assert_subtypes(dir.path(), "Base", &["Generic", "Leaf", "Pair"]);
}

#[test]
fn a_generic_qualifier_names_the_nested_base_and_its_enclosing_arity() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Model.cs"), "namespace p { public class Plain {} public class Generic {} public class Outer { public partial class Inner : Plain {} } public class Outer<T> { public partial class Inner : Generic {} } public class A : Outer.Inner {} public class B : global::p.Outer<System.Collections.Generic.List<int>>.Inner {} }").unwrap();
  assert_subtypes(dir.path(), "p.Generic", &["B", "Inner"]);
  assert_subtypes(dir.path(), "p.Plain", &["A", "Inner"]);
  assert_subtypes(dir.path(), "p.Outer<int>.Inner", &["B"]);
  assert_subtypes(dir.path(), "p.Outer.Inner", &["A"]);
  assert_subtypes(dir.path(), "p.Outer", &[]);
}

#[test]
fn an_alias_for_a_constructed_type_preserves_its_type_arguments() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Model.cs"), "using Alias = p.Base<int>; namespace p { public class Base {} public class Base<T> { public class Inner {} } public class AliasChild : Alias {} public class InnerChild : Alias.Inner {} }").unwrap();
  assert_subtypes(dir.path(), "p.Base<int>", &["AliasChild"]);
  assert_subtypes(dir.path(), "p.Base<int>.Inner", &["InnerChild"]);
}

#[test]
fn an_external_generic_target_keeps_its_written_arity() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Child.cs"), "namespace p { public class A : external.Base {} public class B : external.Base<int> {} public class C : external.Base<int,int> {} }").unwrap();
  assert_subtypes(dir.path(), "external.Base<int>", &["B"]);
  assert_subtypes(dir.path(), "external.Base<int,int>", &["C"]);
  assert_subtypes(dir.path(), "external.Base", &["A", "B", "C"]);
}
