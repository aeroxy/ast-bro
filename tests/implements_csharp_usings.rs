use std::{
  fs,
  path::Path,
  process::{Command, Output},
};

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
  }
  dir
}

fn implements(dir: &Path, target: &str, paths: &[&str]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", target, "--json"])
    .args(paths)
    .current_dir(dir)
    .output()
    .unwrap()
}

fn report(dir: &Path, target: &str, paths: &[&str]) -> serde_json::Value {
  let output = implements(dir, target, paths);
  assert!(
    output.status.success(),
    "{target}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  serde_json::from_slice(&output.stdout).unwrap()
}

fn matched_names(report: &serde_json::Value) -> Vec<String> {
  let mut names: Vec<_> = report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort_unstable();
  names
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
  let report = report(dir, target, &["."]);
  assert_eq!(
    (
      matched_names(&report),
      report["ambiguous"].as_array().map_or(0, Vec::len)
    ),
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
fn a_conditional_type_alias_uses_its_enclosing_namespace() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "#define FEATURE\nnamespace A {\n#if FEATURE\nusing Alias = N.Base;\n#endif\nclass Child : Alias {}\n}",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn mutually_exclusive_branches_bind_their_own_csharp_declarations() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "#if FEATURE\nusing Alias = A.N.Base;\nclass First : Alias {}\n#else\nusing Alias = B.N.Base;\nclass Second : Alias {}\n#endif",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["First"]);
  assert_matches(d.path(), "B.N.Base", &["Second"]);
}

#[test]
fn a_true_csharp_branch_excludes_its_else_using() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "using A.N;\n#if (true)\n#else\nusing B.N;\n#endif\nclass Child : Base {}",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_true_csharp_elif_excludes_the_remaining_else_using() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "using A.N;\n#if false\n#elif true\n#else\nusing B.N;\n#endif\nclass Child : Base {}",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn a_conditional_namespace_using_works_in_a_file_scoped_namespace() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "#define FEATURE\nnamespace A;\n#if FEATURE\nusing N;\n#endif\nclass Child : Base {}",
    ),
  ]);
  assert_matches(d.path(), "A.N.Base", &["Child"]);
  assert_matches(d.path(), "B.N.Base", &[]);
}

#[test]
fn unknown_conditional_branches_keep_both_alias_targets() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "#if FEATURE\nusing Alias = A.N.Base;\n#else\nusing Alias = B.N.Base;\n#endif\nclass Child : Alias {}",
    ),
  ]);
  let report = report(d.path(), "A.N.Base", &["."]);
  let candidates: Vec<_> = report["ambiguous"][0]["candidates"]
    .as_array()
    .unwrap_or_else(|| panic!("expected two alias targets: {report}"))
    .iter()
    .map(|entry| entry["qname"].as_str().unwrap())
    .collect();
  assert_eq!(
    (matched_names(&report), candidates),
    (Vec::<String>::new(), vec!["A.N.Base", "B.N.Base"]),
    "{report}"
  );
}

#[test]
fn a_using_in_a_disabled_branch_keeps_the_live_alias_unambiguous() {
  let d = project(&[
    ("Bases.cs", BASES),
    (
      "Child.cs",
      "using Alias = A.N.Base;\n#if false\nusing Alias = B.N.Base;\n#endif\nclass Child : Alias {}",
    ),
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

#[test]
fn a_csharp_extern_alias_preserves_the_spelling_of_an_external_base() {
  let d = project(&[("Child.cs", "extern alias External; using Alias = External::Api.Base; class AliasedChild : Alias {} class DirectChild : External::Api.Base {}")]);
  assert_matches(
    d.path(),
    "External.Api.Base",
    &["AliasedChild", "DirectChild"],
  );
}

#[test]
fn a_csharp_extern_alias_does_not_bind_a_same_named_local_namespace() {
  let d = project(&[
    ("Local.cs", "namespace External.Api { public class Base {} }"),
    ("Child.cs", "extern alias External; using Alias = External::Api.Base; class AliasedChild : Alias {} class DirectChild : External::Api.Base {}"),
  ]);
  assert_matches(d.path(), "External.Api.Base", &[]);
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

#[test]
fn a_global_query_matches_a_missing_member_of_a_known_partial_type() {
  let d = project(&[
    (
      "scanned/Types.cs",
      "namespace Known; public partial class Outer {} public class Child : Outer.External {}",
    ),
    (
      "excluded/Part.cs",
      "namespace Known; public partial class Outer { public class External {} }",
    ),
  ]);
  let found = report(d.path(), "global::Known.Outer.External", &["scanned"]);
  assert_eq!(matched_names(&found), ["Child"]);

  let wrong = implements(d.path(), "global::Other.Outer.External", &["scanned"]);
  assert_eq!(
    wrong.status.code(),
    Some(2),
    "{}",
    String::from_utf8_lossy(&wrong.stdout)
  );
}

#[test]
fn a_nested_lookup_reports_the_visible_member_and_the_outside_walk_alternative() {
  let d = project(&[
    (
      "first/Types.cs",
      "namespace P { class Outer { public class Nested {} } }",
    ),
    ("second/Types.cs", "namespace P { class Outer {} }"),
    (
      "shared/Sub.cs",
      "namespace P { class Child : Outer.Nested {} }",
    ),
  ]);
  let found = report(d.path(), "P.Outer.Nested", &["first", "second", "shared"]);
  assert_eq!(
    (&found["matches"], &found["ambiguous"]),
    (
      &serde_json::json!([]),
      &serde_json::json!([{
        "path": "shared/Sub.cs",
        "start_line": 1,
        "name": "Child",
        "base": "Outer.Nested",
        "candidates": [{
          "qname": "P.Outer.Nested", "path": "first/Types.cs", "start_line": 1,
        }],
        "outside_walk": true,
      }])
    )
  );
  let conclusive = report(d.path(), "P.Outer.Nested", &["first", "shared"]);
  assert_eq!(
    (
      matched_names(&conclusive),
      conclusive["ambiguous"].as_array().map_or(0, Vec::len)
    ),
    (vec!["Child".to_owned()], 0)
  );
}
