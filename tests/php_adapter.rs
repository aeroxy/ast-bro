//! End-to-end coverage for the PHP adapter against
//! `tests/fixtures/php_adapter/sample.php`. Asserts:
//!   1. namespace / interface / class declarations all surface.
//!   2. Method visibility (`public` / `private` / `protected`) and modifiers
//!      (`static`, `abstract`) are pulled off the declaration's direct
//!      children — they're not exposed as named fields by tree-sitter-php.
//!   3. Property declarations carry visibility, modifiers, and the `$`
//!      prefix that tree-sitter-php already includes in the name token.
//!   4. Top-level functions co-exist with class bodies.

mod common;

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
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("base.php"),
    "<?php\nnamespace App\\Base;\nclass Root {}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("child.php"),
    "<?php\nnamespace App\\Models;\nclass Child {}\n",
  )
  .unwrap();
  let dir_str = dir.path().to_str().unwrap();

  let mapped = run(&["map", dir_str]);
  assert!(
    mapped.contains("namespace App\\Base"),
    "map lost PHP's own spelling:\n{mapped}"
  );

  let digested = run(&["digest", dir_str]);
  assert!(
    digested
      .lines()
      .any(|line| line.trim_start().starts_with("class Root  L")),
    "digest v1 lost the top-level class name:\n{digested}"
  );

  let surfaced = run(&["surface", dir_str]);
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
  let child_path = dir.path().join("child.php");
  let shown = run(&["show", child_path.to_str().unwrap(), "App.Models.Child"]);
  assert!(
    shown.contains("class Child") && shown.contains("namespace App\\Models"),
    "the printed qualified path did not resolve back:\n{shown}"
  );
}

#[test]
fn statement_namespaces_and_their_types_are_siblings_in_map_v1() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("a.php");
  let source =
    "<?php\n\nnamespace P;\n\ninterface Root {}\n\ninterface Other {}\n\nclass Leaf {}\n";
  std::fs::write(&path, source).unwrap();
  let path_str = path.to_str().unwrap();

  for tool in ["map", "digest"] {
    let output = run(&[tool, path_str, "--json", "--max-members", "1"]);
    let doc: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(doc["schema"], "ast-bro.map.v1");
    let file = &doc["files"][0];
    let decls = file["declarations"].as_array().unwrap();
    let names: Vec<_> = decls.iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["P", "Root", "Other", "Leaf"]);
    assert_eq!(decls[0]["end_line"], 3);
    assert_eq!(decls[0]["end_byte"], source.find(';').unwrap() + 1);
    assert_eq!(decls[0].get("children"), None);
    assert_eq!(file.get("truncated"), None);
  }
}

#[test]
fn braced_namespaces_keep_nested_types_and_native_digest_names_in_v1() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("billing.php");
  std::fs::write(&path, r"<?php namespace App\Billing { class Invoice {} }").unwrap();
  let path = path.to_str().unwrap();
  for tool in ["map", "digest"] {
    let output = run(&[tool, path, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&output).unwrap();
    let decls = doc["files"][0]["declarations"].as_array().unwrap();
    assert_eq!(decls.len(), 1);
    let invoice = &decls[0]["children"][0];
    assert_eq!(invoice["name"], "Invoice");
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

#[test]
fn php_surface_names_resolve_in_callers() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("repo.php"),
    "<?php\n\
     namespace App\\Base;\n\
     class Repo {\n\
       public function save() {}\n\
     }\n\
     class Runner {\n\
       public function go() { $this->save(); }\n\
     }\n",
  )
  .unwrap();
  let dir_str = dir.path().to_str().unwrap();

  let surfaced = run(&["surface", dir_str]);
  assert!(
    surfaced.contains("App.Base.Repo.save"),
    "expected dotted PHP method in surface:\n{surfaced}"
  );

  for query in [
    "App.Base.Repo.save",
    r"App\Base\Repo.save",
    r"\App\Base\Repo\save",
  ] {
    let callers = run(&["callers", query, dir_str, "--rebuild"]);
    assert!(
      callers.contains("go"),
      "callers {query} missed caller:\n{callers}"
    );
  }
}

fn ok(r: &common::Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", common::stderr(&out));
  common::stdout(&out)
}

#[test]
fn an_enum_is_outlined_and_its_methods_call() {
  let r = common::Repo::new();
  r.write(
    "suit.php",
    "<?php\nfunction pick() { return 1; }\ninterface HasLabel {}\n\
     enum Suit: string implements HasLabel {\n    case Hearts = 'H';\n    #[Last] case Spades = 'S';\n\
     \x20   const Wild = self::Hearts;\n    public function label(): string { return pick(); }\n}\n\
     enum Plain { case One; }\n",
  );
  let map = ok(&r, &["map", "suit.php"]);
  for line in [
    "enum Suit: string implements HasLabel  L4-9",
    "    case Hearts = 'H'  L5",
    "    case Spades = 'S'  L6",
    "    const Wild  L7",
    "    public function label(): string  L8",
    "enum Plain  L10",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  let callers = ok(&r, &["callers", "pick", "."]);
  assert!(callers.contains("suit.php::Suit::label"), "{callers}");
  let found = ok(&r, &["implements", "HasLabel", "."]);
  assert!(found.contains("enum Suit"), "{found}");
}

/// `if (! function_exists('app')) { … }` is how a helper is declared (#394).
#[test]
fn what_an_if_declares_is_outlined() {
  let r = common::Repo::new();
  let text = "\
<?php
namespace Shop;
/** The helpers. */
if (! function_exists('app')) {
    /** The application. */
    function app($name = null) { return make($name); }
} elseif (OLD) {
    class Own {}
} else {
    if (NEW) { interface Face {} }
}
if (X):
    enum Suit { case Hearts; }
else:
    function suit() {}
endif;
function make($name) { return app(); }
";
  r.write("helpers.php", text);
  let map = ok(&r, &["map", "helpers.php"]);
  for row in [
    "/** The application. */",
    "function app($name = null)  L6",
    "class Own  L8",
    "interface Face  L10",
    "enum Suit  L13",
    "function suit()  L15",
    "function make($name)  L17",
  ] {
    let is_there = |l: &str| l.trim_start().starts_with(row);
    assert!(map.lines().any(is_there), "{row}: {map}");
  }
  assert!(!map.contains("The helpers"), "{map}");
  for (target, caller) in [
    ("make", "Shop::app  (Exact)"),
    ("app", "Shop::make  (Exact)"),
  ] {
    let out = ok(&r, &["callers", target, "."]);
    assert!(out.contains(caller), "{target}: {out}");
  }
}

#[test]
fn a_constant_has_its_name() {
  let r = common::Repo::new();
  r.write(
    "e.php",
    "<?php\nconst LIMIT = 5;\nclass E {\n    const MIN = 1, LOW = 0;\n    #[Api] // since 2.0\n    public const int MAX = 9;\n\
     \x20   final protected const X = 2;\n    private const OWN = 4;\n\
     \x20   public /* any */ const ANY = self::OWN;\n}\ninterface I { const Y = 3; }\n",
  );
  let map = ok(&r, &["map", "e.php"]);
  for line in [
    "const LIMIT  L2",
    "    const MIN  L4",
    "    const LOW  L4",
    "    public const int MAX  L5-6",
    "    final protected const X  L7",
    "    private const OWN  L8",
    "    public const ANY  L9",
    "    const Y  L11",
  ] {
    assert!(map.contains(line), "{line}: {map}");
  }
  let show = ok(&r, &["show", "e.php", "MIN", "MAX"]);
  assert!(show.contains("\nMIN = 1\n"), "{show}");
  let whole = "#[Api] // since 2.0\n    public const int MAX = 9;";
  assert!(show.contains(whole), "{show}");
  let public = ok(&r, &["map", "e.php", "--no-private"]);
  assert!(
    public.contains("MAX") && !public.contains("OWN"),
    "{public}"
  );
}

/// Each name of a list is a declaration of its own, so a change of one is none of
/// the others.
#[test]
fn a_changed_constant_is_the_only_one_in_a_diff() {
  let r = common::Repo::new();
  r.write(
    "e.php",
    "<?php\nclass E {\n    const MIN = 1,\n        MAX = 9;\n}\n",
  );
  r.commit("one");
  r.write(
    "e.php",
    "<?php\nclass E {\n    const MIN = 1,\n        MAX = 10;\n}\n",
  );
  let diff = ok(&r, &["diff"]);
  assert!(diff.contains("E.MAX"), "{diff}");
  assert!(!diff.contains("E.MIN"), "{diff}");
  // Nor is one beside it that comes or goes.
  r.write(
    "e.php",
    "<?php\nclass E {\n    const LOW = 0, MIN = 1,\n        MAX = 9, TOP = 10;\n}\n",
  );
  let diff = ok(&r, &["diff"]);
  assert!(diff.contains("E.LOW") && diff.contains("E.TOP"), "{diff}");
  assert!(!diff.contains("E.MIN") && !diff.contains("E.MAX"), "{diff}");
  // What they share is theirs, and not the class's.
  r.write(
    "e.php",
    "<?php\nclass E {\n    private const MIN = 1,\n        MAX = 9;\n}\n",
  );
  let diff = ok(&r, &["diff"]);
  assert!(diff.contains("E.MIN") && diff.contains("E.MAX"), "{diff}");
  assert!(!diff.contains("class E"), "{diff}");
  // So is an attribute.
  r.write(
    "e.php",
    "<?php\nclass E {\n    #[Old]\n    const MIN = 1,\n        MAX = 9;\n}\n",
  );
  let diff = ok(&r, &["diff"]);
  assert!(diff.contains("E.MIN") && diff.contains("E.MAX"), "{diff}");
  assert!(!diff.contains("class E"), "{diff}");
}
