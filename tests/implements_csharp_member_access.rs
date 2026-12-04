use std::{fs, path::Path, process::Command};

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
  }
  dir
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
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
    .map(|entry| entry["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  assert_eq!(
    (
      names.as_slice(),
      report["ambiguous"].as_array().map_or(0, Vec::len)
    ),
    (expected, 0),
    "{target}: {report}"
  );
}

const ALTERNATIVE: &str = "namespace Types { public class Base {} }";
const LEXICAL_REFERENCE: &str =
  "namespace App { using Types; public class Outer : Dep.Ancestor { class Child : Base {} } }";

fn selected_base_within_one_project(modifiers: &str, selected: &str, other: &str) {
  let d = project(&[
    ("Assembly.csproj", "<Project />"),
    (
      "dep/Ancestor.cs",
      &format!("namespace Dep {{ public class Ancestor {{ {modifiers} class Base {{}} }} }}"),
    ),
    ("app/Base.cs", ALTERNATIVE),
    ("app/Child.cs", LEXICAL_REFERENCE),
  ]);
  assert_matches(d.path(), selected, &["Child"]);
  assert_matches(d.path(), other, &[]);
}

fn selected_base_across_two_projects(modifiers: &str, selected: &str, other: &str) {
  let d = project(&[
    ("dep/Dep.csproj", "<Project />"),
    ("app/App.csproj", "<Project><ItemGroup><ProjectReference Include=\"../dep/Dep.csproj\" /></ItemGroup></Project>"),
    ("dep/Ancestor.cs", &format!("namespace Dep {{ public class Ancestor {{ {modifiers} class Base {{}} }} }}")),
    ("app/Base.cs", ALTERNATIVE),
    ("app/Child.cs", LEXICAL_REFERENCE),
  ]);
  assert_matches(d.path(), selected, &["Child"]);
  assert_matches(d.path(), other, &[]);
}

#[test]
fn a_private_nested_base_from_an_ancestor_does_not_hide_an_imported_type() {
  selected_base_within_one_project("private", "Types.Base", "Dep.Ancestor.Base");
}

#[test]
fn a_default_private_nested_base_from_an_ancestor_does_not_hide_an_imported_type() {
  selected_base_within_one_project("", "Types.Base", "Dep.Ancestor.Base");
}

#[test]
fn a_private_nested_base_is_visible_in_the_type_that_declares_it() {
  let d = project(&[(
    "Holder.cs",
    "public class Holder { private class Base {} private class Child : Base {} }",
  )]);
  assert_matches(d.path(), "Holder.Base", &["Child"]);
}

#[test]
fn a_protected_nested_base_is_visible_in_an_enclosing_derived_type() {
  selected_base_within_one_project("protected", "Dep.Ancestor.Base", "Types.Base");
}

#[test]
fn a_protected_type_qualifier_requires_a_derived_lexical_scope() {
  let d = project(&[
    ("Ancestor.cs", "public class Ancestor { protected class Base {} }"),
    ("Outer.cs", "public class Outer : Ancestor { class Inside : Outer.Base {} } class Outside : Outer.Base {}"),
  ]);
  assert_matches(d.path(), "Ancestor.Base", &["Inside"]);
}

#[test]
fn an_internal_nested_base_is_visible_across_namespaces_in_one_project() {
  selected_base_within_one_project("internal", "Dep.Ancestor.Base", "Types.Base");
}

#[test]
fn an_internal_nested_base_does_not_hide_an_import_across_projects() {
  selected_base_across_two_projects("internal", "Types.Base", "Dep.Ancestor.Base");
}

#[test]
fn a_protected_internal_nested_base_is_visible_to_a_derived_type_in_another_project() {
  selected_base_across_two_projects("protected internal", "Dep.Ancestor.Base", "Types.Base");
}

#[test]
fn a_protected_internal_nested_base_is_visible_to_an_unrelated_type_in_the_same_project() {
  let d = project(&[
    ("Assembly.csproj", "<Project />"),
    (
      "Ancestor.cs",
      "namespace Dep { public class Ancestor { protected internal class Base {} } }",
    ),
    (
      "Child.cs",
      "namespace App { class Child : Dep.Ancestor.Base {} }",
    ),
  ]);
  assert_matches(d.path(), "Dep.Ancestor.Base", &["Child"]);
}

#[test]
fn a_private_protected_nested_base_is_visible_to_a_derived_type_in_its_project() {
  selected_base_within_one_project("private protected", "Dep.Ancestor.Base", "Types.Base");
}

#[test]
fn a_private_protected_nested_base_does_not_hide_an_import_across_projects() {
  selected_base_across_two_projects("private protected", "Types.Base", "Dep.Ancestor.Base");
}

#[test]
fn a_derived_interface_can_reach_an_implicitly_public_nested_base() {
  let d = project(&[
    (
      "Base.cs",
      "namespace Dep { public interface IAncestor { class Base {} } }",
    ),
    (
      "Child.cs",
      "namespace App { public interface IOuter : Dep.IAncestor { class Child : Base {} } }",
    ),
  ]);
  assert_matches(d.path(), "Dep.IAncestor.Base", &["Child"]);
}

#[test]
fn a_derived_interface_cannot_reach_a_private_nested_base() {
  let d = project(&[
    ("Base.cs", "namespace Dep { public interface IAncestor { private class Base {} } }"),
    ("Alternative.cs", ALTERNATIVE),
    ("Child.cs", "namespace App { using Types; public interface IOuter : Dep.IAncestor { class Child : Base {} } }"),
  ]);
  assert_matches(d.path(), "Types.Base", &["Child"]);
  assert_matches(d.path(), "Dep.IAncestor.Base", &[]);
}

#[test]
fn a_class_does_not_inherit_nested_types_through_implemented_interfaces() {
  let d = project(&[
    (
      "Base.cs",
      "namespace Dep { public interface IAncestor { class Base {} } }",
    ),
    ("Alternative.cs", ALTERNATIVE),
    (
      "Child.cs",
      "namespace App { using Types; public class Outer : Dep.IAncestor { class Child : Base {} } }",
    ),
  ]);
  assert_matches(d.path(), "Types.Base", &["Child"]);
  assert_matches(d.path(), "Dep.IAncestor.Base", &[]);
}

#[test]
fn an_inaccessible_intermediate_member_does_not_hide_an_accessible_ancestor_member() {
  let d = project(&[
    ("Base.cs", "namespace Dep { public class Ancestor { public class Base {} } public class Intermediate : Ancestor { private new class Base {} } }"),
    ("Child.cs", "namespace App { public class Outer : Dep.Intermediate { class Child : Base {} } }"),
  ]);
  assert_matches(d.path(), "Dep.Ancestor.Base", &["Child"]);
  assert_matches(d.path(), "Dep.Intermediate.Base", &[]);
}

#[test]
fn a_private_nested_type_does_not_enter_scope_through_a_static_using() {
  let d = project(&[
    (
      "Owner.cs",
      "namespace Dep { public class Owner { private class Base {} } }",
    ),
    ("Alternative.cs", ALTERNATIVE),
    (
      "Child.cs",
      "using static Dep.Owner; using Types; public class Child : Base {}",
    ),
  ]);
  assert_matches(d.path(), "Types.Base", &["Child"]);
  assert_matches(d.path(), "Dep.Owner.Base", &[]);
}

#[test]
fn a_protected_internal_nested_type_requires_one_of_its_access_domains() {
  let d = project(&[
    ("dep/Dep.csproj", "<Project />"),
    ("app/App.csproj", "<Project><ItemGroup><ProjectReference Include=\"../dep/Dep.csproj\" /></ItemGroup></Project>"),
    ("dep/Ancestor.cs", "namespace Dep { public class Ancestor { internal protected class Base {} } }"),
    ("app/Alternative.cs", ALTERNATIVE),
    ("app/Child.cs", "using static Dep.Ancestor; using Types; public class Child : Base {}"),
  ]);
  assert_matches(d.path(), "Types.Base", &["Child"]);
  assert_matches(d.path(), "Dep.Ancestor.Base", &[]);
}
