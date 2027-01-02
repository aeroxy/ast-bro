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

fn query(dir: &Path, target: &str) -> serde_json::Value {
  query_paths(&[dir], target)
}

fn query_paths(paths: &[&Path], target: &str) -> serde_json::Value {
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", target, "--json"])
    .args(paths)
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{target}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
  let result = query(dir, target);
  let mut names: Vec<_> = result["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  assert_eq!(
    (
      names.as_slice(),
      result["ambiguous"].as_array().map_or(0, Vec::len)
    ),
    (expected, 0),
    "{target}: {result}"
  );
}

#[test]
fn a_package_wildcard_imports_the_head_of_a_qualified_base() {
  let d = project(&[
    (
      "dep/Outer.java",
      "package dep; public class Outer { public static class Nested {} }",
    ),
    (
      "other/Outer.java",
      "package other; public class Outer { public static class Nested {} }",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Outer.Nested {}",
    ),
  ]);
  assert_matches(d.path(), "dep.Outer.Nested", &["Child"]);
  assert_matches(d.path(), "other.Outer.Nested", &[]);
}

fn qualified_and_bare_wildcard(import: &str) {
  let d = project(&[
    ("dep/Parent.java", "package dep; public class Parent { public static class Outer { public static class Nested {} } }"),
    ("dep/Owner.java", "package dep; public class Owner extends Parent {}"),
    ("app/Child.java", &format!("package app; {import} public class Child extends Outer.Nested {{}}")),
    ("app/Bare.java", &format!("package app; {import} public class Bare extends Outer {{}}")),
  ]);
  assert_matches(d.path(), "dep.Parent.Outer.Nested", &["Child"]);
  assert_matches(d.path(), "dep.Parent.Outer", &["Bare"]);
}

#[test]
fn a_type_wildcard_imports_a_directly_declared_member_as_the_head() {
  qualified_and_bare_wildcard("import dep.Parent.*;");
}

#[test]
fn a_type_wildcard_excludes_members_inherited_by_its_import_target() {
  let d = project(&[
    ("dep/Parent.java", "package dep; public class Parent { public static class Outer { public static class Nested {} } }"),
    ("dep/Owner.java", "package dep; public class Owner extends Parent {}"),
    ("other/Outer.java", "package other; public class Outer { public static class Nested {} }"),
    ("app/Child.java", "package app; import dep.Owner.*; import other.*; public class Child extends Outer.Nested {}"),
  ]);
  assert_matches(d.path(), "other.Outer.Nested", &["Child"]);
  assert_matches(d.path(), "dep.Parent.Outer.Nested", &[]);
}

#[test]
fn a_static_wildcard_exposes_an_inherited_head_to_bare_and_qualified_references() {
  qualified_and_bare_wildcard("import static dep.Owner.*;");
}

#[test]
fn an_absolute_base_remains_visible_beside_a_wildcard() {
  let d = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    (
      "util/Outer.java",
      "package util; public class Outer { public static class Nested {} }",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends util.Outer.Nested {}",
    ),
  ]);
  assert_matches(d.path(), "util.Outer.Nested", &["Child"]);
}

#[test]
fn an_unresolved_wildcard_does_not_claim_a_known_implicit_platform_type() {
  let d = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    ("p/Object.java", "package p; public class Object {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Object {}",
    ),
  ]);
  assert_matches(d.path(), "java.lang.Object", &["Child"]);
  assert_matches(d.path(), "p.Object", &[]);
}

#[test]
fn unrelated_declarations_do_not_make_an_implicit_platform_type_ambiguous() {
  let d = project(&[
    ("p/Object.java", "package p; public class Object {}"),
    ("q/Object.java", "package q; public class Object {}"),
    (
      "app/Child.java",
      "package app; public class Child extends Object {}",
    ),
  ]);
  assert_matches(d.path(), "java.lang.Object", &["Child"]);
  assert_matches(d.path(), "p.Object", &[]);
  assert_matches(d.path(), "q.Object", &[]);
}

#[test]
fn a_wildcard_candidate_can_conflict_with_an_implicit_platform_type() {
  let d = project(&[
    ("dep/Object.java", "package dep; public class Object {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Object {}",
    ),
  ]);
  let result = query(d.path(), "dep.Object");
  let entries = result["ambiguous"]
    .as_array()
    .unwrap_or_else(|| panic!("{result}"));
  assert_eq!(
    (result["matches"].as_array().unwrap().len(), entries.len()),
    (1, 1)
  );
  assert_eq!(result["matches"][0]["name"], "Child");
  assert_eq!(result["matches"][0]["ambiguous"], true);
  assert_eq!(entries[0]["outside_walk"], true);
  assert_eq!(entries[0]["candidates"][0]["qname"], "dep.Object");
}

#[test]
fn an_implicit_platform_type_can_qualify_an_external_member() {
  let d = project(&[("app/Child.java", "package app; public class Child implements Thread.UncaughtExceptionHandler { public void uncaughtException(Thread t, Throwable e) {} }")]);
  assert_matches(
    d.path(),
    "java.lang.Thread.UncaughtExceptionHandler",
    &["Child"],
  );
}

#[test]
fn an_explicit_type_import_outranks_the_implicit_platform_type() {
  let d = project(&[
    ("dep/Object.java", "package dep; public class Object {}"),
    (
      "app/Child.java",
      "package app; import dep.Object; public class Child extends Object {}",
    ),
  ]);
  assert_matches(d.path(), "dep.Object", &["Child"]);
}

#[test]
fn a_missing_nonplatform_type_can_still_come_from_an_outside_walk_package() {
  let d = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    (
      "other/Unknown.java",
      "package other; public class Unknown {}",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Unknown {}",
    ),
  ]);
  assert_matches(d.path(), "dep.Unknown", &["Child"]);
  assert_matches(d.path(), "other.Unknown", &[]);
}

#[test]
fn a_static_field_import_does_not_hide_a_type_in_the_current_package() {
  let d = project(&[
    (
      "dep/Constants.java",
      "package dep; public class Constants { public static int Base; }",
    ),
    ("app/Base.java", "package app; public class Base {}"),
    (
      "app/Child.java",
      "package app; import static dep.Constants.Base; public class Child extends Base {}",
    ),
  ]);
  assert_matches(d.path(), "app.Base", &["Child"]);
}

#[test]
fn a_static_method_import_does_not_hide_a_type_in_the_current_package() {
  let d = project(&[
    (
      "dep/Factories.java",
      "package dep; public class Factories { public static void Base() {} }",
    ),
    ("app/Base.java", "package app; public class Base {}"),
    (
      "app/Child.java",
      "package app; import static dep.Factories.Base; public class Child extends Base {}",
    ),
  ]);
  assert_matches(d.path(), "app.Base", &["Child"]);
}

#[test]
fn an_explicit_static_type_from_an_outside_walk_owner_keeps_its_spelling() {
  let d = project(&[(
    "app/Child.java",
    "package app; import static dep.Holder.Base; public class Child extends Base {}",
  )]);
  assert_matches(d.path(), "dep.Holder.Base", &["Child"]);
}

#[test]
fn a_static_wildcard_does_not_import_an_inner_class() {
  let d = project(&[
    (
      "dep/Owner.java",
      "package dep; public class Owner { public /* static */ class Base {} }",
    ),
    ("other/Base.java", "package other; public class Base {}"),
    (
      "app/Child.java",
      "package app; import static dep.Owner.*; import other.*; public class Child extends Base {}",
    ),
  ]);
  assert_matches(d.path(), "other.Base", &["Child"]);
  assert_matches(d.path(), "dep.Owner.Base", &[]);
}

#[test]
fn an_ordinary_wildcard_can_import_an_inner_class() {
  let d = project(&[
    ("dep/Owner.java", "package dep; public class Owner { public class Base {} }"),
    ("app/Child.java", "package app; import dep.Owner.*; public class Child extends Base { public Child(dep.Owner owner) { owner.super(); } }"),
  ]);
  assert_matches(d.path(), "dep.Owner.Base", &["Child"]);
}

fn implicit_static(member: &str, holder: &str) {
  let d = project(&[
    ("dep/Holder.java", holder),
    (
      "app/Child.java",
      &format!(
        "package app; import static dep.Holder.*; public class Child extends {member}.Base {{}}"
      ),
    ),
  ]);
  assert_matches(d.path(), &format!("dep.Holder.{member}.Base"), &["Child"]);
}

#[test]
fn a_member_class_of_an_interface_is_implicitly_static() {
  implicit_static(
    "Box",
    "package dep; public interface Holder { class Box { public static class Base {} } }",
  );
}

#[test]
fn a_member_enum_is_implicitly_static() {
  implicit_static(
    "Box",
    "package dep; public class Holder { public enum Box { VALUE; public static class Base {} } }",
  );
}

#[test]
fn a_member_record_is_implicitly_static() {
  implicit_static("Box", "package dep; public class Holder { public record Box(int value) { public static class Base {} } }");
}

#[test]
fn a_member_interface_is_implicitly_static() {
  implicit_static(
    "Box",
    "package dep; public class Holder { public interface Box { class Base {} } }",
  );
}

#[test]
fn a_name_outside_the_platform_catalog_is_not_assumed_to_be_an_implicit_import() {
  let d = project(&[
    (
      "other/Unlisted.java",
      "package other; public class Unlisted {}",
    ),
    (
      "app/Child.java",
      "package app; public class Child extends Unlisted {}",
    ),
  ]);
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "java.lang.Unlisted", "--json"])
    .arg(d.path())
    .output()
    .unwrap();
  assert_eq!(
    output.status.code(),
    Some(2),
    "stdout = {}, stderr = {}",
    String::from_utf8_lossy(&output.stdout),
    String::from_utf8_lossy(&output.stderr)
  );
}

#[test]
fn java_qualified_base_can_reach_an_on_demand_import_outside_the_walk() {
  let dir = project(&[
    (
      "dep/Outer.java",
      "package dep; public class Outer { public static class Nested {} }",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Outer.Nested {}",
    ),
  ]);
  let child = dir.path().join("app/Child.java");
  let doc = query(&child, "dep.Outer.Nested");
  assert_eq!(doc["matches"][0]["name"], "Child", "{doc}");
  assert_eq!(doc["matches"][0]["ambiguous"], true, "{doc}");
  assert_eq!(doc["ambiguous"][0]["outside_walk"], true, "{doc}");
  assert_matches(dir.path(), "dep.Outer.Nested", &["Child"]);
}

#[test]
fn a_walked_java_package_preserves_a_fully_qualified_base_beside_a_wildcard() {
  let dir = project(&[
    ("a/Base.java", "package a; public class Base {}"),
    ("dep/Marker.java", "package dep; public class Marker {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends a.Base {}",
    ),
  ]);
  assert_matches(dir.path(), "a.Base", &["Child"]);
}

#[test]
fn java_platform_type_from_the_module_system_beats_an_unresolved_wildcard() {
  let dir = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends LayerInstantiationException {}",
    ),
  ]);
  assert_matches(
    dir.path(),
    "java.lang.LayerInstantiationException",
    &["Child"],
  );
}

#[test]
fn java_static_import_ignores_a_private_member_type_with_a_public_namesake() {
  let dir = project(&[
    (
      "dep/Constants.java",
      "package dep; public class Constants { private static class Base {} public static final int Base = 1; }",
    ),
    ("app/Base.java", "package app; public class Base {}"),
    (
      "app/Child.java",
      "package app; import static dep.Constants.Base; public class Child extends Base {}",
    ),
  ]);
  assert_matches(dir.path(), "app.Base", &["Child"]);
  assert_matches(dir.path(), "dep.Constants.Base", &[]);
}

#[test]
fn an_unwalked_java_path_and_wildcard_imports_can_both_supply_the_base() {
  let dir = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    ("other/Flag.java", "package other; public class Flag {}"),
    (
      "app/Child.java",
      "package app; import dep.*; import other.*; public class Child extends java.util.ArrayList {}",
    ),
  ]);
  for imported in ["dep.java.util.ArrayList", "other.java.util.ArrayList"] {
    assert_outside_walk_ambiguity(&[dir.path()], "java.util.ArrayList", imported);
  }
}

#[test]
fn a_fully_qualified_external_java_base_resolves_without_a_wildcard() {
  let dir = project(&[(
    "app/Child.java",
    "package app; public class Child extends java.util.ArrayList<String> {}",
  )]);
  assert_matches(dir.path(), "java.util.ArrayList", &["Child"]);
}

#[test]
fn java_deprecated_platform_type_remains_visible_beside_a_wildcard() {
  let dir = project(&[
    ("dep/Marker.java", "package dep; public class Marker {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends ThreadDeath {}",
    ),
  ]);
  assert_matches(dir.path(), "java.lang.ThreadDeath", &["Child"]);
}

#[test]
fn java_keeps_an_omitted_qualifier_uncertain_even_with_capital_letters() {
  let dir = project(&[
    (
      "Build/api/Base.java",
      "package Build.api; public class Base {}",
    ),
    ("dep/Marker.java", "package dep; public class Marker {}"),
    ("other/Flag.java", "package other; public class Flag {}"),
    (
      "app/Child.java",
      "package app; import dep.*; import other.*; public class Child extends Build.api.Base {}",
    ),
  ]);
  let child = dir.path().join("app/Child.java");
  let doc = query(&child, "Build.api.Base");
  assert_eq!(doc["matches"][0]["name"], "Child", "{doc}");
  assert_eq!(doc["matches"][0]["ambiguous"], true, "{doc}");
  assert_eq!(doc["ambiguous"][0]["outside_walk"], true, "{doc}");
  assert_matches(dir.path(), "Build.api.Base", &["Child"]);
}

#[test]
fn java_keeps_an_omitted_on_demand_head_uncertain_even_when_it_is_lowercase() {
  let dir = project(&[
    (
      "dep/outer.java",
      "package dep; public class outer { public static class Nested {} }",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends outer.Nested {}",
    ),
  ]);
  let child = dir.path().join("app/Child.java");
  let doc = query(&child, "dep.outer.Nested");
  assert_eq!(doc["matches"][0]["name"], "Child", "{doc}");
  assert_eq!(doc["matches"][0]["ambiguous"], true, "{doc}");
  assert_eq!(doc["ambiguous"][0]["outside_walk"], true, "{doc}");
  assert_matches(dir.path(), "dep.outer.Nested", &["Child"]);
}

#[test]
fn a_walked_java_package_marker_does_not_bind_an_unwalked_base() {
  let dir = project(&[
    (
      "dep/known.java",
      "package dep; public class known { public static class api { public static class Base {} } }",
    ),
    (
      "known/api/Marker.java",
      "package known.api; public class Marker {}",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends known.api.Base { dep.known.api.Base control = this; }",
    ),
  ]);
  let child = dir.path().join("app/Child.java");
  let marker = dir.path().join("known/api/Marker.java");

  assert_outside_walk_ambiguity(&[&child, &marker], "known.api.Base", "dep.known.api.Base");
  assert_matches(dir.path(), "dep.known.api.Base", &["Child"]);
}

#[test]
fn a_java_qualifier_can_name_an_unwalked_imported_type() {
  let dir = project(&[
    (
      "dep/java.java",
      "package dep; public class java { public static class Base {} }",
    ),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends java.Base { dep.java.Base control = this; }",
    ),
  ]);
  let child = dir.path().join("app/Child.java");

  assert_outside_walk_ambiguity(&[&child], "java.Base", "dep.java.Base");
  assert_matches(dir.path(), "dep.java.Base", &["Child"]);
}

fn assert_outside_walk_ambiguity(paths: &[&Path], written: &str, imported: &str) {
  for target in [written, imported] {
    let doc = query_paths(paths, target);
    let matches = doc["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{target}: {doc}");
    assert_eq!(matches[0]["name"], "Child", "{target}: {doc}");
    assert_eq!(matches[0]["ambiguous"], true, "{target}: {doc}");
    let ambiguity = doc["ambiguous"]
      .as_array()
      .unwrap_or_else(|| panic!("{target}: {doc}"));
    assert_eq!(ambiguity.len(), 1, "{target}: {doc}");
    assert_eq!(ambiguity[0]["name"], "Child", "{target}: {doc}");
    assert_eq!(ambiguity[0]["base"], written, "{target}: {doc}");
    assert_eq!(ambiguity[0]["outside_walk"], true, "{target}: {doc}");
  }
}
