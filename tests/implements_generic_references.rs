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

#[test]
fn the_qualifier_uses_the_same_namespace_search_as_a_bare_type() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Types.cs"), "namespace A { public class Outer { public class Base {} } }\nnamespace N { public class Outer { public class Base {} } }").unwrap();
  fs::write(dir.path().join("Children.cs"), "using Outer = A.Outer;\nnamespace N { public class Local : Outer.Base {} }\nnamespace N.Inner {\n using Outer = A.Outer;\n public class Aliased : Outer.Base {}\n public class Anchored : global::N.Outer.Base {}\n}").unwrap();
  assert_subtypes(dir.path(), "N.Outer.Base", &["Anchored", "Local"]);
  assert_subtypes(dir.path(), "A.Outer.Base", &["Aliased"]);
}

#[test]
fn an_enclosing_lexical_type_selects_the_qualified_generic_owner() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(
    dir.path().join("Types.cs"),
    "namespace A { public class Outer { public class Base {} } }",
  )
  .unwrap();
  fs::write(dir.path().join("Scope.cs"), "using Outer = A.Outer;\nnamespace N {\n public class Container { public class Outer<T> { public class Base {} } public class Child : Outer<int>.Base {} }\n}").unwrap();
  assert_subtypes(dir.path(), "N.Container.Outer<int>.Base", &["Child"]);
  assert_subtypes(dir.path(), "A.Outer.Base", &[]);
}

#[test]
fn a_qualifier_bound_to_a_namespace_stops_at_that_namespace() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Types.cs"), "namespace A { public class Outer { public class Base {} } }\nnamespace N.Outer { public class Base {} }").unwrap();
  fs::write(
    dir.path().join("Scope.cs"),
    "using Outer = A.Outer;\nnamespace N { public class Child : Outer.Base {} }",
  )
  .unwrap();
  assert_subtypes(dir.path(), "N.Outer.Base", &["Child"]);
  assert_subtypes(dir.path(), "A.Outer.Base", &[]);
}

#[test]
fn an_alias_for_a_nongeneric_type_leaves_generic_references_to_the_imported_type() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Types.cs"), "namespace P { public class Target { public class Inner {} } }\nnamespace G { public class Base<T> { public class Inner {} } }").unwrap();
  fs::write(dir.path().join("Scope.cs"), "using Base = P.Target;\nusing G;\nnamespace N { public class Bare : Base {} public class Nested : Base.Inner {} public class Generic : Base<int> {} public class GenericNested : Base<int>.Inner {} }").unwrap();
  assert_subtypes(dir.path(), "P.Target", &["Bare"]);
  assert_subtypes(dir.path(), "P.Target.Inner", &["Nested"]);
  assert_subtypes(dir.path(), "G.Base<int>", &["Generic"]);
  assert_subtypes(dir.path(), "G.Base<int>.Inner", &["GenericNested"]);
}

#[test]
fn a_bound_qualifier_does_not_fall_through_when_its_nested_member_is_missing() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("Scopes.cs"), "using Outer = A.Outer;\nnamespace A { public class Outer { public class Missing {} } }\nnamespace N { public class Outer {} public class Child : Outer.Missing {} }").unwrap();
  assert_subtypes(dir.path(), "A.Outer.Missing", &[]);
  assert_subtypes(dir.path(), "N.Outer.Missing", &["Child"]);
}

#[test]
fn a_csharp_global_query_requires_the_complete_external_namespace() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(
    dir.path().join("Scopes.cs"),
    "using Alias = global::Ext.Root;\npublic class A : global::Ext.Root {} public class B : global::P.Ext.Root {} public class C : Alias {}",
  )
  .unwrap();
  assert_subtypes(dir.path(), "global::Ext.Root", &["A", "C"]);
  assert_subtypes(dir.path(), "global::P.Ext.Root", &["B"]);
}

#[test]
fn a_nested_type_inside_a_generic_can_be_queried_without_enclosing_type_arguments() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(
    dir.path().join("Types.cs"),
    "namespace P; public class B<T> { public class N {} } public class E : B<int>.N {}",
  )
  .unwrap();
  assert_subtypes(dir.path(), "P.B.N", &["E"]);
  assert_subtypes(dir.path(), "B.N", &["E"]);
  assert_subtypes(dir.path(), "P.B<T>.N", &["E"]);
  assert_subtypes(dir.path(), "N", &["E"]);
}

#[test]
fn distinct_csharp_generic_arities_are_not_merged_as_same_type() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(
    dir.path().join("Types.cs"),
    "namespace P {\n\
      public interface IPlain {}\n\
      public interface IGeneric {}\n\
      public class Box : IPlain {}\n\
      public class Box<T> : IGeneric {}\n\
      public class Outer { public class Inner : IPlain {} }\n\
      public class Outer<T> { public class Inner : IGeneric {} }\n\
    }",
  )
  .unwrap();
  fs::write(
    dir.path().join("Children.cs"),
    "#if FEATURE\n\
    using BoxAlias = P.Box;\n\
    using InnerAlias = P.Outer.Inner;\n\
    #else\n\
    using BoxAlias = P.Box<int>;\n\
    using InnerAlias = P.Outer<int>.Inner;\n\
    #endif\n\
    namespace App {\n\
      public class PlainChild : P.Box {}\n\
      public class GenericChild : P.Box<int> {}\n\
      public class AmbiguousBox : BoxAlias {}\n\
      public class AmbiguousInner : InnerAlias {}\n\
    }",
  )
  .unwrap();

  let query = |target: &str| -> (Vec<String>, Vec<String>) {
    let out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
      .args(["implements", target, "--json"])
      .arg(dir.path())
      .output()
      .unwrap();
    assert!(
      out.status.success(),
      "{target}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut definite: Vec<String> = report["matches"]
      .as_array()
      .unwrap()
      .iter()
      .filter(|m| !m["ambiguous"].as_bool().unwrap_or(false))
      .map(|m| m["name"].as_str().unwrap().to_owned())
      .collect();
    let mut ambiguous: Vec<String> = report["matches"]
      .as_array()
      .unwrap()
      .iter()
      .filter(|m| m["ambiguous"].as_bool().unwrap_or(false))
      .map(|m| m["name"].as_str().unwrap().to_owned())
      .collect();
    definite.sort_unstable();
    ambiguous.sort_unstable();
    (definite, ambiguous)
  };

  // Even when querying `P.Box` (which covers both `Box` and `Box<T>` as roots),
  // `AmbiguousBox` must stay Ambiguous because `Box` (arity 0) and `Box<T>` (arity 1)
  // are distinct types and must NOT merge into `BaseRef::SameType`.
  let (def, amb) = query("P.Box");
  assert_eq!(def, ["GenericChild", "PlainChild"]);
  assert_eq!(amb, ["AmbiguousBox"]);

  let (def, amb) = query("P.Box<int>");
  assert_eq!(def, ["GenericChild"]);
  assert_eq!(amb, ["AmbiguousBox"]);

  let (def, amb) = query("P.IPlain");
  assert_eq!(def, ["Box", "Inner", "PlainChild"]);
  assert_eq!(amb, ["AmbiguousBox", "AmbiguousInner"]);

  let (def, amb) = query("P.IGeneric");
  assert_eq!(def, ["Box", "GenericChild", "Inner"]);
  assert_eq!(amb, ["AmbiguousBox", "AmbiguousInner"]);

  // Nested types with the same qname `P.Outer.Inner` and own arity 0 inside
  // `Outer` vs `Outer<T>` have distinct enclosing arities and must NOT merge.
  let (def, amb) = query("P.Outer<int>.Inner");
  assert!(def.is_empty(), "{def:?}");
  assert_eq!(amb, ["AmbiguousInner"]);
}
