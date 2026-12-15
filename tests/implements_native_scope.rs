use std::path::Path;
use std::process::Command;

fn assert_hierarchies(file: &str, source: &str, expectations: &[(&str, &[&str])]) {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join(file), source).unwrap();
  assert_hierarchies_at(dir.path(), ".", expectations);
}

fn assert_hierarchies_at(dir: &Path, path: &str, expectations: &[(&str, &[&str])]) {
  let actual: Vec<_> = expectations
    .iter()
    .map(|(target, _)| {
      let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
        .current_dir(dir)
        .args(["implements", target, path, "--json"])
        .output()
        .unwrap();
      assert_eq!(
        output.status.code(),
        Some(0),
        "{target}: {}",
        String::from_utf8_lossy(&output.stderr)
      );
      let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
      let mut names: Vec<_> = json["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect();
      names.sort_unstable();
      (*target, names)
    })
    .collect();
  let expected: Vec<_> = expectations
    .iter()
    .map(|(target, names)| (*target, names.iter().map(|name| name.to_string()).collect()))
    .collect();
  assert_eq!(actual, expected);
}

#[test]
fn a_cpp_qualifier_follows_its_enclosing_namespace() {
  assert_hierarchies(
    "scopes.cpp",
    r#"
struct Global {};
struct Local {};
namespace q { struct Base : Global {}; }
namespace A {
  namespace q { struct Base : Local {}; }
  namespace B {
    struct Child : q::Base {};
    struct Rooted : ::q::Base {};
  }
}
"#,
    &[
      ("Global", &["Base", "Rooted"]),
      ("Local", &["Base", "Child"]),
    ],
  );
}

#[test]
fn cpp_qualified_lookup_uses_the_visible_head_and_all_following_segments() {
  assert_hierarchies(
    "scopes.cpp",
    r#"
struct Nearest {};
struct Outer {};
struct Unrelated {};
namespace q::Inner { struct Base : Outer {}; }
namespace Unseen::q::Inner { struct Base : Unrelated {}; }
namespace A::B {
  namespace q::Inner { struct Base : Nearest {}; }
  namespace C { struct Child : q::Inner::Base {}; }
}
"#,
    &[
      ("Nearest", &["Base", "Child"]),
      ("Outer", &["Base"]),
      ("Unrelated", &["Base"]),
    ],
  );
}

#[test]
fn a_later_cpp_namespace_cannot_shadow_the_visible_qualifier() {
  assert_hierarchies(
    "scopes.cpp",
    r#"
struct Global {};
struct Later {};
namespace q { struct Base : Global {}; }
namespace A {
  namespace B { struct Child : q::Base {}; }
  namespace q { struct Base : Later {}; }
}
"#,
    &[("Global", &["Base", "Child"]), ("Later", &["Base"])],
  );
}

#[test]
fn a_ruby_qualifier_follows_physical_nesting() {
  assert_hierarchies(
    "scopes.rb",
    r#"
class Global; end
class Local; end
module Q; class Base < Global; end; end
module A
  module Q; class Base < Local; end; end
  module B
    class Child < Q::Base; end
    class Rooted < ::Q::Base; end
  end
end
module A::B
  class Opened < Q::Base; end
end
"#,
    &[
      ("Global", &["Base", "Opened", "Rooted"]),
      ("Local", &["Base", "Child"]),
    ],
  );
}

#[test]
fn a_ruby_nested_namespace_can_supply_a_multi_segment_qualifier() {
  assert_hierarchies(
    "scopes.rb",
    r#"
class Global; end
class Local; end
module Q; module Inner; class Base < Global; end; end; end
module A
  module Q; module Inner; class Base < Local; end; end; end
  module B
    class Child < Q::Inner::Base; end
  end
end
"#,
    &[("Global", &["Base"]), ("Local", &["Base", "Child"])],
  );
}

#[test]
fn a_cpp_qualifier_reaches_an_external_base_through_the_nearer_namespace() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("external.hpp"),
    "namespace A::q { struct Base {}; }",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("scopes.cpp"),
    r#"
#include "external.hpp"
struct Global {};
namespace q { struct Base : Global {}; }
namespace A {
  namespace q {}
  namespace B { struct Child : q::Base {}; }
}
"#,
  )
  .unwrap();
  assert_hierarchies_at(
    dir.path(),
    "scopes.cpp",
    &[("Global", &["Base"]), ("A.q.Base", &["Child"])],
  );
}

#[test]
fn a_cpp_qualifier_inside_an_unnamed_namespace_is_file_local() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("first.cpp"),
    r#"
struct First {};
namespace {
  namespace q { struct Base : First {}; }
  struct Child : q::Base {};
}
"#,
  )
  .unwrap();
  std::fs::write(
    dir.path().join("second.cpp"),
    "struct Second {}; namespace { namespace q { struct Base : Second {}; } }",
  )
  .unwrap();
  assert_hierarchies_at(
    dir.path(),
    ".",
    &[("First", &["Base", "Child"]), ("Second", &["Base"])],
  );
}

#[test]
fn a_cpp_qualified_base_can_start_at_an_inherited_enclosing_member_type() {
  let root = tempfile::tempdir().unwrap();
  std::fs::write(
    root.path().join("Types.cpp"),
    "struct Ancestor { struct X { struct Base {}; }; }; struct A : Ancestor { struct Child : X::Base {}; };",
  )
  .unwrap();
  let output = std::process::Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "Ancestor.X.Base", "--json"])
    .arg(root.path())
    .output()
    .unwrap();
  assert!(
    output.status.success(),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  assert_eq!(json["matches"][0]["name"], "Child", "{json}");
}

#[test]
fn a_rooted_cpp_target_selects_only_the_global_declaration() {
  assert_hierarchies(
    "scopes.cpp",
    "struct Root {}; struct GlobalChild : ::Root {}; namespace B { struct Root {}; struct LocalChild : Root {}; }",
    &[("::Root", &["GlobalChild"]), ("B::Root", &["LocalChild"])],
  );
}

#[test]
fn a_rooted_ruby_target_selects_only_the_global_declaration() {
  assert_hierarchies(
    "scopes.rb",
    "class Root; end\nclass GlobalChild < ::Root; end\nmodule B; class Root; end; class LocalChild < Root; end; end",
    &[("::Root", &["GlobalChild"]), ("B::Root", &["LocalChild"])],
  );
}

#[test]
fn a_cpp_namespace_alias_keeps_the_qualified_types_origin() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace ns { struct Base {}; } namespace A { namespace ns { struct Base {}; } namespace Alias = ::ns; struct Child : Alias::Base {}; }",
    &[("A.ns.Base", &[]), ("ns.Base", &["Child"])],
  );
}

#[test]
fn a_cpp_namespace_alias_can_name_a_nested_namespace_through_another_alias() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace outer { namespace api { struct Base {}; } } namespace a = outer::api; namespace b = a; struct Child : b::Base {};",
    &[("outer.api.Base", &["Child"])],
  );
}

#[test]
fn a_later_cpp_member_does_not_hide_an_inherited_qualifier() {
  assert_hierarchies(
    "scopes.cpp",
    "struct Ancestor { struct X { struct Base {}; }; }; struct A : Ancestor { struct Child : X::Base {}; struct X { struct Base {}; }; };",
    &[("Ancestor.X.Base", &["Child"]), ("A.X.Base", &[])],
  );
}

#[test]
fn a_cpp_qualifier_can_name_a_nested_member_inherited_by_its_owner() {
  assert_hierarchies(
    "scopes.cpp",
    "struct Ancestor { struct Base {}; }; struct B : Ancestor {}; struct Child : B::Base {}; struct Rooted : ::B::Base {};",
    &[("Ancestor.Base", &["Child", "Rooted"])],
  );
}

#[test]
fn a_direct_cpp_nested_member_hides_one_inherited_by_its_owner() {
  assert_hierarchies(
    "scopes.cpp",
    "struct Ancestor { struct Base {}; }; struct B : Ancestor { struct Base {}; }; struct Child : B::Base {};",
    &[("Ancestor.Base", &[]), ("B.Base", &["Child"])],
  );
}

#[test]
fn an_inherited_cpp_member_hides_an_alias_from_an_outer_scope() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace Other { struct Base {}; } namespace X = Other; struct Ancestor { struct X { struct Base {}; }; }; struct A : Ancestor { struct Child : X::Base {}; };",
    &[("Ancestor.X.Base", &["Child"]), ("Other.Base", &[])],
  );
}

#[test]
fn a_bare_cpp_base_can_be_inherited_by_the_enclosing_class() {
  assert_hierarchies(
    "scopes.cpp",
    "struct Root {}; struct Ancestor { struct Root {}; }; struct A : Ancestor { struct Child : Root {}; };",
    &[("Ancestor.Root", &["Child"]), ("::Root", &[])],
  );
}

#[test]
fn a_cpp_alias_can_name_a_namespace_containing_an_inherited_member_owner() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace N { struct Ancestor { struct Base {}; }; struct B : Ancestor {}; } namespace Alias = N; struct Child : Alias::B::Base {};",
    &[("N.Ancestor.Base", &["Child"])],
  );
}

#[test]
fn a_cpp_alias_target_can_bind_an_inherited_head_at_its_declaration() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace X { struct Base {}; } struct Ancestor { struct X { struct Base {}; }; }; struct A : Ancestor { using Alias = X; struct Child : Alias::Base {}; };",
    &[("Ancestor.X.Base", &["Child"]), ("X.Base", &[])],
  );
}

#[test]
fn a_cpp_qualified_base_can_cross_more_than_one_alias() {
  assert_hierarchies(
    "scopes.cpp",
    "namespace Real { struct Base {}; } namespace Owner { namespace Alias = Real; } namespace Export = Owner; struct Child : Export::Alias::Base {};",
    &[("Real.Base", &["Child"])],
  );
}
