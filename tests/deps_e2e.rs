//! End-to-end tests for `ast-bro deps|reverse-deps|cycles|graph`.
//! Each test shells out to the built binary against a fixture directory
//! under `tests/fixtures/deps/`. Tests assert invariants on the output
//! (presence/absence of specific edges) rather than full snapshots.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn run(args: &[&str]) -> (i32, String, String) {
  let out = Command::new(bin())
    .args(args)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro");
  let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
  let stderr = String::from_utf8(out.stderr).expect("utf8 stderr");
  let code = out.status.code().unwrap_or(-1);
  (code, stdout, stderr)
}

fn run_ok(args: &[&str]) -> String {
  let (code, stdout, stderr) = run(args);
  assert!(
    code == 0,
    "expected exit 0, got {}\nstdout: {}\nstderr: {}",
    code,
    stdout,
    stderr
  );
  stdout
}

#[test]
fn csharp_deps_follows_the_using_in_the_live_else_branch() {
  assert_csharp_branch_dependency(
    "#if false\nusing Alias = Other.Base;\n#else\nusing Alias = Api.Base;\n#endif\npublic class Child : Alias {}",
  );
}

#[test]
fn csharp_deps_omits_using_directives_after_a_literal_true_branch() {
  assert_csharp_branch_dependency(
    "#if true\nusing Alias = Api.Base;\n#else\nusing Alias = Other.Base;\n#endif\npublic class Child : Alias {}",
  );
}

/// A Scala package can be opened in several lines, and a comment opens none (#355).
#[test]
fn scala_deps_join_the_package_lines() {
  let d = tempfile::tempdir().unwrap();
  let text = "package app\n\nimport shop.data.Tax\n\nclass Use { val t = new Tax(1) }\n";
  write_in(d.path(), "use.scala", text);
  for (head, want) in [
    ("package shop.data // the data\n", true),
    ("package shop\npackage data\n", true),
    (
      "/*\n * package none\n */\npackage shop // the shop\n\npackage data\n",
      true,
    ),
    ("/* package none */ package shop\npackage data\n", true),
    ("/* a /* b */ c */\npackage shop.data\n", true),
    ("\u{feff}package shop\npackage data\n", true),
    ("package shop.data { class Tax(x: Int) }\n", true),
    (
      "package shop.data\nobject Css { val all = \"\"\"\n/* a\n\"\"\" }\n",
      true,
    ),
    ("package shop /* of\n */\npackage data // }\n", true),
    ("package shop; package data\n", true),
    ("package shop\npackage data {\n  class Inner\n}\n", false),
    (
      "package shop\n/* a /* b */\npackage none\n*/\npackage data\n",
      true,
    ),
    ("package shop /* was:\npackage data\n*/\n", false),
    ("package shop\nimport x.y\n", false),
    ("package shop\npackage object none {}\n", false),
  ] {
    let tax = if head.contains("class Tax") {
      ""
    } else {
      "class Tax(x: Int)"
    };
    write_in(d.path(), "types.scala", &format!("{head}\n{tax}\n"));
    let (code, out, err) = run_in(d.path(), &["deps", "use.scala"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(out.contains("types.scala"), want, "{head}: {out}");
  }
  let quoted = "package app\n\nimport shop.`data model`.Tax\n\nclass Use { val t = new Tax(1) }\n";
  write_in(d.path(), "use.scala", quoted);
  let types = "package shop\npackage `data model`\n\nclass Tax(x: Int)\n";
  write_in(d.path(), "types.scala", types);
  let (_, out, err) = run_in(d.path(), &["deps", "use.scala"]);
  assert!(out.contains("types.scala"), "{out}\n{err}");
}

/// `object` is a name as any other in Java.
#[test]
fn java_deps_find_a_package_called_object() {
  let d = tempfile::tempdir().unwrap();
  write_in(
    d.path(),
    "A.java",
    "package object;\npublic class Tax { }\n",
  );
  let text = "package app;\nimport object.Tax;\nclass Use { Tax tax; }\n";
  write_in(d.path(), "Use.java", text);
  let (_, out, err) = run_in(d.path(), &["deps", "Use.java"]);
  assert!(out.contains("A.java"), "{out}\n{err}");
}

/// A namespace is no type of its name; `using static` and an alias name one (#352).
#[test]
fn csharp_deps_take_no_namespace_for_a_type() {
  let d = tempfile::tempdir().unwrap();
  write_in(
    d.path(),
    "Cart.cs",
    "namespace Shop { public class Cart { } }",
  );
  write_in(
    d.path(),
    "Category.cs",
    "namespace Logging { public class Category { public class Shop { } } }",
  );
  for (using, want) in [
    ("using Shop;", None),
    ("using Logging.Category;", None),
    ("global using Shop;", None),
    ("using static Shop.Cart;", Some("Cart.cs")),
    ("using C = Shop.Cart;", Some("Cart.cs")),
  ] {
    write_in(d.path(), "Page.cs", &format!("{using}\nclass Page {{ }}\n"));
    let (code, out, err) = run_in(d.path(), &["deps", "Page.cs"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let found = ["Cart.cs", "Category.cs"];
    let found = found.into_iter().find(|f| out.contains(f));
    assert_eq!(found, want, "{using}: {out}");
    assert_eq!(out.contains("[external]"), want.is_none(), "{using}: {out}");
  }
}

#[test]
fn csharp_deps_prints_the_alias_of_a_tuple_as_written() {
  let d = tempfile::tempdir().unwrap();
  let source = "using Point = (int x, int y);\nclass A {}\n";
  write_in(d.path(), "A.cs", source);
  let (code, out, err) = run_in(d.path(), &["deps", "A.cs"]);
  assert_eq!(code, 0, "{out}\n{err}");
  assert!(out.contains("(int x, int y)"), "{out}");
}

fn assert_csharp_branch_dependency(source: &str) {
  let d = tempfile::tempdir().unwrap();
  write_in(
    d.path(),
    "Api/Base.cs",
    "namespace Api { public class Base {} }",
  );
  write_in(
    d.path(),
    "Other/Base.cs",
    "namespace Other { public class Base {} }",
  );
  write_in(d.path(), "Child.cs", source);
  let (code, out, err) = run_in(d.path(), &["deps", "Child.cs", "--json", "--rebuild"]);
  assert_eq!(code, 0, "{out}\n{err}");
  let report: serde_json::Value = serde_json::from_str(&out).unwrap();
  let targets: Vec<_> = report["hits"]
    .as_array()
    .unwrap_or_else(|| panic!("expected dependency hits: {report}"))
    .iter()
    .map(|hit| hit["file"].as_str().unwrap())
    .collect();
  assert_eq!(targets, ["Api/Base.cs"], "{report}");
}

// ---- Rust ----

#[test]
fn rust_simple_forward_deps() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/rust_simple/src/net.rs",
    "--depth",
    "2",
    "--rebuild",
  ]);
  // net.rs imports error.rs via `use crate::error::Error`.
  assert!(s.contains("error.rs"), "expected error.rs in deps:\n{s}");
}

#[test]
fn rust_simple_reverse_deps() {
  let s = run_ok(&[
    "reverse-deps",
    "tests/fixtures/deps/rust_simple/src/error.rs",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("net.rs"), "expected net.rs as importer:\n{s}");
}

#[test]
fn rust_cycle_detected() {
  let (code, stdout, _stderr) = run(&["cycles", "tests/fixtures/deps/rust_cycle", "--rebuild"]);
  assert_eq!(code, 3, "cycles command should exit 3 when cycle present");
  assert!(stdout.contains("cycle"), "missing cycle word: {stdout}");
  assert!(stdout.contains("a.rs"), "missing a.rs: {stdout}");
  assert!(stdout.contains("b.rs"), "missing b.rs: {stdout}");
}

#[test]
fn rust_simple_no_cycle() {
  let (code, stdout, _) = run(&["cycles", "tests/fixtures/deps/rust_simple", "--rebuild"]);
  assert_eq!(code, 0, "expected exit 0 (no cycles): {stdout}");
  assert!(
    stdout.contains("no cycles"),
    "expected no cycles message: {stdout}"
  );
}

// ---- Python ----

#[test]
fn python_relative_from_import() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/python_pkg/pkg/sub.py",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("helpers.py"),
    "expected helpers.py in deps:\n{s}"
  );
}

#[test]
fn python_init_resolves_to_init_py() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/python_pkg/pkg/__init__.py",
    "--depth",
    "1",
    "--rebuild",
  ]);
  // __init__.py imports both .helpers and .sub.
  assert!(s.contains("helpers.py"), "expected helpers.py:\n{s}");
  assert!(s.contains("sub.py"), "expected sub.py:\n{s}");
}

// ---- TypeScript ----

#[test]
fn ts_barrel_resolves_relative_imports() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/ts_barrel/src/index.ts",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("client.ts"), "expected client.ts:\n{s}");
  assert!(s.contains("util.ts"), "expected util.ts:\n{s}");
}

#[test]
fn ts_client_imports_util() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/ts_barrel/src/client.ts",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("util.ts"), "expected util.ts:\n{s}");
}

// ---- Java ----

#[test]
fn java_fqn_resolves_via_package_index() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/java_basic/com/example/Greeter.java",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("Formatter.java"),
    "expected Formatter.java via FQN suffix index:\n{s}"
  );
}

// ---- Kotlin and Scala ----

/// A doc comment between an import and the declaration it documents is
/// folded into the grammar's `import_header` node. The extractor used to
/// take the header's raw text as the import path, so the edge pointed at
/// `org.example.api.Widget\n\n/** … */` and resolved to nothing — every
/// Kotlin file whose last import is followed by a comment lost that edge.
#[test]
fn kotlin_import_survives_a_following_comment() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/kotlin_comment_after_import/app/Main.kt",
    "--rebuild",
  ]);
  assert!(s.contains("Widget.kt"), "expected the import edge:\n{s}");
}

#[test]
fn a_scala_import_has_a_path_to_each_comma() {
  let dir = tempfile::tempdir().unwrap();
  let write = |path: &str, body: &str| {
    let path = dir.path().join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
  };
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  for name in ["A", "B", "C"] {
    write(
      &format!("lib/{name}.scala"),
      &format!("package lib\n\nclass {name}\n"),
    );
  }
  for (import, files) in [
    ("lib.A, lib.B", "A B"),
    ("lib.{A, B => X}, lib.C", "A B C"),
    ("lib.{A => _, B}", "A B"),
    ("lib.B as X", "B"),
    ("lib.{A as X, C}", "A C"),
  ] {
    write(
      "app/Main.scala",
      &format!("package app\n\nimport {import}\n\nclass Main\n"),
    );
    let (code, out, err) = run_in(dir.path(), &["deps", "app/Main.scala"]);
    assert_eq!(code, 0, "{import}: {err}");
    let found: Vec<&str> = ["A", "B", "C"]
      .into_iter()
      .filter(|name| out.contains(&format!("lib/{name}.scala")))
      .collect();
    assert_eq!(found.join(" "), files, "{import}:\n{out}");
  }
}

// ---- Go ----

#[test]
fn go_module_prefix_strips_correctly() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/go_module/main.go",
    "--depth",
    "1",
    "--rebuild",
  ]);
  // util/util.go is the resolved file for `example.com/myapp/util`.
  assert!(s.contains("util.go"), "expected util.go:\n{s}");
  // External `fmt` should not appear as a resolved edge.
  assert!(!s.contains("fmt.go"), "unexpected stdlib resolution:\n{s}");
}

#[test]
fn go_nested_module_wins_over_enclosing_one() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/go_multi_module/main.go",
    "--depth",
    "1",
    "--rebuild",
  ]);
  // `example.com/multi/util` belongs to the outer module.
  assert!(s.contains("util/util.go"), "expected util/util.go:\n{s}");
  // `example.com/multi/tools/helper` matches both module prefixes. The
  // outer module holds the importer, so it is tried first — and its
  // `tools/` directory does not exist, which is the case a candidate has
  // to be *skipped* for rather than treated as the answer. The search
  // falls through to the nested `toolkit/go.mod`, whose declared path
  // does not mirror its directory, and the import lands in
  // `toolkit/helper/`.
  assert!(
    s.contains("toolkit/helper/helper.go"),
    "expected toolkit/helper/helper.go:\n{s}"
  );
}

#[test]
fn go_duplicate_module_resolves_within_the_importers_copy() {
  // `backup/` and `service/` both declare `example.com/dup` — the shape a
  // nested checkout or a vendored copy leaves in the tree. Each importer
  // must stay inside its own copy. Both directions are checked because
  // directory-walk order is not alphabetical: picking a fixed copy would
  // satisfy one direction by luck.
  for (own, other) in [("service", "backup"), ("backup", "service")] {
    let s = run_ok(&[
      "deps",
      &format!("tests/fixtures/deps/go_dup_module/{own}/main.go"),
      "--depth",
      "1",
      "--rebuild",
    ]);
    assert!(
      s.contains(&format!("{own}/util/util.go")),
      "expected {own}/util/util.go:\n{s}"
    );
    assert!(
      !s.contains(&format!("{other}/util/util.go")),
      "import from {own} escaped into {other}:\n{s}"
    );
  }
}

#[test]
fn go_importers_own_module_wins_over_a_sibling_declaring_a_longer_path() {
  // `testdata/broken/go.mod` declares `example.com/sibling/sub`, a longer
  // path than the module holding the importer — and it holds an `inner/`
  // package, so both candidates resolve. Ranking on prefix length alone
  // sends the import into `testdata/`, a separate module that is not part
  // of the importer's build at all.
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/go_sibling_module/main.go",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("sub/inner/inner.go"),
    "expected sub/inner/inner.go:\n{s}"
  );
  assert!(
    !s.contains("testdata/broken/inner/inner.go"),
    "import escaped into the sibling module under testdata/:\n{s}"
  );
}

#[test]
fn go_import_of_the_module_root_package_resolves() {
  // `import "example.com/rootpkg"` names the package sitting in the module
  // directory itself — the layout most single-package Go libraries use.
  // It has no path segment after the module prefix, so a rule that only
  // understands `<module>/<subpackage>` drops it into the external bucket.
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/go_root_package/cmd/main.go",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("rootpkg.go"), "expected rootpkg.go:\n{s}");
  assert!(
    !s.contains("[external] example.com/rootpkg"),
    "module-root package left in the external bucket:\n{s}"
  );
}

#[test]
fn go_external_test_package_keeps_the_import_of_its_own_directory() {
  // `api_test.go` (`package shop_test`) imports its own directory and sorts
  // before `shop.go`. A Go import resolves to one file of the directory;
  // when that file is the importer, the self-edge is dropped and the
  // import is lost.
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/go_external_test/shop/api_test.go",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("shop/shop.go"), "expected shop/shop.go:\n{s}");
}

// ---- Graph emission ----

#[test]
fn graph_json_carries_schema() {
  let s = run_ok(&[
    "graph",
    "tests/fixtures/deps/rust_simple",
    "--json",
    "--rebuild",
  ]);
  assert!(
    s.contains("ast-bro.graph.v1"),
    "schema constant missing:\n{s}"
  );
}

// ---- Cache freshness ----

#[test]
fn cache_round_trip_returns_same_graph() {
  // First build (with --rebuild) produces edges; second call (no
  // --rebuild) should hit the cache and return the same edge count.
  let s1 = run_ok(&[
    "graph",
    "tests/fixtures/deps/rust_simple",
    "--json",
    "--rebuild",
  ]);
  let s2 = run_ok(&["graph", "tests/fixtures/deps/rust_simple", "--json"]);
  // Strip `built_at` since it differs run-to-run.
  let extract = |s: &str| {
    let v: serde_json::Value = serde_json::from_str(s).unwrap();
    (
      v["file_count"].clone(),
      v["edge_count"].clone(),
      v["edges"].clone(),
    )
  };
  let (f1, e1, edges1) = extract(&s1);
  let (f2, e2, edges2) = extract(&s2);
  assert_eq!(f1, f2);
  assert_eq!(e1, e2);
  assert_eq!(edges1, edges2);
}

// ---- PHP ----

#[test]
fn php_psr4_use_resolves() {
  // `use App\Account;` in src/User.php resolves to src/Account.php via
  // the composer.json psr-4 mapping `App\\: src/`.
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/php_psr4/src/User.php",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("Account.php"),
    "expected Account.php in deps:\n{s}"
  );
}

#[test]
fn php_require_literal_resolves_relative() {
  // `require_once 'helpers.php'` inside src/User.php resolves to
  // src/helpers.php (resolver treats it as relative to the source file).
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/php_psr4/src/User.php",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("helpers.php"),
    "expected helpers.php in deps:\n{s}"
  );
}

#[test]
fn php_require_parenthesized_resolves() {
  // Regression: `require_once('utils.php')` wraps the string in a
  // `parenthesized_expression`. The extractor must descend into it.
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/php_psr4/src/User.php",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("utils.php"),
    "expected utils.php from parenthesized require_once:\n{s}"
  );
}

#[test]
fn php_reverse_deps() {
  let s = run_ok(&[
    "reverse-deps",
    "tests/fixtures/deps/php_psr4/src/Account.php",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("User.php"),
    "expected User.php as importer:\n{s}"
  );
}

// ---- C++ ----

#[test]
fn cpp_local_include_resolves() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/cpp_basic/src/main.cpp",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("lib.h"), "expected lib.h in deps:\n{s}");
}

#[test]
fn cpp_transitive_include() {
  // main.cpp → lib.h → util.h
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/cpp_basic/src/main.cpp",
    "--depth",
    "2",
    "--rebuild",
  ]);
  assert!(
    s.contains("util.h"),
    "expected util.h reachable transitively:\n{s}"
  );
}

#[test]
fn cpp_system_header_is_external() {
  // `<vector>` and `<string>` are system headers; they should appear in
  // the external-imports listing rather than as resolved edges.
  let s = run_ok(&[
    "graph",
    "tests/fixtures/deps/cpp_basic",
    "--include-external",
    "--json",
    "--rebuild",
  ]);
  let v: serde_json::Value = serde_json::from_str(&s).expect("graph json");
  let externals = v["external"].as_array().expect("external array");
  let main_specs: Vec<String> = externals
    .iter()
    .filter(|e| e["from"].as_str().is_some_and(|p| p.contains("main.cpp")))
    .filter_map(|e| e["spec"].as_str().map(|s| s.to_string()))
    .collect();
  assert!(
    main_specs.iter().any(|s| s.contains("vector")),
    "expected <vector> external in main.cpp:\n{:?}",
    main_specs
  );
  // Local include should NOT appear in externals.
  assert!(
    !main_specs.iter().any(|s| s.contains("lib.h")),
    "lib.h should be a resolved edge, not external:\n{:?}",
    main_specs
  );
}

#[test]
fn cpp_reverse_deps() {
  let s = run_ok(&[
    "reverse-deps",
    "tests/fixtures/deps/cpp_basic/src/util.h",
    "--depth",
    "2",
    "--rebuild",
  ]);
  // util.h is included by lib.h and util.cpp; lib.h is included by main.cpp.
  assert!(s.contains("lib.h"), "expected lib.h as importer:\n{s}");
  assert!(
    s.contains("util.cpp"),
    "expected util.cpp as importer:\n{s}"
  );
}

// ---- Ruby ----

#[test]
fn ruby_require_relative_resolves() {
  let s = run_ok(&[
    "deps",
    "tests/fixtures/deps/ruby_relative/main.rb",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(
    s.contains("helpers.rb"),
    "expected helpers.rb in deps:\n{s}"
  );
}

#[test]
fn ruby_gem_require_is_external() {
  // `require 'json'` should not resolve to any project file. Verify it
  // appears in the external-imports listing instead.
  let s = run_ok(&[
    "graph",
    "tests/fixtures/deps/ruby_relative",
    "--include-external",
    "--json",
    "--rebuild",
  ]);
  let v: serde_json::Value = serde_json::from_str(&s).expect("graph json");
  let externals = v["external"].as_array().expect("external array");
  let main_specs: Vec<String> = externals
    .iter()
    .filter(|e| e["from"].as_str().is_some_and(|p| p.contains("main.rb")))
    .filter_map(|e| e["spec"].as_str().map(|s| s.to_string()))
    .collect();
  assert!(
    main_specs.iter().any(|s| s == "json"),
    "expected `json` as external in main.rb:\n{:?}",
    main_specs
  );
}

#[test]
fn ruby_reverse_deps() {
  let s = run_ok(&[
    "reverse-deps",
    "tests/fixtures/deps/ruby_relative/helpers.rb",
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("main.rb"), "expected main.rb as importer:\n{s}");
  assert!(s.contains("lib.rb"), "expected lib.rb as importer:\n{s}");
}

// ---- Elixir ----

const SHOP: &str = "tests/fixtures/deps/elixir_modules";

#[test]
fn elixir_directives_and_references_resolve_by_module_name() {
  let s = run_ok(&[
    "deps",
    &format!("{SHOP}/lib/shop.ex"),
    "--depth",
    "1",
    "--rebuild",
  ]);
  for (file, kind) in [
    // `alias Shop.{Cart, Pricing}` is two edges.
    ("shop/cart.ex", "(alias)"),
    ("shop/pricing.ex", "(alias)"),
    ("shop/inventory.ex", "(alias) [as Stock]"),
    ("shop/format.ex", "(import)"),
    ("shop/macros.ex", "(use)"),
    // No directive: a remote call, a struct, an `unquote` in a macro.
    ("shop/payment.ex", "(ref)"),
    ("shop/receipt.ex", "(ref)"),
    ("shop/unquoted.ex", "(ref)"),
  ] {
    assert!(
      s.lines().any(|l| l.contains(file) && l.contains(kind)),
      "expected {file} {kind} in deps:\n{s}"
    );
  }
  // A typespec and the inside of a `quote` are not this file's deps.
  assert!(!s.contains("typed.ex"), "{s}");
  assert!(!s.contains("shop/quoted.ex"), "{s}");
  assert!(s.contains("[external] Logger"), "{s}");
}

#[test]
fn elixir_aliases_expand_and_nested_modules_resolve() {
  let s = run_ok(&[
    "deps",
    &format!("{SHOP}/lib/shop/pricing.ex"),
    "--depth",
    "1",
    "--rebuild",
  ]);
  // `alias Shop.Rules` then `Rules.Tax.rate/1` names `Shop.Rules.Tax`.
  assert!(s.contains("shop/rules/tax.ex"), "{s}");
  // `Shop.Cart.Line` is defined nested inside cart.ex.
  assert!(s.contains("shop/cart.ex"), "{s}");
  // An exact name only: `Shop.Rules` is defined nowhere, and must not
  // fall back to the file defining `Shop`.
  assert!(s.contains("[external] Shop.Rules"), "{s}");
  assert!(!s.contains("lib/shop.ex"), "{s}");
}

#[test]
fn elixir_reverse_deps() {
  let s = run_ok(&[
    "reverse-deps",
    &format!("{SHOP}/lib/shop/cart.ex"),
    "--depth",
    "1",
    "--rebuild",
  ]);
  assert!(s.contains("lib/shop.ex"), "{s}");
  assert!(s.contains("shop/pricing.ex"), "{s}");
}

#[test]
fn elixir_defimpl_depends_on_its_protocol_and_types() {
  let s = run_ok(&[
    "deps",
    &format!("{SHOP}/lib/shop/impls.ex"),
    "--depth",
    "1",
    "--rebuild",
  ]);
  // The protocol is an `impl` edge, so `cycles` counts it by default.
  for (file, kind) in [
    ("shop/proto.ex", "(impl)"),
    ("shop/payment.ex", "(ref)"),
    ("shop/receipt.ex", "(ref)"),
  ] {
    assert!(
      s.lines().any(|l| l.contains(file) && l.contains(kind)),
      "expected {file} {kind} in deps:\n{s}"
    );
  }
}

#[test]
fn elixir_cycles_leave_out_ref_edges_by_default() {
  let dir = "tests/fixtures/deps/elixir_cycles";
  // Only the `import` cycle counts; the note names the runtime one.
  let (code, stdout, stderr) = run(&["cycles", dir, "--rebuild"]);
  assert_eq!(code, 3, "stdout: {stdout}\nstderr: {stderr}");
  assert!(stdout.starts_with("1 cycle(s)"), "{stdout}");
  assert!(
    stdout.contains("c.ex") && !stdout.contains("a.ex"),
    "{stdout}"
  );
  assert!(stderr.contains("2 cycle(s), not 1"), "{stderr}");

  let (_, stdout, _) = run(&["cycles", dir, "--json", "--compact"]);
  assert!(stdout.contains("\"cycles_with_refs\":2"), "{stdout}");

  let (code, stdout, stderr) = run(&["cycles", dir, "--include-refs"]);
  assert_eq!(code, 3, "stdout: {stdout}\nstderr: {stderr}");
  assert!(stdout.starts_with("2 cycle(s)"), "{stdout}");
  assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn other_languages_do_not_import_elixir_files_by_path() {
  let s = run_ok(&["graph", SHOP, "--rebuild"]);
  // `import shop` / `import config` / `from "cart"` name no Elixir file.
  for from in ["scripts/gen.py", "assets/app.js"] {
    let block: String = s
      .split("\n\n")
      .filter(|b| b.lines().next().is_some_and(|l| l.ends_with(from)))
      .collect();
    assert!(
      !block.contains(".ex"),
      "{from} reached an Elixir file:\n{s}"
    );
  }
}

// ---- Idempotency ----

#[test]
fn graph_build_is_idempotent() {
  let s1 = run_ok(&[
    "graph",
    "tests/fixtures/deps/python_pkg",
    "--json",
    "--rebuild",
  ]);
  let s2 = run_ok(&[
    "graph",
    "tests/fixtures/deps/python_pkg",
    "--json",
    "--rebuild",
  ]);
  let extract = |s: &str| {
    let v: serde_json::Value = serde_json::from_str(s).unwrap();
    v["edges"].clone()
  };
  assert_eq!(extract(&s1), extract(&s2));
}

// ---- Depth-cap frontier reporting (issue #32) ----

/// A three-file import chain, so `--depth 1` demonstrably stops with a file
/// left to walk and `--depth 3` demonstrably does not.
fn frontier_fixture() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  let write = |rel: &str, body: &str| {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
  };
  write(
    "Cargo.toml",
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
  // a -> b -> c
  write("src/a.rs", "use crate::b::B;\npub struct A(pub B);\n");
  write("src/b.rs", "use crate::c::C;\npub struct B(pub C);\n");
  write("src/c.rs", "pub struct C;\n");
  tmp
}

fn run_in(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
  let out = Command::new(bin())
    .args(args)
    .current_dir(dir)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro");
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8(out.stdout).expect("utf8 stdout"),
    String::from_utf8(out.stderr).expect("utf8 stderr"),
  )
}

fn frontier_flag(json: &str) -> bool {
  let v: serde_json::Value = serde_json::from_str(json.trim()).expect("valid json");
  v["frontier_truncated"]
    .as_bool()
    .expect("frontier_truncated present")
}

#[test]
fn deps_depth_cutoff_reports_frontier() {
  let tmp = frontier_fixture();
  let root = tmp.path();

  // Depth 1 reaches b.rs and stops; b.rs still imports c.rs.
  let (code, out, err) = run_in(
    root,
    &[
      "deps",
      "src/a.rs",
      "--depth",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}{err}");
  assert!(frontier_flag(&out), "depth 1 left c.rs unwalked: {out}");

  // Depth 3 exhausts the chain — the flag must clear rather than stay on.
  let (_, out, _) = run_in(
    root,
    &["deps", "src/a.rs", "--depth", "3", "--json", "--compact"],
  );
  assert!(!frontier_flag(&out), "depth 3 walks the whole chain: {out}");
}

#[test]
fn deps_frontier_note_lands_on_stderr() {
  let tmp = frontier_fixture();
  let (code, out, err) = run_in(
    tmp.path(),
    &["deps", "src/a.rs", "--depth", "1", "--rebuild"],
  );
  assert_eq!(code, 0, "a qualified answer is still an answer: {out}{err}");
  assert!(
    err.contains("--depth 1") && err.contains("raise --depth"),
    "the note must name the cap and the flag that lifts it: {err}"
  );
  assert!(
    !out.contains("raise --depth"),
    "stdout carries results only (#36): {out}"
  );
}

#[test]
fn reverse_deps_depth_cutoff_reports_frontier() {
  let tmp = frontier_fixture();
  let root = tmp.path();

  // Importers of c.rs: b.rs and lib.rs (`pub mod c;`) at depth 1, a.rs at
  // depth 2. `total` counts only what the walk reached, so without the flag
  // a capped 2 is indistinguishable from a file with exactly two importers
  // (issue #32).
  let (code, out, err) = run_in(
    root,
    &[
      "reverse-deps",
      "src/c.rs",
      "--depth",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}{err}");
  let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
  assert_eq!(v["total"], 2, "{out}");
  assert_eq!(v["truncated"], false, "--limit did not cut anything: {out}");
  assert_eq!(v["frontier_truncated"], true, "--depth did: {out}");

  let (_, out, _) = run_in(
    root,
    &[
      "reverse-deps",
      "src/c.rs",
      "--depth",
      "3",
      "--json",
      "--compact",
    ],
  );
  let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
  assert_eq!(v["total"], 3, "{out}");
  assert_eq!(v["frontier_truncated"], false, "{out}");
}

#[test]
fn frontier_flag_is_absent_of_limit_truncation() {
  // The two caps are orthogonal: `--limit` cuts the display of a complete
  // walk, and must not set the depth-frontier flag.
  let tmp = frontier_fixture();
  let (_, out, _) = run_in(
    tmp.path(),
    &[
      "reverse-deps",
      "src/c.rs",
      "--depth",
      "3",
      "--limit",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
  assert_eq!(v["total"], 3, "{out}");
  assert_eq!(v["truncated"], true, "{out}");
  assert_eq!(v["frontier_truncated"], false, "{out}");
}

#[test]
fn reverse_deps_stdout_header_qualifies_a_depth_bounded_total() {
  // The count in the header is the number a reader quotes, and at `--depth
  // 1` it counts only part of the cone. The stderr note says so, but stdout
  // is where the result is (issue #32).
  let tmp = frontier_fixture();
  let root = tmp.path();

  let (code, out, err) = run_in(
    root,
    &["reverse-deps", "src/c.rs", "--depth", "1", "--rebuild"],
  );
  assert_eq!(code, 0, "{out}{err}");
  // Assert the exact form, not just the substring: the qualifier has to
  // follow `N total`, so a `(\d+) total` matcher keeps working on the
  // capped output as well as the complete one.
  assert!(
    out.contains("(2 total within --depth 1)"),
    "a depth-bounded total must say so on stdout, after the count: {out}"
  );

  // A walk that reached the end of the graph needs no qualification.
  let (_, out, _) = run_in(root, &["reverse-deps", "src/c.rs", "--depth", "3"]);
  assert!(out.contains("(3 total)"), "{out}");
  assert!(
    !out.contains("within --depth"),
    "an exhausted walk must not carry the qualifier: {out}"
  );
}

#[test]
fn reverse_deps_header_shapes_are_all_pinned() {
  // `render_reverse_deps_text` emits four headers, one per (depth cap ×
  // limit cap) combination, from one template. Pin all four: the template
  // has been rewritten twice, and the round it broke, the break was in the
  // shape no test asserted.
  let tmp = frontier_fixture();
  let root = tmp.path();
  let header = |args: &[&str]| {
    let mut argv = vec!["reverse-deps", "src/c.rs"];
    argv.extend(args);
    let (code, out, err) = run_in(root, &argv);
    assert_eq!(code, 0, "{out}{err}");
    out.lines().next().unwrap_or_default().to_string()
  };

  // Neither cap: the plain form the other three vary from.
  assert!(header(&["--depth", "3", "--rebuild"]).contains("(3 total)"));
  // `--limit` only — the pre-existing contract this change had to preserve.
  assert!(header(&["--depth", "3", "--limit", "1"])
    .contains("(3 total; showing 1 — raise --limit to see the rest)"));
  // `--depth` only.
  assert!(header(&["--depth", "1"]).contains("(2 total within --depth 1)"));
  // Both at once.
  assert!(header(&["--depth", "1", "--limit", "1"])
    .contains("(2 total within --depth 1; showing 1 — raise --limit to see the rest)"));
}

/// The path of an edge kept a `..` that an import ends in or has behind a
/// `./`, and nothing found the file by its own path then (#341).
#[test]
fn a_dot_dot_anywhere_in_an_import_is_folded() {
  let tmp = tempfile::tempdir().unwrap();
  let root = &tmp.path().join("project");
  std::fs::create_dir_all(root.join(".git")).unwrap();
  // Outside the project.
  write_in(tmp.path(), "index.ts", "export const no = 1;\n");
  write_in(tmp.path(), "__init__.py", "");
  write_in(tmp.path(), "project.ts", "export const no = 1;\n");
  write_in(tmp.path(), "project.py", "");
  write_in(root, "out.ts", "import { no } from '..';\n");
  write_in(root, "out.py", "from .. import *\n");
  write_in(root, "again.ts", "import { no } from '../project';\n");
  write_in(root, "__init__.py", "X = 1\n");
  write_in(root, "in.py", "from . import X\n");
  write_in(root, "src/index.ts", "import { one } from './a/one';\n");
  // Beside the folders, and never what `..` means.
  write_in(root, "src.ts", "export const no = 1;\n");
  write_in(root, "src/a.ts", "export const no = 1;\n");
  write_in(root, "src/a/index.ts", "export const a = 1;\n");
  write_in(root, "src/a/one.ts", "import { one } from '..';\n");
  write_in(root, "src/a/two.ts", "import { one } from './../index';\n");
  write_in(root, "src/a/b/deep.ts", "import { one } from '../..';\n");
  write_in(root, "src/a/b/up.ts", "import { a } from '../';\n");
  write_in(root, "src/a/b/twice.ts", "import { a } from '..//index';\n");
  write_in(root, "src/a/b/below.ts", "import { a } from './/up';\n");
  write_in(root, "src/a/here.js", "const a = require('.');\n");
  write_in(root, "pkg/__init__.py", "");
  write_in(root, "pkg/sub/mod.py", "from .. import *\n");
  write_in(root, "pkg/sub/deep/mod.py", "from ... import *\n");
  write_in(root, "pkg/sub/deep/none.py", "from .. import *\n");
  write_in(root, "pkg/same.py", "from . import *\n");
  write_in(root, "pkg.py", "");
  write_in(root, "stubs/__init__.pyi", "");
  write_in(
    root,
    "stubs/use.py",
    "from . import *\nfrom .low import f\n",
  );
  write_in(root, "stubs/low/__init__.pyi", "");
  write_in(root, "lib/h.php", "<?php\n");
  write_in(root, "web/a.php", "<?php\nrequire './../lib/h.php';\n");
  write_in(root, "web/a.rb", "require_relative './../lib/r'\n");
  write_in(root, "lib/r.rb", "");
  write_in(root, "web/a.cpp", "#include \"./../lib/c.h\"\n");
  write_in(root, "lib/c.h", "");
  write_in(root, "web/b.cpp", "#include \"/opt/c.h\"\n");
  write_in(root, "web/opt/c.h", "");

  let (_, edges, external) = graph_answer(root, true);
  let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
  let pairs = |rows: &serde_json::Value, to: &str| -> Vec<(String, String)> {
    let rows = rows.as_array().unwrap().iter();
    rows.map(|e| (text(&e["from"]), text(&e[to]))).collect()
  };
  let edges = pairs(&edges, "to");
  let want = [
    ("in.py", "__init__.py"),
    ("pkg/same.py", "pkg/__init__.py"),
    ("pkg/sub/deep/mod.py", "pkg/__init__.py"),
    ("pkg/sub/mod.py", "pkg/__init__.py"),
    ("src/a/b/below.ts", "src/a/b/up.ts"),
    ("src/a/b/deep.ts", "src/index.ts"),
    ("src/a/b/twice.ts", "src/a/index.ts"),
    ("src/a/b/up.ts", "src/a/index.ts"),
    ("src/a/here.js", "src/a/index.ts"),
    ("src/a/one.ts", "src/index.ts"),
    ("src/a/two.ts", "src/index.ts"),
    ("src/index.ts", "src/a/one.ts"),
    ("stubs/use.py", "stubs/__init__.pyi"),
    ("stubs/use.py", "stubs/low/__init__.pyi"),
    ("web/a.cpp", "lib/c.h"),
    ("web/a.php", "lib/h.php"),
    ("web/a.rb", "lib/r.rb"),
  ];
  let want = want.map(|(from, to)| (from.to_string(), to.to_string()));
  assert_eq!(edges, want);
  let want = [
    ("again.ts", "../project"),
    ("out.py", ".."),
    ("out.ts", ".."),
    ("pkg/sub/deep/none.py", ".."),
    ("web/b.cpp", "/opt/c.h"),
  ];
  let want = want.map(|(from, spec)| (from.to_string(), spec.to_string()));
  assert_eq!(pairs(&external, "spec"), want);

  let (_, out, _) = run_in(root, &["reverse-deps", "src/index.ts"]);
  assert!(out.contains("(3 total)"), "{out}");
  let (code, out, _) = run_in(root, &["cycles", "."]);
  assert_eq!(code, 3, "{out}");
}

#[test]
fn a_relative_import_names_no_file_elsewhere() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write_in(root, "src/a.ts", "import { api } from '../lib/api';\n");
  write_in(root, "other/lib/api.ts", "export const api = 1;\n");
  // Ruby leaves out the extension, and starts at the folder it runs in.
  write_in(
    root,
    "main.rb",
    "require './app'\nrequire './gone'\nload './Rakefile'\nrequire './'\nrequire './test/'\n",
  );
  write_in(root, "Rakefile", "");
  write_in(root, ".rb", "");
  write_in(root, "test/.rb", "");
  // Nor does it look above the root.
  let name = root.file_name().unwrap().to_string_lossy();
  write_in(root, "outside.rb", &format!("require './{name}/app'\n"));
  write_in(root, "test/app.rb", "require './app'\n");
  write_in(root, "app.rb", "");
  write_in(root, "other/gone.rb", "");
  write_in(
    root,
    "test/unit/app_test.rb",
    "require './app'\nrequire_relative './app'\n",
  );
  let (_, edges, external) = graph_answer(root, true);
  assert_eq!(edges.as_array().unwrap().len(), 4, "{edges}");
  assert!(has_edge(&edges, "main.rb", "Rakefile"), "{edges}");
  // The nearest one that is not the file itself.
  for (importer, target) in [
    ("main.rb", "app.rb"),
    ("test/app.rb", "app.rb"),
    ("test/unit/app_test.rb", "test/app.rb"),
  ] {
    assert!(has_edge(&edges, importer, target), "{edges}");
  }
  for spec in ["../lib/api", "./gone", "./app"] {
    assert!(
      external.to_string().contains(&format!("{spec}\"")),
      "{spec}: {external}"
    );
  }
}

#[test]
#[cfg(unix)]
fn an_absolute_include_can_lead_into_the_project() {
  let tmp = tempfile::tempdir().unwrap();
  let root = &tmp.path().canonicalize().unwrap();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  let include = format!("#include \"{}/lib/c.h\"\n", root.display());
  write_in(root, "web/a.c", &include);
  write_in(root, "lib/c.h", "");
  let (_, edges, _) = graph_answer(root, true);
  assert!(has_edge(&edges, "web/a.c", "lib/c.h"), "{edges}");
}

// ---- Incremental update parity (issue #93) ----
//
// An incremental update must give the answer a cold build gives. Each test
// builds the cache, changes the tree, reads the graph through the update,
// and compares it with `--rebuild`. The change never touches the importer,
// so only resolving it again can move its edge.

fn write_in(root: &std::path::Path, rel: &str, body: &str) {
  let p = root.join(rel);
  std::fs::create_dir_all(p.parent().unwrap()).unwrap();
  std::fs::write(p, body).unwrap();
}

/// File count, edges, and external imports of `graph . --json`, the part
/// of the answer an incremental update can get wrong.
fn graph_answer(
  root: &std::path::Path,
  rebuild: bool,
) -> (serde_json::Value, serde_json::Value, serde_json::Value) {
  let mut args = vec!["graph", ".", "--json"];
  if rebuild {
    args.push("--rebuild");
  }
  let (code, out, err) = run_in(root, &args);
  assert_eq!(code, 0, "stdout: {}\nstderr: {}", out, err);
  let v: serde_json::Value = serde_json::from_str(&out).unwrap();
  (
    v["file_count"].clone(),
    v["edges"].clone(),
    v["external"].clone(),
  )
}

fn has_edge(edges: &serde_json::Value, from: &str, to: &str) -> bool {
  edges
    .as_array()
    .unwrap()
    .iter()
    .any(|e| e["from"] == from && e["to"] == to)
}

/// Build the cache, apply `change`, then check the incremental answer
/// against a cold build. Returns the incremental edges.
fn incremental_matches_cold(
  root: &std::path::Path,
  change: impl FnOnce(&std::path::Path),
) -> serde_json::Value {
  std::fs::create_dir_all(root.join(".git")).unwrap();
  graph_answer(root, true);
  change(root);
  let incremental = graph_answer(root, false);
  let cold = graph_answer(root, true);
  assert_eq!(
    incremental, cold,
    "incremental update differs from a cold build"
  );
  incremental.1
}

#[test]
fn incremental_update_resolves_unchanged_files_after_an_add_and_a_delete() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "a.py", "import b\nimport c\nimport d\n");
  write_in(root, "b.py", "X = 1\n");
  write_in(root, "c.py", "Y = 2\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "d.py", "Z = 3\n");
    std::fs::remove_file(root.join("c.py")).unwrap();
  });
  assert!(has_edge(&edges, "a.py", "d.py"), "{}", edges);
  assert!(!has_edge(&edges, "a.py", "c.py"), "{}", edges);
}

#[test]
fn incremental_update_follows_an_elixir_module_to_its_new_file() {
  // No file is added or deleted: the module moves between two files, and
  // only their contents say where it is.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "mix.exs", "defmodule App.MixProject do\nend\n");
  write_in(root, "lib/a.ex", "defmodule A do\n  alias Foo.Bar\nend\n");
  write_in(root, "lib/x.ex", "defmodule Foo.Bar do\nend\n");
  write_in(root, "lib/y.ex", "defmodule Other do\nend\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "lib/x.ex", "defmodule Other.Moved do\nend\n");
    write_in(root, "lib/y.ex", "defmodule Foo.Bar do\n  # moved\nend\n");
  });
  assert!(has_edge(&edges, "lib/a.ex", "lib/y.ex"), "{}", edges);
  assert!(!has_edge(&edges, "lib/a.ex", "lib/x.ex"), "{}", edges);
}

#[test]
fn incremental_update_moves_an_edge_to_a_closer_new_file() {
  // The importer's edge already resolves; a file added nearer to it wins
  // the same suffix, as it does in a cold build.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "x/src/util.rs", "pub fn f() {}\n");
  write_in(
    root,
    "y/src/main.rs",
    "use crate::util::f;\nfn main() { f(); }\n",
  );
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "y/src/util.rs", "pub fn f() {}\n");
  });
  assert!(
    has_edge(&edges, "y/src/main.rs", "y/src/util.rs"),
    "{}",
    edges
  );
  assert!(
    !has_edge(&edges, "y/src/main.rs", "x/src/util.rs"),
    "{}",
    edges
  );
}

#[test]
fn incremental_update_parses_an_edited_file_again() {
  // The edited file's own imports change, so its cached imports must not
  // be kept: one import line replaced, one added.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "a.py", "import b\n");
  write_in(root, "b.py", "X = 1\n");
  write_in(root, "c.py", "Y = 2\n");
  write_in(root, "d.py", "Z = 3\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "a.py", "import c\nimport d\n");
  });
  assert!(has_edge(&edges, "a.py", "c.py"), "{}", edges);
  assert!(has_edge(&edges, "a.py", "d.py"), "{}", edges);
  assert!(!has_edge(&edges, "a.py", "b.py"), "{}", edges);
}

#[test]
fn incremental_update_drops_a_deleted_importer() {
  // The deleted file imports something, so a graph that kept its entry or
  // its cached imports would still show its edge and count it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "a.py", "import b\n");
  write_in(root, "b.py", "X = 1\n");
  write_in(root, "gone.py", "import b\nimport missing\n");
  let edges = incremental_matches_cold(root, |root| {
    std::fs::remove_file(root.join("gone.py")).unwrap();
  });
  assert!(has_edge(&edges, "a.py", "b.py"), "{}", edges);
  assert!(!has_edge(&edges, "gone.py", "b.py"), "{}", edges);
}

// ---- Change detection covers every deps input (issue #123) ----
//
// Each change below is the only change in the tree. The cache must notice
// it on its own: a file the deps graph reads but the freshness check does
// not track keeps its old answer until `--rebuild`.

#[test]
fn incremental_update_sees_an_edit_to_a_hidden_file() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, ".cfg/h.py", "import x\n");
  write_in(root, "x.py", "X = 1\n");
  write_in(root, "y.py", "Y = 1\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, ".cfg/h.py", "import y\n");
  });
  assert!(has_edge(&edges, ".cfg/h.py", "y.py"), "{}", edges);
}

#[test]
fn incremental_update_sees_an_edit_to_a_file_over_the_search_size_cap() {
  // The search index skips files over 2 MB; the deps graph reads them.
  let pad = "#".repeat(2_100_000);
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "big.py", &format!("import x\n{}\n", pad));
  write_in(root, "x.py", "X = 1\n");
  write_in(root, "y.py", "Y = 1\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "big.py", &format!("import y\n{}\n", pad));
  });
  assert!(has_edge(&edges, "big.py", "y.py"), "{}", edges);
}

#[test]
fn incremental_update_sees_an_edit_to_go_mod() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "go.mod", "module example.com/old\n");
  write_in(
    root,
    "main.go",
    "package main\n\nimport \"example.com/new/pkg\"\n\nfunc main() { pkg.P() }\n",
  );
  write_in(root, "pkg/p.go", "package pkg\n\nfunc P() {}\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "go.mod", "module example.com/new\n");
  });
  assert!(has_edge(&edges, "main.go", "pkg/p.go"), "{}", edges);
}

#[test]
fn incremental_update_sees_an_edit_to_tsconfig_json() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@old/*": ["lib/*"] } } }"#,
  );
  write_in(root, "a.ts", "import { u } from \"@lib/u\";\n");
  write_in(root, "lib/u.ts", "export const u = 1;\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "tsconfig.json",
      r#"{ "compilerOptions": { "paths": { "@lib/*": ["lib/*"] } } }"#,
    );
  });
  assert!(has_edge(&edges, "a.ts", "lib/u.ts"), "{}", edges);
}

#[test]
fn incremental_update_sees_an_edit_to_a_gitignored_tsconfig_json() {
  // The walk skips an ignored file, but the alias reader opens the root
  // manifests by name, so the freshness check adds them by name too.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write_in(root, ".gitignore", "tsconfig.json\n");
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@old/*": ["lib/*"] } } }"#,
  );
  write_in(root, "a.ts", "import { u } from \"@lib/u\";\n");
  write_in(root, "lib/u.ts", "export const u = 1;\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "tsconfig.json",
      r#"{ "compilerOptions": { "paths": { "@lib/*": ["lib/*"] } } }"#,
    );
  });
  assert!(has_edge(&edges, "a.ts", "lib/u.ts"), "{}", edges);
}

#[test]
fn incremental_update_sees_an_edit_to_composer_json() {
  // Two classes share a name, so only the PSR-4 mapping decides which one
  // `use Vendor\Account;` reaches.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "composer.json",
    r#"{ "autoload": { "psr-4": { "Vendor\\": "a/" } } }"#,
  );
  write_in(root, "User.php", "<?php\nuse Vendor\\Account;\n");
  write_in(root, "a/Account.php", "<?php\nclass Account {}\n");
  write_in(root, "b/Account.php", "<?php\nclass Account {}\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "composer.json",
      r#"{ "autoload": { "psr-4": { "Vendor\\": "b/" } } }"#,
    );
  });
  assert!(has_edge(&edges, "User.php", "b/Account.php"), "{}", edges);
}

#[test]
fn incremental_update_sees_a_non_source_import_target_come_and_go() {
  // A relative import may name any file, and the resolver checks that it
  // exists. The graph depends on those files existing, whatever they hold.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "a.ts",
    "import d from \"./data.json\";\nimport l from \"./later.json\";\n",
  );
  write_in(root, "data.json", "{}\n");
  write_in(root, "b.ts", "import s from \"./logo.svg\";\n");
  write_in(root, "logo.svg", "<svg/>\n");
  let edges = incremental_matches_cold(root, |root| {
    std::fs::remove_file(root.join("data.json")).unwrap();
    std::fs::remove_file(root.join("logo.svg")).unwrap();
    write_in(root, "later.json", "{}\n");
  });
  assert!(has_edge(&edges, "a.ts", "later.json"), "{}", edges);
  assert!(!has_edge(&edges, "a.ts", "data.json"), "{}", edges);
  assert!(!has_edge(&edges, "b.ts", "logo.svg"), "{}", edges);
}

#[test]
fn a_bare_typescript_import_is_external_without_a_base_url() {
  // A bare specifier names a package unless `tsconfig.json` maps it: it
  // is not the project file whose path happens to end in it (#127).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "scripts/react.py", "def useState():\n    pass\n");
  write_in(root, "source/types/ky.ts", "export class NetworkError {}\n");
  write_in(root, "src/util.ts", "export const u = 1;\n");
  write_in(
    root,
    "src/c.ts",
    "import { useState } from \"react\";\nimport { NetworkError } from \"ky\";\nimport { u } from \"./util\";\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(has_edge(&edges, "src/c.ts", "src/util.ts"), "{}", edges);
  assert!(
    !has_edge(&edges, "src/c.ts", "scripts/react.py"),
    "{}",
    edges
  );
  assert!(
    !has_edge(&edges, "src/c.ts", "source/types/ky.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_bare_typescript_import_resolves_under_the_base_url() {
  // `baseUrl` alone, without `paths`, makes `components/Button` a project
  // path, anchored at that directory.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
  );
  write_in(root, "src/components/Button.ts", "export const b = 1;\n");
  write_in(root, "other/components/Button.ts", "export const b = 2;\n");
  write_in(root, "src/components/index.ts", "export const i = 1;\n");
  write_in(
    root,
    "src/app.ts",
    "import { b } from \"components/Button\";\nimport { i } from \"components\";\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/components/Button.ts"),
    "{}",
    edges
  );
  assert!(
    has_edge(&edges, "src/app.ts", "src/components/index.ts"),
    "{}",
    edges
  );
  assert!(
    !has_edge(&edges, "src/app.ts", "other/components/Button.ts"),
    "{}",
    edges
  );
}

#[test]
fn python_an_absolute_from_import_resolves_to_the_module_file() {
  // `from a import real` names `real` in `a.py`: the name is not a file.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "a.py", "def real():\n    pass\n");
  write_in(root, "pkg/__init__.py", "");
  write_in(root, "pkg/mod.py", "def f():\n    pass\n");
  write_in(
    root,
    "c.py",
    "from a import real as alias\nfrom pkg.mod import f\nfrom pkg import mod\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "d.py", "\n"));
  assert!(has_edge(&edges, "c.py", "a.py"), "{}", edges);
  assert!(has_edge(&edges, "c.py", "pkg/mod.py"), "{}", edges);
}

#[test]
fn a_bare_typescript_import_under_a_root_base_url_is_still_a_package() {
  // `"baseUrl": "."` makes `react` the root's `react.ts` if there is one,
  // not any file whose path ends in `react`. `.config/preview` starts there
  // too: only `./` and `../` start at the importer.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "." } }"#,
  );
  write_in(root, "scripts/react.py", "def useState():\n    pass\n");
  write_in(root, "src/util.ts", "export const u = 1;\n");
  write_in(root, ".config/preview.ts", "export const p = 1;\n");
  write_in(
    root,
    "src/c.ts",
    "import { useState } from \"react\";\nimport { u } from \"src/util\";\nimport { p } from \".config/preview\";\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    !has_edge(&edges, "src/c.ts", "scripts/react.py"),
    "{}",
    edges
  );
  for target in ["src/util.ts", ".config/preview.ts"] {
    assert!(has_edge(&edges, "src/c.ts", target), "{}", edges);
  }
}

#[test]
fn a_python_import_resolves_only_to_a_python_file() {
  // The suffix index holds every language's files; `requests` and `os`
  // here are TypeScript, so the imports stay external (#127).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "web/requests.ts", "export function get() {}\n");
  write_in(root, "web/os.ts", "export const sep = 1;\n");
  write_in(root, "util.py", "def f():\n    pass\n");
  write_in(root, "tools/xml.py", "def f():\n    pass\n");
  write_in(
    root,
    "c.py",
    "import requests\nimport os.path\nfrom requests import get\nfrom util import f\nimport xml.etree\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "d.py", "\n"));
  assert!(!has_edge(&edges, "c.py", "web/requests.ts"), "{}", edges);
  assert!(!has_edge(&edges, "c.py", "web/os.ts"), "{}", edges);
  assert!(has_edge(&edges, "c.py", "util.py"), "{}", edges);
  // `import xml.etree` names the module `xml.etree`, so only a
  // `from … import` drops the last segment: `tools/xml.py` is not it.
  assert!(!has_edge(&edges, "c.py", "tools/xml.py"), "{}", edges);
}

/// `src/app.ts` imports `lib/helpers` and `@app/util`; under `"baseUrl":
/// "src"` they are `src/lib/helpers.ts` and `src/app/util.ts`.
fn base_url_fixture(root: &std::path::Path) {
  write_in(root, "src/lib/helpers.ts", "export const h = 1;\n");
  write_in(root, "src/app/util.ts", "export const u = 1;\n");
  write_in(
    root,
    "src/app.ts",
    "import { h } from \"lib/helpers\";\nimport { u } from \"@app/util\";\n",
  );
}

#[test]
fn a_base_url_is_read_from_a_tsconfig_with_block_comments() {
  // What `tsc --init` writes: block comments, some after a value and some
  // spanning lines, beside strings that hold `/*` and `*/` themselves.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "tsconfig.json",
    r#"{
  /* Visit https://aka.ms/tsconfig to read more about this file */
  "compilerOptions": {
    "target": "es2016",                                  /* Set the JavaScript language version. */
    /* "rootDir": "./",
       spans lines */
    "baseUrl": "./src",                                  /* Specify the base directory. */
    "paths": { "@app/*": ["app/*"] },                    // `paths` too
  },
  "include": ["src/**/*", "types/*.d.ts"],
}
"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{}",
    edges
  );
  assert!(
    has_edge(&edges, "src/app.ts", "src/app/util.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_base_url_is_read_from_a_tsconfig_saved_with_a_byte_order_mark() {
  // Visual Studio saves `tsconfig.json` with a UTF-8 BOM, and `tsc`
  // reads it as if the BOM were not there.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "tsconfig.json",
    "\u{feff}{ \"compilerOptions\": { \"baseUrl\": \"src\", \"paths\": { \"@app/*\": [\"app/*\"] } } }",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{}",
    edges
  );
  assert!(
    has_edge(&edges, "src/app.ts", "src/app/util.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_null_base_url_or_paths_clears_the_inherited_setting() {
  // `tsc` clears an inherited `baseUrl` or `paths` on an explicit
  // `null`. A root `lib/helpers.ts` and `app/util.ts` would otherwise
  // be the targets under the cleared `"baseUrl": "."`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(root, "lib/helpers.ts", "export const h = 2;\n");
  write_in(root, "app/util.ts", "export const u = 2;\n");
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@app/*": ["app/*"] } } }"#,
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json", "compilerOptions": { "baseUrl": null, "paths": null } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  for target in [
    "lib/helpers.ts",
    "app/util.ts",
    "src/lib/helpers.ts",
    "src/app/util.ts",
  ] {
    assert!(!has_edge(&edges, "src/app.ts", target), "{target}: {edges}");
  }
}

#[test]
fn a_missing_base_url_keeps_the_inherited_setting() {
  // An absent property is not `null`: the child inherits.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src", "paths": { "@app/*": ["app/*"] } } }"#,
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json", "compilerOptions": { "strict": true } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  for target in ["src/lib/helpers.ts", "src/app/util.ts"] {
    assert!(has_edge(&edges, "src/app.ts", target), "{target}: {edges}");
  }
}

#[test]
fn a_null_paths_clears_only_the_inherited_aliases() {
  // `"paths": null` on its own: `@app/util` has no alias left, while the
  // inherited `baseUrl` still makes `lib/helpers` `src/lib/helpers.ts`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src", "paths": { "@app/*": ["app/*"] } } }"#,
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json", "compilerOptions": { "paths": null } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "src/app.ts", "src/app/util.ts"),
    "{edges}"
  );
}

#[test]
fn a_null_base_url_leaves_the_inherited_paths_under_their_own_config() {
  // `"baseUrl": null` on its own: `lib/helpers` is no longer under `src/`,
  // and with no `baseUrl` the inherited `paths` target resolves against the
  // directory of the config that sets it, so `@app/util` is
  // `configs/app/util.ts`, not `src/app/util.ts`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(root, "configs/app/util.ts", "export const u = 3;\n");
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src", "paths": { "@app/*": ["./app/*"] } } }"#,
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json", "compilerOptions": { "baseUrl": null } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "configs/app/util.ts"),
    "{edges}"
  );
  for target in ["src/lib/helpers.ts", "src/app/util.ts"] {
    assert!(!has_edge(&edges, "src/app.ts", target), "{target}: {edges}");
  }
}

#[test]
fn a_paths_target_names_the_file_under_its_base_not_one_nearer_the_importer() {
  // `@app/*` maps to the root's `src/*`. A `src/util.ts` beside the
  // importer ends in the same path, but `tsc` resolves the target
  // under its base only.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "src/util.ts", "export const u = 1;\n");
  write_in(root, "packages/client/src/util.ts", "export const u = 2;\n");
  write_in(
    root,
    "packages/client/main.ts",
    "import { u } from \"@app/util\";\n",
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@app/*": ["src/*"] } } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "packages/client/main.ts", "src/util.ts"),
    "{}",
    edges
  );
  assert!(
    !has_edge(
      &edges,
      "packages/client/main.ts",
      "packages/client/src/util.ts"
    ),
    "{}",
    edges
  );
}

#[test]
fn a_non_ascii_base_url_names_its_directory() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "源码/helpers.ts", "export const h = 1;\n");
  write_in(root, "源码/app.ts", "import { h } from \"helpers\";\n");
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "源码", }, }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "源码/app.ts", "源码/helpers.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_base_url_is_inherited_through_a_relative_extends() {
  // `baseUrl` and `paths` resolve against the file that sets them, and
  // `extends` may leave out `.json`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base", "compilerOptions": { "strict": true } }"#,
  );
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src", "paths": { "@app/*": ["app/*"] } } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{}",
    edges
  );
  assert!(
    has_edge(&edges, "src/app.ts", "src/app/util.ts"),
    "{}",
    edges
  );
}

#[test]
fn an_edit_to_an_extended_tsconfig_reaches_the_cached_graph() {
  // Only `configs/base.json` changes; the cache must still see it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(root, "lib/lib/helpers.ts", "export const h = 2;\n");
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": ["./configs/base.json"] }"#,
  );
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src" } }"#,
  );
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "configs/base.json",
      r#"{ "compilerOptions": { "baseUrl": "../lib" } }"#,
    )
  });
  assert!(
    has_edge(&edges, "src/app.ts", "lib/lib/helpers.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_javascript_project_reads_its_base_url_from_jsconfig() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "src/lib/helpers.js", "export const h = 1;\n");
  write_in(root, "src/app.js", "import { h } from \"lib/helpers\";\n");
  write_in(
    root,
    "jsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.js", "\n"));
  assert!(
    has_edge(&edges, "src/app.js", "src/lib/helpers.js"),
    "{}",
    edges
  );
}

#[test]
fn a_shared_base_config_keeps_its_settings_under_a_later_parent() {
  // The root extends `[a, b]`, and both extend `shared`. `a` overrides
  // the `baseUrl` that `shared` sets; `b` inherits it, and the later
  // entry wins, as in `tsc`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(root, "lib/lib/helpers.ts", "export const h = 2;\n");
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": ["./configs/a.json", "./configs/b.json"] }"#,
  );
  write_in(
    root,
    "configs/shared.json",
    r#"{ "compilerOptions": { "baseUrl": "../src" } }"#,
  );
  write_in(
    root,
    "configs/a.json",
    r#"{ "extends": "./shared.json", "compilerOptions": { "baseUrl": "../lib" } }"#,
  );
  write_in(root, "configs/b.json", r#"{ "extends": "./shared.json" }"#);
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{}",
    edges
  );
  assert!(
    !has_edge(&edges, "src/app.ts", "lib/lib/helpers.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_paths_target_that_leaves_its_config_directory_names_the_file() {
  // No `baseUrl`: the `paths` targets resolve against the config that
  // sets them, and `../src/app/*` from `configs/` is `src/app/*`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json" }"#,
  );
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "paths": { "@app/*": ["../src/app/*"] } } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "src/app/util.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_base_config_that_stops_parsing_reaches_the_cached_graph() {
  // `configs/base.json` is valid, then is not: a cold build then reads
  // no `baseUrl`, and the update must see the edit.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "tsconfig.json",
    r#"{ "extends": "./configs/base.json" }"#,
  );
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src" } }"#,
  );
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "configs/base.json",
      r#"{ "compilerOptions": { "baseUrl": "#,
    )
  });
  assert!(
    !has_edge(&edges, "src/app.ts", "src/lib/helpers.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_base_url_import_with_a_parent_segment_names_the_file() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  base_url_fixture(root);
  write_in(
    root,
    "src/other.ts",
    "import { u } from \"lib/../app/util\";\n",
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/other.ts", "src/app/util.ts"),
    "{}",
    edges
  );
}

#[test]
fn a_base_url_import_finds_each_file_form_the_probe_tries() {
  // A `.d.ts` file, a spec with its own extension, and a directory's
  // `index.ts` or `index.d.ts`, each under `baseUrl`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "src/types/env.d.ts", "export type E = 1;\n");
  write_in(root, "src/lib/x.js", "export const x = 1;\n");
  write_in(root, "src/ui/index.ts", "export const u = 1;\n");
  write_in(root, "src/decl/index.d.ts", "export type D = 1;\n");
  write_in(
    root,
    "src/app/main.ts",
    "import { E } from \"types/env\";\nimport { x } from \"lib/x.js\";\nimport { u } from \"ui\";\nimport { D } from \"decl\";\n",
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  for target in [
    "src/types/env.d.ts",
    "src/lib/x.js",
    "src/ui/index.ts",
    "src/decl/index.d.ts",
  ] {
    assert!(
      has_edge(&edges, "src/app/main.ts", target),
      "{target}: {edges}"
    );
  }
}

#[test]
fn a_paths_import_finds_each_file_form_the_probe_tries() {
  // A `paths` target is probed as a `baseUrl` candidate is: a spec with
  // its own extension, an exact target with one, and a directory's
  // `index.ts`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "src/util.ts", "export const u = 1;\n");
  write_in(root, "src/config.ts", "export const c = 1;\n");
  write_in(root, "src/ui/index.ts", "export const i = 1;\n");
  write_in(
    root,
    "app/main.ts",
    "import { u } from \"@app/util.ts\";\nimport { c } from \"@cfg\";\nimport { i } from \"@app/ui\";\n",
  );
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@app/*": ["src/*"], "@cfg": ["src/config.ts"] } } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  for target in ["src/util.ts", "src/config.ts", "src/ui/index.ts"] {
    assert!(has_edge(&edges, "app/main.ts", target), "{target}: {edges}");
  }
}

#[test]
fn paths_keys_match_as_tsc_matches_them() {
  // #141, checked against `tsc --traceResolution`: every target is tried in
  // order, a `*` may stand anywhere in the key, a key without one takes
  // only the specifier equal to it, and of two keys that take a specifier
  // the one with the longer prefix wins.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "gen/x.ts", "export const x = 1;\n");
  write_in(root, "src/util2.ts", "export const u = 2;\n");
  write_in(root, "src/config.ts", "export const c = 3;\n");
  write_in(root, "src/config-dev.ts", "export const d = 4;\n");
  write_in(root, "src/foo/lib.ts", "export const l = 5;\n");
  write_in(root, "src/app/shared/x.ts", "export const y = 1;\n");
  write_in(root, "libs/shared/x.ts", "export const y = 2;\n");
  write_in(
    root,
    "main.ts",
    "import { x } from '@app/x';\nimport { u } from 'util2';\nimport { c } from '@cfg';\n\
     import { l } from '@lib/foo/lib';\nimport { y } from '@sh/shared/x';\n",
  );
  write_in(root, "dev.ts", "import { d } from '@cfg-dev';\n");
  // A key whose one target leaves the root still beats `*`.
  write_in(root, "src/@out.ts", "export const o = 6;\n");
  write_in(root, "out.ts", "import { o } from '@out';\n");
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "baseUrl": ".", "paths": {
      "@app/*": ["src/*", "gen/*"],
      "*": ["src/*"],
      "@cfg": ["src/config"],
      "@out": ["../outside/x"],
      "@lib/*/lib": ["src/*/lib"],
      "@sh/*": ["src/app/*"],
      "@sh/shared/*": ["libs/shared/*"] } } }"#,
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  // The second target, a key that is all `*`, an exact key, a `*` inside
  // the key, and the longer of two prefixes.
  for target in [
    "gen/x.ts",
    "src/util2.ts",
    "src/config.ts",
    "src/foo/lib.ts",
    "libs/shared/x.ts",
  ] {
    assert!(has_edge(&edges, "main.ts", target), "{target}: {edges}");
  }
  // The shorter of two prefixes loses.
  assert!(
    !has_edge(&edges, "main.ts", "src/app/shared/x.ts"),
    "{edges}"
  );
  // `@cfg` is no prefix of `@cfg-dev`, which names no file at all, and
  // `@out` is its own key, whose target is outside the project.
  for importer in ["dev.ts", "out.ts"] {
    let from = edges
      .as_array()
      .unwrap()
      .iter()
      .filter(|e| e["from"] == importer)
      .count();
    assert_eq!(from, 0, "{importer}: {edges}");
  }
}

// ---- Rust module paths (#135, #133, #154) ----
//
// A Rust path names a module in the module tree, as rustc walks it: from
// the crate root for `crate::` and the package name, from the file's own
// module for `self::` and `mod x;`, one module up for each `super::`.

/// Write `files` into a new crate, then return the edges and external
/// imports of a cold build.
fn rust_crate(files: &[(&str, &str)]) -> (tempfile::TempDir, serde_json::Value, serde_json::Value) {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
  for (rel, body) in files {
    write_in(tmp.path(), rel, body);
  }
  let (_, edges, external) = graph_answer(tmp.path(), true);
  (tmp, edges, external)
}

/// The external specs of `from`.
fn externals_of(external: &serde_json::Value, from: &str) -> Vec<String> {
  // The key is absent when no file has an external import.
  external
    .as_array()
    .into_iter()
    .flatten()
    .filter(|e| e["from"] == from)
    .map(|e| e["spec"].as_str().unwrap().to_string())
    .collect()
}

/// The #135 layout: `src/a.rs` owns `src/a/`, and `src/util.rs` is a decoy
/// one level up.
const RUST_FILE_MODULE_WITH_FOLDER: &[(&str, &str)] = &[
  ("Cargo.toml", "[package]\nname = \"x\"\n"),
  ("src/lib.rs", "mod a;\nmod util;\npub fn top() {}\n"),
  ("src/util.rs", "pub fn helper() {}\n"),
  ("src/a.rs", "mod b;\nmod util;\nmod missing;\n"),
  ("src/a/util.rs", "pub fn helper() {}\n"),
  (
    "src/a/b.rs",
    "use super::util;\nuse super::util::helper as h2;\nuse crate::top as t;\npub fn go() { util::helper(); h2(); t(); }\n",
  ),
];

#[test]
fn rust_file_module_owns_the_folder_of_its_name() {
  let (_tmp, edges, external) = rust_crate(RUST_FILE_MODULE_WITH_FOLDER);
  // `mod b;` and `mod util;` in `src/a.rs` are in `src/a/`.
  assert!(has_edge(&edges, "src/a.rs", "src/a/b.rs"), "{edges}");
  assert!(has_edge(&edges, "src/a.rs", "src/a/util.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/a.rs", "src/util.rs"), "{edges}");
  // `super` in `src/a/b.rs` is the module `a`, and `crate` is `lib.rs`.
  assert!(has_edge(&edges, "src/a/b.rs", "src/a/util.rs"), "{edges}");
  assert!(has_edge(&edges, "src/a/b.rs", "src/lib.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/a/b.rs", "src/util.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/a/b.rs").is_empty(),
    "{external}"
  );
  // A `mod x;` with no file stays external.
  assert_eq!(
    externals_of(&external, "src/a.rs"),
    ["missing"],
    "{external}"
  );
}

#[test]
fn rust_file_module_calls_reach_the_folder_of_its_name() {
  let (tmp, _, _) = rust_crate(RUST_FILE_MODULE_WITH_FOLDER);
  let (code, out, err) = run_in(tmp.path(), &["callees", "go", "--rebuild"]);
  assert_eq!(code, 0, "stdout: {out}\nstderr: {err}");
  // `h2()` goes through its `use`, and `t()` reaches `lib.rs`.
  assert!(
    out.contains("src/a/util.rs::helper  (Exact)"),
    "`h2()`:\n{out}"
  );
  assert!(out.contains("src/lib.rs::top  (Exact)"), "`t()`:\n{out}");
  // `util::helper()` is a path call: only the dep graph narrows it, and
  // through `lib.rs` the file reaches both `helper`s. It must not take
  // the decoy.
  assert!(!out.contains("src/util.rs::helper"), "{out}");
}

#[test]
fn rust_super_in_a_child_of_a_mod_rs_folder_is_that_folder() {
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod m;\nmod b;\n"),
    ("src/b.rs", "pub fn decoy() {}\n"),
    ("src/m/mod.rs", "mod a;\nmod b;\n"),
    ("src/m/b.rs", "pub fn bf() {}\n"),
    ("src/m/a.rs", "use super::b;\npub fn go() { b::bf(); }\n"),
  ]);
  assert!(has_edge(&edges, "src/m/a.rs", "src/m/b.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/m/a.rs", "src/b.rs"), "{edges}");
}

#[test]
fn rust_crate_path_to_an_item_reaches_the_crate_root() {
  for root in ["src/lib.rs", "src/main.rs"] {
    let (_tmp, edges, external) = rust_crate(&[
      ("Cargo.toml", "[package]\nname = \"x\"\n"),
      (root, "mod c;\npub fn top() {}\n"),
      ("src/c.rs", "use crate::top;\npub fn f() { top(); }\n"),
    ]);
    assert!(has_edge(&edges, "src/c.rs", root), "{root}: {edges}");
    assert!(externals_of(&external, "src/c.rs").is_empty(), "{external}");
  }
}

#[test]
fn rust_use_path_into_a_mod_rs_folder_resolves() {
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod c;\nmod m;\n"),
    ("src/m/mod.rs", "pub fn real() {}\n"),
    (
      "src/c.rs",
      "use crate::m::real as m_real;\npub fn via_mod() { m_real(); }\n",
    ),
  ]);
  assert!(has_edge(&edges, "src/c.rs", "src/m/mod.rs"), "{edges}");
  assert!(externals_of(&external, "src/c.rs").is_empty(), "{external}");
}

#[test]
fn rust_use_through_the_package_name_reaches_the_library() {
  // Cargo turns `-` into `_` in the crate name.
  for (name, path) in [("mycli", "mycli::run"), ("my-cli", "my_cli::run")] {
    let (_tmp, edges, external) = rust_crate(&[
      ("Cargo.toml", &format!("[package]\nname = \"{name}\"\n")),
      ("src/lib.rs", "pub fn run() {}\n"),
      (
        "src/main.rs",
        &format!("use {path};\nfn main() {{ run(); }}\n"),
      ),
    ]);
    assert!(
      has_edge(&edges, "src/main.rs", "src/lib.rs"),
      "{name}: {edges}"
    );
    assert!(
      externals_of(&external, "src/main.rs").is_empty(),
      "{external}"
    );
  }
}

/// Whether `from` has a `use` edge to `to`, apart from any `mod x;` edge.
fn has_use_edge(edges: &serde_json::Value, from: &str, to: &str) -> bool {
  edges
    .as_array()
    .unwrap()
    .iter()
    .any(|e| e["from"] == from && e["to"] == to && e["kind"] == "use")
}

/// A package named like one of its library's child modules (`engine` with
/// `src/engine.rs`).
const RUST_PACKAGE_NAMED_LIKE_A_CHILD: &[(&str, &str)] = &[
  ("Cargo.toml", "[package]\nname = \"engine\"\n"),
  (
    "src/lib.rs",
    "pub mod engine;\npub mod user;\nuse engine::run as r;\npub fn run() {}\npub fn go() { r(); }\n",
  ),
  ("src/engine.rs", "pub fn run() {}\n"),
  ("src/user.rs", "use engine::run as r3;\npub fn go3() { r3(); }\n"),
  ("src/main.rs", "use engine::run;\nfn main() { run(); }\n"),
];

#[test]
fn rust_use_of_a_child_module_named_like_the_package_is_that_module() {
  let (_tmp, edges, _) = rust_crate(RUST_PACKAGE_NAMED_LIKE_A_CHILD);
  // In `lib.rs`, `engine` is the child module before the crate's name.
  assert!(
    has_use_edge(&edges, "src/lib.rs", "src/engine.rs"),
    "{edges}"
  );
  // `src/user.rs` has no child `engine`, and `main.rs` is another crate
  // root: both keep the package-name rule.
  assert!(has_use_edge(&edges, "src/user.rs", "src/lib.rs"), "{edges}");
  assert!(
    !has_use_edge(&edges, "src/user.rs", "src/engine.rs"),
    "{edges}"
  );
  assert!(has_use_edge(&edges, "src/main.rs", "src/lib.rs"), "{edges}");
  assert!(
    !has_use_edge(&edges, "src/main.rs", "src/engine.rs"),
    "{edges}"
  );
}

#[test]
fn rust_call_through_a_child_module_named_like_the_package_reaches_it() {
  let (tmp, _, _) = rust_crate(RUST_PACKAGE_NAMED_LIKE_A_CHILD);
  let (code, out, err) = run_in(tmp.path(), &["callees", "go", "--rebuild"]);
  assert_eq!(code, 0, "stdout: {out}\nstderr: {err}");
  assert!(out.contains("src/engine.rs::run  (Exact)"), "`r()`:\n{out}");
  assert!(!out.contains("src/lib.rs::run"), "`r()`:\n{out}");
}

#[test]
fn rust_each_super_goes_up_one_module() {
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod a;\nmod x;\nmod y;\n"),
    ("src/x.rs", "pub fn decoy() {}\n"),
    ("src/y.rs", "pub fn y() {}\n"),
    ("src/a.rs", "mod b;\nmod x;\n"),
    ("src/a/x.rs", "pub fn x() {}\n"),
    ("src/a/b.rs", "mod c;\n"),
    ("src/a/b/x.rs", "pub fn decoy() {}\n"),
    (
      "src/a/b/c.rs",
      "use super::super::x;\nuse super::super::super::y;\n",
    ),
  ]);
  assert!(has_edge(&edges, "src/a/b/c.rs", "src/a/x.rs"), "{edges}");
  assert!(has_edge(&edges, "src/a/b/c.rs", "src/y.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/a/b/c.rs", "src/x.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/a/b/c.rs", "src/a/b/x.rs"), "{edges}");
}

#[test]
fn rust_paths_inside_an_inline_module_start_at_that_module() {
  // `super` in `mod tests { … }` is the file's own module, and `mod deep;`
  // in `mod inner { … }` is in the folder `inner/` of the file's module.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod a;\nmod c;\nmod top {\n  pub mod b;\n}\n"),
    ("src/b.rs", "pub fn decoy() {}\n"),
    ("src/top/b.rs", "pub fn f() {}\n"),
    ("src/c.rs", "use crate::top::b::f;\n"),
    (
      "src/a.rs",
      "pub fn f() {}\nmod inner {\n  mod deep;\n  use super::super::c;\n}\n#[cfg(test)]\nmod tests {\n  use super::f;\n  use super::*;\n}\n",
    ),
    ("src/a/inner/deep.rs", "pub fn d() {}\n"),
  ]);
  assert!(has_edge(&edges, "src/lib.rs", "src/top/b.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/lib.rs", "src/b.rs"), "{edges}");
  assert!(has_edge(&edges, "src/c.rs", "src/top/b.rs"), "{edges}");
  assert!(
    has_edge(&edges, "src/a.rs", "src/a/inner/deep.rs"),
    "{edges}"
  );
  assert!(has_edge(&edges, "src/a.rs", "src/c.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/a.rs", "src/lib.rs"), "{edges}");
  assert!(externals_of(&external, "src/a.rs").is_empty(), "{external}");
}

#[test]
fn rust_a_path_through_an_inline_module_reaches_its_child_file() {
  // `mod a { pub mod b; }` in `src/lib.rs` has no file, but its child
  // `b` lives in `src/a/b/mod.rs`: `use a::b::f;` starts at the file's
  // own module, as `use crate::a::b::f;` does.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "mod a { pub mod b; }\nuse a::b::f;\npub fn go() { f(); }\n",
    ),
    ("src/a/b/mod.rs", "pub fn f() {}\n"),
  ]);
  assert!(
    has_use_edge(&edges, "src/lib.rs", "src/a/b/mod.rs"),
    "{edges}"
  );
  assert!(
    externals_of(&external, "src/lib.rs").is_empty(),
    "{external}"
  );
}

#[test]
fn rust_a_crate_named_like_a_folder_with_no_module_is_no_inline_module() {
  // `foo` is a dependency, and `src/foo/x/mod.rs` sits in a folder no
  // `mod foo` declares: `use foo::x::helper;` names the crate, not that
  // file. Only an inline module the file declares has no file of its own.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[dependencies]\nfoo = \"1\"\n",
    ),
    (
      "src/lib.rs",
      "use foo::x::helper;\npub fn go() { helper(); }\n",
    ),
    ("src/foo/x/mod.rs", "pub fn helper() {}\n"),
  ]);
  assert!(
    !has_use_edge(&edges, "src/lib.rs", "src/foo/x/mod.rs"),
    "{edges}"
  );
  assert_eq!(
    externals_of(&external, "src/lib.rs"),
    ["foo::x::helper"],
    "{external}"
  );
}

#[test]
fn rust_bin_and_test_files_are_crate_roots() {
  // A file no module declares is its own crate root: its `mod x;` is
  // beside it.
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "pub fn run() {}\n"),
    ("src/bin/tool.rs", "mod helper;\n"),
    ("src/bin/helper.rs", "pub fn h() {}\n"),
    ("src/bin/multi/main.rs", "mod part;\n"),
    ("src/bin/multi/part.rs", "use crate::main_item;\n"),
    ("tests/it.rs", "mod common;\n"),
    ("tests/common/mod.rs", "mod util;\n"),
    ("tests/common/util.rs", "pub fn u() {}\n"),
  ]);
  assert!(
    has_edge(&edges, "src/bin/tool.rs", "src/bin/helper.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/bin/multi/main.rs", "src/bin/multi/part.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/bin/multi/part.rs", "src/bin/multi/main.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "tests/it.rs", "tests/common/mod.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "tests/common/mod.rs", "tests/common/util.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_main_rs_beside_other_crate_roots_owns_none_of_them() {
  // In `tests/`, `examples/` and `src/bin/` each file is a crate root,
  // also beside a `main.rs`: `tests/main.rs` is the test crate `main`.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "pub fn run() {}\n"),
    ("tests/main.rs", "#[test]\nfn t() {}\n"),
    ("tests/other.rs", "mod common;\n"),
    ("tests/common/mod.rs", "pub fn help() {}\n"),
    ("examples/main.rs", "fn main() {}\n"),
    ("examples/demo.rs", "mod util;\nfn main() {}\n"),
    ("examples/util.rs", "pub fn u() {}\n"),
    ("src/bin/main.rs", "fn main() {}\n"),
    ("src/bin/server.rs", "mod helper;\nfn main() {}\n"),
    ("src/bin/helper.rs", "pub fn h() {}\n"),
  ]);
  assert!(
    has_edge(&edges, "tests/other.rs", "tests/common/mod.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "examples/demo.rs", "examples/util.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/bin/server.rs", "src/bin/helper.rs"),
    "{edges}"
  );
  for from in ["tests/other.rs", "examples/demo.rs", "src/bin/server.rs"] {
    assert!(
      externals_of(&external, from).is_empty(),
      "{from}: {external}"
    );
  }
  // The same beside a library at the package root (`[lib] path`).
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"x\"\n[lib]\npath = \"lib.rs\"\n",
    ),
    ("lib.rs", "pub fn run() {}\n"),
    ("tests/it.rs", "mod common;\n"),
    ("tests/common/mod.rs", "pub fn help() {}\n"),
  ]);
  assert!(
    has_edge(&edges, "tests/it.rs", "tests/common/mod.rs"),
    "{edges}"
  );
}

#[test]
fn rust_super_beside_a_declared_lib_rs_is_the_owning_module() {
  // `src/feature.rs` declares `mod lib;`, so `src/feature/lib.rs` is a
  // child module, and `super` in its siblings is `feature`.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod feature;\n"),
    ("src/feature.rs", "mod lib;\nmod sib;\npub fn feat() {}\n"),
    ("src/feature/lib.rs", "use super::feat;\n"),
    ("src/feature/sib.rs", "use super::feat;\n"),
  ]);
  for from in ["src/feature/sib.rs", "src/feature/lib.rs"] {
    assert!(has_edge(&edges, from, "src/feature.rs"), "{from}: {edges}");
    assert!(
      externals_of(&external, from).is_empty(),
      "{from}: {external}"
    );
  }
  assert!(
    !has_edge(&edges, "src/feature/sib.rs", "src/feature/lib.rs"),
    "{edges}"
  );
}

#[test]
fn rust_use_through_the_lib_name_reaches_the_library() {
  // `[lib] name` names the library crate; the package name does not.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"my-pkg\"\n\n[lib]\nname = \"mylib\"\n",
    ),
    ("src/lib.rs", "pub fn run() {}\n"),
    ("src/main.rs", "use mylib::run;\nfn main() { run(); }\n"),
  ]);
  assert!(has_edge(&edges, "src/main.rs", "src/lib.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/main.rs").is_empty(),
    "{external}"
  );
}

#[test]
fn rust_a_lib_path_in_the_manifest_is_the_crate_root() {
  // `[lib] path` names the crate root (`src/mylib.rs`), so it owns `src/`:
  // a file there is its module, not a root, and `crate::top` in `src/y/z.rs`
  // names an item of `src/mylib.rs`, not of `src/y.rs`.
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"x\"\n\n[lib]\npath = \"src/mylib.rs\"\n",
    ),
    ("src/mylib.rs", "mod x;\nmod y;\npub fn top() {}\n"),
    ("src/x.rs", "pub fn f() {}\n"),
    ("src/y.rs", "mod z;\npub fn yf() {}\n"),
    ("src/y/z.rs", "use crate::top;\npub fn go() { top(); }\n"),
  ]);
  assert!(!has_edge(&edges, "src/y/z.rs", "src/y.rs"), "{edges}");
  assert!(has_edge(&edges, "src/y/z.rs", "src/mylib.rs"), "{edges}");
  assert!(has_edge(&edges, "src/mylib.rs", "src/x.rs"), "{edges}");
  assert!(has_edge(&edges, "src/y.rs", "src/y/z.rs"), "{edges}");
}

#[test]
fn rust_use_through_the_lib_name_reaches_a_lib_path() {
  // With `[lib] path`, the library's crate root is that file, not
  // `src/lib.rs`: `use demo::run;` in `src/main.rs` reaches `src/api.rs`.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[lib]\nname = \"demo\"\npath = \"src/api.rs\"\n",
    ),
    ("src/api.rs", "pub fn run() {}\n"),
    ("src/main.rs", "use demo::run;\nfn main() { run(); }\n"),
  ]);
  assert!(has_use_edge(&edges, "src/main.rs", "src/api.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/main.rs").is_empty(),
    "{external}"
  );
}

#[test]
fn rust_a_lib_path_through_a_parent_folder_is_the_crate_root() {
  // `[lib] path = "src/../src/api.rs"` names `src/api.rs`, as Cargo reads
  // it: the library's `mod helper;` is `src/helper.rs`, beside the bin
  // `src/main.rs`.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"x\"\n\n[lib]\npath = \"src/../src/api.rs\"\n",
    ),
    (
      "src/api.rs",
      "mod helper;\npub fn run() { helper::go(); }\n",
    ),
    ("src/helper.rs", "pub fn go() {}\n"),
    ("src/main.rs", "fn main() { x::run(); }\n"),
  ]);
  assert!(has_edge(&edges, "src/api.rs", "src/helper.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/api.rs").is_empty(),
    "{external}"
  );
  // An update that writes the path again gives the cold answer.
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"x\"\n\n[lib]\npath = \"./src/../src/api.rs\"\n",
    );
  });
  assert!(has_edge(&edges, "src/api.rs", "src/helper.rs"), "{edges}");
}

#[test]
fn rust_a_lib_path_owns_its_folder_before_a_bin_path() {
  // `[lib] path` and `[[bin]] path` in one folder: the library owns it, as
  // `lib.rs` comes before `main.rs`, whatever the file names.
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[lib]\npath = \"src/z_lib.rs\"\n\n\
       [[bin]]\nname = \"abin\"\npath = \"src/a_bin.rs\"\n",
    ),
    ("src/z_lib.rs", "pub mod sub;\npub fn top() {}\n"),
    ("src/a_bin.rs", "fn main() {}\npub fn top() {}\n"),
    ("src/sub/mod.rs", "pub mod child;\n"),
    (
      "src/sub/child.rs",
      "use crate::top;\npub fn go() { top(); }\n",
    ),
  ]);
  assert!(
    has_use_edge(&edges, "src/sub/child.rs", "src/z_lib.rs"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "src/sub/child.rs", "src/a_bin.rs"),
    "{edges}"
  );
  // The default bin `src/main.rs` beside the `[lib] path` owns no module of
  // the library either.
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[lib]\npath = \"src/api.rs\"\n",
    ),
    ("src/api.rs", "pub mod sub;\npub fn top() {}\n"),
    ("src/main.rs", "fn main() {}\npub fn top() {}\n"),
    ("src/sub.rs", "use crate::top;\npub fn go() { top(); }\n"),
  ]);
  assert!(has_use_edge(&edges, "src/sub.rs", "src/api.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/sub.rs", "src/main.rs"), "{edges}");
}

#[test]
fn rust_a_bin_path_below_src_keeps_its_modules() {
  // `[[bin]] path` names a crate root below `src/`, beside the library:
  // its `mod x;` reaches `src/x.rs`.
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"x\"\n\n[[bin]]\nname = \"server\"\npath = \"src/server.rs\"\n",
    ),
    ("src/lib.rs", "pub fn lib_fn() {}\n"),
    (
      "src/server.rs",
      "mod handlers;\nmod util;\nfn main() { handlers::h(); util::u(); }\n",
    ),
    ("src/handlers.rs", "pub fn h() {}\n"),
    ("src/util.rs", "pub fn u() {}\n"),
  ]);
  assert!(
    has_edge(&edges, "src/server.rs", "src/handlers.rs"),
    "{edges}"
  );
  assert!(has_edge(&edges, "src/server.rs", "src/util.rs"), "{edges}");
}

#[test]
fn rust_a_workspace_member_below_a_src_folder_keeps_its_target_roots() {
  // A member at `src/tools/foo` (rust-lang's layout): its `tests/` and
  // `build.rs` are crate roots of that package, whatever folder holds it.
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[workspace]\nmembers = [\"src/tools/foo\"]\n"),
    ("src/tools/foo/Cargo.toml", "[package]\nname = \"foo\"\n"),
    ("src/tools/foo/src/lib.rs", "pub fn help() {}\n"),
    ("src/tools/foo/build.rs", "mod gen;\nfn main() {}\n"),
    ("src/tools/foo/gen.rs", "pub fn g() {}\n"),
    (
      "src/tools/foo/tests/it.rs",
      "mod common;\n#[test]\nfn t() { common::help(); }\n",
    ),
    ("src/tools/foo/tests/common/mod.rs", "pub fn help() {}\n"),
  ]);
  assert!(
    has_edge(
      &edges,
      "src/tools/foo/tests/it.rs",
      "src/tools/foo/tests/common/mod.rs"
    ),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/tools/foo/build.rs", "src/tools/foo/gen.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_path_through_a_child_module_starts_at_that_module() {
  // A first segment that names a child module of the file's module is
  // that module, as in rustc's 2018 paths; a file of the name elsewhere
  // in the project is no candidate.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod installers;\nmod m;\nuse m::real;\n"),
    ("src/installers.rs", "mod common;\n"),
    ("src/installers/common.rs", "pub fn help() {}\n"),
    ("src/m/mod.rs", "pub fn real() {}\n"),
    ("tests/a_e2e.rs", "mod common;\nuse common::help;\n"),
    ("tests/common/mod.rs", "pub fn help() {}\n"),
  ]);
  assert!(
    has_use_edge(&edges, "src/lib.rs", "src/m/mod.rs"),
    "{edges}"
  );
  assert!(
    has_use_edge(&edges, "tests/a_e2e.rs", "tests/common/mod.rs"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "tests/a_e2e.rs", "src/installers/common.rs"),
    "{edges}"
  );
  for from in ["src/lib.rs", "tests/a_e2e.rs"] {
    assert!(
      externals_of(&external, from).is_empty(),
      "{from}: {external}"
    );
  }
}

#[test]
fn rust_a_path_from_no_crate_root_keeps_the_suffix_lookup() {
  // `crate::` in a `mod.rs` no crate root declares, and the package name
  // with no `src/lib.rs`, start at no module the walk knows: the suffix
  // lookup still finds the file.
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"mycli\"\n"),
    (
      "src/main.rs",
      "mod mycli;\nuse mycli::run;\nfn main() { run(); }\n",
    ),
    ("src/mycli.rs", "pub fn run() {}\n"),
    ("tests/common/mod.rs", "use crate::common::x::f;\n"),
    ("tests/common/x.rs", "pub fn f() {}\n"),
  ]);
  assert!(
    has_use_edge(&edges, "src/main.rs", "src/mycli.rs"),
    "{edges}"
  );
  assert!(
    has_use_edge(&edges, "tests/common/mod.rs", "tests/common/x.rs"),
    "{edges}"
  );
}

#[test]
fn rust_super_above_a_crate_root_names_no_module() {
  // rustc rejects `super` in a crate root, so the path stays external
  // and does not fall back to the root's children.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"x\"\n"),
    ("src/lib.rs", "mod a;\nuse super::a::f;\n"),
    ("src/a.rs", "pub fn f() {}\n"),
  ]);
  assert!(!has_use_edge(&edges, "src/lib.rs", "src/a.rs"), "{edges}");
  assert_eq!(
    externals_of(&external, "src/lib.rs"),
    ["super::a::f"],
    "{external}"
  );
}

#[test]
fn incremental_update_moves_a_rust_path_to_a_new_module_file() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "Cargo.toml", "[package]\nname = \"x\"\n");
  write_in(root, "src/lib.rs", "mod c;\nmod m;\n");
  write_in(root, "src/m/mod.rs", "pub fn real() {}\n");
  write_in(root, "src/c.rs", "use crate::m::sub::f;\n");
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "src/m/sub.rs", "pub fn f() {}\n");
  });
  assert!(has_edge(&edges, "src/c.rs", "src/m/sub.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/c.rs", "src/m/mod.rs"), "{edges}");
  let edges = incremental_matches_cold(root, |root| {
    std::fs::remove_file(root.join("src/m/sub.rs")).unwrap();
  });
  assert!(has_edge(&edges, "src/c.rs", "src/m/mod.rs"), "{edges}");
}

#[test]
fn incremental_update_follows_an_edit_to_the_package_name() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "Cargo.toml", "[package]\nname = \"other\"\n");
  write_in(root, "src/lib.rs", "pub fn run() {}\n");
  write_in(
    root,
    "src/main.rs",
    "use mycli::run;\nfn main() { run(); }\n",
  );
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "Cargo.toml", "[package]\nname = \"mycli\"\n");
  });
  assert!(has_edge(&edges, "src/main.rs", "src/lib.rs"), "{edges}");
}

#[test]
fn incremental_update_follows_an_edit_to_the_lib_path() {
  // `use demo::run;` reaches `src/api.rs` only while `[lib] path` names
  // it, and `src/sub.rs` is a module of the library then, not of
  // `src/main.rs`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  let plain = "[package]\nname = \"demo\"\n";
  let lib = "[package]\nname = \"demo\"\n\n[lib]\npath = \"src/api.rs\"\n";
  write_in(root, "Cargo.toml", plain);
  write_in(root, "src/api.rs", "pub mod sub;\npub fn run() {}\n");
  write_in(root, "src/sub.rs", "use crate::run;\n");
  write_in(
    root,
    "src/main.rs",
    "use demo::run;\nfn main() { run(); }\npub fn run() {}\n",
  );
  let edges = incremental_matches_cold(root, |root| write_in(root, "Cargo.toml", lib));
  assert!(has_use_edge(&edges, "src/main.rs", "src/api.rs"), "{edges}");
  assert!(has_use_edge(&edges, "src/sub.rs", "src/api.rs"), "{edges}");
  let edges = incremental_matches_cold(root, |root| write_in(root, "Cargo.toml", plain));
  assert!(!has_edge(&edges, "src/main.rs", "src/api.rs"), "{edges}");
  assert!(!has_edge(&edges, "src/sub.rs", "src/api.rs"), "{edges}");
}

#[test]
fn incremental_update_moves_a_package_name_path_to_a_new_child_module() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "Cargo.toml", "[package]\nname = \"engine\"\n");
  write_in(
    root,
    "src/lib.rs",
    "pub mod engine;\nuse engine::run as r;\npub fn go() { r(); }\n",
  );
  let edges = incremental_matches_cold(root, |root| {
    write_in(root, "src/engine.rs", "pub fn run() {}\n");
  });
  assert!(
    has_use_edge(&edges, "src/lib.rs", "src/engine.rs"),
    "{edges}"
  );
  let edges = incremental_matches_cold(root, |root| {
    std::fs::remove_file(root.join("src/engine.rs")).unwrap();
  });
  assert!(!has_edge(&edges, "src/lib.rs", "src/engine.rs"), "{edges}");
}

#[test]
fn rust_a_lib_path_owns_its_folder_before_a_lib_rs_module() {
  // `[lib] path = "src/api.rs"` declares `pub mod lib;`, so `src/lib.rs` is
  // a child module of the library, not a crate root (#281 review 3).
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[lib]\npath = \"src/api.rs\"\n",
    ),
    (
      "src/api.rs",
      "pub mod lib;\npub mod sub;\npub fn top() {}\n",
    ),
    ("src/lib.rs", "pub mod inner;\npub fn top() {}\n"),
    ("src/lib/inner.rs", "use super::super::top;\n"),
    ("src/inner.rs", "pub fn decoy() {}\n"),
    ("src/sub/mod.rs", "pub mod child;\n"),
    (
      "src/sub/child.rs",
      "use crate::top;\npub fn go() { top(); }\n",
    ),
  ]);
  assert!(
    has_use_edge(&edges, "src/sub/child.rs", "src/api.rs"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "src/sub/child.rs", "src/lib.rs"),
    "{edges}"
  );
  // `src/lib.rs` is the module `lib`: its child lives in `src/lib/`, and
  // `super::super` there is the library's root.
  assert!(
    has_edge(&edges, "src/lib.rs", "src/lib/inner.rs"),
    "{edges}"
  );
  assert!(!has_edge(&edges, "src/lib.rs", "src/inner.rs"), "{edges}");
  assert!(
    has_use_edge(&edges, "src/lib/inner.rs", "src/api.rs"),
    "{edges}"
  );
  // An update that removes and adds the `[lib] path` gives the cold answer.
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(root, "Cargo.toml", "[package]\nname = \"demo\"\n");
  });
  assert!(
    has_use_edge(&edges, "src/sub/child.rs", "src/lib.rs"),
    "{edges}"
  );
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[lib]\npath = \"src/api.rs\"\n",
    );
  });
  assert!(
    has_use_edge(&edges, "src/sub/child.rs", "src/api.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_mod_with_a_path_attribute_reaches_that_file() {
  // `#[path = "…"]` names the module file relative to the folder of the
  // file that declares the module (#281 review 3).
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "pub mod parse;\n#[path = \"arch/general.rs\"]\npub mod general;\n",
    ),
    (
      "src/parse.rs",
      "#[path = \"discouraged.rs\"]\npub mod discouraged;\npub fn go() { discouraged::risky(); }\n",
    ),
    ("src/discouraged.rs", "pub fn risky() {}\n"),
    ("src/arch/general.rs", "pub fn g() {}\n"),
    (
      "tests/it.rs",
      "#[path = \"../src/discouraged.rs\"]\nmod discouraged;\n#[test]\nfn t() { discouraged::risky(); }\n",
    ),
  ]);
  assert!(
    has_edge(&edges, "src/parse.rs", "src/discouraged.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/lib.rs", "src/arch/general.rs"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "tests/it.rs", "src/discouraged.rs"),
    "{edges}"
  );
  assert!(
    externals_of(&external, "src/parse.rs").is_empty(),
    "{external}"
  );
  // A path attribute that names no file stays external.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    ("src/lib.rs", "#[path = \"gone.rs\"]\nmod util;\n"),
    ("src/util.rs", "pub fn f() {}\n"),
  ]);
  assert!(!has_edge(&edges, "src/lib.rs", "src/util.rs"), "{edges}");
  assert_eq!(externals_of(&external, "src/lib.rs"), vec!["util"]);
  // The file the attribute names arrives in an update.
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(root, "src/gone.rs", "pub fn f() {}\n");
  });
  assert!(has_edge(&edges, "src/lib.rs", "src/gone.rs"), "{edges}");
}

#[test]
fn rust_a_first_segment_is_a_module_only_when_a_mod_names_it() {
  // `use foo::run;` with `src/foo/mod.rs` and no `mod foo;`: no module of
  // the crate is `foo`, so the path starts outside it.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[dependencies]\nfoo = \"1\"\n",
    ),
    ("src/main.rs", "use foo::run;\nfn main() { run(); }\n"),
    ("src/foo/mod.rs", "pub fn run() {}\n"),
  ]);
  assert!(
    !has_edge(&edges, "src/main.rs", "src/foo/mod.rs"),
    "{edges}"
  );
  assert_eq!(externals_of(&external, "src/main.rs"), vec!["foo::run"]);
  // A `mod foo;` that arrives and leaves in an update gives the cold
  // answer.
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "src/main.rs",
      "mod foo;\nuse foo::run;\nfn main() { run(); }\n",
    );
  });
  assert!(
    has_use_edge(&edges, "src/main.rs", "src/foo/mod.rs"),
    "{edges}"
  );
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(root, "src/main.rs", "use foo::run;\nfn main() { run(); }\n");
  });
  assert!(
    !has_edge(&edges, "src/main.rs", "src/foo/mod.rs"),
    "{edges}"
  );
  // With `mod foo;` it is the module.
  let (_tmp, edges, _) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/main.rs",
      "mod foo;\nuse foo::run;\nfn main() { run(); }\n",
    ),
    ("src/foo/mod.rs", "pub fn run() {}\n"),
  ]);
  assert!(
    has_use_edge(&edges, "src/main.rs", "src/foo/mod.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_cargo_target_beside_a_folder_owns_no_file_in_it() {
  // `[[bin]] path = "src.rs"` is a crate root, whose children sit beside
  // it: it is no module that owns `src/`, so `src/lib.rs` stays the
  // library's root and its `mod util;` is `src/util.rs`.
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[[bin]]\nname = \"tool\"\npath = \"src.rs\"\n",
    ),
    ("src.rs", "fn main() {}\n"),
    ("src/lib.rs", "mod util;\npub fn f() { util::g(); }\n"),
    ("src/util.rs", "pub fn g() {}\n"),
  ]);
  assert!(has_edge(&edges, "src/lib.rs", "src/util.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/lib.rs").is_empty(),
    "{external}"
  );
  // An update that renames the target and names it again gives the cold
  // answer.
  incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[[bin]]\nname = \"tool\"\npath = \"tool.rs\"\n",
    );
  });
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[[bin]]\nname = \"tool\"\npath = \"src.rs\"\n",
    );
  });
  assert!(has_edge(&edges, "src/lib.rs", "src/util.rs"), "{edges}");
}

#[test]
fn rust_a_cargo_target_named_mod_rs_is_a_crate_root() {
  // `[lib] path = "custom/mod.rs"` in package `engine`: inside the library
  // `engine` is the child module `mod engine;` declares, not the library.
  let (_tmp, edges, _) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"engine\"\n\n[lib]\npath = \"custom/mod.rs\"\n",
    ),
    (
      "custom/mod.rs",
      "mod engine;\nuse engine::deep::run2;\nuse engine::run;\npub fn f() { run(); run2(); }\n",
    ),
    ("custom/engine.rs", "pub mod deep;\npub fn run() {}\n"),
    ("custom/engine/deep.rs", "pub fn run2() {}\n"),
  ]);
  assert!(
    has_use_edge(&edges, "custom/mod.rs", "custom/engine/deep.rs"),
    "{edges}"
  );
  assert!(
    has_use_edge(&edges, "custom/mod.rs", "custom/engine.rs"),
    "{edges}"
  );
  // An update that drops the `[lib] path` and names it again gives the
  // cold answer.
  incremental_matches_cold(_tmp.path(), |root| {
    write_in(root, "Cargo.toml", "[package]\nname = \"engine\"\n");
  });
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"engine\"\n\n[lib]\npath = \"custom/mod.rs\"\n",
    );
  });
  assert!(
    has_use_edge(&edges, "custom/mod.rs", "custom/engine/deep.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_cfg_attr_path_keeps_the_default_module_file() {
  // `#[cfg_attr(pred, path = "…")]` names the file only when `pred` holds,
  // which the code does not say: the module keeps its default file.
  let (_tmp, edges, external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "#[cfg_attr(any(), path = \"gone.rs\")]\nmod util;\npub fn f() { util::g(); }\n",
    ),
    ("src/util.rs", "pub fn g() {}\n"),
  ]);
  assert!(has_edge(&edges, "src/lib.rs", "src/util.rs"), "{edges}");
  assert!(
    externals_of(&external, "src/lib.rs").is_empty(),
    "{external}"
  );
}

#[test]
fn rust_an_example_bench_or_test_path_is_a_crate_root() {
  // `[[example]]` and `[[bench]]` paths in one folder: each is a crate root
  // with its children beside it (#281 review 3, winnow's layout).
  let (_tmp, edges, external) = rust_crate(&[
    (
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[[example]]\nname = \"arith\"\npath = \"examples/arith/main.rs\"\n\n\
       [[bench]]\nname = \"arith\"\npath = \"examples/arith/bench.rs\"\n\n\
       [[test]]\nname = \"it\"\npath = \"checks/it.rs\"\n",
    ),
    ("src/lib.rs", "pub fn f() {}\n"),
    (
      "examples/arith/main.rs",
      "mod parser;\nfn main() { parser::parse(); }\n",
    ),
    (
      "examples/arith/bench.rs",
      "mod parser;\nfn main() { parser::parse(); }\n",
    ),
    ("examples/arith/parser.rs", "pub fn parse() {}\n"),
    ("checks/it.rs", "mod common;\n"),
    ("checks/common.rs", "pub fn c() {}\n"),
  ]);
  for from in ["examples/arith/main.rs", "examples/arith/bench.rs"] {
    assert!(
      has_edge(&edges, from, "examples/arith/parser.rs"),
      "{from}: {edges}"
    );
    assert!(externals_of(&external, from).is_empty(), "{external}");
  }
  assert!(
    has_edge(&edges, "checks/it.rs", "checks/common.rs"),
    "{edges}"
  );
  // Without the `[[bench]]` table, `bench.rs` is a module of `main.rs` again,
  // in a cold build and in an update.
  let edges = incremental_matches_cold(_tmp.path(), |root| {
    write_in(
      root,
      "Cargo.toml",
      "[package]\nname = \"demo\"\n\n[[example]]\nname = \"arith\"\npath = \"examples/arith/main.rs\"\n",
    );
  });
  assert!(
    !has_edge(
      &edges,
      "examples/arith/bench.rs",
      "examples/arith/parser.rs"
    ),
    "{edges}"
  );
}

#[test]
fn rust_a_use_through_a_mod_with_a_path_attribute_reaches_that_file() {
  // `#[path = "arch/general.rs"] pub mod general;` in the crate root, then
  // `use crate::general::g;`: the path goes through the module the
  // attribute names, not to the crate root (#281 review, Greptile
  // `rust_path.rs:117`). Also from a module below, by `super::`.
  let (_tmp, edges, _external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "#[path = \"arch/general.rs\"]\npub mod general;\npub mod user;\n",
    ),
    ("src/arch/general.rs", "pub fn g() {}\n"),
    (
      "src/user.rs",
      "use crate::general::g;\nuse super::general;\npub fn go() { g(); general::g(); }\n",
    ),
  ]);
  assert!(
    has_use_edge(&edges, "src/user.rs", "src/arch/general.rs"),
    "{edges}"
  );
  assert!(
    !has_use_edge(&edges, "src/user.rs", "src/lib.rs"),
    "{edges}"
  );
}

#[test]
fn rust_two_cfg_arms_of_a_path_module_place_neither() {
  // tokio's `process/mod.rs`: `#[cfg(unix)] #[path = "unix/mod.rs"] mod
  // imp;` and `#[cfg(windows)] #[path = "windows.rs"] mod imp;`. A path
  // through `imp` is not known to reach either file, so it reaches
  // neither.
  let (_tmp, edges, _external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    ("src/lib.rs", "pub mod process;\n"),
    (
      "src/process/mod.rs",
      "#[cfg(unix)]\n#[path = \"unix/mod.rs\"]\nmod imp;\n#[cfg(windows)]\n#[path = \"windows.rs\"]\nmod imp;\npub mod user;\n",
    ),
    ("src/process/unix/mod.rs", "pub mod orphan;\n"),
    ("src/process/unix/orphan.rs", "pub fn o() {}\n"),
    ("src/process/windows.rs", "pub fn w() {}\n"),
    (
      "src/process/user.rs",
      "use crate::process::imp::orphan::o;\npub fn go() { o(); }\n",
    ),
  ]);
  assert!(
    !has_use_edge(&edges, "src/process/user.rs", "src/process/windows.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_path_through_an_inline_module_takes_no_namesake_the_file_places() {
  // `#[path = "arch/general.rs"] pub mod general;` beside `pub mod inl {
  // pub mod general; }`: `crate::inl::general` is `src/inl/general.rs`,
  // the inline module's child, not the file the attribute places.
  let (_tmp, edges, _external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "#[path = \"arch/general.rs\"]\npub mod general;\npub mod inl {\n    pub mod general;\n}\npub mod user;\n",
    ),
    ("src/arch/general.rs", "pub fn g() {}\n"),
    ("src/inl/general.rs", "pub fn h() {}\n"),
    (
      "src/user.rs",
      "use crate::inl::general::h;\nuse crate::general::g;\npub fn go() { h(); g(); }\n",
    ),
  ]);
  assert!(
    has_use_edge(&edges, "src/user.rs", "src/inl/general.rs"),
    "{edges}"
  );
  assert!(
    has_use_edge(&edges, "src/user.rs", "src/arch/general.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_module_of_main_named_like_the_package_is_that_module() {
  // Package `engine`, `src/main.rs` with `mod engine; use engine::run;`:
  // the module `main.rs` declares, not the library (#281 review,
  // CodeRabbit `rust_path.rs:78`). rustc rejects the path as ambiguous
  // when both exist, so the module is main's answer kept.
  let (_tmp, edges, _external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"engine\"\n"),
    ("src/lib.rs", "pub fn run() {}\n"),
    ("src/engine.rs", "pub fn run() {}\n"),
    (
      "src/main.rs",
      "mod engine;\nuse engine::run;\nfn main() { run(); }\n",
    ),
  ]);
  assert!(
    has_use_edge(&edges, "src/main.rs", "src/engine.rs"),
    "{edges}"
  );
  assert!(
    !has_use_edge(&edges, "src/main.rs", "src/lib.rs"),
    "{edges}"
  );
}

#[test]
fn rust_a_plain_mod_beside_a_path_arm_of_its_name_keeps_its_file() {
  // `#[cfg(unix)] #[path = "unix.rs"] mod imp;` beside `#[cfg(windows)]
  // mod imp;`: the plain arm is `src/imp.rs`, and a path through `imp` is
  // not known to reach either file (CodeRabbit on the round-19 push).
  let (_tmp, edges, _external) = rust_crate(&[
    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
    (
      "src/lib.rs",
      "#[cfg(unix)]\n#[path = \"unix.rs\"]\nmod imp;\n#[cfg(windows)]\nmod imp;\npub mod user;\n",
    ),
    ("src/unix.rs", "pub fn f() {}\n"),
    ("src/imp.rs", "pub fn f() {}\n"),
    ("src/user.rs", "use crate::imp::f;\npub fn go() { f(); }\n"),
  ]);
  assert!(has_edge(&edges, "src/lib.rs", "src/imp.rs"), "{edges}");
  assert!(has_edge(&edges, "src/lib.rs", "src/unix.rs"), "{edges}");
  assert!(
    !has_use_edge(&edges, "src/user.rs", "src/unix.rs"),
    "{edges}"
  );
}

#[test]
fn ts_monorepo_resolves_package_json_workspaces_and_nested_tsconfig_paths() {
  // Repro from #302: root `package.json` workspaces + nested `apps/web/tsconfig.json`
  // `paths`, while root `tsconfig.json` declares no `paths`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "package.json",
    r#"{ "name": "mono", "workspaces": ["packages/*", "apps/*", "services/*"] }"#,
  );
  write_in(root, "tsconfig.json", r#"{ "compilerOptions": {} }"#);
  write_in(
    root,
    "packages/shared/package.json",
    r#"{ "name": "shared" }"#,
  );
  write_in(
    root,
    "packages/shared/logger.ts",
    "export class Logger {}\n",
  );
  write_in(
    root,
    "packages/ui-kit/package.json",
    r#"{ "name": "ui-kit", "main": "src/index.ts" }"#,
  );
  write_in(
    root,
    "packages/ui-kit/src/index.ts",
    "export const theme = 1;\n",
  );
  write_in(
    root,
    "packages/ui-kit/src/Button/index.tsx",
    "export default function Button() { return null; }\n",
  );
  write_in(
    root,
    "services/api/package.json",
    r#"{ "name": "api", "dependencies": { "shared": "workspace:*" } }"#,
  );
  write_in(
    root,
    "services/api/src/app.ts",
    "import { Logger } from \"shared/logger\";\nexport const l = new Logger();\n",
  );
  write_in(
    root,
    "apps/web/tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "ui-kit/*": ["../../packages/ui-kit/src/*"] } } }"#,
  );
  write_in(
    root,
    "apps/web/src/Page.tsx",
    "import Button from \"ui-kit/Button\";\nimport { theme } from \"ui-kit\";\nimport { Logger } from \"shared/logger\";\nexport { Button, theme, Logger };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "services/api/src/d.ts", "\n"));
  assert!(
    has_edge(
      &edges,
      "services/api/src/app.ts",
      "packages/shared/logger.ts"
    ),
    "{edges}"
  );
  assert!(
    has_edge(
      &edges,
      "apps/web/src/Page.tsx",
      "packages/ui-kit/src/Button/index.tsx"
    ),
    "{edges}"
  );
  assert!(
    has_edge(
      &edges,
      "apps/web/src/Page.tsx",
      "packages/ui-kit/src/index.ts"
    ),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "apps/web/src/Page.tsx", "packages/shared/logger.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspaces_support_object_form_negations_and_pnpm_workspace_yaml() {
  // Object form `{ "packages": [...] }` with negation, plus `pnpm-workspace.yaml`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "package.json",
    r#"{ "workspaces": { "packages": ["packages/*", "!packages/excluded"] } }"#,
  );
  write_in(
    root,
    "pnpm-workspace.yaml",
    "packages:\n  - 'libs/*'\n  - '!libs/hidden'\n",
  );
  write_in(
    root,
    "packages/core/package.json",
    r#"{ "name": "@acme/core" }"#,
  );
  write_in(root, "packages/core/index.ts", "export const core = 1;\n");
  write_in(
    root,
    "packages/excluded/package.json",
    r#"{ "name": "@acme/excluded" }"#,
  );
  write_in(root, "packages/excluded/index.ts", "export const ex = 1;\n");
  write_in(
    root,
    "libs/math/package.json",
    r#"{ "name": "@acme/math" }"#,
  );
  write_in(
    root,
    "libs/math/add.ts",
    "export const add = (a: number, b: number) => a + b;\n",
  );
  write_in(
    root,
    "libs/hidden/package.json",
    r#"{ "name": "@acme/hidden" }"#,
  );
  write_in(root, "libs/hidden/index.ts", "export const h = 1;\n");
  write_in(
    root,
    "src/app.ts",
    "import { core } from \"@acme/core\";\nimport { ex } from \"@acme/excluded\";\nimport { add } from \"@acme/math/add\";\nimport { h } from \"@acme/hidden\";\nexport { core, ex, add, h };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "src/d.ts", "\n"));
  assert!(
    has_edge(&edges, "src/app.ts", "packages/core/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "src/app.ts", "libs/math/add.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "src/app.ts", "packages/excluded/index.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "src/app.ts", "libs/hidden/index.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_exports_handles_conditions_wildcards_dist_fallback_and_null_blocks() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/kit/package.json",
    r#"{
      "name": "@acme/kit",
      "exports": {
        ".": { "types": "./dist/index.d.ts", "import": "./dist/index.js" },
        "./utils": "./dist/utils.js",
        "./*": "./src/*",
        "./internal/*": null
      }
    }"#,
  );
  write_in(
    root,
    "packages/kit/src/index.ts",
    "export const root = 1;\n",
  );
  write_in(
    root,
    "packages/kit/src/utils.ts",
    "export const util = 2;\n",
  );
  write_in(
    root,
    "packages/kit/src/button.ts",
    "export const btn = 3;\n",
  );
  write_in(
    root,
    "packages/kit/src/internal/secret.ts",
    "export const secret = 4;\n",
  );
  write_in(
    root,
    "app.ts",
    "import { root } from \"@acme/kit\";\nimport { util } from \"@acme/kit/utils\";\nimport { btn } from \"@acme/kit/button\";\nimport { secret } from \"@acme/kit/internal/secret\";\nexport { root, util, btn, secret };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "app.ts", "packages/kit/src/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/kit/src/utils.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/kit/src/button.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "app.ts", "packages/kit/src/internal/secret.ts"),
    "{edges}"
  );
}

#[test]
fn nested_tsconfigs_isolate_sibling_apps_and_invalidate_cache_on_edit() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "apps/a/tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@/*": ["src/*"] } } }"#,
  );
  write_in(root, "apps/a/src/util.ts", "export const a = 1;\n");
  write_in(root, "apps/a/src/alt.ts", "export const a = 2;\n");
  write_in(
    root,
    "apps/a/src/main.ts",
    "import { a } from \"@/util\";\nexport const x = a;\n",
  );
  write_in(
    root,
    "apps/b/tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@/*": ["lib/*"] } } }"#,
  );
  write_in(root, "apps/b/lib/util.ts", "export const b = 1;\n");
  write_in(
    root,
    "apps/b/src/main.ts",
    "import { b } from \"@/util\";\nexport const y = b;\n",
  );

  // Edit `apps/a/tsconfig.json` so `@/util` moves to `apps/a/src/alt.ts`.
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "apps/a/tsconfig.json",
      r#"{ "compilerOptions": { "paths": { "@/util": ["src/alt.ts"] } } }"#,
    )
  });
  assert!(
    has_edge(&edges, "apps/a/src/main.ts", "apps/a/src/alt.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "apps/a/src/main.ts", "apps/a/src/util.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "apps/b/src/main.ts", "apps/b/lib/util.ts"),
    "{edges}"
  );
}

#[test]
fn incremental_update_sees_edits_to_workspace_manifests_and_nested_extends() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/shared/package.json",
    r#"{ "name": "shared", "main": "a.ts" }"#,
  );
  write_in(root, "packages/shared/a.ts", "export const v = 1;\n");
  write_in(root, "packages/shared/b.ts", "export const v = 2;\n");
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "paths": { "@cfg/*": ["../apps/web/v1/*"] } } }"#,
  );
  write_in(
    root,
    "apps/web/tsconfig.json",
    r#"{ "extends": "../../configs/base.json" }"#,
  );
  write_in(root, "apps/web/v1/item.ts", "export const item = 1;\n");
  write_in(root, "apps/web/v2/item.ts", "export const item = 2;\n");
  write_in(
    root,
    "apps/web/src/app.ts",
    "import { v } from \"shared\";\nimport { item } from \"@cfg/item\";\nexport { v, item };\n",
  );

  // Edit both the workspace member `package.json` and the config extended by
  // the nested `apps/web/tsconfig.json`.
  let edges = incremental_matches_cold(root, |root| {
    write_in(
      root,
      "packages/shared/package.json",
      r#"{ "name": "shared", "main": "b.ts" }"#,
    );
    write_in(
      root,
      "configs/base.json",
      r#"{ "compilerOptions": { "paths": { "@cfg/*": ["../apps/web/v2/*"] } } }"#,
    );
  });
  assert!(
    has_edge(&edges, "apps/web/src/app.ts", "packages/shared/b.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "apps/web/src/app.ts", "apps/web/v2/item.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_wildcard_exports_break_equal_prefix_ties_by_suffix_length() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/kit/package.json",
    r#"{
      "name": "kit",
      "exports": {
        "./*": "./src/*",
        "./*.js": null,
        "./features/*": "./broad/*",
        "./features/*.js": "./specific/*.js"
      }
    }"#,
  );
  write_in(root, "packages/kit/src/foo.ts", "export const foo = 1;\n");
  write_in(root, "packages/kit/broad/a.js", "export const a = 1;\n");
  write_in(root, "packages/kit/specific/a.js", "export const a = 2;\n");
  write_in(
    root,
    "app.ts",
    "import { foo } from \"kit/foo.js\";\nimport { a } from \"kit/features/a.js\";\nexport { foo, a };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  // `./*.js: null` is more specific than `./*`, so `kit/foo.js` stays blocked.
  assert!(
    !has_edge(&edges, "app.ts", "packages/kit/src/foo.ts"),
    "{edges}"
  );
  // `./features/*.js` beats `./features/*`.
  assert!(
    has_edge(&edges, "app.ts", "packages/kit/specific/a.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "app.ts", "packages/kit/broad/a.js"),
    "{edges}"
  );
}

#[test]
fn nested_tsconfig_without_matching_alias_falls_back_to_root_config() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(
    root,
    "tsconfig.json",
    r#"{ "compilerOptions": { "paths": { "@shared/*": ["shared/*"], "@dup/*": ["root-dup/*"] } } }"#,
  );
  write_in(root, "shared/util.ts", "export const u = 1;\n");
  write_in(root, "root-dup/item.ts", "export const r = 1;\n");
  write_in(
    root,
    "apps/web/tsconfig.json",
    r#"{ "compilerOptions": { "strict": true, "paths": { "@dup/*": ["local-dup/*"] } } }"#,
  );
  write_in(root, "apps/web/local-dup/item.ts", "export const l = 1;\n");
  write_in(
    root,
    "apps/web/src/page.ts",
    "import { u } from \"@shared/util\";\nimport { l } from \"@dup/item\";\nexport { u, l };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "apps/web/src/d.ts", "\n"));
  // Nested config has no `@shared/*`, so root config fallback applies.
  assert!(
    has_edge(&edges, "apps/web/src/page.ts", "shared/util.ts"),
    "{edges}"
  );
  // Nested override still beats root.
  assert!(
    has_edge(&edges, "apps/web/src/page.ts", "apps/web/local-dup/item.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "apps/web/src/page.ts", "root-dup/item.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_dist_fallback_handles_js_importers_and_dts_targets() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/js-exp/package.json",
    r#"{ "name": "@acme/js-exp", "exports": "./dist/index.js" }"#,
  );
  write_in(
    root,
    "packages/js-exp/src/index.ts",
    "export const a = 1;\n",
  );
  write_in(
    root,
    "packages/dts-exp/package.json",
    r#"{ "name": "@acme/dts-exp", "exports": "./dist/index.d.ts" }"#,
  );
  write_in(
    root,
    "packages/dts-exp/src/index.ts",
    "export const b = 2;\n",
  );
  write_in(
    root,
    "app.js",
    "import { a } from \"@acme/js-exp\";\nimport { b } from \"@acme/dts-exp\";\nexport { a, b };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.js", "\n"));
  assert!(
    has_edge(&edges, "app.js", "packages/js-exp/src/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.js", "packages/dts-exp/src/index.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_prefers_runtime_implementation_over_types_declarations() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/both-exp/package.json",
    r#"{ "name": "both-exp", "exports": { ".": { "types": "./index.d.ts", "import": "./index.js" } } }"#,
  );
  write_in(
    root,
    "packages/both-exp/index.d.ts",
    "export declare const x: number;\n",
  );
  write_in(root, "packages/both-exp/index.js", "export const x = 1;\n");
  write_in(
    root,
    "packages/both-fields/package.json",
    r#"{ "name": "both-fields", "types": "./index.d.ts", "main": "./index.js" }"#,
  );
  write_in(
    root,
    "packages/both-fields/index.d.ts",
    "export declare const y: number;\n",
  );
  write_in(
    root,
    "packages/both-fields/index.js",
    "export const y = 2;\n",
  );
  write_in(
    root,
    "packages/types-only/package.json",
    r#"{ "name": "types-only", "exports": { ".": { "types": "./index.d.ts" } } }"#,
  );
  write_in(
    root,
    "packages/types-only/index.d.ts",
    "export declare const z: number;\n",
  );
  write_in(
    root,
    "app.ts",
    "import { x } from \"both-exp\";\nimport { y } from \"both-fields\";\nimport { z } from \"types-only\";\nexport { x, y, z };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "app.ts", "packages/both-exp/index.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "app.ts", "packages/both-exp/index.d.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/both-fields/index.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "app.ts", "packages/both-fields/index.d.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/types-only/index.d.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_conditional_exports_preserve_order_require_and_null_blocks() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/dual/package.json",
    r#"{ "name": "dual", "exports": { "import": "./import.js", "require": "./require.js" } }"#,
  );
  write_in(root, "packages/dual/import.js", "export const m = 1;\n");
  write_in(
    root,
    "packages/dual/require.js",
    "module.exports = { m: 2 };\n",
  );
  write_in(
    root,
    "packages/order-node/package.json",
    r#"{ "name": "order-node", "exports": { "node": "./node.js", "default": "./default.js" } }"#,
  );
  write_in(root, "packages/order-node/node.js", "export const n = 1;\n");
  write_in(
    root,
    "packages/order-node/default.js",
    "export const n = 2;\n",
  );
  write_in(
    root,
    "packages/order-default/package.json",
    r#"{ "name": "order-default", "exports": { "default": "./default.js", "node": "./node.js" } }"#,
  );
  write_in(
    root,
    "packages/order-default/node.js",
    "export const d = 1;\n",
  );
  write_in(
    root,
    "packages/order-default/default.js",
    "export const d = 2;\n",
  );
  write_in(
    root,
    "packages/null-cond/package.json",
    r#"{ "name": "null-cond", "exports": { "import": null, "default": "./fallback.js" } }"#,
  );
  write_in(
    root,
    "packages/null-cond/fallback.js",
    "module.exports = { f: 1 };\n",
  );
  write_in(
    root,
    "packages/cjs-only/package.json",
    r#"{ "name": "cjs-only", "exports": { "require": "./cjs.js" } }"#,
  );
  write_in(
    root,
    "packages/cjs-only/cjs.js",
    "module.exports = { c: 1 };\n",
  );
  write_in(
    root,
    "esm.mjs",
    "import { m } from \"dual\";\nimport { n } from \"order-node\";\nimport { d } from \"order-default\";\nimport { f } from \"null-cond\";\nexport { m, n, d, f };\n",
  );
  write_in(
    root,
    "cjs.cjs",
    "const dual = require(\"dual\");\nconst nc = require(\"null-cond\");\nmodule.exports = { dual, nc };\n",
  );
  write_in(
    root,
    "standalone.cjs",
    "require(\"dual\");\nrequire(\"cjs-only\");\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.js", "\n"));
  assert!(
    has_edge(&edges, "esm.mjs", "packages/dual/import.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "esm.mjs", "packages/dual/require.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "cjs.cjs", "packages/dual/require.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "cjs.cjs", "packages/dual/import.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "esm.mjs", "packages/order-node/node.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "esm.mjs", "packages/order-default/default.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "esm.mjs", "packages/null-cond/fallback.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "cjs.cjs", "packages/null-cond/fallback.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "standalone.cjs", "packages/dual/require.js"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "standalone.cjs", "packages/dual/import.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "standalone.cjs", "packages/cjs-only/cjs.js"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_nested_custom_export_conditions_under_active_branch() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/nested-custom/package.json",
    r#"{
      "name": "nested-custom",
      "exports": {
        ".": {
          "import": { "@acme/source": "./src/esm.ts" },
          "require": { "@acme/source": "./src/cjs.ts" }
        },
        "./browser-null": {
          "import": {
            "browser": null,
            "@acme/source": "./src/custom.ts"
          }
        },
        "./cjs-only": {
          "require": { "@acme/source": "./src/only-cjs.ts" }
        }
      }
    }"#,
  );
  write_in(
    root,
    "packages/nested-custom/src/esm.ts",
    "export const v = 1;\n",
  );
  write_in(
    root,
    "packages/nested-custom/src/cjs.ts",
    "export const v = 2;\n",
  );
  write_in(
    root,
    "packages/nested-custom/src/custom.ts",
    "export const c = 3;\n",
  );
  write_in(
    root,
    "packages/nested-custom/src/only-cjs.ts",
    "export const only = 4;\n",
  );
  write_in(
    root,
    "esm.mts",
    "import { v } from \"nested-custom\";\nimport { c } from \"nested-custom/browser-null\";\nimport { only } from \"nested-custom/cjs-only\";\nexport { v, c, only };\n",
  );
  write_in(
    root,
    "cjs.cjs",
    "require(\"nested-custom\");\nconst only = require(\"nested-custom/cjs-only\");\nmodule.exports = { only };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "esm.mts", "packages/nested-custom/src/esm.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "esm.mts", "packages/nested-custom/src/cjs.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "esm.mts", "packages/nested-custom/src/custom.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "esm.mts", "packages/nested-custom/src/only-cjs.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "cjs.cjs", "packages/nested-custom/src/cjs.ts"),
    "{edges}"
  );
  assert!(
    !has_edge(&edges, "cjs.cjs", "packages/nested-custom/src/esm.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "cjs.cjs", "packages/nested-custom/src/only-cjs.ts"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_supports_multiple_wildcards_and_blocks_package_escapes() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(root, "outside.ts", "export const secret = 1;\n");
  write_in(
    root,
    "packages/multi/package.json",
    r#"{ "name": "multi", "exports": { "./*": "./src/*/index-*.ts", "./escape": "../../outside.ts" } }"#,
  );
  write_in(
    root,
    "packages/multi/src/foo/index-foo.ts",
    "export const foo = 1;\n",
  );
  write_in(root, "packages/open/package.json", r#"{ "name": "open" }"#);
  write_in(
    root,
    "app.ts",
    "import { foo } from \"multi/foo\";\nimport { secret as s1 } from \"multi/escape\";\nimport { secret as s2 } from \"open/../../outside\";\nexport { foo, s1, s2 };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "app.ts", "packages/multi/src/foo/index-foo.ts"),
    "{edges}"
  );
  assert!(!has_edge(&edges, "app.ts", "outside.ts"), "{edges}");
}

#[test]
fn ts_workspace_lib_output_falls_back_to_src_and_keeps_indexed_lib() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/docs-like/package.json",
    r#"{ "name": "docs-like", "exports": { "./client": "./lib/client/index.js", "./types": "./lib/types/index.d.ts" } }"#,
  );
  write_in(
    root,
    "packages/docs-like/src/client/index.ts",
    "export const client = 1;\n",
  );
  write_in(
    root,
    "packages/docs-like/src/types/index.ts",
    "export type DocType = string;\n",
  );
  write_in(
    root,
    "packages/indexed-lib/package.json",
    r#"{ "name": "indexed-lib", "exports": { "./client": "./lib/client/index.js" } }"#,
  );
  write_in(
    root,
    "packages/indexed-lib/lib/client/index.js",
    "export const client = 2;\n",
  );
  write_in(
    root,
    "packages/indexed-lib/src/client/index.ts",
    "export const client = 3;\n",
  );
  write_in(
    root,
    "app.ts",
    "import { client as c1 } from \"docs-like/client\";\nimport type { DocType } from \"docs-like/types\";\nimport { client as c2 } from \"indexed-lib/client\";\nexport { c1, c2 };\nexport type { DocType };\n",
  );
  write_in(
    root,
    "app.js",
    "import { client as c1 } from \"docs-like/client\";\nimport { client as c2 } from \"indexed-lib/client\";\nexport { c1, c2 };\n",
  );

  let edges = incremental_matches_cold(root, |root| write_in(root, "d.ts", "\n"));
  assert!(
    has_edge(&edges, "app.ts", "packages/docs-like/src/client/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/docs-like/src/types/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.ts", "packages/indexed-lib/lib/client/index.js"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.js", "packages/docs-like/src/client/index.ts"),
    "{edges}"
  );
  assert!(
    has_edge(&edges, "app.js", "packages/indexed-lib/lib/client/index.js"),
    "{edges}"
  );
}

#[test]
fn ts_workspace_incremental_refresh_tracks_new_and_upgraded_manifests() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();

  write_in(root, "package.json", r#"{ "workspaces": ["packages/a"] }"#);
  write_in(
    root,
    "packages/a/package.json",
    r#"{ "name": "pkg-a", "exports": { ".": "./src/index.ts" } }"#,
  );
  write_in(root, "packages/a/src/index.ts", "export const a = 1;\n");

  // Pre-existing package outside initial workspaces.
  write_in(
    root,
    "packages/late/package.json",
    r#"{ "name": "late", "exports": { ".": "./src/v1.ts" } }"#,
  );
  write_in(root, "packages/late/src/v1.ts", "export const late = 1;\n");
  write_in(root, "packages/late/src/v2.ts", "export const late = 2;\n");

  // Nested tsconfig extending a base config outside tsconfig.json naming.
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src1" } }"#,
  );
  write_in(root, "src1/util.ts", "export const u = 1;\n");
  write_in(root, "src2/util.ts", "export const u = 2;\n");
  write_in(root, "src3/util.ts", "export const u = 3;\n");
  write_in(
    root,
    "apps/web/tsconfig.json",
    r#"{ "extends": "../../configs/base.json" }"#,
  );
  write_in(
    root,
    "apps/web/main.ts",
    "import { u } from \"util\";\nimport { a } from \"pkg-a\";\nimport { late } from \"late\";\nimport { f } from \"fresh\";\nexport { u, a, late, f };\n",
  );

  // Cold build.
  let cold0 = graph_answer(root, true);
  assert!(
    has_edge(&cold0.1, "apps/web/main.ts", "src1/util.ts"),
    "{}",
    cold0.1
  );
  assert!(
    !has_edge(&cold0.1, "apps/web/main.ts", "packages/late/src/v1.ts"),
    "{}",
    cold0.1
  );

  // Step 1: add brand-new workspace member `fresh`, widen workspaces to include `late`,
  // and update `configs/base.json` (while `apps/web/tsconfig.json` stays untouched).
  write_in(root, "package.json", r#"{ "workspaces": ["packages/*"] }"#);
  write_in(
    root,
    "packages/fresh/package.json",
    r#"{ "name": "fresh", "exports": { ".": "./src/v1.ts" } }"#,
  );
  write_in(root, "packages/fresh/src/v1.ts", "export const f = 1;\n");
  write_in(root, "packages/fresh/src/v2.ts", "export const f = 2;\n");
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src2" } }"#,
  );

  // Do NOT rebuild between step 1 and step 2 so step 2 exercises the records
  // written by `refresh_records` during step 1.
  let inc1 = graph_answer(root, false);
  assert!(
    has_edge(&inc1.1, "apps/web/main.ts", "packages/fresh/src/v1.ts"),
    "{}",
    inc1.1
  );
  assert!(
    has_edge(&inc1.1, "apps/web/main.ts", "packages/late/src/v1.ts"),
    "{}",
    inc1.1
  );
  assert!(
    has_edge(&inc1.1, "apps/web/main.ts", "src2/util.ts"),
    "{}",
    inc1.1
  );

  // Step 2: edit `fresh/package.json`, `late/package.json`, and `configs/base.json` again
  // (refresh_records must have kept/promoted all three as content-tracked without re-walking).
  write_in(
    root,
    "packages/fresh/package.json",
    r#"{ "name": "fresh", "exports": { ".": "./src/v2.ts" } }"#,
  );
  write_in(
    root,
    "packages/late/package.json",
    r#"{ "name": "late", "exports": { ".": "./src/v2.ts" } }"#,
  );
  write_in(
    root,
    "configs/base.json",
    r#"{ "compilerOptions": { "baseUrl": "../src3" } }"#,
  );

  let inc2 = graph_answer(root, false);
  let cold2 = graph_answer(root, true);
  assert_eq!(inc2, cold2, "step 2 incremental differs from cold");
  assert!(
    has_edge(&inc2.1, "apps/web/main.ts", "packages/fresh/src/v2.ts"),
    "{}",
    inc2.1
  );
  assert!(
    !has_edge(&inc2.1, "apps/web/main.ts", "packages/fresh/src/v1.ts"),
    "{}",
    inc2.1
  );
  assert!(
    has_edge(&inc2.1, "apps/web/main.ts", "packages/late/src/v2.ts"),
    "{}",
    inc2.1
  );
  assert!(
    !has_edge(&inc2.1, "apps/web/main.ts", "packages/late/src/v1.ts"),
    "{}",
    inc2.1
  );
  assert!(
    has_edge(&inc2.1, "apps/web/main.ts", "src3/util.ts"),
    "{}",
    inc2.1
  );
  assert!(
    !has_edge(&inc2.1, "apps/web/main.ts", "src2/util.ts"),
    "{}",
    inc2.1
  );
}
