mod common;

use common::{bin, isolated, output_within};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn query_json(dir: &Path, path: &str, target: &str) -> serde_json::Value {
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
  serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_hierarchies(file: &str, source: &str, expectations: &[(&str, &[&str])]) {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join(file), source).unwrap();
  assert_hierarchies_at(dir.path(), ".", expectations);
}

fn assert_hierarchies_at(dir: &Path, path: &str, expectations: &[(&str, &[&str])]) {
  let actual: Vec<_> = expectations
    .iter()
    .map(|(target, _)| {
      let json = query_json(dir, path, target);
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
  let json = query_json(root.path(), ".", "Ancestor.X.Base");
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

#[test]
fn cpp_qualified_bases_through_using_directives_and_unnamed_namespaces_keep_their_edges() {
  assert_hierarchies(
    "using_ns.cpp",
    "struct Root {}; namespace lib { struct Outer { struct Inner : Root {}; }; } using namespace lib; struct D : Outer::Inner {};",
    &[("Root", &["D", "Inner"])],
  );
  assert_hierarchies(
    "unnamed.cpp",
    "struct Root {}; namespace { struct Outer { struct Inner : Root {}; }; } struct D : Outer::Inner {};",
    &[("Root", &["D", "Inner"])],
  );
  assert_hierarchies(
    "inline_ns.cpp",
    "struct Root {}; inline namespace v1 { struct Outer { struct Inner : Root {}; }; } struct D : Outer::Inner {};",
    &[("Root", &["D", "Inner"])],
  );
}

#[test]
fn an_unincluded_cpp_file_does_not_hide_an_included_namespace() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("a.h"),
    "namespace util { struct Base {}; }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("b.cpp"),
    "#include \"a.h\"\nnamespace app { struct D : util::Base {}; }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("z.cpp"),
    "namespace app { namespace util { int f(); } }\n",
  )
  .unwrap();

  let doc = query_json(dir.path(), ".", "util.Base");
  let names: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["D"], "{doc}");
}

#[test]
fn ruby_implicit_namespace_prefixes_and_included_constants_resolve() {
  assert_hierarchies(
    "rails.rb",
    "class Root; end\nclass Admin::Billing::Invoice < Root; end\nmodule Admin\n  class X < Billing::Invoice; end\nend\n",
    &[("Root", &["Admin::Billing::Invoice", "X"])],
  );
  assert_hierarchies(
    "included.rb",
    "class Root; end\nmodule P\n  module Q\n    class R < Root; end\n  end\nend\nclass A\n  include P\n  class D < Q::R; end\nend\n",
    &[("Root", &["D", "R"])],
  );
}

#[test]
fn cpp_nested_inline_unnamed_reexports_and_header_aliases_resolve() {
  assert_hierarchies(
    "nested_inline.cpp",
    "struct Root {}; namespace lib { inline namespace v1 { struct Base : Root {}; } } struct D : lib::Base {};",
    &[("Root", &["Base", "D"])],
  );
  assert_hierarchies(
    "nested_unnamed.cpp",
    "struct Root {}; namespace lib { namespace { struct Base : Root {}; } } struct D : lib::Base {};",
    &[("Root", &["Base", "D"])],
  );
  assert_hierarchies(
    "reexport_decl.cpp",
    "struct Root {}; namespace d { struct Base : Root {}; } namespace lib { using d::Base; } struct D : lib::Base {};",
    &[("Root", &["Base", "D"])],
  );
  assert_hierarchies(
    "reexport_dir.cpp",
    "struct Root {}; namespace d { struct Base : Root {}; } namespace lib { using namespace d; } struct D : lib::Base {};",
    &[("Root", &["Base", "D"])],
  );

  // Header namespace alias + include/ vs src/ layout with angled include and unrelated z.cpp.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(dir.path().join("include")).unwrap();
  std::fs::create_dir_all(dir.path().join("src")).unwrap();
  std::fs::write(
    dir.path().join("include/a.h"),
    "struct Root {}; namespace lib { struct Base : Root {}; } namespace L = lib;\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/b.cpp"),
    "#include <a.h>\nnamespace app { struct D : L::Base {}; }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/z.cpp"),
    "namespace app { namespace L { int f(); } }\n",
  )
  .unwrap();
  assert_hierarchies_at(dir.path(), ".", &[("Root", &["Base", "D"])]);

  // Using-directive with an unrelated file declaring a same-named namespace.
  let dir2 = tempfile::tempdir().unwrap();
  std::fs::write(
    dir2.path().join("main.cpp"),
    "struct Root {}; namespace lib { struct Outer { struct Inner : Root {}; }; } using namespace lib; struct D : Outer::Inner {};\n",
  )
  .unwrap();
  std::fs::write(dir2.path().join("z.cpp"), "namespace Outer { int f(); }\n").unwrap();
  assert_hierarchies_at(dir2.path(), ".", &[("Root", &["D", "Inner"])]);
}

#[test]
fn ruby_inherited_constants_resolve_and_unmodeled_qualifiers_report_ambiguity() {
  assert_hierarchies(
    "inherited.rb",
    "class Root; end\nclass Parent\n  class Inner < Root; end\nend\nclass Child < Parent; end\nclass D < Child::Inner; end\n",
    &[("Root", &["D", "Inner"])],
  );

  // Unrelated `module Q; end` does not drop `class D < Q::R`.
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("app.rb"),
    "class Root; end\nmodule P\n  module Q\n    class R < Root; end\n  end\nend\nclass A\n  include P\n  class D < Q::R; end\nend\n",
  )
  .unwrap();
  std::fs::write(dir.path().join("other.rb"), "module Q; end\n").unwrap();
  assert_hierarchies_at(dir.path(), ".", &[("Root", &["D", "R"])]);

  // Unmodeled Ruby module inclusion (`module M; include P; end; class D < M::R`)
  // and constant alias (`Al = P; class D < Al::R`) surface as `(Ambiguous)` in matches
  // and in `ambiguous` instead of dropping silently.
  let dir2 = tempfile::tempdir().unwrap();
  std::fs::write(
    dir2.path().join("alias.rb"),
    "class Root; end\nmodule P\n  class R < Root; end\nend\nmodule M\n  include P\nend\nAl = P\nclass FromMod < M::R; end\nclass FromAlias < Al::R; end\n",
  )
  .unwrap();
  let doc = query_json(dir2.path(), ".", "Root");
  let ambig_matches: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| m["ambiguous"] == true)
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  assert!(
    ambig_matches.contains(&"FromMod") && ambig_matches.contains(&"FromAlias"),
    "expected FromMod and FromAlias marked ambiguous in matches: {doc}"
  );
  let ambig: Vec<_> = doc["ambiguous"]
    .as_array()
    .unwrap()
    .iter()
    .map(|e| e["name"].as_str().unwrap())
    .collect();
  assert!(
    ambig.contains(&"FromMod") && ambig.contains(&"FromAlias"),
    "expected FromMod and FromAlias in ambiguous: {doc}"
  );
}

#[test]
fn cpp_include_guards_inheriting_ctors_typedef_nested_inline_and_injected_names_resolve() {
  // Whole-file `#ifndef` include guards allow transitive includes, header aliases,
  // and unconditional definitions.
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("a.h"),
    "#ifndef A_H\n#define A_H\nstruct Root {};\nnamespace lib { struct Base : Root {}; }\nnamespace L = lib;\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("m.h"),
    "#ifndef M_H\n#define M_H\n#include \"a.h\"\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("c.h"),
    "namespace lib { struct Base {}; }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("b.cpp"),
    "#include \"m.h\"\nstruct D : L::Base {};\n",
  )
  .unwrap();
  assert_hierarchies_at(dir.path(), ".", &[("Root", &["Base", "D"])]);

  // Inheriting constructors (`using Base::Base;`) do not shadow the base class.
  assert_hierarchies(
    "ctor.cpp",
    "struct Root {}; struct Base : Root {}; struct D : Base { using Base::Base; struct In : Base {}; };",
    &[("Root", &["Base", "D", "In"])],
  );

  // `typedef`, C++20 `namespace lib::inline v1`, relative `using namespace`,
  // injected class name (`E : D::Base`), and out-of-line nested class (`Foo::Impl`).
  assert_hierarchies(
    "typedef_inline.cpp",
    "struct Root {}; namespace lib::inline v1 { struct Base : Root {}; } namespace x { typedef lib::Base Alias; } struct D : x::Alias {}; struct E : D::Base {};",
    &[("Root", &["Base", "D", "E"])],
  );
  assert_hierarchies(
    "rel_using.cpp",
    "struct Root {}; namespace o { namespace a { struct Base : Root {}; } namespace x { using namespace a; } } struct D : o::x::Base {};",
    &[("Root", &["Base", "D"])],
  );
  assert_hierarchies(
    "out_of_line.cpp",
    "struct Root {}; struct Foo { struct Base : Root {}; struct Impl; }; struct Foo::Impl : Base {};",
    &[("Root", &["Base", "Foo::Impl"])],
  );

  // Rooted Ruby inherited constant (`::Child::Inner`).
  assert_hierarchies(
    "rooted_ruby.rb",
    "class Root; end\nclass Parent\n  class Inner < Root; end\nend\nclass Child < Parent; end\nclass D < ::Child::Inner; end\n",
    &[("Root", &["D", "Inner"])],
  );

  // `#pragma once` beside or inside an `#ifndef` guard, out-of-line nested class split
  // across header + `.cpp`, and spaced C++20 `lib :: inline  v1`.
  let split = tempfile::tempdir().unwrap();
  std::fs::write(
    split.path().join("a.h"),
    "#pragma once\n#ifndef A_H\n#pragma once\n#define A_H\nstruct Root {};\nnamespace lib :: inline  v1 { struct Base : Root {}; }\nnamespace L = lib;\nnamespace n { struct Foo { struct Inner : Root {}; struct Impl; }; }\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    split.path().join("m.h"),
    "#pragma once\n#ifndef M_H\n#define M_H\n#include \"a.h\"\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    split.path().join("b.cpp"),
    "#include \"m.h\"\nstruct D : L::Base {};\nstruct n::Foo::Impl : Inner {};\n",
  )
  .unwrap();
  assert_hierarchies_at(
    split.path(),
    ".",
    &[("Root", &["Base", "D", "Inner", "n::Foo::Impl"])],
  );

  // An unrelated class `struct foo` in another file must not shadow `namespace foo`
  // in `a.cpp`, spaced `# ifndef` guards work, and `lib :: inline  v1 { namespace q }`
  // registers `lib.v1.q` without a leading space.
  let clash = tempfile::tempdir().unwrap();
  std::fs::write(
    clash.path().join("a.cpp"),
    "struct Root {}; struct Base {}; namespace foo { struct Base : Root {}; struct D : Base {}; }\n",
  )
  .unwrap();
  std::fs::write(
    clash.path().join("z.cpp"),
    "struct foo { struct Base {}; int x; };\n",
  )
  .unwrap();
  std::fs::write(
    clash.path().join("g.h"),
    "# ifndef G_H\n# define G_H\nnamespace lib :: inline  v1 { namespace q { struct Target : Root {}; } }\nnamespace q { struct Target {}; }\n# endif\n",
  )
  .unwrap();
  std::fs::write(
    clash.path().join("u.cpp"),
    "#include \"g.h\"\nstruct FromInlineNested : lib::q::Target {};\n",
  )
  .unwrap();
  assert_hierarchies_at(
    clash.path(),
    ".",
    &[
      ("foo.Base", &["D"]),
      ("lib.v1.q.Target", &["FromInlineNested"]),
    ],
  );

  // Forward declaration `class Foo;` in `fwd.h` must not hide `Foo::Base` for
  // out-of-line `struct Foo::Impl : Base {}`, even with a global `struct Base {}`.
  let fwd = tempfile::tempdir().unwrap();
  std::fs::write(fwd.path().join("fwd.h"), "class Foo;\n").unwrap();
  std::fs::write(
    fwd.path().join("foo.h"),
    "#include \"fwd.h\"\nclass Foo { public: struct Base {}; struct Impl; };\n",
  )
  .unwrap();
  std::fs::write(
    fwd.path().join("foo.cpp"),
    "#include \"foo.h\"\nstruct Base {};\nstruct Foo::Impl : Base {};\n",
  )
  .unwrap();
  assert_hierarchies_at(
    fwd.path(),
    ".",
    &[("Foo.Base", &["Foo::Impl"]), ("::Base", &[])],
  );

  // Two tied real definitions of `Foo` in `a/foo.h` and `b/foo.h` share `qname = "Foo.Base"`:
  // querying `Foo.Base` treats both copies as the same type (definite match, never falling
  // through to `::Base`), while querying a base implemented by only one copy (`TagA`) marks
  // `Foo::Impl` as `(Ambiguous)` instead of omitting it.
  let tied = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(tied.path().join("a")).unwrap();
  std::fs::create_dir_all(tied.path().join("b")).unwrap();
  std::fs::create_dir_all(tied.path().join("c")).unwrap();
  std::fs::write(
    tied.path().join("a/foo.h"),
    "struct TagA {};\nclass Foo { public: struct Base : TagA {}; struct Impl; };\n",
  )
  .unwrap();
  std::fs::write(
    tied.path().join("b/foo.h"),
    "struct TagB {};\nclass Foo { public: struct Base : TagB {}; struct Impl; };\n",
  )
  .unwrap();
  std::fs::write(
    tied.path().join("c/foo.cpp"),
    "struct Base {};\nstruct Foo::Impl : Base {};\n",
  )
  .unwrap();
  let foo_base = query_json(tied.path(), ".", "Foo.Base");
  assert_eq!(
    foo_base["matches"].as_array().unwrap().len(),
    1,
    "{foo_base}"
  );
  assert_eq!(foo_base["matches"][0]["name"], "Foo::Impl", "{foo_base}");
  assert_ne!(foo_base["matches"][0]["ambiguous"], true, "{foo_base}");
  assert!(foo_base.get("ambiguous").is_none(), "{foo_base}");
  assert_hierarchies_at(tied.path(), ".", &[("::Base", &[])]);

  let tag_a = query_json(tied.path(), ".", "TagA");
  let tag_a_matches = tag_a["matches"].as_array().unwrap();
  let impl_hit = tag_a_matches
    .iter()
    .find(|m| m["name"] == "Foo::Impl")
    .unwrap_or_else(|| panic!("expected Foo::Impl in TagA matches: {tag_a}"));
  assert_eq!(impl_hit["ambiguous"], true, "{tag_a}");
  assert_eq!(tag_a["ambiguous"][0]["name"], "Foo::Impl", "{tag_a}");
}

#[test]
fn cpp_forward_declarations_do_not_compete_with_definitions() {
  // googletest pattern: `class Test;` forward-declared in multiple headers
  // alongside `class GTEST_API_ Test { ... };`, with subclasses across
  // included headers, unincluded files, `using testing::Test`, and a transitive base.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(dir.path().join("include/gtest/internal")).unwrap();
  std::fs::create_dir_all(dir.path().join("test")).unwrap();
  std::fs::write(
    dir.path().join("include/gtest/internal/gtest-internal.h"),
    "#ifndef GTEST_INTERNAL_H_\n#define GTEST_INTERNAL_H_\nnamespace testing {\nclass Test;\nclass TestBase {};\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("include/gtest/gtest-param-test.h"),
    "#ifndef GTEST_PARAM_TEST_H_\n#define GTEST_PARAM_TEST_H_\n#include \"gtest/internal/gtest-internal.h\"\nnamespace testing {\nclass Test;\ntemplate <typename T>\nclass TestWithParam : public Test {};\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("include/gtest/gtest.h"),
    "#ifndef GTEST_H_\n#define GTEST_H_\n#include \"gtest/internal/gtest-internal.h\"\nnamespace testing {\nclass Test;\nclass GTEST_API_ Test : public TestBase {\npublic:\n  virtual ~Test();\n};\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("test/suite_test.cc"),
    "#include \"gtest/gtest.h\"\nclass RootedTest : public ::testing::Test {};\nnamespace app {\nclass QualifiedTest : public testing::Test {};\n}\nusing testing::Test;\nclass UsingTest : public Test {};\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("test/unincluded_test.cc"),
    "class UnincludedTest : public testing::Test {};\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("test/other_ns.cc"),
    "namespace other { class Test {}; class OtherChild : public Test {}; }\n",
  )
  .unwrap();

  for target in ["testing::Test", "::testing::Test"] {
    let doc = query_json(dir.path(), ".", target);
    let mut names: Vec<_> = doc["matches"]
      .as_array()
      .unwrap()
      .iter()
      .map(|m| {
        assert_ne!(m["ambiguous"], true, "{target}: {doc}");
        m["name"].as_str().unwrap().to_string()
      })
      .collect();
    names.sort_unstable();
    assert_eq!(
      names,
      vec![
        "QualifiedTest",
        "RootedTest",
        "TestWithParam",
        "UnincludedTest",
        "UsingTest",
      ],
      "{target}: {doc}"
    );
    assert!(doc.get("ambiguous").is_none(), "{target}: {doc}");
    assert!(doc.get("target_candidates").is_none(), "{target}: {doc}");
  }

  // Transitive query through `Test` must stay definite (forward declarations must not
  // appear as base-less copies that turn subclasses ambiguous).
  let trans = query_json(dir.path(), ".", "testing::TestBase");
  let mut trans_names: Vec<_> = trans["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| {
      assert_ne!(m["ambiguous"], true, "TestBase: {trans}");
      m["name"].as_str().unwrap().to_string()
    })
    .collect();
  trans_names.sort_unstable();
  assert_eq!(
    trans_names,
    vec![
      "QualifiedTest",
      "RootedTest",
      "Test",
      "TestWithParam",
      "UnincludedTest",
      "UsingTest",
    ],
    "{trans}"
  );
  assert!(trans.get("ambiguous").is_none(), "{trans}");

  // Nested template forward declaration + forward-declaration-only boundary control.
  let nested = tempfile::tempdir().unwrap();
  std::fs::write(
    nested.path().join("types.hpp"),
    "struct Outer {\n  template <typename T> class Inner;\n  template <typename T> class Inner {};\n};\nstruct Child : Outer::Inner<int> {};\nclass FwdOnly;\nstruct FwdChild : FwdOnly {};\n",
  )
  .unwrap();
  let inner_doc = query_json(nested.path(), ".", "Outer::Inner");
  assert_eq!(inner_doc["matches"][0]["name"], "Child", "{inner_doc}");
  assert!(inner_doc.get("target_candidates").is_none(), "{inner_doc}");
  assert!(inner_doc.get("ambiguous").is_none(), "{inner_doc}");

  let fwd_only = query_json(nested.path(), ".", "FwdOnly");
  assert_eq!(fwd_only["matches"][0]["name"], "FwdChild", "{fwd_only}");
  assert!(fwd_only.get("ambiguous").is_none(), "{fwd_only}");
}

#[test]
fn cpp_template_specializations_unify_with_their_primary_template() {
  // fmt pattern: primary `template<typename T> struct formatter {};` plus explicit
  // and partial specializations across headers inside an inline namespace, external
  // subclasses, and a specialization inheriting an unrelated base.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(dir.path().join("include/fmt")).unwrap();
  std::fs::create_dir_all(dir.path().join("src")).unwrap();
  std::fs::write(
    dir.path().join("include/fmt/base.h"),
    "#ifndef FMT_BASE_H_\n#define FMT_BASE_H_\nnamespace fmt {\ninline namespace v11 {\nstruct CustomBase {};\ntemplate <typename T, typename Char = char>\nstruct formatter {};\ntemplate <typename T, typename Char>\nstruct formatter<T*, Char> : formatter<const void*, Char> {};\n}\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("include/fmt/format.h"),
    "#ifndef FMT_FORMAT_H_\n#define FMT_FORMAT_H_\n#include \"base.h\"\nnamespace fmt {\ninline namespace v11 {\ntemplate <typename Char>\nstruct formatter<void*, Char> : formatter<const void*, Char> {};\ntemplate <typename Char>\nstruct formatter<char*, Char> : formatter<const char*, Char> {};\ntemplate <>\nstruct formatter<int> : CustomBase {};\ntemplate <typename Char>\nstruct basic_ostream_formatter : formatter<const char*, Char> {};\n}\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("include/fmt/std.h"),
    "#ifndef FMT_STD_H_\n#define FMT_STD_H_\n#include \"format.h\"\nnamespace fmt {\ninline namespace v11 {\ntemplate <typename T, typename Char>\nstruct formatter<T&, Char> : formatter<T, Char> {};\n}\n}\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/user.cpp"),
    "#include \"fmt/format.h\"\nstruct MyFormatter : fmt::formatter<int> {};\nstruct MyOstream : fmt::basic_ostream_formatter<char> {};\n",
  )
  .unwrap();

  let doc = query_json(dir.path(), ".", "formatter");
  let mut names: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| {
      assert_ne!(m["ambiguous"], true, "formatter: {doc}");
      m["name"].as_str().unwrap().to_string()
    })
    .collect();
  names.sort_unstable();
  assert_eq!(
    names,
    vec![
      "MyFormatter",
      "MyOstream",
      "basic_ostream_formatter",
      "formatter<T&, Char>",
      "formatter<T*, Char>",
      "formatter<char*, Char>",
      "formatter<void*, Char>",
    ],
    "{doc}"
  );
  assert!(doc.get("ambiguous").is_none(), "{doc}");

  // Boundary: `formatter<int> : CustomBase` is definite for `CustomBase` (and not a
  // match for `formatter`), while `MyFormatter : fmt::formatter<int>` surfaces as
  // `(Ambiguous)` for `CustomBase` because only a subset of `formatter` specializations
  // inherit `CustomBase`.
  let custom = query_json(dir.path(), ".", "CustomBase");
  let custom_matches = custom["matches"].as_array().unwrap();
  let spec_hit = custom_matches
    .iter()
    .find(|m| m["name"] == "formatter<int>")
    .unwrap_or_else(|| panic!("expected formatter<int> in CustomBase matches: {custom}"));
  assert_ne!(spec_hit["ambiguous"], true, "{custom}");
  let sub_hit = custom_matches
    .iter()
    .find(|m| m["name"] == "MyFormatter")
    .unwrap_or_else(|| panic!("expected MyFormatter in CustomBase matches: {custom}"));
  assert_eq!(sub_hit["ambiguous"], true, "{custom}");

  // Boundary: a specialization in `format.h` must not hide a primary template
  // inheriting `Root` in included `base.h`.
  let primary = tempfile::tempdir().unwrap();
  std::fs::write(
    primary.path().join("base.h"),
    "#ifndef BASE_H\n#define BASE_H\nstruct Root {};\ntemplate <typename T> struct Box : Root {};\n#endif\n",
  )
  .unwrap();
  std::fs::write(
    primary.path().join("format.h"),
    "#include \"base.h\"\ntemplate <> struct Box<int> {};\nstruct MyBox : Box<double> {};\n",
  )
  .unwrap();
  let root_doc = query_json(primary.path(), ".", "Root");
  let my_box = root_doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .find(|m| m["name"] == "MyBox")
    .unwrap_or_else(|| {
      panic!("same-file specialization hid included primary template: {root_doc}")
    });
  assert_eq!(my_box["ambiguous"], true, "{root_doc}");
}

#[test]
fn ruby_reopened_classes_unify_while_conflicting_superclasses_stay_ambiguous() {
  let reopened = tempfile::tempdir().unwrap();
  std::fs::write(
    reopened.path().join("base.rb"),
    "class Root; end\nmodule App\n  class Base < Root; end\nend\n",
  )
  .unwrap();
  std::fs::write(
    reopened.path().join("ext.rb"),
    "module App\n  class Base\n    class Nested < Root; end\n    def helper; end\n  end\nend\n",
  )
  .unwrap();
  std::fs::write(
    reopened.path().join("child.rb"),
    "module App\n  class Child < Base; end\n  class NestedChild < Base::Nested; end\nend\n",
  )
  .unwrap();

  let root_doc = query_json(reopened.path(), ".", "Root");
  let mut root_names: Vec<_> = root_doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| {
      assert_ne!(m["ambiguous"], true, "Root: {root_doc}");
      m["name"].as_str().unwrap().to_string()
    })
    .collect();
  root_names.sort_unstable();
  assert_eq!(
    root_names,
    vec!["Base", "Child", "Nested", "NestedChild"],
    "{root_doc}"
  );
  assert!(root_doc.get("ambiguous").is_none(), "{root_doc}");

  let base_doc = query_json(reopened.path(), ".", "App::Base");
  assert_eq!(
    base_doc["matches"].as_array().unwrap().len(),
    1,
    "{base_doc}"
  );
  assert_eq!(base_doc["matches"][0]["name"], "Child", "{base_doc}");
  assert!(base_doc.get("target_candidates").is_none(), "{base_doc}");

  // Boundary: two Ruby classes with the same `qname` in sibling directories declaring
  // different superclasses must NOT unify `identity`; equidistant subtypes surface as
  // `(Ambiguous)` for each superclass while staying definite for `App::Base`.
  let conflict = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(conflict.path().join("a")).unwrap();
  std::fs::create_dir_all(conflict.path().join("b")).unwrap();
  std::fs::create_dir_all(conflict.path().join("c")).unwrap();
  std::fs::write(
    conflict.path().join("roots.rb"),
    "class Desktop; end\nclass Mobile; end\n",
  )
  .unwrap();
  std::fs::write(
    conflict.path().join("a/base.rb"),
    "module App\n  class Base < Desktop; end\nend\n",
  )
  .unwrap();
  std::fs::write(
    conflict.path().join("a/local_child.rb"),
    "module App\n  class LocalChild < Base; end\nend\n",
  )
  .unwrap();
  std::fs::write(
    conflict.path().join("b/base.rb"),
    "module App\n  class Base < Mobile; end\nend\n",
  )
  .unwrap();
  std::fs::write(
    conflict.path().join("c/shared_child.rb"),
    "module App\n  class SharedChild < Base; end\nend\n",
  )
  .unwrap();

  let app_base = query_json(conflict.path(), ".", "App::Base");
  let mut app_base_names: Vec<_> = app_base["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| {
      assert_ne!(m["ambiguous"], true, "App::Base: {app_base}");
      m["name"].as_str().unwrap().to_string()
    })
    .collect();
  app_base_names.sort_unstable();
  assert_eq!(
    app_base_names,
    vec!["LocalChild", "SharedChild"],
    "{app_base}"
  );

  let desktop = query_json(conflict.path(), ".", "Desktop");
  let desktop_matches = desktop["matches"].as_array().unwrap();
  let local = desktop_matches
    .iter()
    .find(|m| m["name"] == "LocalChild")
    .unwrap_or_else(|| panic!("expected LocalChild in Desktop: {desktop}"));
  assert_ne!(local["ambiguous"], true, "{desktop}");
  let shared = desktop_matches
    .iter()
    .find(|m| m["name"] == "SharedChild")
    .unwrap_or_else(|| panic!("expected SharedChild in Desktop: {desktop}"));
  assert_eq!(shared["ambiguous"], true, "{desktop}");
}

#[test]
fn chained_guarded_headers_and_repeated_using_namespace_std_stay_fast() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("h0.h"),
    "#ifndef H0_H\n#define H0_H\nnamespace core { struct Base {}; }\n#endif\n",
  )
  .unwrap();
  for i in 1..=20 {
    std::fs::write(
      dir.path().join(format!("h{i}.h")),
      format!(
        "#ifndef H{i}_H\n#define H{i}_H\n#include \"h{}.h\"\n#endif\n",
        i - 1
      ),
    )
    .unwrap();
  }
  for i in 0..50 {
    std::fs::write(
      dir.path().join(format!("u{i}.cpp")),
      format!("#include \"h20.h\"\nusing namespace std;\nstruct Child{i} : core::Base {{}};\n"),
    )
    .unwrap();
  }
  let out = output_within(
    isolated(&mut Command::new(bin()))
      .current_dir(dir.path())
      .args(["implements", "core::Base", ".", "--json"]),
    b"",
    Duration::from_secs(5),
  );
  assert!(
    out.status.success(),
    "{}",
    String::from_utf8_lossy(&out.stderr)
  );
  let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
  assert_eq!(doc["matches"].as_array().unwrap().len(), 50, "{doc}");
}
