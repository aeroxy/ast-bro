//! End-to-end coverage for the PHP adapter against
//! `tests/fixtures/php_adapter/sample.php`. Asserts:
//!   1. namespace / interface / class declarations all surface.
//!   2. Method visibility (`public` / `private` / `protected`) and modifiers
//!      (`static`, `abstract`) are pulled off the declaration's direct
//!      children — they're not exposed as named fields by tree-sitter-php.
//!   3. Property declarations carry visibility, modifiers, and the `$`
//!      prefix that tree-sitter-php already includes in the name token.
//!   4. Top-level functions co-exist with class bodies.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

const FIXTURE: &str = "tests/fixtures/php_adapter/sample.php";

fn run(args: &[&str]) -> String {
  let out = Command::new(bin())
    .args(args)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert!(out.status.success(), "exit non-zero: {:?}", out);
  String::from_utf8(out.stdout).expect("utf8")
}

#[test]
fn namespace_interface_class_render() {
  let s = run(&["map", FIXTURE]);
  assert!(
    s.contains("namespace App\\Billing"),
    "namespace missing:\n{s}"
  );
  assert!(s.contains("interface Payable"), "interface missing:\n{s}");
  assert!(s.contains("class Account"), "class missing:\n{s}");
}

#[test]
fn property_visibility_and_modifiers_render() {
  let s = run(&["map", FIXTURE]);
  // Properties keep their `$` prefix from tree-sitter-php.
  assert!(s.contains("public $email"), "public property missing:\n{s}");
  assert!(
    s.contains("protected static $count"),
    "protected static property missing:\n{s}"
  );
}

#[test]
fn method_visibility_and_modifiers_render() {
  let s = run(&["map", FIXTURE]);
  // Default visibility is "public" on `__construct`.
  assert!(
    s.contains("public function __construct"),
    "ctor visibility missing:\n{s}"
  );
  // Abstract method keeps `abstract` modifier on a public method.
  assert!(s.contains("abstract"), "abstract modifier missing:\n{s}");
  assert!(s.contains("balance"), "abstract method name missing:\n{s}");
  // Private + static combine into one signature.
  assert!(
    s.contains("private static function bump"),
    "private static method missing:\n{s}"
  );
}

#[test]
fn top_level_function_surfaced() {
  let s = run(&["map", FIXTURE]);
  assert!(
    s.contains("function format_amount"),
    "top-level function missing:\n{s}"
  );
}

#[test]
fn a_multi_segment_namespace_is_spelled_for_the_surface_that_prints_it() {
  let dir = "tests/fixtures/implements_collision/namespace_separators/php";
  let mapped = run(&["map", dir]);
  assert!(
    mapped.contains("namespace App\\Base"),
    "map lost PHP's own spelling:\n{mapped}"
  );

  let digested = run(&["digest", dir]);
  assert!(
    digested
      .lines()
      .any(|line| line.trim_start().starts_with("class Root  L")),
    "digest v1 lost the top-level class name:\n{digested}"
  );

  let surfaced = run(&["surface", dir]);
  for want in ["App.Base.Root", "App.Models.Child"] {
    assert!(
      surfaced.contains(want),
      "surface did not spell the qualified path in dots, expected {want:?}:\n{surfaced}"
    );
  }
  assert!(
    !surfaced.contains("App\\"),
    "a qualified path kept a separator only PHP understands:\n{surfaced}"
  );

  // The name `surface` printed is a name `show` accepts, and the clause it
  // reports around it is still the source's.
  let shown = run(&["show", &format!("{dir}/child.php"), "App.Models.Child"]);
  assert!(
    shown.contains("class Child") && shown.contains("namespace App\\Models"),
    "the printed qualified path did not resolve back:\n{shown}"
  );
}

#[test]
fn statement_namespaces_and_their_types_are_siblings_in_map_v1() {
  let path = "tests/fixtures/implements_collision/languages/php/a.php";
  for tool in ["map", "digest"] {
    let output = run(&[tool, path, "--json", "--max-members", "1"]);
    let doc: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(doc["schema"], "ast-bro.map.v1");
    let file = &doc["files"][0];
    let decls = file["declarations"].as_array().unwrap();
    let signatures: Vec<_> = decls
      .iter()
      .map(|d| d["signature"].as_str().unwrap())
      .collect();
    assert_eq!(
      signatures,
      [
        "namespace P",
        "interface Root",
        "interface Other",
        "class Leaf",
        "class Hard"
      ]
    );
    assert_eq!(decls[0]["end_line"], 3);
    let source = std::fs::read_to_string(path).unwrap();
    assert_eq!(decls[0]["end_byte"], source.find(';').unwrap() + 1);
    assert_eq!(decls[0].get("children"), None);
    assert_eq!(decls[3].get("bases"), None);
    assert_eq!(file.get("truncated"), None);
  }
}

#[test]
fn braced_namespaces_keep_nested_types_and_native_digest_names_in_v1() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("billing.php");
  std::fs::write(
    &path,
    r"<?php namespace App\Billing { class Invoice extends Document {} }",
  )
  .unwrap();
  let path = path.to_str().unwrap();
  for tool in ["map", "digest"] {
    let output = run(&[tool, path, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&output).unwrap();
    let decls = doc["files"][0]["declarations"].as_array().unwrap();
    assert_eq!(decls.len(), 1);
    let invoice = &decls[0]["children"][0];
    assert_eq!(invoice["signature"], "class Invoice");
    assert_eq!(invoice.get("bases"), None);
  }
  let digest = run(&["digest", path, "--no-lines"]);
  assert_eq!(
    digest
      .lines()
      .find(|line| line.trim_start().starts_with("class "))
      .map(str::trim),
    Some(r"class App\Billing.Invoice")
  );
}

fn assert_utf16_statement_namespace_outline(tool: &str) {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("billing.php");
  let source = "<?php\nnamespace App\\Billing;\nclass FactureÉté {}\n";
  let mut utf16 = vec![0xFF, 0xFE];
  utf16.extend(source.encode_utf16().flat_map(u16::to_le_bytes));
  std::fs::write(&path, utf16).unwrap();

  let output = run(&[tool, path.to_str().unwrap(), "--json"]);
  let doc: serde_json::Value = serde_json::from_str(&output).unwrap();
  assert_eq!(doc["schema"], "ast-bro.map.v1");
  let declarations = doc["files"][0]["declarations"].as_array().unwrap();
  let outline: Vec<_> = declarations
    .iter()
    .map(|decl| (decl["signature"].as_str().unwrap(), decl.get("children")))
    .collect();
  assert_eq!(
    outline,
    [(r"namespace App\Billing", None), ("class FactureÉté", None)],
    "{doc}"
  );
}

#[test]
fn map_v1_decodes_a_utf16_php_statement_namespace() {
  assert_utf16_statement_namespace_outline("map");
}

#[test]
fn digest_v1_decodes_a_utf16_php_statement_namespace() {
  assert_utf16_statement_namespace_outline("digest");
}
