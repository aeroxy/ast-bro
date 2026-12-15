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

fn assert_children(dir: &Path, target: &str, expected: &[&str]) {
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
  let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
  let mut names: Vec<_> = json["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  assert_eq!(names, expected, "{target}: {json}");
}

#[test]
fn explicit_import_keeps_its_target_as_the_walk_grows() {
  let dir = project(&[
    ("mylib/Widget.java", "package mylib; public class Widget {}"),
    (
      "app/Child.java",
      "package app; import com.ext.Widget; class Child extends Widget {}",
    ),
  ]);
  assert_children(dir.path(), "mylib.Widget", &[]);
  assert_children(dir.path(), "com.ext.Widget", &["Child"]);
  assert_children(&dir.path().join("app"), "com.ext.Widget", &["Child"]);
}

#[test]
fn nested_java_class_is_visible_to_its_sibling_and_through_its_outer() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; class Outer { static class Base {} static class Inside extends Base {} }",
    ),
    ("q/Base.java", "package q; public class Base {}"),
    (
      "p/Sub.java",
      "package p; import q.*; class Sub extends Base {} class Explicit extends Outer.Base {}",
    ),
  ]);
  assert_children(dir.path(), "q.Base", &["Sub"]);
  assert_children(dir.path(), "p.Outer.Base", &["Explicit", "Inside"]);
}

#[test]
fn nested_python_config_is_not_in_the_enclosing_module_scope() {
  let dir = project(&[
    ("settings/base.py", "class Config: pass\nclass Hidden:\n    class Config: pass"),
    ("app.py", "from settings.base import Config\nclass Model:\n    class Config: pass\nclass Sub(Config): pass\nclass Nested(Model.Config): pass\n"),
  ]);
  assert_children(dir.path(), "settings.base.Config", &["Sub"]);
  assert_children(dir.path(), "Model.Config", &["Nested"]);
  assert_children(dir.path(), "settings.base.Hidden.Config", &[]);
}

#[test]
fn python_qualified_reference_ignores_the_bare_import() {
  let dir = project(&[
    ("a/mod.py", "class Base: pass"),
    ("b/mod.py", "class Base: pass"),
    ("b/wrong/mod.py", "class Base: pass"),
    ("app.py", "from a.mod import Base\nimport b.mod\nclass Plain(Base): pass\nclass Qualified(b.mod.Base): pass"),
  ]);
  assert_children(dir.path(), "a.mod.Base", &["Plain"]);
  assert_children(dir.path(), "b.mod.Base", &["Qualified"]);
  assert_children(dir.path(), "b.wrong.mod.Base", &[]);
}

#[test]
fn typescript_namespace_import_ignores_the_bare_import() {
  let dir = project(&[
    ("a/base.ts", "export class Base {}"),
    ("b/base/unrelated.ts", "export class Base {}"),
    ("b/base.ts", "export class Base {}"),
    ("app.ts", "import {Base} from './a/base';\nimport * as other from './b/base';\nclass Plain extends Base {}\nclass Qualified extends other.Base {}"),
  ]);
  assert_children(dir.path(), "a.base.Base", &["Plain"]);
  assert_children(dir.path(), "b.base.Base", &["Qualified"]);
  assert_children(dir.path(), "b.base.unrelated.Base", &[]);
}

#[test]
fn rust_crate_path_ignores_the_bare_import() {
  let dir = project(&[
    ("lib.rs", "mod a { pub trait Base {} }\nmod b { pub trait Base {} }\nuse crate::a::Base;\nstruct Plain;\nimpl Base for Plain {}\nstruct Qualified;\nimpl crate::b::Base for Qualified {}"),
  ]);
  assert_children(dir.path(), "a.Base", &["Plain"]);
  assert_children(dir.path(), "b.Base", &["Qualified"]);
}

#[test]
fn javascript_object_member_resolves_the_name_stored_in_the_property() {
  let dir = project(&[
    ("a.js", "export class Base {}"),
    ("b.js", "export class Base {}"),
    ("app.js", "import {Base} from './a.js';\nimport {Base as Other} from './b.js';\nconst ns = {Base: Other};\nclass ThroughObject extends ns.Base {}\nclass Plain extends Base {}"),
  ]);
  assert_children(dir.path(), "a.Base", &["Plain"]);
  assert_children(dir.path(), "b.Base", &["ThroughObject"]);
}

#[test]
fn absolute_module_import_prefers_its_own_source_root() {
  let dir = project(&[
    (
      "desktop/pkg/base.py",
      "class Desktop: pass\nclass Root(Desktop): pass",
    ),
    (
      "mobile/pkg/base.py",
      "class Mobile: pass\nclass Root(Mobile): pass",
    ),
    (
      "desktop/child.py",
      "from pkg.base import Root\nclass DeskChild(Root): pass",
    ),
    (
      "mobile/child.py",
      "import pkg.base\nclass MobileChild(pkg.base.Root): pass",
    ),
    (
      "shared/child.py",
      "from pkg.base import Root\nclass Shared(Root): pass",
    ),
  ]);
  assert_children(dir.path(), "Desktop", &["DeskChild", "Root"]);
  assert_children(dir.path(), "Mobile", &["MobileChild", "Root"]);
}

#[test]
fn java_type_import_on_demand_exposes_only_immediate_member_types() {
  let dir = project(&[
    ("p/Outer.java", "package p; public class Outer { public static class Base {} public static class Inner { public static class Base {} } }"),
    ("member/Member.java", "package member; import p.Outer.*; class Member extends Base {}"),
    ("deeper/Deeper.java", "package deeper; import p.Outer.Inner.*; class Deeper extends Base {}"),
    ("packageonly/Invisible.java", "package packageonly; import p.*; class Invisible extends Base {}"),
  ]);
  assert_children(dir.path(), "p.Outer.Base", &["Member"]);
  assert_children(dir.path(), "p.Outer.Inner.Base", &["Deeper"]);
}

#[test]
fn java_same_package_type_outranks_an_on_demand_member_import() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; public class Outer { public static class Base {} }",
    ),
    ("q/Base.java", "package q; public class Base {}"),
    (
      "q/Sub.java",
      "package q; import p.Outer.*; class Sub extends Base {}",
    ),
    (
      "r/Explicit.java",
      "package r; import q.Base; import p.Outer.*; class Explicit extends Base {}",
    ),
  ]);
  assert_children(dir.path(), "q.Base", &["Explicit", "Sub"]);
  assert_children(dir.path(), "p.Outer.Base", &[]);
}

#[test]
fn kotlin_type_import_on_demand_exposes_its_nested_class() {
  let dir = project(&[
    ("p/Outer.kt", "package p\nclass Outer { open class Base }"),
    (
      "q/Child.kt",
      "package q\nimport p.Outer.*\nclass Child : Base()",
    ),
  ]);
  assert_children(dir.path(), "p.Outer.Base", &["Child"]);
}

#[test]
fn nested_members_are_visible_across_parts_of_the_enclosing_type() {
  let dir = project(&[
    ("desktop/App.csproj", "<Project />"),
    ("desktop/Model.cs", "namespace p { public class Base {} public partial class Outer { public class Base {} } }"),
    ("desktop/Child.cs", "namespace p { public partial class Outer { public class Child : Base {} } public class Other { public class Unrelated : Base {} } }"),
    ("mobile/App.csproj", "<Project />"),
    ("mobile/Child.cs", "namespace p { public class Base {} public partial class Outer { public class OtherProject : Base {} } }"),
  ]);
  assert_children(dir.path(), "p.Outer.Base", &["Child"]);
  assert_children(dir.path(), "p.Base", &["OtherProject", "Unrelated"]);
}

#[test]
fn nested_partial_types_belong_to_their_enclosing_generic_arity() {
  let dir = project(&[
    ("App.csproj", "<Project />"),
    ("Roots.cs", "namespace p { public class PlainBase {} public class GenericBase {} public partial class Outer { public partial class Inner : PlainBase {} } public partial class Outer<T> { public partial class Inner : GenericBase {} } }"),
    ("Children.cs", "namespace p { public partial class Outer { public partial class Inner {} public class PlainChild : Inner {} } public partial class Outer<T> { public partial class Inner {} public class GenericChild : Inner {} } }"),
  ]);
  assert_children(dir.path(), "p.PlainBase", &["Inner", "PlainChild"]);
  assert_children(dir.path(), "p.GenericBase", &["GenericChild", "Inner"]);
}

#[test]
fn a_base_clause_cannot_see_members_declared_in_its_own_type_body() {
  let dir = project(&[(
    "Scope.cs",
    "namespace p { public class Base {} public class Child : Base { public class Base {} } }",
  )]);
  assert_children(dir.path(), "p.Base", &["Child"]);
  assert_children(dir.path(), "p.Child.Base", &[]);
}

#[test]
fn typescript_external_default_import_claims_its_local_name() {
  let dir = project(&[
    ("b.ts", "export class Root {}"),
    (
      "direct.ts",
      "import Root from 'external';\nclass Direct extends Root {}",
    ),
    (
      "brace.ts",
      "import {default as Root} from 'external';\nclass Brace extends Root {}",
    ),
  ]);
  assert_children(dir.path(), "b.Root", &[]);
  assert_children(dir.path(), "external.default", &["Brace", "Direct"]);
}

#[test]
fn typescript_default_and_named_import_select_different_exports() {
  for export in [
    "export default class Actual {}",
    "class Actual {}\nexport default Actual;",
    "class Actual {}\nexport {Actual as default};",
  ] {
    let source = format!("export class Root {{}}\n{export}");
    let dir = project(&[
      ("api.ts", &source),
      ("other.ts", "export class Root {}"),
      ("app.ts", "import Root, {Root as Named} from './api';\nimport { default as Renamed } from './api';\nimport * as ns from './other';\nimport * as api from './api';\nclass NamespaceDefault extends api.default {}\nclass ByDefault extends Root {}\nclass ByBrace extends Renamed {}\nclass ByName extends Named {}\nclass ByNamespace extends ns.Root {}"),
    ]);

    assert_children(
      dir.path(),
      "api.Actual",
      &["ByBrace", "ByDefault", "NamespaceDefault"],
    );
    assert_children(dir.path(), "api.Root", &["ByName"]);
    assert_children(dir.path(), "other.Root", &["ByNamespace"]);
  }
}

#[test]
fn unresolved_default_export_does_not_adopt_a_named_export() {
  let dir = project(&[
    (
      "api.ts",
      "export class Root {}\nexport {Unknown as default} from 'external';",
    ),
    (
      "app.ts",
      "import Root from './api';\nclass Child extends Root {}",
    ),
  ]);
  assert_children(dir.path(), "api.Root", &[]);
}

fn report(dir: &Path, target: &str) -> serde_json::Value {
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
  serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn same_scope_aliases_of_a_qualified_head_preserve_ties_in_both_orders() {
  for (other, outside) in [("b.mod", false), ("external.mod", true)] {
    for reverse in [false, true] {
      let mut bindings = ["a.mod", other];
      if reverse {
        bindings.reverse();
      }
      let source = format!(
        "import {} as chosen\nimport {} as chosen\nclass Child(chosen.Base): pass",
        bindings[0], bindings[1]
      );
      let dir = project(&[
        ("app.py", &source),
        ("a/mod.py", "class Base: pass"),
        ("b/mod.py", "class Base: pass"),
      ]);
      let result = report(dir.path(), "a.mod.Base");
      assert_eq!(result["matches"], serde_json::json!([]), "{result}");
      assert_eq!(result["ambiguous"][0]["name"], "Child", "{result}");
      assert_eq!(
        result["ambiguous"][0]["candidates"]
          .as_array()
          .unwrap()
          .len(),
        if outside { 1 } else { 2 }
      );
      assert_eq!(
        result["ambiguous"][0]["outside_walk"]
          .as_bool()
          .unwrap_or(false),
        outside,
        "{result}"
      );
      let other = report(dir.path(), &format!("{other}.Base"));
      assert_eq!(other["matches"], serde_json::json!([]), "{other}");
      assert_eq!(other["ambiguous"][0]["name"], "Child", "{other}");
    }
  }
}

#[test]
fn agreeing_aliases_authorize_one_external_spelling_while_different_aliases_report_a_tie() {
  let dir = project(&[
    (
      "agreed.py",
      "import external.a as chosen\nimport external.a as chosen\nclass Agreed(chosen.Base): pass",
    ),
    (
      "tied.py",
      "import external.a as chosen\nimport external.b as chosen\nclass Tied(chosen.Base): pass",
    ),
  ]);
  let report = report(dir.path(), "external.a.Base");
  assert_eq!(report["matches"].as_array().unwrap().len(), 1, "{report}");
  assert_eq!(report["matches"][0]["name"], "Agreed", "{report}");
  assert_eq!(report["ambiguous"][0]["name"], "Tied", "{report}");
  assert_eq!(report["ambiguous"][0]["outside_walk"], true, "{report}");
}

#[test]
fn importing_a_python_module_binds_its_first_segment() {
  let dir = project(&[
    ("lib/Base.py", "class Base: pass"),
    ("other.py", "class Base: pass"),
    ("app.py", "import lib.Base\nfrom other import Base\nclass Qualified(lib.Base.Base): pass\nclass Bare(Base): pass"),
  ]);
  assert_children(dir.path(), "other.Base", &["Bare"]);
  assert_children(dir.path(), "lib.Base.Base", &["Qualified"]);
}

#[test]
fn php_absolute_and_namespace_relative_bases_bypass_imports() {
  let dir = project(&[
    ("global.php", "<?php class Root {}"),
    ("a.php", "<?php namespace A; class Root {}"),
    ("b.php", "<?php namespace B; class Root {}"),
    (
      "sub.php",
      r"<?php namespace B; use A\Root; class Imported extends Root {} class GlobalChild extends \Root {} class Relative extends namespace\Root {}",
    ),
  ]);
  assert_children(dir.path(), r"\Root", &["GlobalChild"]);
  assert_children(dir.path(), "B.Root", &["Relative"]);
  assert_children(dir.path(), "A.Root", &["Imported"]);
  fs::remove_file(dir.path().join("global.php")).unwrap();
  fs::remove_file(dir.path().join("b.php")).unwrap();
  assert_children(dir.path(), r"\Root", &["GlobalChild"]);
  assert_children(dir.path(), "B.Root", &["Relative"]);
  assert_children(dir.path(), "A.Root", &["Imported"]);
}

#[test]
fn php_qualified_names_expand_only_their_unanchored_head() {
  let dir = project(&[
    ("root.php", r"<?php namespace X; class Root {}"),
    ("imported.php", r"<?php namespace A\X; class Root {}"),
    ("local.php", r"<?php namespace B\X; class Root {}"),
    (
      "sub.php",
      r"<?php namespace B; use A\X; class Imported extends X\Root {} class GlobalChild extends \X\Root {} class Relative extends namespace\X\Root {}",
    ),
  ]);
  for declared in [true, false] {
    if !declared {
      for f in ["root.php", "imported.php", "local.php"] {
        fs::remove_file(dir.path().join(f)).unwrap();
      }
    }
    assert_children(dir.path(), r"\X\Root", &["GlobalChild"]);
    assert_children(dir.path(), "B.X.Root", &["Relative"]);
    assert_children(dir.path(), "A.X.Root", &["Imported"]);
  }
}

#[test]
fn csharp_aliases_stay_in_the_namespace_block_that_declares_them() {
  let dir = project(&[
    ("Types.cs", "namespace A { public class Base { public class Nested {} } } namespace B { public class Base { public class Nested {} } }"),
    ("Children.cs", "namespace Shared { using Pick = A.Base; class Left : Pick {} class LeftNested : Pick.Nested {} } namespace Shared { using Pick = B.Base; class Right : Pick {} class RightNested : Pick.Nested {} }"),
  ]);
  assert_children(dir.path(), "A.Base", &["Left"]);
  assert_children(dir.path(), "B.Base", &["Right"]);
  assert_children(dir.path(), "A.Base.Nested", &["LeftNested"]);
  assert_children(dir.path(), "B.Base.Nested", &["RightNested"]);
}

#[test]
fn csharp_namespace_alias_shadows_an_outer_alias_on_the_same_line() {
  let dir = project(&[
    ("Types.cs", "namespace A { public class Base {} } namespace B { public class Base {} }"),
    ("Children.cs", "using Pick = A.Base; namespace N { class Outer : Pick {} namespace M { using Pick = B.Base; class Inner : Pick {} } }"),
  ]);
  assert_children(dir.path(), "A.Base", &["Outer"]);
  assert_children(dir.path(), "B.Base", &["Inner"]);
}

#[test]
fn csharp_file_scoped_namespace_starts_after_compilation_unit_usings() {
  let dir = project(&[
    (
      "Types.cs",
      "namespace A { public class Base {} } namespace B { public class Base {} }",
    ),
    (
      "Children.cs",
      "using Pick = A.Base; namespace N; using Pick = B.Base; class Child : Pick {}",
    ),
  ]);
  assert_children(dir.path(), "A.Base", &[]);
  assert_children(dir.path(), "B.Base", &["Child"]);
}

fn assert_php_namespace_imports(source: &str) {
  let dir = project(&[
    (
      "types.php",
      r"<?php namespace A { class Base {} } namespace B { class Base {} } namespace Shared { class Pick {} }",
    ),
    ("children.php", source),
  ]);
  assert_children(dir.path(), "A.Base", &["Left"]);
  assert_children(dir.path(), "B.Base", &["Right"]);
  assert_children(dir.path(), "Shared.Pick", &["BeforeUse"]);
}

#[test]
fn php_statement_imports_end_at_the_next_namespace_statement() {
  assert_php_namespace_imports(
    r"<?php namespace Shared; class BeforeUse extends Pick {} use A\Base as Pick; class Left extends Pick {} namespace Shared; use B\Base as Pick; class Right extends Pick {} namespace Other; class Unrelated {} use A\Base as Pick;",
  );
}

#[test]
fn php_braced_imports_end_at_the_closing_brace() {
  assert_php_namespace_imports(
    r"<?php namespace Shared { class BeforeUse extends Pick {} use A\Base as Pick; class Left extends Pick {} } namespace Shared { use B\Base as Pick; class Right extends Pick {} } namespace Other { class Unrelated {} use A\Base as Pick; }",
  );
}

#[test]
fn php_grouped_imports_bind_only_types_in_their_namespace_block() {
  let dir = project(&[
    (
      "types.php",
      r"<?php namespace A; class Base {} function make() {} namespace Shared; class Local {}",
    ),
    (
      "children.php",
      r"<?php namespace Shared; use A\{Base AS Pick, function make as Local}; class Imported extends Pick {} class FromNamespace extends Local {} namespace Other; use function A\make as Pick; class Pick {} class Own extends Pick {}",
    ),
  ]);
  assert_children(dir.path(), "A.Base", &["Imported"]);
  assert_children(dir.path(), "Shared.Local", &["FromNamespace"]);
  assert_children(dir.path(), "Other.Pick", &["Own"]);
}

#[test]
fn java_static_import_on_demand_reaches_imported_member_type() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; public class Outer { public static class Base {} }",
    ),
    (
      "app/Child.java",
      "package app; import static p.Outer.*; class Child extends Base {}",
    ),
  ]);
  assert_children(dir.path(), "p.Outer.Base", &["Child"]);
}

#[test]
fn java_static_single_type_import_reaches_imported_member_type() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; public class Outer { public static class Base {} }",
    ),
    (
      "app/Child.java",
      "package app; import static p.Outer.Base; class Child extends Base {}",
    ),
  ]);
  assert_children(dir.path(), "p.Outer.Base", &["Child"]);
}

fn java_import_trivia_keeps_the_named_type(import: &str) {
  let dir = project(&[
    ("p/Base.java", "package p; public class Base {}"),
    ("other/Base.java", "package other; public class Base {}"),
    (
      "app/Child.java",
      &format!("package app; {import} class Child extends Base {{}}"),
    ),
  ]);
  assert_children(dir.path(), "p.Base", &["Child"]);
  assert_children(dir.path(), "other.Base", &[]);
}

#[test]
fn java_import_comment_after_separator_keeps_the_named_type() {
  java_import_trivia_keeps_the_named_type("import p. /*keep*/ Base;");
}

#[test]
fn java_import_comment_before_separator_keeps_the_named_type() {
  java_import_trivia_keeps_the_named_type("import p /*keep*/ . Base;");
}

#[test]
fn java_import_on_demand_allows_trivia_around_the_wildcard() {
  java_import_trivia_keeps_the_named_type("import p . /*keep*/ *;");
}

#[test]
fn java_qualified_base_uses_the_package_written_in_source() {
  let dir = project(&[
    ("a/Base.java", "package a; public class Base {}"),
    ("p/a/Base.java", "package p.a; public class Base {}"),
    (
      "p/a/Child.java",
      "package p.a; public class Child extends a.Base {}",
    ),
  ]);
  assert_children(dir.path(), "a.Base", &["Child"]);
  assert_children(dir.path(), "p.a.Base", &[]);
}

#[test]
fn java_qualified_base_ignores_the_declaring_files_stem() {
  let dir = project(&[
    ("app/dep.java", "package a; class Base {}"),
    (
      "app/Child.java",
      "package app; public class Child extends dep.a.Base {}",
    ),
  ]);
  assert_children(dir.path(), "a.Base", &[]);
  assert_children(dir.path(), "dep.a.Base", &["Child"]);
}

#[test]
fn cpp_global_base_bypasses_the_enclosing_namespace() {
  let dir = project(&[(
    "main.cpp",
    "struct Root {}; namespace B { struct Root {}; struct Child : ::Root {}; }",
  )]);
  assert_children(dir.path(), "B.Root", &[]);
  assert_children(dir.path(), "Root", &["Child"]);
}

#[test]
fn cpp_global_qualified_base_uses_the_root_namespace() {
  let dir = project(&[(
    "main.cpp",
    "namespace N { struct Root {}; } namespace B { namespace N { struct Root {}; } struct Child : ::N::Root {}; }",
  )]);
  assert_children(dir.path(), "B.N.Root", &[]);
  assert_children(dir.path(), "N.Root", &["Child"]);
}

#[test]
fn ruby_global_base_bypasses_the_enclosing_namespace() {
  let dir = project(&[(
    "main.rb",
    "class Root; end\nmodule B\n  class Root; end\n  class Child < ::Root; end\nend",
  )]);
  assert_children(dir.path(), "B.Root", &[]);
  assert_children(dir.path(), "Root", &["Child"]);
}

#[test]
fn java_qualified_member_type_is_inherited_through_multiple_owners() {
  let dir = project(&[(
    "p/Main.java",
    "package p; class Base { static class Nested {} } class Middle extends Base {} class Outer extends Middle {} class Child extends Outer.Nested {} class Other extends Middle.Nested {}",
  )]);
  assert_children(dir.path(), "p.Base.Nested", &["Child", "Other"]);
}

#[test]
fn java_qualified_member_type_declared_in_owner_hides_inherited_member() {
  let dir = project(&[(
    "p/Main.java",
    "package p; class Base { static class Nested {} } class Outer extends Base { static class Nested {} } class Child extends Outer.Nested {}",
  )]);
  assert_children(dir.path(), "p.Base.Nested", &[]);
  assert_children(dir.path(), "p.Outer.Nested", &["Child"]);
}

#[test]
fn csharp_qualified_type_can_name_an_inherited_member() {
  let dir = project(&[(
    "main.cs",
    "class Base { public class Nested {} } class Middle : Base {} class Outer : Middle {} class Child : Outer.Nested {}",
  )]);
  assert_children(dir.path(), "Base.Nested", &["Child"]);
}

#[test]
fn csharp_qualified_member_type_declared_in_owner_hides_inherited_member() {
  let dir = project(&[(
    "main.cs",
    "class Base { public class Nested {} } class Outer : Base { public new class Nested {} } class Child : Outer.Nested {}",
  )]);
  assert_children(dir.path(), "Base.Nested", &[]);
  assert_children(dir.path(), "Outer.Nested", &["Child"]);
}

#[test]
fn java_fully_qualified_owner_exposes_its_inherited_member_type() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; class Base { public static class Nested {} } public class Outer extends Base {}",
    ),
    (
      "app/Child.java",
      "package app; class Child extends p.Outer.Nested {}",
    ),
  ]);
  assert_children(dir.path(), "p.Base.Nested", &["Child"]);
}

#[test]
fn java_single_type_import_exposes_the_owners_inherited_member_type() {
  let dir = project(&[
    (
      "p/Outer.java",
      "package p; class Base { public static class Nested {} } public class Outer extends Base {}",
    ),
    (
      "app/Child.java",
      "package app; import p.Outer; class Child extends Outer.Nested {}",
    ),
  ]);
  assert_children(dir.path(), "p.Base.Nested", &["Child"]);
}

#[test]
fn csharp_globally_qualified_owner_exposes_its_inherited_member_type() {
  let dir = project(&[(
    "Types.cs",
    "namespace P { class Base { public class Nested {} } class Outer : Base {} } namespace Q { class Child : global::P.Outer.Nested {} }",
  )]);
  assert_children(dir.path(), "P.Base.Nested", &["Child"]);
}

#[test]
fn csharp_namespace_qualified_owner_exposes_its_inherited_member_type() {
  let dir = project(&[(
    "Types.cs",
    "namespace P { class Base { public class Nested {} } class Outer : Base {} } namespace Q { class Child : P.Outer.Nested {} }",
  )]);
  assert_children(dir.path(), "P.Base.Nested", &["Child"]);
}

#[test]
fn csharp_partial_owner_inherits_member_from_base_written_in_another_part() {
  let dir = project(&[
    (
      "Types.cs",
      "class Base { public class Nested {} } partial class Outer {} class Child : Outer.Nested {}",
    ),
    ("Other.cs", "partial class Outer : Base {}"),
  ]);
  assert_children(dir.path(), "Base.Nested", &["Child"]);
}

#[test]
fn java_nested_class_sees_members_inherited_by_its_enclosing_type() {
  let dir = project(&[(
    "p/Main.java",
    "package p; class Base { public static class Nested {} } class Outer extends Base { public static class Child extends Nested {} }",
  )]);
  assert_children(dir.path(), "p.Base.Nested", &["Child"]);
}

#[test]
fn csharp_nested_class_sees_members_inherited_by_its_enclosing_type() {
  let dir = project(&[(
    "Types.cs",
    "class Base { public class Nested {} } class Outer : Base { public class Child : Nested {} }",
  )]);
  assert_children(dir.path(), "Base.Nested", &["Child"]);
}
