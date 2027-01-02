//! Focused regression tests for PR #63 review findings:
//! - Foundational A: same qualified name = same type, non-supertype singleton objects
//! - Foundational B: undecided/unfollowable edges listed as Ambiguous & propagated transitively
//! - Items 1–13: Java wildcards, JVM cross-language, Kotlin/Scala inherited nested types,
//!   Python re-exports/star/class-shadowing/nested-scope, Go qualified bases & imports,
//!   Scala package object / split package / _root_ / Scala 3 / precedence, Elixir single expansion
//!   & scope isolation, PHP leading backslash & case-insensitivity, Rust deferred qualified target,
//!   unimported Exception isolation, enum vs trait Source, TS 150-file performance, and note capping.

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

fn bin() -> &'static str {
  env!("CARGO_BIN_EXE_ast-bro")
}

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
  }
  dir
}

fn run_text(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
  let out = Command::new(bin())
    .current_dir(dir)
    .env("NO_COLOR", "1")
    .args(args)
    .output()
    .unwrap();
  (
    out.status.code(),
    String::from_utf8(out.stdout).unwrap(),
    String::from_utf8(out.stderr).unwrap(),
  )
}

fn query_json(dir: &Path, target: &str, extra: &[&str]) -> (Option<i32>, Value, String) {
  let mut args = vec!["implements", target, ".", "--json"];
  args.extend_from_slice(extra);
  let (code, stdout, stderr) = run_text(dir, &args);
  let doc = if stdout.trim().is_empty() {
    Value::Null
  } else {
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{target}: {e}\n{stdout}\n{stderr}"))
  };
  (code, doc, stderr)
}

fn definite_names(doc: &Value) -> Vec<&str> {
  let mut out: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| !m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  out.sort_unstable();
  out
}

fn ambiguous_names(doc: &Value) -> Vec<&str> {
  let mut out: Vec<_> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| m["ambiguous"].as_bool().unwrap_or(false))
    .map(|m| m["name"].as_str().unwrap())
    .collect();
  out.sort_unstable();
  out
}

fn mcp_call(dir: &Path, target: &str, json: bool) -> String {
  let req = serde_json::json!({
    "jsonrpc": "2.0",
    "id": 1,
    "method": "tools/call",
    "params": {
      "name": "implements",
      "arguments": {"target": target, "paths": [dir.to_str().unwrap()], "json": json}
    }
  });
  let out = Command::new(bin())
    .arg("mcp")
    .env("NO_COLOR", "1")
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .spawn()
    .and_then(|mut child| {
      use std::io::Write;
      child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{req}\n").as_bytes())?;
      child.wait_with_output()
    })
    .unwrap();
  let raw = String::from_utf8(out.stdout).unwrap();
  let doc: Value = serde_json::from_str(raw.trim()).unwrap();
  doc["result"]["content"][0]["text"]
    .as_str()
    .unwrap()
    .to_string()
}

// ---- Foundational A: same qualified name = same type & non-supertype objects ----

#[test]
fn scala_cross_version_and_companion_objects_do_not_tie() {
  let dir = project(&[
    (
      "scala-2.12/cats/Functor.scala",
      "package cats\ntrait Invariant\ntrait Functor extends Invariant\nobject Functor\ncase object Empty extends Functor\n",
    ),
    (
      "scala-2.13/cats/Functor.scala",
      "package cats\ntrait Invariant\ntrait Functor extends Invariant\nobject Functor\n",
    ),
    (
      "shared/cats/ListFunctor.scala",
      "package cats\nclass ListFunctor extends Functor\n",
    ),
    (
      "shared/cats/Holder.scala",
      "package cats\nobject Holder {\n  trait Inner\n}\nclass UsesInner extends Holder.Inner\n",
    ),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "cats.Functor", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Empty", "ListFunctor"], "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "cats.Invariant", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(
    definite_names(&doc),
    ["Empty", "Functor", "Functor", "ListFunctor"],
    "{doc}"
  );
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  // An `object` cannot be extended itself, but still works as an enclosing
  // namespace for nested traits (`Holder.Inner`).
  let (code, doc, stderr) = query_json(dir.path(), "cats.Holder.Inner", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["UsesInner"], "{doc}");
}

#[test]
fn kotlin_expect_actual_and_go_build_tags_resolve_as_same_type() {
  let kt = project(&[
    (
      "commonMain/p/Disp.kt",
      "package p\ninterface Element\nexpect open class Dispatcher : Element\n",
    ),
    (
      "jvmMain/p/Disp.kt",
      "package p\nactual open class Dispatcher : Element\n",
    ),
    (
      "shared/p/Custom.kt",
      "package p\nclass Custom : Dispatcher()\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(kt.path(), "p.Dispatcher", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Custom"], "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let (code, doc, stderr) = query_json(kt.path(), "p.Element", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(
    definite_names(&doc),
    ["Custom", "Dispatcher", "Dispatcher"],
    "{doc}"
  );
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let go = project(&[
    ("pkg/base.go", "package pkg\ntype Root interface{}\n"),
    (
      "pkg/disc_unix.go",
      "package pkg\ntype Discovery struct { Root }\n",
    ),
    (
      "pkg/disc_windows.go",
      "package pkg\ntype Discovery struct { Root }\n",
    ),
    (
      "pkg/custom.go",
      "package pkg\ntype Custom struct { Discovery }\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(go.path(), "pkg.Discovery", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Custom"], "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let (code, doc, stderr) = query_json(go.path(), "pkg.Root", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(
    definite_names(&doc),
    ["Custom", "Discovery", "Discovery"],
    "{doc}"
  );
}

// ---- Foundational B: ambiguous matches listed & propagated transitively ----

#[test]
fn ambiguous_matches_propagate_transitively_unless_definitely_reached() {
  let dir = project(&[
    ("p1/Base.java", "package p1; public interface Base {}"),
    ("p2/Base.java", "package p2; public interface Base {}"),
    (
      "app/Ambig.java",
      "package app; public class Ambig implements Base {}",
    ),
    (
      "app/Child.java",
      "package app; public class Child extends Ambig {}",
    ),
    (
      "app/Definite.java",
      "package app; import p1.Base; public class Definite extends Ambig implements Base {}",
    ),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "p1.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Definite"], "{doc}");
  assert_eq!(ambiguous_names(&doc), ["Ambig", "Child"], "{doc}");

  // CLI text and MCP text both mark ambiguous rows with `(Ambiguous)` and keep
  // definite rows plain.
  let (code, cli_stdout, _) = run_text(dir.path(), &["implements", "p1.Base", "."]);
  assert_eq!(code, Some(0));
  assert!(
    cli_stdout
      .lines()
      .any(|l| l.contains("class Definite") && !l.contains("(Ambiguous)")),
    "{cli_stdout}"
  );
  assert!(
    cli_stdout
      .lines()
      .any(|l| l.contains("class Ambig") && l.contains("(Ambiguous)")),
    "{cli_stdout}"
  );
  assert!(
    cli_stdout
      .lines()
      .any(|l| l.contains("class Child") && l.contains("[via Ambig]") && l.contains("(Ambiguous)")),
    "{cli_stdout}"
  );

  let mcp_body = mcp_call(dir.path(), "p1.Base", false);
  assert!(
    mcp_body
      .lines()
      .any(|l| l.contains("class Child") && l.contains("(Ambiguous)")),
    "{mcp_body}"
  );
}

// ---- Item 1: Java multiple wildcard imports outside walk ----

#[test]
fn java_multiple_external_wildcards_resolve_for_bare_target_and_stay_ambiguous_when_qualified() {
  let dir = project(&[(
    "app/Record.java",
    "package app;\nimport java.io.*;\nimport java.util.*;\npublic class Record implements Serializable {}\n",
  )]);

  let (code, doc, stderr) = query_json(dir.path(), "Serializable", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Record"], "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");
  assert!(doc.get("ambiguous").is_none(), "{doc}");
  assert!(doc.get("external_spellings").is_none(), "{doc}");

  // Qualified query stays ambiguous because without jars we cannot pick which
  // wildcard package supplied Serializable.
  let (code, doc, _) = query_json(dir.path(), "java.io.Serializable", &[]);
  assert_eq!(code, Some(0));
  assert!(definite_names(&doc).is_empty(), "{doc}");
  assert_eq!(ambiguous_names(&doc), ["Record"], "{doc}");
  assert_eq!(doc["ambiguous"][0]["outside_walk"], true, "{doc}");
}

// ---- Item 2: JVM cross-language inheritance (Java <-> Kotlin <-> Scala) ----

#[test]
fn jvm_cross_language_inheritance_works_across_java_kotlin_and_scala() {
  let dir = project(&[
    ("api/JBase.java", "package api; public interface JBase {}"),
    (
      "api/KBase.kt",
      "package api\nopen class KBase {\n  open class KNested\n}\ninternal open class KInternal\n",
    ),
    ("api/STrait.scala", "package api\ntrait STrait\n"),
    (
      "app/JavaImpls.java",
      "package app;\nimport api.KBase;\nimport api.KInternal;\nimport api.STrait;\nimport static api.KBase.KNested;\npublic class JavaExtendsKt extends KBase {}\npublic class JavaExtendsKtInternal extends KInternal {}\npublic class JavaImplsScala implements STrait {}\npublic class JavaExtendsKtNested extends KNested {}\n",
    ),
    (
      "app/KtImpls.kt",
      "package app\nimport api.JBase\nimport api.STrait\nclass KtImplsJava : JBase\nclass KtImplsScala : STrait\n",
    ),
    (
      "app/ScalaImpls.scala",
      "package app\nimport api.JBase\nimport api.KBase\nclass ScalaImplsJava extends JBase\nclass ScalaExtendsKt extends KBase\n",
    ),
  ]);

  for (target, expected) in [
    ("api.JBase", &["KtImplsJava", "ScalaImplsJava"][..]),
    ("api.KBase", &["JavaExtendsKt", "ScalaExtendsKt"][..]),
    ("api.KInternal", &["JavaExtendsKtInternal"][..]),
    ("api.KBase.KNested", &["JavaExtendsKtNested"][..]),
    ("api.STrait", &["JavaImplsScala", "KtImplsScala"][..]),
  ] {
    let (code, doc, stderr) = query_json(dir.path(), target, &[]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert_eq!(definite_names(&doc), expected, "{target}: {doc}");
    assert!(ambiguous_names(&doc).is_empty(), "{target}: {doc}");
  }
}

// ---- Item 3: Kotlin and Scala inherited nested types ----

#[test]
fn kotlin_and_scala_resolve_inherited_nested_types() {
  let kt = project(&[
    (
      "db/Dialect.kt",
      "package db\nopen class Dialect {\n  open class Named\n}\n",
    ),
    (
      "h2/H2.kt",
      "package h2\nimport db.Dialect\nclass H2 : Dialect() {\n  companion object : Named()\n}\nclass Direct : H2.Named()\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(kt.path(), "db.Dialect.Named", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Companion", "Direct"], "{doc}");

  let sc = project(&[
    (
      "db/Dialect.scala",
      "package db\ntrait Dialect {\n  trait Named\n}\n",
    ),
    (
      "h2/H2.scala",
      "package h2\nimport db.Dialect\nclass H2 extends Dialect {\n  object Comp extends Named\n}\nclass Direct extends H2.Named\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(sc.path(), "db.Dialect.Named", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Comp", "Direct"], "{doc}");
}

// ---- Item 4: Python re-exports, star imports, class Base(Base), nested scope ----

#[test]
fn python_nested_type_through_init_reexport_resolves() {
  let dir = project(&[
    (
      "sqlalchemy/sql/type_api.py",
      "class TypeEngine:\n    class Comparator:\n        pass\n",
    ),
    (
      "sqlalchemy/sql/__init__.py",
      "from .type_api import TypeEngine\n",
    ),
    (
      "sqlalchemy/dialects/pg.py",
      "from sqlalchemy.sql import TypeEngine\nimport sqlalchemy.sql as sql\nclass PGComp(TypeEngine.Comparator):\n    pass\nclass AliasComp(sql.TypeEngine.Comparator):\n    pass\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(dir.path(), "TypeEngine.Comparator", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["AliasComp", "PGComp"], "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");
}

#[test]
fn python_star_imports_follow_exports_and_mark_dynamic_ones_ambiguous() {
  let dir = project(&[
    (
      "pkg/impl.py",
      "class Public:\n    pass\nclass Hidden:\n    pass\n",
    ),
    (
      "pkg/__init__.py",
      "from .impl import Public, Hidden\n__all__ = ['Public']\n",
    ),
    ("dyn/__init__.py", "def __getattr__(name):\n    pass\n"),
    (
      "app.py",
      "from pkg import *\nclass Good(Public):\n    pass\nclass NotExported(Hidden):\n    pass\n",
    ),
    (
      "dyn_app.py",
      "from dyn import *\nclass Maybe(Public):\n    pass\n",
    ),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "pkg.impl.Public", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Good"], "{doc}");
  assert_eq!(ambiguous_names(&doc), ["Maybe"], "{doc}");

  // `Hidden` is omitted from static `__all__`, so `from pkg import *` does not bind it.
  let (code, doc, stderr) = query_json(dir.path(), "pkg.impl.Hidden", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
}

#[test]
fn python_class_base_of_base_and_enclosing_class_scope_depth() {
  let dir = project(&[
    ("dep.py", "class Base:\n    pass\n"),
    (
      "app.py",
      "from dep import Base\nclass Base(Base):\n    pass\nclass Sub(Base):\n    pass\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(dir.path(), "dep.Base", &["--direct"]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Base"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "app.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Sub"], "{doc}");

  let scope = project(&[(
    "nested.py",
    "class Base:\n    pass\nclass Outer:\n    class Base:\n        pass\n    class DirectInner(Base):\n        pass\n    class Mid:\n        class DeepInner(Base):\n            pass\n",
  )]);
  let (code, doc, stderr) = query_json(scope.path(), "Outer.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["DirectInner"], "{doc}");

  let (code, doc, stderr) = query_json(scope.path(), "nested.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["DeepInner"], "{doc}");
}

// ---- Item 5: Go qualified base extraction & import resolution ----

#[test]
fn go_preserves_qualified_embedded_bases_and_resolves_imports() {
  let dir = project(&[
    (
      "discovery/base.go",
      "package discovery\ntype Discoverer interface { Run() }\n",
    ),
    (
      "other/base.go",
      "package other\ntype Discoverer interface { Stop() }\n",
    ),
    (
      "app/app.go",
      "package app\nimport (\n  \"example.com/prom/discovery\"\n  alt \"example.com/prom/other\"\n)\ntype StructVal struct { discovery.Discoverer }\ntype StructPtr struct { *discovery.Discoverer }\ntype IfaceEmbed interface { discovery.Discoverer }\ntype Aliased struct { alt.Discoverer }\n",
    ),
    (
      "dotapp/dot.go",
      "package dotapp\nimport . \"example.com/prom/discovery\"\ntype DotChild struct { Discoverer }\n",
    ),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "discovery.Discoverer", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(
    definite_names(&doc),
    ["DotChild", "IfaceEmbed", "StructPtr", "StructVal"],
    "{doc}"
  );
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "other.Discoverer", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Aliased"], "{doc}");
}

// ---- Item 6: Scala package object, split package, _root_, Scala 3, precedence ----

#[test]
fn scala_package_object_split_package_root_prefix_and_precedence() {
  let dir = project(&[
    ("cats/Functor.scala", "package cats\ntrait Functor\n"),
    (
      "cats/data/Nel.scala",
      "package cats\npackage data\nclass Nel extends Functor\n",
    ),
    (
      "foo/package.scala",
      "package foo\ntrait PkgMarker\npackage object bar extends PkgMarker {\n  trait Base\n}\n",
    ),
    (
      "foo/bar/Sub.scala",
      "package foo.bar\nclass Sub extends Base\n",
    ),
    (
      "app/Rooted.scala",
      "package app\nimport _root_.cats.{Functor as F}, foo.bar.Base\nclass Rooted extends _root_.cats.Functor\nclass Renamed extends F\nclass Multi extends Base\n",
    ),
    (
      "prec/p/Target.scala",
      "package prec.p\ntrait Shared\n",
    ),
    (
      "prec/q/Target.scala",
      "package prec.q\ntrait Shared\n",
    ),
    (
      "prec/p/OtherFile.scala",
      "package prec.p\nimport prec.q.*\nclass WildcardWins extends Shared\n",
    ),
    (
      "prec/p/SameFile.scala",
      "package prec.p\nimport prec.q._\ntrait Local\nclass SameFileWins extends Local\n",
    ),
    ("prec/q/Local.scala", "package prec.q\ntrait Local\n"),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "cats.Functor", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Nel", "Renamed", "Rooted"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "_root_.cats.Functor", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Nel", "Renamed", "Rooted"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "foo.bar.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Multi", "Sub"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "foo.PkgMarker", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["bar"], "{doc}");

  // Wildcard `import prec.q.*` outranks other files in `prec.p`.
  let (code, doc, stderr) = query_json(dir.path(), "prec.q.Shared", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["WildcardWins"], "{doc}");
  let (code, doc, _) = query_json(dir.path(), "prec.p.Shared", &[]);
  assert_eq!(code, Some(0));
  assert!(definite_names(&doc).is_empty(), "{doc}");

  // Same-file definition still outranks `import prec.q._`.
  let (code, doc, stderr) = query_json(dir.path(), "prec.p.Local", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["SameFileWins"], "{doc}");
}

// ---- Item 7: Elixir single alias expansion & per-module scope isolation ----

#[test]
fn elixir_does_not_double_expand_or_leak_aliases_across_modules() {
  let dir = project(&[
    (
      "lib/behaviours.ex",
      "defmodule Base do\nend\ndefmodule Other.Base do\nend\ndefmodule App.Api do\nend\n",
    ),
    (
      "lib/workers.ex",
      "defmodule First do\n  alias Other.Base\n  @behaviour Base\nend\ndefmodule Second do\n  @behaviour Base\nend\ndefmodule SelfAliased do\n  alias App.Api, as: App\n  @behaviour App\nend\n",
    ),
  ]);

  let (code, doc, stderr) = query_json(dir.path(), "Other.Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["First"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "Base", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  // Bare `Base` covers both `Base` and `Other.Base`; check `Second` did not
  // leak into `Other.Base` above and `SelfAliased` resolved once to `App.Api`.
  assert_eq!(definite_names(&doc), ["First", "Second"], "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "App.Api", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["SelfAliased"], "{doc}");
}

// ---- Item 8: PHP leading backslash on grouped use & case-insensitivity ----

#[test]
fn php_leading_backslash_group_use_and_case_insensitivity() {
  let dir = project(&[
    ("api.php", "<?php namespace App\\Api; interface Base {}"),
    (
      "child.php",
      "<?php namespace Consumer; use \\App\\Api\\{Base}; class Child implements BASE {}",
    ),
  ]);
  for target in ["App\\Api\\Base", "app\\api\\base", "APP.API.BASE"] {
    let (code, doc, stderr) = query_json(dir.path(), target, &[]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert_eq!(definite_names(&doc), ["Child"], "{target}: {doc}");
  }
}

// ---- Item 9: Rust qualified target while deferred in #63 ----

#[test]
fn rust_qualified_reexported_target_resolves_while_deferred() {
  let dir = project(&[
    ("src/adapters/base.rs", "pub trait Adapter {}\n"),
    (
      "src/adapters/mod.rs",
      "pub mod base;\npub use base::Adapter;\n",
    ),
    (
      "src/impls.rs",
      "struct ImplA;\nimpl crate::adapters::Adapter for ImplA {}\n",
    ),
  ]);
  for target in ["crate::adapters::Adapter", "crate::adapters::base::Adapter"] {
    let (code, doc, stderr) = query_json(dir.path(), target, &[]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert_eq!(definite_names(&doc), ["ImplA"], "{target}: {doc}");
  }
}

// ---- Item 10: unimported stdlib Exception never binds to unrelated a.Exception ----

#[test]
fn unimported_exception_never_binds_to_unrelated_project_declaration() {
  let kt = project(&[
    ("a/Exception.kt", "package a\nopen class Exception\n"),
    ("app/MyErr.kt", "package app\nclass MyErr : Exception()\n"),
  ]);
  let (code, doc, stderr) = query_json(kt.path(), "a.Exception", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let sc = project(&[
    ("a/Exception.scala", "package a\nclass Exception\n"),
    (
      "app/MyErr.scala",
      "package app\nclass MyErr extends Exception\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(sc.path(), "a.Exception", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let py = project(&[
    ("a/err.py", "class Exception:\n    pass\n"),
    ("app/my_err.py", "class MyErr(Exception):\n    pass\n"),
  ]);
  let (code, doc, stderr) = query_json(py.path(), "a.err.Exception", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let go = project(&[
    ("a/foo.go", "package a\ntype Foo struct{}\n"),
    ("b/my.go", "package b\ntype My struct { Foo }\n"),
  ]);
  let (code, doc, stderr) = query_json(go.path(), "a.Foo", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
}

// ---- Item 11: enum Source + trait Source never mix children ----

#[test]
fn enum_source_never_claims_trait_source_children() {
  let dir = project(&[
    ("a/Source.scala", "package a\nenum Source { case A }\n"),
    ("b/Source.scala", "package b\ntrait Source\n"),
    (
      "app/Sub.scala",
      "package app\nimport b.Source\nclass Sub extends Source\n",
    ),
  ]);
  let (code, doc, stderr) = query_json(dir.path(), "a.Source", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(definite_names(&doc).is_empty(), "{doc}");
  assert!(ambiguous_names(&doc).is_empty(), "{doc}");

  let (code, doc, stderr) = query_json(dir.path(), "b.Source", &[]);
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(definite_names(&doc), ["Sub"], "{doc}");
}

// ---- Item 12: TS 150-file performance regression ----

#[test]
fn ts_150_files_with_common_class_names_stay_fast() {
  let dir = tempfile::tempdir().unwrap();
  for i in 0..150 {
    fs::write(
      dir.path().join(format!("m{i:03}.ts")),
      "export class Base {}\nexport class Mid extends Base {}\nexport class Leaf extends Mid {}\n",
    )
    .unwrap();
  }
  let started = Instant::now();
  let (code, doc, stderr) = query_json(dir.path(), "Base", &[]);
  let elapsed = started.elapsed();
  assert_eq!(code, Some(0), "{stderr}");
  assert_eq!(doc["matches"].as_array().unwrap().len(), 300);
  // Before the O(V + E) state machine, 150 files took ~540 ms+ in release
  // (seconds in debug). Even in debug builds this should stay well under 500 ms.
  assert!(
    elapsed.as_millis() < 500,
    "150 TS files took {} ms (regression!)",
    elapsed.as_millis()
  );
}

// ---- Item 13: cap the "declared in N places" note ----

#[test]
fn target_candidates_note_is_capped_on_cli_and_mcp_while_json_stays_full() {
  let dir = tempfile::tempdir().unwrap();
  for i in 0..15 {
    fs::write(
      dir.path().join(format!("m{i:02}.py")),
      "class Meta:\n    pass\n",
    )
    .unwrap();
  }

  let (code, _, stderr) = run_text(dir.path(), &["implements", "Meta", "."]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stderr.contains("'Meta' is declared in 15 places"),
    "{stderr}"
  );
  assert!(
    stderr.contains("… and 5 more; the full list is in --json"),
    "{stderr}"
  );

  let (code, doc, _) = query_json(dir.path(), "Meta", &[]);
  assert_eq!(code, Some(0));
  assert_eq!(doc["target_candidates"].as_array().unwrap().len(), 15);

  let mcp_body = mcp_call(dir.path(), "Meta", false);
  assert!(
    mcp_body.contains("'Meta' is declared in 15 places")
      && mcp_body.contains("… and 5 more; set json: true for the full list"),
    "{mcp_body}"
  );
}
