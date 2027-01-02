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
    .filter(|entry| !entry["ambiguous"].as_bool().unwrap_or(false))
    .map(|entry| entry["name"].as_str().unwrap().to_owned())
    .collect();
  names.sort_unstable();
  names
}

fn ambiguous_match_names(report: &serde_json::Value) -> Vec<String> {
  let mut names: Vec<_> = report["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|entry| entry["ambiguous"].as_bool().unwrap_or(false))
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
    (
      matched_names(&report),
      ambiguous_match_names(&report),
      candidates
    ),
    (
      Vec::<String>::new(),
      vec!["Child".to_owned()],
      vec!["A.N.Base", "B.N.Base"]
    ),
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
    (
      matched_names(&found),
      ambiguous_match_names(&found),
      &found["ambiguous"]
    ),
    (
      Vec::<String>::new(),
      vec!["Child".to_owned()],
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

#[test]
fn a_namespace_in_another_project_does_not_hide_an_imported_type_or_root_namespace() {
  let d = project(&[
    ("lib/Lib.csproj", "<Project />"),
    (
      "lib/Types.cs",
      "namespace Lib { public class Logging {} } namespace Lib.Models { public class Base {} }",
    ),
    (
      "app/App.csproj",
      "<Project><ItemGroup><ProjectReference Include=\"../lib/Lib.csproj\" /></ItemGroup></Project>",
    ),
    (
      "app/Child.cs",
      "using Lib; namespace Acme.App; public class C : Logging {} public class D : Lib.Models.Base {}",
    ),
    ("other/Other.csproj", "<Project />"),
    (
      "other/Decoy.cs",
      "namespace Acme.Logging { public class Z {} } namespace Acme.Lib { public class W {} }",
    ),
  ]);
  let bare = report(d.path(), "Lib.Logging", &["."]);
  assert_eq!(matched_names(&bare), ["C"], "{bare}");
  let qualified = report(d.path(), "Lib.Models.Base", &["."]);
  assert_eq!(matched_names(&qualified), ["D"], "{qualified}");
}

#[test]
fn using_directives_inside_a_namespace_resolve_relative_to_a_referenced_project() {
  let d = project(&[
    ("lib/Lib.csproj", "<Project />"),
    (
      "lib/Shared.cs",
      "namespace Acme.Shared { public class Base {} public class H { public class Nested {} } }",
    ),
    ("other/Other.csproj", "<Project />"),
    ("other/Zed.cs", "namespace Zed { public class Base {} }"),
    ("app/App.csproj", "<Project />"),
    (
      "app/AliasNs.cs",
      "namespace Acme { using X = Shared; public class C1 : X.Base {} }",
    ),
    (
      "app/Static.cs",
      "namespace Acme { using static Shared.H; public class C2 : Nested {} }",
    ),
    (
      "app/AliasType.cs",
      "namespace Acme { using X = Shared.Base; public class C3 : X {} }",
    ),
    (
      "app/FileScoped.cs",
      "namespace Acme.App; using X = Shared.Base; public class C4 : X {}",
    ),
    (
      "app/Plain.cs",
      "namespace Acme { using Shared; public class C5 : Base {} }",
    ),
  ]);
  let base = report(d.path(), "Acme.Shared.Base", &["."]);
  assert_eq!(matched_names(&base), ["C1", "C3", "C4", "C5"], "{base}");
  let nested = report(d.path(), "Acme.Shared.H.Nested", &["."]);
  assert_eq!(matched_names(&nested), ["C2"], "{nested}");
}

#[test]
fn an_unrelated_projects_nested_namespace_does_not_hijack_own_root_using() {
  let d = project(&[
    ("other/Other.csproj", "<Project />"),
    (
      "other/Decoy.cs",
      "namespace Acme.Shared { public class Unrelated {} } namespace Zed { public class Base {} }",
    ),
    ("app/App.csproj", "<Project />"),
    ("app/Shared.cs", "namespace Shared { public class Base {} }"),
    (
      "app/Alias.cs",
      "namespace Acme { using X = Shared; public class FromAlias : X.Base {} }",
    ),
    (
      "app/Plain.cs",
      "namespace Acme { using Shared; public class FromPlain : Base {} }",
    ),
  ]);
  let res = report(d.path(), "Shared.Base", &["."]);
  assert_eq!(matched_names(&res), ["FromAlias", "FromPlain"], "{res}");
  assert_eq!(res["ambiguous"].as_array().map_or(0, Vec::len), 0, "{res}");

  // When both the unrelated project's `Acme.Shared` and `app`'s root `Shared`
  // declare `Base`, report ambiguity rather than silently picking one.
  let d2 = project(&[
    ("other/Other.csproj", "<Project />"),
    (
      "other/Decoy.cs",
      "namespace Acme.Shared { public class Base {} }",
    ),
    ("app/App.csproj", "<Project />"),
    ("app/Shared.cs", "namespace Shared { public class Base {} }"),
    (
      "app/Plain.cs",
      "namespace Acme { using Shared; public class C : Base {} }",
    ),
  ]);
  let ambig = report(d2.path(), "Shared.Base", &["."]);
  assert_eq!(matched_names(&ambig), Vec::<String>::new(), "{ambig}");
  assert_eq!(ambig["ambiguous"][0]["name"], "C", "{ambig}");
  assert_eq!(ambiguous_match_names(&ambig), vec!["C"], "{ambig}");
}

#[test]
fn directly_qualified_base_is_not_hijacked_by_an_unrelated_projects_nested_namespace() {
  // When an unrelated project declares `Acme.Shared.Base` and own project
  // declares `Shared.Base`, `class Qual : Shared.Base` inside `namespace Acme`
  // surfaces as Ambiguous on both targets instead of dropping `Shared.Base`.
  let d = project(&[
    ("other/Other.csproj", "<Project />"),
    (
      "other/Decoy.cs",
      "namespace Acme.Shared { public class Base {} }",
    ),
    ("app/App.csproj", "<Project />"),
    ("app/Shared.cs", "namespace Shared { public class Base {} }"),
    (
      "app/Qual.cs",
      "namespace Acme { public class Qual : Shared.Base {} }",
    ),
  ]);
  for target in ["Shared.Base", "Acme.Shared.Base"] {
    let res = report(d.path(), target, &["."]);
    assert_eq!(matched_names(&res), Vec::<String>::new(), "{target}: {res}");
    assert_eq!(ambiguous_match_names(&res), vec!["Qual"], "{target}: {res}");
    let mut cands: Vec<_> = res["ambiguous"][0]["candidates"]
      .as_array()
      .unwrap()
      .iter()
      .map(|c| c["qname"].as_str().unwrap())
      .collect();
    cands.sort_unstable();
    assert_eq!(
      cands,
      ["Acme.Shared.Base", "Shared.Base"],
      "{target}: {res}"
    );
  }

  // When the unrelated project's `Acme.Shared` does not declare `Base`,
  // own project's `Shared.Base` resolves unambiguously.
  let d_clean = project(&[
    ("other/Other.csproj", "<Project />"),
    (
      "other/Decoy.cs",
      "namespace Acme.Shared { public class Unrelated {} }",
    ),
    ("app/App.csproj", "<Project />"),
    ("app/Shared.cs", "namespace Shared { public class Base {} }"),
    (
      "app/Qual.cs",
      "namespace Acme { public class Qual : Shared.Base {} }",
    ),
  ]);
  assert_matches(d_clean.path(), "Shared.Base", &["Qual"]);

  // When only the referenced library declares `Acme.Shared.Base` and no root
  // `Shared.Base` exists, `Qual` resolves cleanly to `Acme.Shared.Base`.
  let d_lib = project(&[
    ("lib/Lib.csproj", "<Project />"),
    (
      "lib/Shared.cs",
      "namespace Acme.Shared { public class Base {} }",
    ),
    ("app/App.csproj", "<Project />"),
    (
      "app/Qual.cs",
      "namespace Acme { public class Qual : Shared.Base {} }",
    ),
  ]);
  assert_matches(d_lib.path(), "Acme.Shared.Base", &["Qual"]);

  // Boundary: when `app` itself declares `Acme.Shared`, C# stops at `Acme.Shared`
  // and never falls through to root `Shared`.
  let d_own = project(&[
    ("app/App.csproj", "<Project />"),
    (
      "app/Own.cs",
      "namespace Acme.Shared { public class Base {} } namespace Shared { public class Base {} }",
    ),
    (
      "app/Qual.cs",
      "namespace Acme { public class Qual : Shared.Base {} }",
    ),
  ]);
  assert_matches(d_own.path(), "Acme.Shared.Base", &["Qual"]);
  assert_matches(d_own.path(), "Shared.Base", &[]);
}

#[test]
fn efcore_dbcontext_with_two_fixture_copies_resolves_all_subtypes_cleanly() {
  let d = project(&[
    ("src/EFCore/EFCore.csproj", "<Project />"),
    (
      "src/EFCore/DbContext.cs",
      "namespace Microsoft.EntityFrameworkCore { public class DbContext {} }",
    ),
    ("test/Fixtures1/Fixtures1.csproj", "<Project />"),
    (
      "test/Fixtures1/DbContext.cs",
      "namespace Microsoft.EntityFrameworkCore { public class DbContext {} }",
    ),
    ("test/Fixtures2/Fixtures2.csproj", "<Project />"),
    (
      "test/Fixtures2/DbContext.cs",
      "namespace Microsoft.EntityFrameworkCore { public class DbContext {} }",
    ),
    ("src/EFCore.Relational/Relational.csproj", "<Project />"),
    (
      "src/EFCore.Relational/RelationalContext.cs",
      "using Microsoft.EntityFrameworkCore; namespace Relational { public class RelationalContext : DbContext {} }",
    ),
    ("test/Tests/Tests.csproj", "<Project />"),
    (
      "test/Tests/MyContext.cs",
      "using Microsoft.EntityFrameworkCore; namespace Tests { public class MyContext : DbContext {} public class DeepContext : MyContext {} }",
    ),
    ("app/App.csproj", "<Project />"),
    (
      "app/AppContext.cs",
      "using Microsoft.EntityFrameworkCore; namespace App { public class AppContext : DbContext {} }",
    ),
    (
      "app/AliasedContext.cs",
      "using Ctx = Microsoft.EntityFrameworkCore.DbContext; namespace App { public class AliasedContext : Ctx {} }",
    ),
    (
      "app/NsAliasedContext.cs",
      "using Efc = Microsoft.EntityFrameworkCore; namespace App { public class NsAliasedContext : Efc.DbContext {} }",
    ),
    (
      "app/GlobalContext.cs",
      "namespace App { public class GlobalContext : global::Microsoft.EntityFrameworkCore.DbContext {} }",
    ),
  ]);
  let expected = &[
    "AliasedContext",
    "AppContext",
    "DeepContext",
    "GlobalContext",
    "MyContext",
    "NsAliasedContext",
    "RelationalContext",
  ];
  for target in ["DbContext", "Microsoft.EntityFrameworkCore.DbContext"] {
    let res = report(d.path(), target, &["."]);
    assert_eq!(matched_names(&res), expected, "{target}: {res}");
    assert_eq!(
      ambiguous_match_names(&res),
      Vec::<String>::new(),
      "{target}: {res}"
    );
    assert_eq!(
      res["ambiguous"].as_array().map_or(0, Vec::len),
      0,
      "{target}: {res}"
    );
  }
}

#[test]
fn duplicated_same_qname_owner_works_for_static_using_and_inherited_members() {
  let d = project(&[
    (
      "fixtures/a/Outer.cs",
      "namespace P { public class Outer { public class Nested {} } }",
    ),
    (
      "fixtures/b/Outer.cs",
      "namespace P { public class Outer { public class Nested {} } }",
    ),
    (
      "app/StaticUse.cs",
      "using static P.Outer; namespace App { public class FromStatic : Nested {} }",
    ),
    (
      "app/Inherited.cs",
      "namespace App { public class Derived : P.Outer { public class FromInherited : Nested {} } }",
    ),
  ]);
  assert_matches(d.path(), "P.Outer.Nested", &["FromInherited", "FromStatic"]);
}
