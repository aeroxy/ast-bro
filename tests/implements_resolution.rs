use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
  }
  dir
}

fn query(dir: &Path, target: &str, paths: &[&str], direct: bool) -> (Option<i32>, Value) {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_ast-bro"));
  cmd
    .current_dir(dir)
    .args(["implements", target, "--json"])
    .args(paths);
  if direct {
    cmd.arg("--direct");
  }
  let out = cmd.output().unwrap();
  let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
    panic!(
      "{target}: {error}: {}",
      String::from_utf8_lossy(&out.stderr)
    )
  });
  (out.status.code(), body)
}

fn match_names(body: &Value) -> Vec<&str> {
  let mut names: Vec<_> = body["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  names
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
  let (code, body) = query(dir, target, &["."], false);
  assert_eq!(
    (code, match_names(&body).as_slice()),
    (Some(0), expected),
    "{target}: {body}"
  );
}

#[test]
fn java_on_demand_import_beats_an_unrelated_walked_class() {
  let dir = project(&[
    ("wrong/Root.java", "package wrong; public class Root {}"),
    (
      "app/Child.java",
      "package app; import dep.*; public class Child extends Root {}",
    ),
  ]);
  assert_matches(dir.path(), "wrong.Root", &[]);
  assert_matches(dir.path(), "dep.Root", &["Child"]);
}

#[test]
fn java_implicit_lang_import_leaves_an_unrelated_class_unselected() {
  let dir = project(&[
    ("p/Object.java", "package p; public class Object {}"),
    (
      "app/Child.java",
      "package app; public class Child extends Object {}",
    ),
  ]);
  assert_matches(dir.path(), "p.Object", &[]);
  assert_matches(dir.path(), "java.lang.Object", &["Child"]);
}

fn repeated_partial_types() -> tempfile::TempDir {
  project(&[
    ("P.csproj", "<Project />"),
    ("A.cs", "interface IRoot {} partial class Split : IRoot {} partial interface ISplit : IRoot {}"),
    ("B.cs", "partial class Split : IRoot {} partial interface ISplit : IRoot {} class Leaf : Split {} interface ILeaf : ISplit {}"),
  ])
}

#[test]
fn repeated_partial_base_clauses_report_each_type_once_in_direct_results() {
  let dir = repeated_partial_types();
  let (code, body) = query(dir.path(), "IRoot", &["."], true);
  assert_eq!(
    (code, match_names(&body)),
    (Some(0), vec!["ISplit", "Split"]),
    "{body}"
  );
}

#[test]
fn repeated_partial_base_clauses_report_each_type_and_its_children_once() {
  let dir = repeated_partial_types();
  assert_matches(dir.path(), "IRoot", &["ILeaf", "ISplit", "Leaf", "Split"]);
}

fn ties_between_target_roots() -> tempfile::TempDir {
  project(&[
    ("first/p/Base.java", "package p; public class Base {}"),
    ("second/p/Base.java", "package p; public class Base {}"),
    (
      "referring/q/Base.java",
      "package q; class Base extends p.Base {}",
    ),
    (
      "referring/q/Leaf.java",
      "package q; class Leaf extends Base {}",
    ),
  ])
}

fn assert_reported_root_tie(target: &str, direct: bool, names: &[&str]) {
  let dir = ties_between_target_roots();
  let (code, body) = query(dir.path(), target, &["."], direct);
  let entries = body["ambiguous"].as_array();
  let omitted = entries.and_then(|entries| entries.first());
  assert_eq!(
    (
      code,
      match_names(&body).as_slice(),
      omitted.map(|entry| &entry["base"]),
      entries.map(Vec::len)
    ),
    (Some(0), names, Some(&json!("p.Base")), Some(1)),
    "{body}"
  );
  assert_eq!(
    omitted.unwrap()["candidates"].as_array().unwrap().len(),
    2,
    "{body}"
  );
}

#[test]
fn omitted_edge_still_matters_when_its_subtype_is_another_direct_target() {
  assert_reported_root_tie("Base", true, &["Leaf"]);
}

#[test]
fn omitted_edge_still_matters_when_its_subtype_is_another_transitive_target() {
  assert_reported_root_tie("Base", false, &["Leaf"]);
}

#[test]
fn qualified_query_reports_the_same_omitted_edge() {
  assert_reported_root_tie("p.Base", false, &[]);
}

fn external_suffix_overlap() -> tempfile::TempDir {
  project(&[
    (
      "First.java",
      "package app; import codec.Base; class First extends Base {}",
    ),
    (
      "Second.java",
      "package app; import one.codec.Base; class Second extends Base {}",
    ),
    (
      "Third.java",
      "package app; import two.codec.Base; class Third extends Base {}",
    ),
  ])
}

#[test]
fn exact_external_target_selects_its_full_binding() {
  let dir = external_suffix_overlap();
  assert_matches(dir.path(), "codec.Base", &["First"]);
  assert_matches(dir.path(), "one.codec.Base", &["Second"]);
  assert_matches(dir.path(), "two.codec.Base", &["Third"]);
}

#[test]
fn bare_external_target_reports_all_distinct_bindings_with_a_shared_suffix() {
  let dir = external_suffix_overlap();
  let (code, body) = query(dir.path(), "Base", &["."], false);
  assert_eq!(
    (code, match_names(&body)),
    (Some(0), vec!["First", "Second", "Third"]),
    "{body}"
  );
  assert_eq!(
    body["external_spellings"],
    json!(["codec.Base", "one.codec.Base", "two.codec.Base"]),
    "{body}"
  );
}

#[test]
fn csharp_anchored_query_excludes_a_non_csharp_binding_without_the_literal_global_segment() {
  let dir = project(&[
    ("Csharp.cs", "class CsChild : global::N.Base {}"),
    (
      "Java.java",
      "package app; import N.Base; class JavaChild extends Base {}",
    ),
    (
      "Literal.java",
      "package app; import global.N.Base; class Literal extends Base {}",
    ),
  ]);
  assert_matches(dir.path(), "global::N.Base", &["CsChild", "Literal"]);
}

fn php_global_namespace() -> tempfile::TempDir {
  project(&[(
    "Types.php",
    "<?php namespace { class Base {} } namespace Example { class Child extends \\Base {} class Leaf extends Child {} }",
  )])
}

#[test]
fn php_global_namespace_block_connects_its_base_to_transitive_children() {
  let dir = php_global_namespace();
  assert_matches(dir.path(), "Base", &["Child", "Leaf"]);
  assert_matches(dir.path(), "\\Base", &["Child", "Leaf"]);
}

#[test]
fn php_global_namespace_block_connects_its_base_to_direct_children() {
  let dir = php_global_namespace();
  let (bare, body) = query(dir.path(), "Base", &["."], true);
  let (absolute, rooted) = query(dir.path(), "\\Base", &["."], true);
  assert_eq!(
    (bare, match_names(&body), absolute, match_names(&rooted)),
    (Some(0), vec!["Child"], Some(0), vec!["Child"]),
    "{body}\n{rooted}"
  );
}

fn assert_wide_direct_hierarchy(roots: usize) {
  let dir = tempfile::tempdir().unwrap();
  let children = 512;
  let mut expected = Vec::new();
  for root in 0..roots {
    let mut source = format!("package p{root}; interface Base {{}}\n");
    for child in 0..children {
      let name = format!("Type{root}_{child}");
      source.push_str(&format!("class {name} implements Base {{}}\n"));
      expected.push(name);
    }
    fs::write(dir.path().join(format!("Root{root}.java")), source).unwrap();
  }
  expected.sort();
  let (code, body) = query(dir.path(), "Base", &["."], true);
  assert_eq!(
    (code, match_names(&body)),
    (Some(0), expected.iter().map(String::as_str).collect())
  );
}

#[test]
fn direct_query_reports_each_child_of_a_wide_root_once() {
  assert_wide_direct_hierarchy(1);
}

#[test]
fn direct_query_reports_each_child_of_multiple_wide_roots_once() {
  assert_wide_direct_hierarchy(2);
}

fn declared_and_external_suffixes() -> tempfile::TempDir {
  project(&[
    ("p/Base.java", "package p; public class Base {}"),
    ("one/p/Base.java", "package one.p; public class Base {}"),
    (
      "app/First.java",
      "package app; class First extends p.Base {}",
    ),
    (
      "app/Second.java",
      "package app; class Second extends one.p.Base {}",
    ),
  ])
}

#[test]
fn exact_declared_target_wins_over_a_longer_declared_suffix() {
  let dir = declared_and_external_suffixes();
  assert_matches(dir.path(), "p.Base", &["First"]);
  assert_matches(dir.path(), "one.p.Base", &["Second"]);
}

#[test]
fn exact_external_target_wins_over_a_longer_declared_suffix() {
  let dir = declared_and_external_suffixes();
  let paths = ["one", "app"];
  let (code, body) = query(dir.path(), "p.Base", &paths, false);
  assert_eq!(
    (code, match_names(&body)),
    (Some(0), vec!["First"]),
    "{body}"
  );
}

#[test]
fn qualified_shorthand_is_available_when_the_exact_spelling_is_unknown() {
  let dir = project(&[
    ("one/p/Base.java", "package one.p; public class Base {}"),
    (
      "app/Second.java",
      "package app; class Second extends one.p.Base {}",
    ),
  ]);
  assert_matches(dir.path(), "p.Base", &["Second"]);
}

fn java_inherited_visibility(modifier: &str, package: &str) -> tempfile::TempDir {
  project(&[
    ("dep/Ancestor.java", &format!("package dep; public class Ancestor {{ {modifier} static class Base {{}} }}")),
    ("types/Base.java", "package types; public class Base {}"),
    (
      "Outer.java",
      &format!("package {package}; import types.Base; public class Outer extends dep.Ancestor {{ public static class Child extends Base {{}} }}"),
    ),
  ])
}

#[test]
fn private_java_member_does_not_hide_an_import_in_a_derived_scope() {
  let dir = java_inherited_visibility("private", "app");
  assert_matches(dir.path(), "types.Base", &["Child"]);
  assert_matches(dir.path(), "dep.Ancestor.Base", &[]);
}

#[test]
fn package_private_java_member_is_not_inherited_by_another_package() {
  let dir = java_inherited_visibility("", "app");
  assert_matches(dir.path(), "types.Base", &["Child"]);
  assert_matches(dir.path(), "dep.Ancestor.Base", &[]);
}

#[test]
fn package_private_java_member_hides_an_import_within_its_package() {
  let dir = java_inherited_visibility("", "dep");
  assert_matches(dir.path(), "dep.Ancestor.Base", &["Child"]);
  assert_matches(dir.path(), "types.Base", &[]);
}

#[test]
fn protected_java_member_hides_an_import_in_a_derived_scope() {
  let dir = java_inherited_visibility("protected", "app");
  assert_matches(dir.path(), "dep.Ancestor.Base", &["Child"]);
  assert_matches(dir.path(), "types.Base", &[]);
}

#[test]
fn java_qualified_base_ignores_trivia_between_its_segments() {
  let dir = project(&[
    ("p/Base.java", "package p; public class Base {}"),
    ("Child.java", "class Child extends p. /*keep*/ Base {}"),
  ]);
  assert_matches(dir.path(), "p.Base", &["Child"]);
}

#[test]
fn cpp_qualified_base_ignores_trivia_between_its_segments() {
  let dir = project(&[(
    "types.cpp",
    "namespace P { class Base {}; } class Child : public P:: /*keep*/ Base {};",
  )]);
  assert_matches(dir.path(), "P.Base", &["Child"]);
}

#[test]
fn csharp_qualified_base_ignores_trivia_between_its_segments() {
  let dir = project(&[(
    "Types.cs",
    "namespace P { public class Base {} } public class Child : P. /*keep*/ Base {}",
  )]);
  assert_matches(dir.path(), "P.Base", &["Child"]);
}

#[test]
fn java_package_access_does_not_cross_an_intermediate_superclass_in_another_package() {
  let dir = project(&[
    ("p/Base.java", "package p; public class Base { static class Nested {} }"),
    ("q/Middle.java", "package q; public class Middle extends p.Base {}"),
    ("p/Outer.java", "package p; import types.Nested; public class Outer extends q.Middle { public static class Child extends Nested {} }"),
    ("types/Nested.java", "package types; public class Nested {}"),
  ]);
  assert_matches(dir.path(), "types.Nested", &["Child"]);
  assert_matches(dir.path(), "p.Base.Nested", &[]);
}
