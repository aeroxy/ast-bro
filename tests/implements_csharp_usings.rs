use std::{fs, path::Path, process::Command};

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    fs::write(dir.path().join(name), source).unwrap();
  }
  dir
}

fn matches(dir: &Path, target: &str) -> (Vec<String>, usize) {
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", target, "--json"])
    .arg(dir)
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{target}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  let mut names: Vec<_> = report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort_unstable();
  (names, report["ambiguous"].as_array().map_or(0, Vec::len))
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
  assert_eq!(
    matches(dir, target),
    (expected.iter().map(|name| (*name).to_owned()).collect(), 0),
    "{target}"
  );
}

const BASES: &str = "namespace A.N { public class Base {} } namespace B.N { public class Base {} }";

#[test]
fn a_type_alias_target_starts_in_its_declaring_namespace() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "namespace A { using Alias = N.Base; class Child : Alias {} }",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_namespace_alias_target_starts_in_its_declaring_namespace() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "namespace A { using Alias = N; class Child : Alias::Base {} }",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn an_alias_qualifier_reaches_the_namespace_alias_despite_a_same_named_type() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Other.cs",
      "namespace A { public class Alias { public class Base {} } }",
    ),
    (
      "Child.cs",
      "namespace A { using Alias = N; class Child : Alias::Base {} }",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "A.Alias.Base", &[]);
}

#[test]
fn a_namespace_using_target_starts_in_its_declaring_namespace() {
  let d = project(&[
    ("Bases.cs", BASES),
    ("Child.cs", "namespace A { using N; class Child : Base {} }"),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_global_alias_target_bypasses_the_declaring_namespace() {
  let d = project(&[
    (
      "Bases.cs",
      "namespace A.N { public class Base {} } namespace N { public class Base {} }",
    ),
    (
      "Child.cs",
      "namespace A { using Alias = global::N.Base; class Child : Alias {} }",
    ),
  ]);
  assert_matches(d.path(), "global::N.Base", &["Child"]);
  assert_matches(d.path(), "A.N.Base", &[]);
}

#[test]
fn a_directive_target_can_use_an_alias_declared_in_an_outer_scope() {
  let d = project(&[
    ("Bases.cs", BASES),
    ("Child.cs", "namespace A { using Outer = N; namespace Inner { using Alias = Outer::Base; class Child : Alias {} } }"),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_directive_target_ignores_aliases_in_its_own_scope() {
  let d = project(&[
    (
      "Bases.cs",
      "namespace A.N { public class Base {} } namespace B.N { public class Base {} }",
    ),
    (
      "Child.cs",
      "namespace A { using N = global::B.N; using Alias = N.Base; class Child : Alias {} }",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_namespace_alias_preserves_the_path_to_a_type_outside_the_walk() {
  let d = project(&[
    (
      "Bases.cs",
      "namespace A.N { public class Other {} } namespace B.N { public class Base {} }",
    ),
    (
      "Child.cs",
      "namespace A { using Alias = N; class Child : Alias::Base {} }",
    ),
  ]);
  assert_matches(d.path(), "B.N.Base", &[]);
  assert_matches(d.path(), "global::A.N.Base", &["Child"]);
}

const STATIC_BASES: &str = "namespace A { public class Outer { public class Inner {} } public class Outer<T> { public class Inner {} } }";

#[test]
fn a_static_using_can_select_the_generic_containing_type() {
  let d = project(&[
    ("Bases.cs", STATIC_BASES),
    (
      "Child.cs",
      "using static A.Outer<int>; namespace B { class Child : Inner {} }",
    ),
  ]);
  assert_matches(d.path(), "A.Outer<int>.Inner", &["Child"]);
  assert_matches(d.path(), "A.Outer.Inner", &[]);
}

#[test]
fn a_static_using_can_select_the_nongeneric_containing_type() {
  let d = project(&[
    ("Bases.cs", STATIC_BASES),
    (
      "Child.cs",
      "using static A.Outer; namespace B { class Child : Inner {} }",
    ),
  ]);
  assert_matches(d.path(), "A.Outer.Inner", &["Child"]);
  assert_matches(d.path(), "A.Outer<int>.Inner", &[]);
}

#[test]
fn a_static_using_can_target_an_inherited_member_type() {
  let d = project(&[
    ("Bases.cs", "namespace A { public class Parent { public class Level { public class Inner {} } } public class Derived : Parent {} }"),
    ("Child.cs", "using static A.Derived.Level; namespace B { class Child : Inner {} }"),
  ]);
  assert_matches(d.path(), "A.Parent.Level.Inner", &["Child"]);
}

#[test]
fn a_static_using_does_not_import_members_declared_on_an_ancestor() {
  let d = project(&[
    ("Bases.cs", "namespace A { public class Parent { public class Inner {} } public class Derived : Parent {} }"),
    ("Child.cs", "using static A.Derived; namespace B { class Child : Inner {} }"),
  ]);
  assert_matches(d.path(), "A.Parent.Inner", &[]);
}

#[test]
fn a_directive_alias_qualifier_bypasses_a_type_that_shadows_the_alias() {
  let d = project(&[
    ("Bases.cs", BASES),
    ("Child.cs", "namespace A { using Outer = N; namespace Inner { using Qualified = Outer::Base; using Dotted = Outer.Base; public class Outer { public class Base {} } class QualifiedChild : Qualified {} class DottedChild : Dotted {} } }"),
  ]);
  assert_matches(d.path(), "A.N.Base", &["QualifiedChild"]);
  assert_matches(d.path(), "A.Inner.Outer.Base", &["DottedChild"]);
}
