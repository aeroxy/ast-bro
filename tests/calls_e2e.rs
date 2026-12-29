//! End-to-end tests for `callers` / `callees` against a small fixture
//! repo containing inter-file calls in Rust, Python, and TypeScript.
//!
//! These don't try to assert the full graph — just that the resolver
//! finds the *right* callers/callees and doesn't include obvious noise.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn run_in(dir: &std::path::Path, args: &[&str]) -> (String, i32) {
  let out = Command::new(bin())
    .args(args)
    .current_dir(dir)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  (stdout, out.status.code().unwrap_or(-1))
}

fn write(p: &std::path::Path, body: &str) {
  if let Some(parent) = p.parent() {
    std::fs::create_dir_all(parent).unwrap();
  }
  std::fs::write(p, body).unwrap();
}

#[test]
fn rust_callers_finds_cross_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();

  // Minimal Cargo project so the dep resolver detects this as a project root.
  write(
    &root.join("Cargo.toml"),
    "[package]\nname = \"smoke\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub mod helper;
pub fn run() {
    helper::greet();
}
"#,
  );
  write(
    &root.join("src/helper.rs"),
    r#"
pub fn greet() {
    println!("hi");
}
"#,
  );

  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("src/lib.rs") && out.contains("run"),
    "expected lib.rs::run in callers output, got:\n{}",
    out
  );
}

#[test]
fn rust_callees_lists_local_call() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname = \"smoke\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub fn helper() {}
pub fn run() {
    helper();
}
"#,
  );
  let (out, code) = run_in(root, &["callees", "run", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("helper"),
    "expected `helper` in callees output, got:\n{}",
    out
  );
}

#[test]
fn python_callers_finds_cross_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  // pyproject.toml so the dep resolver picks this dir as the root.
  write(
    &root.join("pyproject.toml"),
    "[project]\nname = \"smoke\"\nversion = \"0.0.0\"\n",
  );
  write(&root.join("smoke/__init__.py"), "");
  write(
    &root.join("smoke/helper.py"),
    "def greet():\n    print('hi')\n",
  );
  write(
    &root.join("smoke/main.py"),
    "from smoke.helper import greet\n\ndef run():\n    greet()\n",
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("smoke/main.py") && out.contains("run"),
    "expected smoke/main.py::run in callers, got:\n{}",
    out
  );
}

/// A class whose getter calls `load` and whose setter calls `validate`, beside
/// a plain method that calls `validate` too.
fn python_property_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("pyproject.toml"),
    "[project]\nname=\"x\"\nversion=\"0\"\n",
  );
  write(
    &root.join("m.py"),
    r#"def load():
    pass

def validate(v):
    pass

class C:
    @property
    def size(self):
        return load()

    @size.setter
    def size(self, v):
        validate(v)

    def run(self):
        validate(1)
"#,
  );
  tmp
}

/// The `(source, line)` pairs `callers <target>` reports, sorted.
fn caller_sites(root: &std::path::Path, target: &str) -> Vec<(String, u64)> {
  let (out, code) = run_in(
    root,
    &["callers", target, ".", "--rebuild", "--json", "--compact"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let mut sites: Vec<(String, u64)> = doc["matches"]
    .as_array()
    .expect("matches")
    .iter()
    .map(|m| {
      (
        m["source"].as_str().unwrap().to_string(),
        m["line"].as_u64().unwrap(),
      )
    })
    .collect();
  sites.sort();
  sites
}

#[test]
fn python_property_setter_is_reported_as_a_caller() {
  let tmp = python_property_project();
  assert_eq!(
    caller_sites(tmp.path(), "validate"),
    vec![
      ("m.py::C::run".to_string(), 17),
      ("m.py::C::size".to_string(), 14)
    ],
    "callers of validate"
  );
}

#[test]
fn python_property_getter_is_reported_as_a_caller() {
  let tmp = python_property_project();
  assert_eq!(
    caller_sites(tmp.path(), "load"),
    vec![("m.py::C::size".to_string(), 10)],
    "callers of load"
  );
}

#[test]
fn python_property_that_calls_nothing_resolves_as_a_callee_target() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("pyproject.toml"),
    "[project]\nname=\"x\"\nversion=\"0\"\n",
  );
  write(
    &root.join("m.py"),
    r#"class C:
    @property
    def size(self):
        return self._s

    @size.setter
    def size(self, v):
        self._s = v
"#,
  );
  let (out, code) = run_in(
    root,
    &["callees", "C.size", ".", "--rebuild", "--json", "--compact"],
  );
  assert_eq!(code, 0, "callees C.size must find the property: {out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["total"], 0, "{out}");
}

#[test]
fn typescript_callers_finds_cross_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/helper.ts"),
    "export function greet(): void { console.log('hi'); }\n",
  );
  write(
    &root.join("src/main.ts"),
    "import { greet } from './helper';\n\nexport function run(): void {\n  greet();\n}\n",
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("src/main.ts") && out.contains("run"),
    "expected src/main.ts::run in callers, got:\n{}",
    out
  );
}

#[test]
fn typescript_callees_from_arrow_const() {
  // Regression: arrow functions / function expressions bound to a const
  // had their bodies skipped, so the call graph saw zero calls from them.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/main.ts"),
    "function beta(): void {}\n\
         // block-body arrow\n\
         const gamma = (): void => { beta(); };\n\
         // async block-body arrow\n\
         const delta = async (): Promise<void> => { beta(); };\n\
         // concise expression-body arrow\n\
         const epsilon = (): void => beta();\n\
         // function expression\n\
         const zeta = function (): void { beta(); };\n",
  );

  for sym in ["gamma", "delta", "epsilon", "zeta"] {
    let (out, code) = run_in(root, &["callees", sym, ".", "--rebuild"]);
    assert_eq!(code, 0, "callees {} exited non-zero: {}", sym, out);
    assert!(
      out.contains("beta"),
      "expected `beta` in callees of {}, got:\n{}",
      sym,
      out
    );
  }
}

#[test]
fn typescript_callees_descends_into_anonymous_closures() {
  // Calls inside anonymous closures — curried arrows, returned closures,
  // and inline callbacks — are attributed to the enclosing declaration.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/main.ts"),
    "function beta(): void {}\n\
         // curried arrow: outer body IS the inner arrow\n\
         const curried = (x: number) => (y: number) => beta();\n\
         // block body returning an anonymous closure\n\
         const returns = () => { return () => beta(); };\n\
         // inline callback inside a plain function declaration\n\
         function withCallback(): void { [1].forEach(() => beta()); }\n\
         // inline `function` expression callback (legacy `function` node kind)\n\
         function withFnExpr(): void { [1].forEach(function () { beta(); }); }\n",
  );

  for sym in ["curried", "returns", "withCallback", "withFnExpr"] {
    let (out, code) = run_in(root, &["callees", sym, ".", "--rebuild"]);
    assert_eq!(code, 0, "callees {} exited non-zero: {}", sym, out);
    assert!(
      out.contains("beta"),
      "expected `beta` in callees of {}, got:\n{}",
      sym,
      out
    );
  }
}

#[test]
fn typescript_callees_bubbles_block_local_const_closure() {
  // A const-bound closure declared *inside* a function body is not extracted
  // as its own declaration, so — like an inline callback — its calls are
  // attributed to the enclosing function. (Intentionally the opposite of the
  // named-nested-function case below.)
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/main.ts"),
    "function beta(): void {}\n\
         function outer(): void { const inner = () => beta(); inner(); }\n",
  );
  let (out, code) = run_in(root, &["callees", "outer", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("beta"),
    "expected `beta` to bubble up to outer from the const closure, got:\n{}",
    out
  );
}

#[test]
fn typescript_callees_still_stops_at_named_nested_scope() {
  // A *named* nested function is its own scope: calls inside it must NOT
  // bubble up to the enclosing declaration.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/main.ts"),
    "function beta(): void {}\n\
         function outer(): void {\n\
           function nested(): void { beta(); }\n\
         }\n",
  );
  let (out, code) = run_in(root, &["callees", "outer", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    !out.contains("beta"),
    "beta should NOT be a callee of outer (it is inside named `nested`), got:\n{}",
    out
  );
}

#[test]
fn typescript_callers_includes_arrow_const() {
  // The flip side: `beta`'s callers must include the arrow-const callers.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("package.json"),
    r#"{"name":"smoke","version":"0.0.0"}"#,
  );
  write(
    &root.join("src/main.ts"),
    "function beta(): void {}\n\
         function alpha(): void { beta(); }\n\
         const gamma = (): void => { beta(); };\n\
         const epsilon = (): void => beta();\n",
  );
  let (out, code) = run_in(root, &["callers", "beta", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  for caller in ["alpha", "gamma", "epsilon"] {
    assert!(
      out.contains(caller),
      "expected `{}` in callers of beta, got:\n{}",
      caller,
      out
    );
  }
}

#[test]
fn callers_with_file_filter_narrows_match() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  // Two functions named `helper` in different files. `use` brings each
  // into scope so pass A resolves the calls precisely (no receiver).
  write(
    &root.join("src/lib.rs"),
    r#"
pub mod a;
pub mod b;
pub mod consumer_a;
pub mod consumer_b;
"#,
  );
  write(&root.join("src/a.rs"), "pub fn helper() {}\n");
  write(&root.join("src/b.rs"), "pub fn helper() {}\n");
  write(
    &root.join("src/consumer_a.rs"),
    "use crate::a::helper;\npub fn run_a() { helper(); }\n",
  );
  write(
    &root.join("src/consumer_b.rs"),
    "use crate::b::helper;\npub fn run_b() { helper(); }\n",
  );

  // With the file filter, only callers of `src/a.rs::helper` should appear.
  let (out, code) = run_in(root, &["callers", "src/a.rs:helper", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("run_a"),
    "expected run_a (caller of a::helper), got:\n{}",
    out
  );
  assert!(
    !out.contains("run_b"),
    "did not expect run_b (caller of b::helper), got:\n{}",
    out
  );
}

#[test]
fn callers_with_flag_form_matches_positional_form() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub mod h;\nuse crate::h::greet;\npub fn run() { greet(); }\n",
  );
  write(&root.join("src/h.rs"), "pub fn greet() {}\n");

  let (positional_out, code1) = run_in(root, &["callers", "src/h.rs:greet", ".", "--rebuild"]);
  assert_eq!(code1, 0);

  // `--file` / `--symbol` form. Note: omit the trailing positional path
  // (defaults to "."); clap can't disambiguate optional-positional vs
  // optional-target when both are present, same shape as `find-related`.
  let (flag_out, code2) = run_in(
    root,
    &[
      "callers",
      "--file",
      "src/h.rs",
      "--symbol",
      "greet",
      "--rebuild",
    ],
  );
  assert_eq!(code2, 0);

  // Strip the header line which differs ("for 'X:Y'" vs "for 'X:Y'") —
  // both spell the target the same way after compose_target, so they
  // should match exactly. We compare the body lines for safety.
  let body_pos: Vec<&str> = positional_out
    .lines()
    .filter(|l| l.starts_with("src/") || l.starts_with("src\\"))
    .collect();
  let body_flag: Vec<&str> = flag_out
    .lines()
    .filter(|l| l.starts_with("src/") || l.starts_with("src\\"))
    .collect();
  assert_eq!(
    body_pos, body_flag,
    "flag form should match positional form"
  );
  assert!(
    body_pos.iter().any(|l| l.contains("run")),
    "expected `run` in callers output, got:\n{}",
    positional_out
  );
}

#[test]
fn callers_file_filter_unknown_path_errors() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub fn foo() {}\n");
  let out = Command::new(bin())
    .args(["callers", "src/nope.rs:foo", "."])
    .current_dir(root)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert_eq!(
    out.status.code(),
    Some(2),
    "expected exit 2 when file filter has no matches"
  );
}

#[test]
fn passing_subdir_as_path_walks_up_to_project_root() {
  // Regression: `ast-bro callers <sym> ./src` used to treat ./src as
  // the project root, producing qns like `main.rs::run` instead of
  // `src/main.rs::run`. The `<file>:<symbol>` filter then silently missed.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub mod h;\nuse crate::h::greet;\npub fn run() { greet(); }\n",
  );
  write(&root.join("src/h.rs"), "pub fn greet() {}\n");

  let (out, code) = run_in(root, &["callers", "src/h.rs:greet", "./src", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("run"),
    "expected `run` (caller of greet) when project root is walked up to, got:\n{}",
    out
  );
}

#[test]
fn rust_callers_on_trait_returns_implementations() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub trait Animal { fn speak(&self); }

pub struct Dog;
impl Animal for Dog { fn speak(&self) { println!("woof"); } }

pub struct Cat;
impl Animal for Cat { fn speak(&self) { println!("meow"); } }
"#,
  );
  let (out, code) = run_in(root, &["callers", "Animal", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("implementation(s)"),
    "expected implementations group, got:\n{}",
    out
  );
  assert!(
    out.contains("Dog") && out.contains("Cat"),
    "expected both impls listed, got:\n{}",
    out
  );
}

#[test]
fn rust_callers_on_struct_returns_constructions() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub struct Greeter;
impl Greeter {
    pub fn hello(&self) {}
}

pub fn run() {
    Greeter.hello();
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "Greeter", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("construction(s)"),
    "expected constructions group, got:\n{}",
    out
  );
  assert!(
    out.contains("run"),
    "expected `run` (caller of Greeter.hello) in constructions, got:\n{}",
    out
  );
}

#[test]
fn callees_on_subtype_walks_to_ancestor_and_lists_its_methods() {
  // `callees <Type>` is the inverse of `callers <Type>` on the type
  // relationship graph: callers = downstream uses; callees = upstream
  // bases + the methods declared on those bases.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub trait Animal {
    fn speak(&self);
    fn breathe(&self);
}

pub struct Dog;
impl Animal for Dog {
    fn speak(&self) {}
    fn breathe(&self) {}
}
"#,
  );
  let (out, code) = run_in(root, &["callees", "Dog", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("ancestor(s) of struct Dog"),
    "expected ancestor header, got:\n{}",
    out
  );
  assert!(
    out.contains("trait Animal"),
    "expected `Animal` ancestor listed, got:\n{}",
    out
  );
  assert!(
    out.contains("speak") && out.contains("breathe"),
    "expected ancestor's method signatures listed, got:\n{}",
    out
  );
}

#[test]
fn callees_on_root_type_reports_no_ancestors() {
  // A type with no `bases` (e.g. a top-level trait or a unit struct
  // without `impl X for` blocks) returns gracefully without errors.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub trait Animal { fn speak(&self); }\n",
  );
  let (out, code) = run_in(root, &["callees", "Animal", ".", "--rebuild"]);
  assert_eq!(
    code, 0,
    "callees on root type should not error, got exit {}",
    code
  );
  assert!(
    out.contains("no ancestors"),
    "expected `no ancestors` notice, got:\n{}",
    out
  );
}

#[test]
fn callees_on_type_walks_multiple_levels_with_depth() {
  // `--depth 2` should chase grandparents in a Java-style hierarchy
  // (Rust traits don't typically nest, but Scala / Java / Kotlin do).
  // Use Java for this test since multi-level hierarchies are idiomatic
  // there and tree-sitter-java is in our adapter set.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
        &root.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><groupId>x</groupId><artifactId>x</artifactId><version>0.0.0</version></project>\n",
    );
  write(
    &root.join("src/Animal.java"),
    "package smoke;\npublic interface Animal { void speak(); }\n",
  );
  write(
    &root.join("src/Mammal.java"),
    "package smoke;\npublic interface Mammal extends Animal { void nurse(); }\n",
  );
  write(
        &root.join("src/Dog.java"),
        "package smoke;\npublic class Dog implements Mammal { public void speak() {} public void nurse() {} }\n",
    );
  let (out, code) = run_in(root, &["callees", "Dog", ".", "--depth", "2", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("Mammal"),
    "expected direct ancestor `Mammal`, got:\n{}",
    out
  );
  assert!(
    out.contains("Animal"),
    "expected grandparent `Animal` at depth=2, got:\n{}",
    out
  );
  assert!(
    out.contains("depth=2"),
    "expected `depth=2` annotation, got:\n{}",
    out
  );
}

#[test]
fn java_callers_finds_intra_file_caller() {
  // Single-file Java: pingTwice() calls greet(). Pass A in resolve.rs
  // (same-file lookup) should promote the bare `greet` name to a
  // Resolved qn pointing back to `Greeter::greet`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
        &root.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><groupId>x</groupId><artifactId>x</artifactId><version>0.0.0</version></project>\n",
    );
  write(
    &root.join("src/Greeter.java"),
    r#"
package smoke;
public class Greeter {
    public void greet() { System.out.println("hi"); }
    public void pingTwice() { greet(); greet(); }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers output, got:\n{}",
    out
  );
}

#[test]
fn java_callees_lists_construct_and_invocation() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
        &root.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><groupId>x</groupId><artifactId>x</artifactId><version>0.0.0</version></project>\n",
    );
  write(
    &root.join("src/Demo.java"),
    r#"
package smoke;
public class Demo {
    public static String make() { return new String("x"); }
    public static int len() { return make().length(); }
}
"#,
  );
  let (out, code) = run_in(root, &["callees", "len", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("make") || out.contains("length"),
    "expected `make` or `length` in callees, got:\n{}",
    out
  );
}

#[test]
fn csharp_callers_finds_intra_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
        &root.join("Smoke.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>\n",
    );
  write(
    &root.join("src/Greeter.cs"),
    r#"
namespace Smoke;
public class Greeter {
    public void Greet() { System.Console.WriteLine("hi"); }
    public void PingTwice() { Greet(); Greet(); }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "Greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("PingTwice"),
    "expected `PingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn csharp_dotted_namespace_matches_segment_by_segment() {
  // `namespace Shop.Billing` is two scopes, the way the query is split:
  // `Billing.Pricing.Tax` must find the method like `Pricing.Tax` does.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/Pricing.cs"),
    r#"
namespace Shop.Billing
{
    public class Pricing
    {
        public int Sum(int x) { return Tax(x); }
        public int Tax(int x) { return x; }
    }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "Billing.Pricing.Tax", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("Sum"),
    "expected `Sum` in callers, got:\n{}",
    out
  );
}

#[test]
fn php_function_named_like_a_class_keeps_its_callers() {
  // The function `Foo` and the class `Foo` share a qn; both are queried.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
        &root.join("php/foo.php"),
        "<?php\nfunction Foo() { return 1; }\nclass Foo { public function bar() {} }\nfunction g() { Foo(); }\nfunction h() { $x = new Foo(); }\n",
    );
  let (out, code) = run_in(root, &["callers", "php/foo.php:Foo", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("php/foo.php::g  (Exact)"), "{}", out);
}

#[test]
fn csharp_dotted_query_prefers_the_type_it_names_in_full() {
  // `Billing.Pricing` names `namespace Billing`'s class; the classes in
  // `Shop.Billing` and `Other.Billing` only end with those parts.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/Pricing.cs"),
    r#"
namespace Shop.Billing { public class Pricing { } }
namespace Other.Billing { public class Pricing { } }
namespace Billing
{
    public class Pricing { }
    public class Use { public object A() { return new Pricing(); } }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "Billing.Pricing", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert_eq!(
    out.matches("construction(s) of").count(),
    1,
    "one type expected:\n{}",
    out
  );
  // The class in a dotted namespace is found by its full name.
  let (out, _) = run_in(root, &["callers", "Shop.Billing.Pricing", "."]);
  assert_eq!(out.matches("construction(s) of").count(), 1, "{}", out);
}

/// An Elixir project: `Shop.Pricing` is reached through an alias, `Shop.Util`
/// through an import, and `Shop.Other` defines homonyms of Kernel and local
/// names that no call may bind to.
fn elixir_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/shop/pricing.ex"),
    r#"
defmodule Shop.Pricing do
  defstruct [:total]

  def sum(lines), do: Enum.reduce(lines, 0, &add/2)
  defp add(x, acc), do: x + acc
end
"#,
  );
  write(
    &root.join("lib/shop/util.ex"),
    "defmodule Shop.Util do\n  def fmt(x), do: x\nend\n",
  );
  write(
    &root.join("lib/shop/other.ex"),
    "defmodule Shop.Other do\n  def elem(_, _), do: :no\n  def total(_), do: :no\nend\n",
  );
  write(
    &root.join("lib/shop/cart.ex"),
    r#"
defmodule Shop.Cart do
  alias Shop.Pricing
  import Shop.Util

  def total(cart) do
    sum = Pricing.sum(cart.lines)
    fmt(elem({sum}, 0))
  end

  def checkout(cart), do: %Pricing{total: total(cart)}
end
"#,
  );
  write(
    &root.join("test/cart_test.exs"),
    r#"
defmodule Shop.CartTest do
  use ExUnit.Case

  describe "Shop.Cart.total/1" do
    test "sums the lines" do
      assert Shop.Cart.total(cart()) == 3
    end
  end

  defp cart, do: %{lines: [1, 2]}
end
"#,
  );
  tmp
}

#[test]
fn elixir_callers_finds_intra_file_caller() {
  let tmp = elixir_project();
  let (out, code) = run_in(tmp.path(), &["callers", "Cart.total", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("Shop.Cart::checkout"),
    "expected `checkout`, got:\n{}",
    out
  );
}

#[test]
fn elixir_callers_survives_a_long_operator_chain() {
  let tmp = tempfile::tempdir().unwrap();
  let chain = vec!["\"a\""; 20_000].join(" <> ");
  write(
    &tmp.path().join("lib/chain.ex"),
    &format!("defmodule Chain do\n  def s, do: {chain} <> t()\n  def t, do: 1\nend\n"),
  );
  let (out, code) = run_in(tmp.path(), &["callers", "t", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(out.contains("Chain::s"), "expected `s`, got:\n{}", out);
}

#[test]
fn elixir_callees_lists_construct_and_remote_call() {
  // The alias is expanded, the import followed, and a stdlib or Kernel
  // call is external — never the project's homonym in `Shop.Other`.
  let tmp = elixir_project();
  let (out, code) = run_in(tmp.path(), &["callees", "Cart.total", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("Shop.Pricing::sum"),
    "alias not followed:\n{}",
    out
  );
  assert!(
    out.contains("Shop.Util::fmt"),
    "import not followed:\n{}",
    out
  );
  assert!(
    out.contains("[external] elem"),
    "Kernel call not external:\n{}",
    out
  );
  assert!(
    !out.contains("Shop.Other::"),
    "bound to a homonym:\n{}",
    out
  );
  // `cart.lines` reads a field; it is not a call.
  assert!(
    !out.contains("lines"),
    "field access taken for a call:\n{}",
    out
  );

  let (out, _) = run_in(tmp.path(), &["callees", "Pricing.sum", "."]);
  assert!(out.contains("[external] Enum.reduce"), "{}", out);
  assert!(
    out.contains("Shop.Pricing::add"),
    "capture not a call:\n{}",
    out
  );

  let (out, _) = run_in(tmp.path(), &["callers", "Shop.Pricing", "."]);
  assert!(
    out.contains("checkout"),
    "struct literal not a construction:\n{}",
    out
  );
}

#[test]
fn elixir_callees_follow_pipes_delegates_and_relative_names() {
  let tmp = tempfile::tempdir().unwrap();
  write(
    &tmp.path().join("lib/calc.ex"),
    r#"
defmodule Shop.Calc do
  require Shop.Macros
  defdelegate half(x), to: Shop.Calc.Sub
  def piped(x), do: x |> double
  def nested(x) do
    alias Shop.Calc.Sub
    Sub.f(x)
  end
  def relative(x), do: __MODULE__.Sub.f(x)
  def quoted(x), do: quote(do: unquote(double(x)) + 1)
  def required, do: bar()
  defp double(x), do: x * 2
end

defmodule Shop.Calc.Sub do
  def f(x), do: x
  def half(x), do: x
end

defmodule Shop.Macros do
  defmacro bar, do: 1
end
"#,
  );
  let callees = |sym: &str| {
    let (out, code) = run_in(tmp.path(), &["callees", sym, "."]);
    assert_eq!(code, 0, "callees {sym} exited non-zero: {out}");
    out
  };
  let out = callees("Calc.half");
  assert!(
    out.contains("Shop.Calc.Sub::half"),
    "delegate not followed:\n{out}"
  );
  let out = callees("Calc.piped");
  assert!(
    out.contains("Shop.Calc::double"),
    "pipe target not a call:\n{out}"
  );
  let out = callees("Calc.nested");
  assert!(
    out.contains("Shop.Calc.Sub::f"),
    "body alias not expanded:\n{out}"
  );
  let out = callees("Calc.relative");
  assert!(
    out.contains("Shop.Calc.Sub::f"),
    "`__MODULE__.Sub` not expanded:\n{out}"
  );
  let out = callees("Calc.quoted");
  assert!(
    out.contains("Shop.Calc::double"),
    "`unquote` not walked:\n{out}"
  );
  // `require` brings no functions into scope.
  let out = callees("Calc.required");
  assert!(
    out.contains("[external] bar"),
    "bound through `require`:\n{out}"
  );
}

#[test]
fn elixir_calls_stay_in_elixir() {
  // `Shop::Util.fmt` in Ruby has the module path `Shop.Util` imports.
  let tmp = tempfile::tempdir().unwrap();
  write(
    &tmp.path().join("lib/cart.ex"),
    "defmodule Shop.Cart do\n  import Shop.Util\n  def total(c), do: fmt(c)\nend\n",
  );
  write(
    &tmp.path().join("app/util.rb"),
    "module Shop\n  module Util\n    def self.fmt(x); x; end\n  end\nend\n",
  );
  let (out, code) = run_in(tmp.path(), &["callees", "Cart.total", ".", "--rebuild"]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(out.contains("[external] fmt"), "bound into Ruby:\n{}", out);
}

#[test]
fn elixir_trace_follows_an_alias_and_a_capture() {
  let tmp = elixir_project();
  let (out, code) = run_in(
    tmp.path(),
    &["trace", "Cart.total", "Pricing.add", ".", "--rebuild"],
  );
  assert_eq!(code, 0, "trace exited non-zero: {}", out);
  assert!(
    out.contains("Shop.Pricing::sum"),
    "no path through `sum`:\n{}",
    out
  );
  assert!(
    out.contains("Shop.Pricing::add"),
    "capture not followed:\n{}",
    out
  );
}

#[test]
fn elixir_test_callers_name_the_test() {
  // A test inside `describe "Shop.Cart.total/1"` sits in `Shop.CartTest`:
  // the dotted label is not split into modules.
  let tmp = elixir_project();
  let (out, code) = run_in(
    tmp.path(),
    &["callers", "Cart.total", ".", "--tests", "--rebuild"],
  );
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("test Shop.Cart.total/1 sums the lines"),
    "expected the test as a caller, got:\n{}",
    out
  );
  // And its bare call to a helper of the test module binds there.
  let (out, _) = run_in(tmp.path(), &["callers", "CartTest.cart", ".", "--tests"]);
  assert!(
    out.contains("sums the lines"),
    "helper call not bound:\n{}",
    out
  );
}

#[test]
fn elixir_test_labels_are_not_names() {
  // A label is free text: a `.` or `::` in it neither names a function nor
  // starts a module, and only a `describe` level is left out of a module.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("test/t_test.exs"),
    r#"defmodule T do
  test "reads map.field" do
    :ok
  end
  test "Foo::bar" do
    :ok
  end
  describe "A::B" do
    test "works" do
      helper()
    end
  end
  def go, do: bar()
  defp helper, do: 1
end
"#,
  );
  write(
    &root.join("lib/concat.ex"),
    "defmodule Module.concat([Foo, Bar]) do\n  def run, do: helper()\nend\n",
  );
  write(&root.join("script.exs"), "def helper, do: 1\n");
  let (out, code) = run_in(root, &["callees", "field", ".", "--rebuild"]);
  assert_eq!(code, 2, "a label's last word answered a lookup:\n{}", out);
  let (out, _) = run_in(root, &["callees", "T.go", "."]);
  assert!(
    !out.contains("(Exact)"),
    "`bar()` bound to a label:\n{}",
    out
  );
  let (out, _) = run_in(root, &["callers", "T.helper", ".", "--tests"]);
  assert!(
    out.contains("works"),
    "test in `describe \"A::B\"`:\n{}",
    out
  );
  let (out, _) = run_in(root, &["callees", "lib/concat.ex:run", "."]);
  assert!(!out.contains("script.exs"), "bound to a script:\n{}", out);
}

#[test]
fn elixir_a_test_label_with_a_colon_is_a_name() {
  // A target's single `:` separates a file from a symbol, but a label holds
  // one too (`test "returns :ok"`), issue #106.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/shop.ex"),
    "defmodule Shop do\n  def run, do: :ok\nend\n",
  );
  write(
    &root.join("test/shop_test.exs"),
    "defmodule ShopTest do\n  test \"returns :ok\" do\n    assert Shop.run() == :ok\n  end\nend\n",
  );
  run_in(root, &["callers", "Shop.run", ".", "--rebuild"]);
  for target in [
    "test/shop_test.exs::ShopTest::test returns :ok",
    "ShopTest.test returns :ok",
    "test returns :ok",
    "test/shop_test.exs:ShopTest.test returns :ok",
  ] {
    let (out, code) = run_in(root, &["callees", target, "."]);
    assert_eq!(code, 0, "{}: {}", target, out);
    assert!(
      out.contains("lib/shop.ex::Shop::run"),
      "{}: {}",
      target,
      out
    );
  }
  // A file filter that matches nothing still answers nothing.
  let (out, code) = run_in(root, &["callees", "lib/other.ex:run", "."]);
  assert_eq!(code, 2, "{}", out);
}

#[test]
fn elixir_a_module_in_a_describe_is_named_by_its_module() {
  // A `describe` adds no module level, issue #107.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
        &root.join("test/d_test.exs"),
        "defmodule DTest do\n  describe \"group\" do\n    defmodule Helper do\n      def go, do: :ok\n    end\n\n    test \"uses it\" do\n      Helper.go()\n    end\n  end\nend\n",
    );
  let (out, code) = run_in(root, &["callers", "DTest.Helper.go", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("test group uses it"), "{}", out);
}

#[test]
fn elixir_partial_update_resolves_new_calls_the_same_way() {
  let tmp = elixir_project();
  let root = tmp.path();
  run_in(root, &["callers", "Pricing.sum", ".", "--rebuild"]);
  std::thread::sleep(std::time::Duration::from_millis(1100));
  write(
        &root.join("lib/shop/report.ex"),
        "defmodule Shop.Report do\n  alias Shop.Pricing\n  def run(c), do: elem({Pricing.sum(c)}, 0)\nend\n",
    );
  let (out, code) = run_in(root, &["callees", "Report.run", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("Shop.Pricing::sum"), "{}", out);
  assert!(out.contains("[external] elem"), "{}", out);
  assert!(!out.contains("Shop.Other::"), "{}", out);
}

#[test]
fn elixir_partial_update_links_a_new_module_to_its_callers() {
  // `Shop.Later.go()` is external until `later.ex` defines it; adding the
  // file must link the unchanged caller, as a cold build would.
  let tmp = elixir_project();
  let root = tmp.path();
  write(
    &root.join("lib/shop/early.ex"),
    "defmodule Shop.Early do\n  def run, do: Shop.Later.go()\nend\n",
  );
  let (out, _) = run_in(root, &["callees", "Early.run", ".", "--rebuild"]);
  assert!(out.contains("[external] Shop.Later.go"), "{}", out);
  std::thread::sleep(std::time::Duration::from_millis(1100));
  write(
    &root.join("lib/shop/later.ex"),
    "defmodule Shop.Later do\n  def go, do: :ok\nend\n",
  );
  let (out, code) = run_in(root, &["callers", "Later.go", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("Shop.Early::run"),
    "caller not linked:\n{}",
    out
  );
}

#[test]
fn elixir_dotted_protocol_lists_its_implementations() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("lib/printable.ex"),
    r#"
defprotocol Billing.Printable do
  def print(value)
end

defimpl Billing.Printable, for: Integer do
  def print(n), do: n
end

defmodule Billing.Text do
  alias Billing.Printable

  defimpl Printable do
    def print(t), do: t
  end
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "Billing.Printable", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  // `defimpl Printable` implements `Billing.Printable` through the alias.
  assert!(
    out.contains("2 implementation"),
    "expected the Integer and Text impls in callers, got:\n{}",
    out
  );
  // And the impl finds the protocol as its ancestor.
  let (out, code) = run_in(root, &["callees", "Billing.Printable.Integer", "."]);
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  assert!(
    out.contains("protocol Billing.Printable"),
    "ancestor not found:\n{}",
    out
  );
}

/// Modules whose last parts collide: `Shop.Pricing` and `Other.Pricing`,
/// `Shop.Repo` and the dependency `Ecto.Repo`, and `Shop.Money` with its
/// `Inspect` implementation `Inspect.Shop.Money`.
fn elixir_types_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/money.ex"),
    r#"
defmodule Shop.Money do
  defstruct [:amount]
  def new(a), do: %Shop.Money{amount: a}
end

defimpl Inspect, for: Shop.Money do
  def inspect(m, _opts), do: m.amount
end
"#,
  );
  write(
    &root.join("lib/store.ex"),
    "defmodule Shop.Store do\n  @callback get(term) :: term\nend\n",
  );
  write(
        &root.join("lib/mem_store.ex"),
        "defmodule Shop.MemStore do\n  alias Shop.Store\n  @behaviour Store\n  def get(k), do: k\nend\n",
    );
  write(
    &root.join("lib/repo.ex"),
    "defmodule Shop.Repo do\n  @behaviour Ecto.Repo\n  def all(q), do: [q]\nend\n",
  );
  write(
    &root.join("lib/pricing.ex"),
    r#"
defmodule Shop.Pricing do
  defstruct [:total]
  def sum(xs), do: Enum.sum(xs)
end

defmodule Other.Pricing do
  defstruct [:total]
  def build, do: %Other.Pricing{total: 0}
end
"#,
  );
  write(
    &root.join("lib/cart.ex"),
    r#"
defmodule Shop.Cart do
  alias Shop.Pricing

  def build(xs) do
    total = Pricing.sum(xs)
    %Pricing{total: total}
  end
end
"#,
  );
  tmp
}

#[test]
fn elixir_type_query_names_one_module() {
  // `Inspect.Shop.Money` ends with `Shop.Money` but is another module.
  let tmp = elixir_types_project();
  let root = tmp.path();
  let (out, code) = run_in(root, &["callers", "Shop.Money", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(!out.contains("Inspect"), "the impl matched too:\n{}", out);
  assert_eq!(out.matches("Shop.Money::new").count(), 1, "{}", out);
  let (out, code) = run_in(root, &["context", "lib/money.ex:Shop.Money", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(!out.contains("Inspect"), "the impl matched too:\n{}", out);
}

#[test]
fn elixir_behaviour_implementors_agree_across_commands() {
  // `@behaviour Store` names `Shop.Store` through the alias.
  let tmp = elixir_types_project();
  let root = tmp.path();
  for cmd in ["callers", "impact", "context"] {
    let (out, code) = run_in(root, &[cmd, "Shop.Store", ".", "--rebuild"]);
    assert_eq!(code, 0, "{}: {}", cmd, out);
    assert!(
      out.contains("Shop.MemStore"),
      "{} lists no implementor:\n{}",
      cmd,
      out
    );
  }
}

#[test]
fn elixir_types_are_keyed_by_full_module_name() {
  let tmp = elixir_types_project();
  let root = tmp.path();
  // `Shop.Repo` implements `Ecto.Repo`, a dependency, not itself.
  let (out, code) = run_in(root, &["callers", "Shop.Repo", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    !out.contains("implementation"),
    "implements itself:\n{}",
    out
  );
  let (out, code) = run_in(root, &["callees", "Shop.Repo", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("[external] Ecto.Repo"),
    "base not listed:\n{}",
    out
  );
  // `%Pricing{}` builds `Shop.Pricing`, and `Pricing.sum` is called on it;
  // `%Other.Pricing{}` builds another module.
  let (out, code) = run_in(root, &["callers", "Shop.Pricing", "."]);
  assert_eq!(code, 0, "{}", out);
  // The file column uses the platform separator.
  let out = out.replace('\\', "/");
  assert!(
    out.contains("lib/cart.ex:7"),
    "struct literal missing:\n{}",
    out
  );
  assert!(
    out.contains("lib/cart.ex:6"),
    "`Pricing.sum()` missing:\n{}",
    out
  );
  assert!(
    !out.contains("Other.Pricing"),
    "another module's struct:\n{}",
    out
  );
  let (out, code) = run_in(root, &["callees", "Shop.Cart.build", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("lib/pricing.ex::Shop.Pricing  (Exact)"),
    "{}",
    out
  );
}

#[test]
fn elixir_nested_modules_are_keyed_by_full_name() {
  // A nested `defmodule Pricing` is `Shop.Pricing`, as a struct literal and
  // a behaviour name it from outside.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/shop.ex"),
    r#"defmodule Shop do
  defmodule Pricing do
    defstruct [:total]

    defimpl Inspect do
      def inspect(p, _), do: p.total
    end
  end

  defmodule Store do
    @callback get(term) :: term
  end

  defmodule MemStore do
    @behaviour Shop.Store
    def get(k), do: k
  end
end
"#,
  );
  write(
        &root.join("lib/cart.ex"),
        "defmodule Shop.Cart do\n  def build(), do: %Shop.Pricing{total: 0}\n  def show(p), do: Inspect.Shop.Pricing.inspect(p, [])\nend\n",
    );
  let (out, code) = run_in(root, &["callers", "Shop.Pricing", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  // The file column uses the platform separator.
  let out = out.replace('\\', "/");
  assert!(
    out.contains("lib/cart.ex:2"),
    "struct literal missing:\n{}",
    out
  );
  let (out, _) = run_in(root, &["callees", "Shop.Cart.build", "."]);
  assert!(
    out.contains("lib/shop.ex::Shop::Pricing  (Exact)"),
    "{}",
    out
  );
  for cmd in ["callers", "impact", "context"] {
    let (out, _) = run_in(root, &[cmd, "Shop.Store", "."]);
    assert!(
      out.contains("MemStore"),
      "{} lists no implementor:\n{}",
      cmd,
      out
    );
  }
  let (out, _) = run_in(root, &["callees", "Shop.MemStore", "."]);
  assert!(out.contains("module Store"), "ancestor not found:\n{}", out);
  // A `defimpl` in the module is named in full, `Inspect.Shop.Pricing`.
  let (out, _) = run_in(root, &["callers", "Inspect.Shop.Pricing", "."]);
  let out = out.replace('\\', "/");
  assert!(
    out.contains("lib/cart.ex:3"),
    "call on the impl missing:\n{}",
    out
  );
  // An incremental update keys the module the same way.
  let shop = std::fs::read_to_string(root.join("lib/shop.ex")).unwrap();
  write(
    &root.join("lib/shop.ex"),
    &shop.replace(
      "def get(k), do: k",
      "def get(k), do: k\n    def put(k), do: k",
    ),
  );
  // The update ran: the new function is in the graph.
  let (out, code) = run_in(root, &["callees", "Shop.MemStore.put", "."]);
  assert_eq!(code, 0, "update not applied:\n{}", out);
  let (out, _) = run_in(root, &["callees", "Shop.Cart.build", "."]);
  assert!(
    out.contains("lib/shop.ex::Shop::Pricing  (Exact)"),
    "{}",
    out
  );
}

#[test]
fn elixir_incremental_update_keeps_full_type_keys() {
  let tmp = elixir_types_project();
  let root = tmp.path();
  let (out, _) = run_in(root, &["callers", "Shop.Store", ".", "--rebuild"]);
  assert!(out.contains("Shop.MemStore"), "{}", out);
  write(
        &root.join("lib/mem_store.ex"),
        "defmodule Shop.MemStore do\n  alias Shop.Store\n  @behaviour Store\n  def get(k), do: k\n  def put(k), do: k\nend\n",
    );
  // The update ran: the new function is in the graph.
  let (out, code) = run_in(root, &["callees", "Shop.MemStore.put", "."]);
  assert_eq!(code, 0, "update not applied:\n{}", out);
  let (out, code) = run_in(root, &["callers", "Shop.Store", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("Shop.MemStore"),
    "implementor lost after the update:\n{}",
    out
  );
  // A struct literal's target is a type, which the update re-resolves.
  let (out, _) = run_in(root, &["callees", "Shop.Cart.build", "."]);
  assert!(
    out.contains("lib/pricing.ex::Shop.Pricing  (Exact)"),
    "{}",
    out
  );
}

/// Imports scoped by module, function and block, with `only:` and `except:`.
fn elixir_imports_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/util.ex"),
    r#"defmodule Shop.Util do
  def fmt(x), do: x
  def fmt(x, y), do: {x, y}
  def pad(x), do: x
  def wrap(x, opts), do: {x, opts}
end

defmodule Shop do
  def foo(), do: :ok
end
"#,
  );
  write(
    &root.join("lib/a.ex"),
    r#"defmodule Shop.A do
  import Shop.Util, only: [fmt: 1, wrap: 2]
  def one(x), do: fmt(x)
  def two(x), do: fmt(x, x)
  def three(x), do: pad(x)
  def piped(x), do: x |> fmt(x)
  def captured(), do: &fmt/2
  def block(x) do
    wrap x do
      :ok
    end
  end
end

defmodule Shop.B do
  def four(x), do: fmt(x)
end

defmodule Shop.C do
  import Shop.Util, except: [pad: 1]
  alias Shop
  def five(x), do: pad(x)
  def six(x), do: fmt(x)
  def seven(), do: foo()
end
"#,
  );
  write(
    &root.join("lib/d.ex"),
    r#"defmodule Shop.D do
  def eight(x) do
    import Shop.Util
    pad(x)
  end

  def nine(x), do: pad(x)

  def ten(x) do
    if x do
      alias Shop.Util, as: U
      U.pad(x)
    end
    U.pad(x)
  end

  def eleven(x) do
    require Shop.Util, as: R
    R.pad(x)
  end
end
"#,
  );
  tmp
}

#[test]
fn elixir_imports_are_lexical_and_honour_selectors() {
  let tmp = elixir_imports_project();
  let root = tmp.path();
  run_in(root, &["callers", "fmt", ".", "--rebuild"]);
  let callees = |sym: &str| {
    let (out, code) = run_in(root, &["callees", sym, "."]);
    assert_eq!(code, 0, "callees {sym} exited non-zero: {out}");
    // The file column uses the platform separator.
    out.replace('\\', "/")
  };
  let exact = |sym: &str, target: &str| {
    let out = callees(sym);
    assert!(
      out.contains(&format!("{target}  (Exact)")),
      "{sym}: {target} not Exact:\n{out}"
    );
  };
  let external = |sym: &str, name: &str| {
    let out = callees(sym);
    assert!(
      out.contains(&format!("[external] {name}")),
      "{sym}: {name} not external:\n{out}"
    );
  };
  exact("Shop.A.one", "Shop.Util::fmt");
  // `only: [fmt: 1]` imports neither `fmt/2` nor `pad/1`.
  external("Shop.A.two", "fmt");
  external("Shop.A.three", "pad");
  // A pipe and a `do` block each pass one more argument.
  external("Shop.A.piped", "fmt");
  external("Shop.A.captured", "fmt");
  exact("Shop.A.block", "Shop.Util::wrap");
  // A sibling module in the same file imports nothing.
  external("Shop.B.four", "fmt");
  external("Shop.C.five", "pad");
  exact("Shop.C.six", "Shop.Util::fmt");
  // `alias Shop` names `Shop`; it imports nothing.
  external("Shop.C.seven", "foo");
  // An `import` in a function ends with it.
  exact("Shop.D.eight", "Shop.Util::pad");
  external("Shop.D.nine", "pad");
  // An `alias` in an `if` ends with the block.
  let out = callees("Shop.D.ten");
  assert!(
    out.contains("lib/d.ex:12    lib/util.ex::Shop.Util::pad  (Exact)"),
    "{out}"
  );
  assert!(
    !out.contains("lib/d.ex:14    lib/util.ex"),
    "alias leaked out of the `if`:\n{out}"
  );
  // `require … as:` aliases the module.
  exact("Shop.D.eleven", "Shop.Util::pad");
}

#[test]
fn elixir_callees_cover_defaults_bound_quotes_and_split_modules() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/a.ex"),
    r#"defmodule Shop.A do
  def compute(), do: 1
  def f(x \\ compute()), do: x
  def q() do
    quote bind_quoted: [v: compute()] do
      v
    end
  end
end
"#,
  );
  // `Shop.M` is defined in two files; each calls its own `b`.
  write(
    &root.join("lib/m1.ex"),
    "defmodule Shop.M do\n  def a(), do: b()\n  def b(), do: 1\nend\n",
  );
  write(
    &root.join("lib/m2.ex"),
    "defmodule Shop.M do\n  def b(), do: 2\nend\n",
  );
  for sym in ["Shop.A.f", "Shop.A.q"] {
    let (out, code) = run_in(root, &["callees", sym, ".", "--rebuild"]);
    assert_eq!(code, 0, "{}", out);
    assert!(out.contains("Shop.A::compute  (Exact)"), "{sym}:\n{out}");
  }
  let (out, _) = run_in(root, &["callees", "lib/m1.ex:Shop.M.a", "."]);
  assert!(out.contains("lib/m1.ex::Shop.M::b  (Exact)"), "{}", out);
}

#[test]
fn elixir_struct_patterns_are_not_constructions() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/pricing.ex"),
    r#"defmodule Shop.Pricing do
  defstruct [:total]
  def build(), do: %Shop.Pricing{total: 0}
  def total(%Shop.Pricing{total: t} = p), do: {t, p}
  def match(p) do
    %Shop.Pricing{total: t} = p
    case p do
      %Shop.Pricing{} -> t
      x when is_cheap(x) -> x
    end
  end
  defguard is_cheap(x) when x < 10
  def anon(), do: fn %Shop.Pricing{} = p -> p end
  def from(x) do
    with %Shop.Pricing{} = p <- fetch(x), do: p
  end
  def fetch(x), do: x
  def check(x) do
    cond do
      valid?(x) -> :ok
      true -> :no
    end
  end
  def valid?(_), do: true
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "Shop.Pricing", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("# 1 caller"),
    "a pattern counted as a construction:\n{}",
    out
  );
  // The file column uses the platform separator.
  let out = out.replace('\\', "/");
  assert!(out.contains("lib/pricing.ex:3 "), "{}", out);
  // A `with` clause calls its right side, and a `cond` clause its condition.
  let (out, _) = run_in(root, &["callees", "Shop.Pricing.from", "."]);
  assert!(out.contains("Shop.Pricing::fetch  (Exact)"), "{}", out);
  let (out, _) = run_in(root, &["callees", "Shop.Pricing.check", "."]);
  assert!(out.contains("Shop.Pricing::valid?  (Exact)"), "{}", out);
  // A clause's guard is not a pattern.
  let (out, _) = run_in(root, &["callees", "Shop.Pricing.match", "."]);
  assert!(out.contains("Shop.Pricing::is_cheap  (Exact)"), "{}", out);
}

#[test]
fn elixir_bare_calls_compare_arity() {
  // A local `elem/3` or `length/2` does not take Kernel's `elem/2` or
  // `length/1`; a default argument accepts one argument fewer.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/util.ex"),
    "defmodule Shop.Util do\n  def length(a, b), do: {a, b}\nend\n",
  );
  write(
    &root.join("lib/t.ex"),
    r#"defmodule Shop.T do
  import Shop.Util
  def elem(a, b, c), do: {a, b, c}
  def opt(a, b \\ 1), do: {a, b}
  def guarded(a, b \\ 1) when is_integer(a), do: {a, b}
  def pair(a), do: a
  def pair(a, b), do: {a, b}
  def kernel(t), do: {elem(t, 0), length(t)}
  def own(t), do: {elem(t, 1, 2), length(t, 1)}
  def defaults(t), do: {opt(t), opt(t, 2), guarded(t), pair(t)}
end
"#,
  );
  let callees = |sym: &str| run_in(root, &["callees", sym, ".", "--rebuild"]).0;
  let out = callees("Shop.T.kernel");
  assert!(out.contains("[external] elem"), "{}", out);
  assert!(out.contains("[external] length"), "{}", out);
  assert!(!out.contains("(Exact)"), "{}", out);
  let out = callees("Shop.T.own");
  assert!(out.contains("Shop.T::elem  (Exact)"), "{}", out);
  assert!(out.contains("Shop.Util::length  (Exact)"), "{}", out);
  let out = callees("Shop.T.defaults");
  assert_eq!(out.matches("Shop.T::opt  (Exact)").count(), 2, "{}", out);
  assert!(out.contains("Shop.T::guarded  (Exact)"), "{}", out);
  // `pair/1` and `pair/2` share a qn; each definition counts.
  assert!(out.contains("Shop.T::pair  (Exact)"), "{}", out);
}

#[test]
fn elixir_incremental_update_resolves_against_the_new_definitions() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/util.ex"),
    "defmodule Shop.Util do\n  def pad(x), do: x\nend\n",
  );
  write(
    &root.join("lib/dup.ex"),
    "defmodule Shop.Dup do\n  def f(), do: 1\nend\n",
  );
  write(
    &root.join("lib/dup2.ex"),
    "defmodule Shop.Dup do\n  def f(), do: 2\nend\n",
  );
  write(
        &root.join("lib/e.ex"),
        "defmodule Shop.E do\n  import Shop.Util\n  import Shop.Dup\n  def go(x), do: extra(x)\n  def dup(), do: f()\n  def mk(), do: %Shop.Later{}\nend\n",
    );
  let (out, _) = run_in(root, &["callees", "Shop.E.go", ".", "--rebuild"]);
  assert!(out.contains("[external] extra"), "{}", out);
  let (out, _) = run_in(root, &["callees", "Shop.E.dup", "."]);
  assert!(out.contains("Ambiguous"), "{}", out);
  // A function added to an imported module, and a module left in one file.
  write(
    &root.join("lib/util.ex"),
    "defmodule Shop.Util do\n  def pad(x), do: x\n  def extra(x), do: x\nend\n",
  );
  std::fs::remove_file(root.join("lib/dup2.ex")).unwrap();
  write(
    &root.join("lib/later.ex"),
    "defmodule Shop.Later do\n  defstruct [:a]\nend\n",
  );
  let (out, code) = run_in(root, &["callees", "Shop.E.go", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("Shop.Util::extra  (Exact)"),
    "added function not found:\n{}",
    out
  );
  let (out, _) = run_in(root, &["callees", "Shop.E.dup", "."]);
  assert!(
    out.contains("lib/dup.ex::Shop.Dup::f  (Exact)"),
    "deleted candidate kept:\n{}",
    out
  );
  // A struct literal of a module added since resolves to it.
  let (out, _) = run_in(root, &["callees", "Shop.E.mk", "."]);
  assert!(out.contains("lib/later.ex::Shop.Later  (Exact)"), "{}", out);
}

#[test]
fn elixir_callees_cover_less_common_forms() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/forms.ex"),
    r#"defmodule Shop.Target do
  def send(v), do: v
end

defmodule Shop.Forms do
  def greet(name, # who
            opts \\ []), do: {name, opts}
  def run, do: greet("a")

  def default_value, do: 1
  defdelegate send(v \\ default_value()), to: Shop.Target

  def permitted(_), do: true
  def fetch, do: {:ok, 1}
  def guarded do
    with {:ok, v} when permitted(v) <- fetch() do
      v
    end
  end

  def timeout_ms, do: 10
  def fallback, do: :none
  def waits do
    receive do
      :ready -> :ok
    after
      timeout_ms() -> fallback()
    end
  end

  def helper(x), do: x
  def captures(offset), do: &(offset + helper(&1))
end

defmodule Shop.MyMacros do
  defmacro if(c, v), do: {c, v}
end

defmodule Shop.OwnIf do
  import Kernel, except: [if: 2]
  import Shop.MyMacros, only: [if: 2]
  def u, do: if(true, :ok)
end

defmodule Shop.AnyIf do
  import Kernel, except: [if: 2]
  import Shop.MyMacros
  def u, do: if(true, :ok)
end

defmodule Shop.KernelIf do
  import Shop.MyMacros, only: [if: 2]
  import Kernel, except: [unless: 2]
  def k(x), do: if(x, do: 1)
end

defmodule Shop.NoKernel do
  def u do
    import Kernel, only: []
    import Shop.MyMacros, only: [if: 2]
    if(true, :ok)
  end
end
"#,
  );
  let callees = |sym: &str| run_in(root, &["callees", sym, ".", "--rebuild"]).0;
  // A comment in a head does not hide its default argument.
  let out = callees("Shop.Forms.run");
  assert!(out.contains("Shop.Forms::greet  (Exact)"), "{}", out);
  // A delegate evaluates its default arguments.
  let out = callees("Shop.Forms.send");
  assert!(
    out.contains("Shop.Forms::default_value  (Exact)"),
    "{}",
    out
  );
  assert!(out.contains("Shop.Target::send  (Exact)"), "{}", out);
  // A guard on the left of `<-` is code; the pattern is not.
  let out = callees("Shop.Forms.guarded");
  assert!(out.contains("Shop.Forms::permitted  (Exact)"), "{}", out);
  assert!(out.contains("Shop.Forms::fetch  (Exact)"), "{}", out);
  // A `receive` timeout is an expression.
  let out = callees("Shop.Forms.waits");
  assert!(out.contains("Shop.Forms::timeout_ms  (Exact)"), "{}", out);
  assert!(out.contains("Shop.Forms::fallback  (Exact)"), "{}", out);
  // A capture of an expression calls what the expression calls.
  let out = callees("Shop.Forms.captures");
  assert!(out.contains("Shop.Forms::helper  (Exact)"), "{}", out);
  assert!(!out.contains("offset"), "{}", out);
  // A Kernel macro excluded for an import that names it is a call.
  let out = callees("Shop.OwnIf.u");
  assert!(out.contains("Shop.MyMacros::if  (Exact)"), "{}", out);
  let out = callees("Shop.AnyIf.u");
  assert!(out.contains("Shop.MyMacros::if  (Exact)"), "{}", out);
  // So is one after `import Kernel, only: []`, which imports nothing of
  // Kernel.
  let out = callees("Shop.NoKernel.u");
  assert!(out.contains("Shop.MyMacros::if  (Exact)"), "{}", out);
  // Kernel's own `if` is not.
  let out = callees("Shop.KernelIf.k");
  assert!(out.contains("# 0 callee"), "{}", out);
}

#[test]
fn elixir_imports_select_as_elixir_does() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/imports.ex"),
    r#"defmodule Shop.A do
  def fmt(x), do: x
  def pad(x), do: x
  def other(x), do: x
end

defmodule Shop.B do
  def fmt(x), do: x
end

defmodule Shop.Reimport do
  import Shop.A, only: [fmt: 1, pad: 1]
  def f(x) do
    import Shop.A, except: [fmt: 1]
    import Shop.B, only: [fmt: 1]
    {fmt(x), pad(x), other(x)}
  end
  def g(x), do: fmt(x)
end

defmodule Shop.MacA do
  defmacro mfmt(x), do: x
end

defmodule Shop.FunB do
  def mfmt(x), do: x
end

defmodule Shop.Kinds do
  import Shop.MacA, only: :functions
  import Shop.FunB, only: [mfmt: 1]
  def k(x), do: mfmt(x)
end

defmodule Shop.Macros do
  import Shop.MacA, only: :macros
  import Shop.FunB, only: :macros
  def m(x), do: mfmt(x)
end

defmodule Shop.Guards do
  defguard is_pos(x) when is_integer(x) and x > 0
end

defmodule Shop.GuardMacros do
  import Shop.Guards, only: :macros
  def ok(x) when is_pos(x), do: x
end

defmodule Shop.GuardFns do
  import Shop.Guards, only: :functions
  def ok(x) when is_pos(x), do: x
end

defmodule Shop.Tools do
  def pad(x), do: x
  def plain(x), do: x
  defmacro twice(x), do: x
end

defmodule Shop.ExceptAfterFunctions do
  import Shop.Tools, only: :functions
  def e(x) do
    import Shop.Tools, except: [pad: 1]
    {twice(x), pad(x), plain(x)}
  end
end

defmodule Shop.ExceptAfterMacros do
  import Shop.Tools, only: :macros
  def e(x) do
    import Shop.Tools, except: [twice: 1]
    {twice(x), plain(x)}
  end
end

defmodule Shop.FunctionsExcept do
  import Shop.Tools
  def e(x) do
    import Shop.Tools, only: :functions, except: [pad: 1]
    {twice(x), pad(x), plain(x)}
  end
end

defmodule Shop.Tuple do
  import Shop.A, only: [{:fmt, 1}]
  def t(x), do: fmt(x)
end

defmodule Shop.Hidden do
  defp work(x), do: x
  def own(x), do: work(x)
end

defmodule Shop.Public do
  def work(x), do: x
end

defmodule Shop.Priv do
  import Shop.Hidden
  import Shop.Public
  def p(x), do: work(x)
end
"#,
  );
  let callees = |sym: &str| run_in(root, &["callees", sym, ".", "--rebuild"]).0;
  // `except:` filters the earlier import of the same module, and the
  // module-level import is back once the function ends.
  let out = callees("Shop.Reimport.f");
  assert!(out.contains("Shop.B::fmt  (Exact)"), "{}", out);
  assert!(out.contains("Shop.A::pad  (Exact)"), "{}", out);
  assert!(out.contains("[external] other"), "{}", out);
  let out = callees("Shop.Reimport.g");
  assert!(out.contains("Shop.A::fmt  (Exact)"), "{}", out);
  // `only: :functions` leaves out a macro, `only: :macros` a function.
  let out = callees("Shop.Kinds.k");
  assert!(out.contains("Shop.FunB::mfmt  (Exact)"), "{}", out);
  let out = callees("Shop.Macros.m");
  assert!(out.contains("Shop.MacA::mfmt  (Exact)"), "{}", out);
  // A guard is a macro.
  let out = callees("Shop.GuardMacros.ok");
  assert!(out.contains("Shop.Guards::is_pos  (Exact)"), "{}", out);
  let out = callees("Shop.GuardFns.ok");
  assert!(out.contains("[external] is_pos"), "{}", out);
  // `except:` alone applies per kind: it filters the kind imported
  // before and brings in the kind that was not.
  let out = callees("Shop.ExceptAfterFunctions.e");
  assert!(out.contains("Shop.Tools::twice  (Exact)"), "{}", out);
  assert!(out.contains("Shop.Tools::plain  (Exact)"), "{}", out);
  assert!(out.contains("[external] pad"), "{}", out);
  let out = callees("Shop.ExceptAfterMacros.e");
  assert!(out.contains("Shop.Tools::plain  (Exact)"), "{}", out);
  assert!(out.contains("[external] twice"), "{}", out);
  // With `only:` it replaces the earlier import.
  let out = callees("Shop.FunctionsExcept.e");
  assert!(out.contains("Shop.Tools::plain  (Exact)"), "{}", out);
  assert!(out.contains("[external] twice"), "{}", out);
  assert!(out.contains("[external] pad"), "{}", out);
  // `[{:fmt, 1}]` is `[fmt: 1]`.
  let out = callees("Shop.Tuple.t");
  assert!(out.contains("Shop.A::fmt  (Exact)"), "{}", out);
  // An import brings only public functions; the module calls its own.
  let out = callees("Shop.Priv.p");
  assert!(out.contains("Shop.Public::work  (Exact)"), "{}", out);
  let out = callees("Shop.Hidden.own");
  assert!(out.contains("Shop.Hidden::work  (Exact)"), "{}", out);
}

#[test]
fn elixir_unresolved_call_on_another_module_is_not_a_possible_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("mix.exs"),
    "defmodule MyApp.MixProject do\nend\n",
  );
  write(
    &root.join("lib/repo.ex"),
    r#"defmodule MyApp.Repo do
  use Ecto.Repo, otp_app: :my_app
end

defmodule MyApp.Accounts do
  def all(x), do: x
end

defmodule MyApp.Web do
  alias MyApp.Repo
  def list, do: MyApp.Repo.all(:users)
  def short, do: Repo.all(:users)
  def own, do: MyApp.Accounts.all(:a, :b)
  def go(repo), do: repo.all(:users)
end
"#,
  );
  // `all` comes from `use Ecto.Repo`, so the call stays unresolved, but
  // its receiver names a project module that is not the target's.
  let (out, _) = run_in(root, &["callers", "MyApp.Accounts.all", ".", "--rebuild"]);
  assert!(!out.contains("recv=MyApp.Repo"), "{}", out);
  assert!(
    out.contains("MyApp.Web::own recv=MyApp.Accounts"),
    "{}",
    out
  );
  assert!(out.contains("MyApp.Web::go recv=repo"), "{}", out);
}

#[test]
fn elixir_remote_calls_compare_arity() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/remote.ex"),
    r#"defmodule Shop.Tools do
  def fmt(a, b), do: {a, b}
  def zero, do: :z
  def one(a), do: a
end

defmodule Shop.Hid do
  defp secret, do: :s
  def own, do: __MODULE__.secret()
end

defmodule Shop.Remote do
  def private(), do: Shop.Hid.secret()
  def wrong(x), do: Shop.Tools.fmt(x)
  def right(x), do: Shop.Tools.fmt(x, x)
  def piped(x), do: x |> Shop.Tools.fmt(1)
  def captured, do: &Shop.Tools.fmt/2
  def miscaptured, do: &Shop.Tools.fmt/1
  def bare, do: Shop.Tools.fmt
  def bare_piped(x), do: x |> Shop.Tools.fmt
  def bare_zero, do: Shop.Tools.zero
  def bare_one(x), do: x |> Shop.Tools.one
end

defmodule Shop.Delegates do
  defdelegate one(x, y), to: Shop.Tools
  defdelegate fmt(x), to: Shop.Tools
  defdelegate full(x, y), to: Shop.Tools, as: :fmt
  defdelegate defaulted(x, y \\ 1), to: Shop.Tools, as: :fmt
end
"#,
  );
  let callees = |sym: &str| run_in(root, &["callees", sym, ".", "--rebuild"]).0;
  let out = callees("Shop.Remote.wrong");
  assert!(!out.contains("(Exact)"), "{}", out);
  // A remote call, even into its own module, cannot reach a `defp`.
  let out = callees("Shop.Remote.private");
  assert!(!out.contains("(Exact)"), "{}", out);
  let out = callees("Shop.Hid.own");
  assert!(!out.contains("(Exact)"), "{}", out);
  let out = callees("Shop.Remote.right");
  assert!(out.contains("Shop.Tools::fmt  (Exact)"), "{}", out);
  let out = callees("Shop.Remote.piped");
  assert!(out.contains("Shop.Tools::fmt  (Exact)"), "{}", out);
  let out = callees("Shop.Remote.captured");
  assert!(out.contains("Shop.Tools::fmt  (Exact)"), "{}", out);
  let out = callees("Shop.Remote.miscaptured");
  assert!(!out.contains("(Exact)"), "{}", out);
  // Without parentheses a remote call takes no arguments, or the piped one.
  for sym in ["Shop.Remote.bare", "Shop.Remote.bare_piped"] {
    let out = callees(sym);
    assert!(!out.contains("(Exact)"), "{}: {}", sym, out);
  }
  let out = callees("Shop.Remote.bare_zero");
  assert!(out.contains("Shop.Tools::zero  (Exact)"), "{}", out);
  let out = callees("Shop.Remote.bare_one");
  assert!(out.contains("Shop.Tools::one  (Exact)"), "{}", out);
  // A delegate passes its target every argument of its head, defaults too.
  for sym in ["Shop.Delegates.one", "Shop.Delegates.fmt"] {
    let out = callees(sym);
    assert!(!out.contains("(Exact)"), "{}: {}", sym, out);
  }
  for sym in ["Shop.Delegates.full", "Shop.Delegates.defaulted"] {
    let out = callees(sym);
    assert!(out.contains("Shop.Tools::fmt  (Exact)"), "{}: {}", sym, out);
  }
  // An incremental update compares arity too.
  write(
    &root.join("lib/remote.ex"),
    &std::fs::read_to_string(root.join("lib/remote.ex"))
      .unwrap()
      .replace("fmt(a, b)", "fmt(a)"),
  );
  let (out, _) = run_in(root, &["callees", "Shop.Remote.wrong", "."]);
  assert!(out.contains("Shop.Tools::fmt  (Exact)"), "{}", out);
  let (out, _) = run_in(root, &["callees", "Shop.Remote.right", "."]);
  assert!(!out.contains("(Exact)"), "{}", out);
}

#[test]
fn elixir_callbacks_take_no_calls() {
  // A `@callback` declares a function for other modules to define; no
  // call reaches it, at any arity (Ecto.Association: `struct(s, d)` next
  // to `@callback struct(module, field, opts)` calls `Kernel.struct/2`).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/beh.ex"),
    r#"defmodule Shop.Beh do
  @callback struct(module, atom, keyword) :: term
  @callback fetch(term) :: term
  @macrocallback build(term) :: Macro.t()
  @callback get(term) :: term
  def get(k), do: k

  def apply_defaults(s, d), do: struct(s, d)
  def own(k), do: get(k)
end

defmodule Shop.User do
  import Shop.Beh
  def remote(x), do: Shop.Beh.fetch(x)
  def macro(x), do: Shop.Beh.build(x)
  def imported(x), do: fetch(x)
end
"#,
  );
  let callees = |sym: &str| run_in(root, &["callees", sym, ".", "--rebuild"]).0;
  for (sym, name) in [
    ("Shop.Beh.apply_defaults", "struct"),
    ("Shop.User.remote", "fetch"),
    ("Shop.User.macro", "build"),
    ("Shop.User.imported", "fetch"),
  ] {
    let out = callees(sym);
    assert!(
      !out.contains(&format!("Shop.Beh::{name}  (")),
      "{}: {}",
      sym,
      out
    );
  }
  // A `def` of the callback's name still takes its calls.
  let out = callees("Shop.Beh.own");
  assert!(out.contains("Shop.Beh::get  (Exact)"), "{}", out);
  // An incremental update that defines the function binds the call.
  write(
    &root.join("lib/beh.ex"),
    &std::fs::read_to_string(root.join("lib/beh.ex"))
      .unwrap()
      .replace(
        "  def get(k), do: k\n",
        "  def get(k), do: k\n  def fetch(k), do: k\n",
      ),
  );
  let (out, _) = run_in(root, &["callees", "Shop.User.remote", "."]);
  assert!(out.contains("Shop.Beh::fetch  (Exact)"), "{}", out);
}

#[test]
fn elixir_and_rust_types_of_one_name_stay_apart() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/worker.ex"),
    "defmodule Shop.Worker do\n  @behaviour Service\n  def call, do: :ok\nend\n",
  );
  write(
        &root.join("src/lib.rs"),
        "pub trait Service { fn call(&self); }\npub struct RustImpl;\nimpl Service for RustImpl { fn call(&self) {} }\n",
    );
  for cmd in ["callers", "impact", "context"] {
    let (out, _) = run_in(root, &[cmd, "Service", ".", "--rebuild"]);
    assert!(
      out.contains("RustImpl"),
      "{} lists no implementor:\n{}",
      cmd,
      out
    );
    assert!(
      !out.contains("Worker"),
      "{} lists an Elixir module:\n{}",
      cmd,
      out
    );
  }
  let (out, _) = run_in(root, &["callees", "Shop.Worker", "."]);
  assert!(!out.contains("trait Service"), "{}", out);
  assert!(out.contains("[external] Service"), "{}", out);
  let (out, _) = run_in(root, &["callees", "RustImpl", "."]);
  assert!(out.contains("trait Service"), "{}", out);
  // The incremental update keeps them apart too.
  write(
        &root.join("lib/worker.ex"),
        "defmodule Shop.Worker do\n  @behaviour Service\n  def call, do: :ok\n  def stop, do: :ok\nend\n",
    );
  let (out, _) = run_in(root, &["callers", "Service", "."]);
  assert!(!out.contains("Worker"), "{}", out);
}

#[test]
fn elixir_and_ruby_types_of_one_name_keep_their_constructions() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
        &root.join("lib/shop.ex"),
        "defmodule Shop do\n  defstruct [:a]\n  def fmt(x), do: x\nend\n\ndefmodule Shop.Cart do\n  def build, do: %Shop{a: 1}\nend\n",
    );
  write(
    &root.join("lib/shop.rb"),
    "class Shop\n  def self.fmt(x)\n    x\n  end\nend\n\ndef go\n  Shop.fmt(1)\nend\n",
  );
  let (out, _) = run_in(root, &["callers", "lib/shop.ex:Shop", ".", "--rebuild"]);
  assert!(out.contains("Shop.Cart::build"), "{}", out);
  assert!(
    !out.contains("shop.rb"),
    "a Ruby call under an Elixir module:\n{}",
    out
  );
  let (out, _) = run_in(root, &["callers", "lib/shop.rb:Shop", "."]);
  assert!(out.contains("lib/shop.rb::go"), "{}", out);
  assert!(
    !out.contains("Shop.Cart"),
    "an Elixir struct under a Ruby class:\n{}",
    out
  );
}

#[test]
fn elixir_struct_impact_counts_each_construction_once() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule Shop.MixProject do\nend\n");
  write(
    &root.join("lib/pricing.ex"),
    "defmodule Shop.Pricing do\n  defstruct total: 0\nend\n",
  );
  write(
    &root.join("lib/cart.ex"),
    "defmodule Shop.Cart do\n  def build, do: %Shop.Pricing{total: 1}\nend\n",
  );
  write(
        &root.join("test/cart_test.exs"),
        "defmodule Shop.CartTest do\n  use ExUnit.Case\n  def both do\n    Shop.Cart.build()\n    %Shop.Pricing{total: 2}\n  end\nend\n",
    );
  let (out, code) = run_in(
    root,
    &["impact", "Shop.Pricing", ".", "--json", "--rebuild"],
  );
  assert_eq!(code, 0, "{}", out);
  let v: serde_json::Value = serde_json::from_str(&out).unwrap();
  let report = &v["impacts"][0];
  let sections = report["sections"].as_array().unwrap();
  let called_by = sections
    .iter()
    .find(|s| s["title"].as_str().unwrap().contains("called by"))
    .unwrap();
  assert_eq!(called_by["total"], 2, "{}", out);
  assert_eq!(report["test_count"], 1, "{}", out);
  // A struct's location is where its module is defined.
  let (out, _) = run_in(root, &["impact", "Shop.Cart.build", ".", "--json"]);
  let v: serde_json::Value = serde_json::from_str(&out).unwrap();
  let calls = &v["impacts"][0]["sections"][0]["entries"][0];
  assert_eq!(calls["qn"], "lib/pricing.ex::Shop.Pricing", "{}", out);
  // The file uses the platform separator.
  let file = calls["file"].as_str().unwrap().replace('\\', "/");
  assert_eq!(file, "lib/pricing.ex", "{}", out);
  assert_eq!(calls["line"], 1, "{}", out);
}

#[test]
fn kotlin_callers_finds_intra_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("build.gradle.kts"),
    "plugins { kotlin(\"jvm\") version \"1.9.0\" }\n",
  );
  write(
    &root.join("src/main/kotlin/Greeter.kt"),
    r#"
package smoke
class Greeter {
    fun greet() { println("hi") }
    fun pingTwice() { greet(); greet() }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn scala_callers_finds_intra_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("build.sbt"),
    "name := \"smoke\"\nscalaVersion := \"2.13.10\"\n",
  );
  write(
    &root.join("src/main/scala/Greeter.scala"),
    r#"
package smoke
object Greeter {
  def greet(): Unit = println("hi")
  def pingTwice(): Unit = { greet(); greet() }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn cpp_callers_finds_intra_file_caller() {
  // Single-file C++: pingTwice() calls greet(). The C++ adapter walks
  // call_expression nodes inside the function body; pass A in resolve.rs
  // promotes the bare `greet` to the same-file qn.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("CMakeLists.txt"),
    "cmake_minimum_required(VERSION 3.10)\nproject(smoke)\n",
  );
  write(
    &root.join("src/greeter.cpp"),
    r#"
#include <cstdio>
void greet() { printf("hi"); }
void pingTwice() { greet(); greet(); }
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn cpp_callees_lists_construct_and_invocation() {
  // `run()` exercises both call kinds the C++ adapter classifies:
  //   `new Greeter()` → CallKind::Construct, name="Greeter"
  //   `g->greet()`    → CallKind::Call,      name="greet"
  // The construct stays unresolved (the resolver matches against
  // callables, not types), so we pass `--external` to surface
  // unresolved/external edges. JSON output is asserted to make the
  // two edges distinguishable — text output would let "Greeter"
  // match the substring inside `Greeter::greet`, hiding bugs.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("CMakeLists.txt"),
    "cmake_minimum_required(VERSION 3.10)\nproject(smoke)\n",
  );
  write(
    &root.join("src/demo.cpp"),
    r#"
class Greeter {
public:
    int greet() { return 42; }
};

int run() {
    Greeter* g = new Greeter();
    int n = g->greet();
    delete g;
    return n;
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value =
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("invalid JSON ({}):\n{}", e, out));
  let matches = v["matches"].as_array().expect("matches array");

  // The `[unresolved] Greeter` target asserts current resolver behaviour:
  // pass A/B/C match against callable declarations only, so a Construct
  // whose name is a *type* never gets resolved to that type's constructors.
  // If the resolver is later taught to map type names → constructors, this
  // assertion will need to switch to the resolved qn.
  let has_construct = matches
    .iter()
    .any(|m| m["kind"] == "construct" && m["target"].as_str() == Some("[unresolved] Greeter"));
  assert!(
    has_construct,
    "expected a construct edge targeting `Greeter`, got:\n{}",
    out
  );

  let has_call = matches
    .iter()
    .any(|m| m["kind"] == "call" && m["target"].as_str() == Some("src/demo.cpp::Greeter::greet"));
  assert!(
    has_call,
    "expected a call edge resolved to `Greeter::greet`, got:\n{}",
    out
  );
}

#[test]
fn go_callers_finds_intra_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module smoke\n\ngo 1.21\n");
  write(
    &root.join("greeter.go"),
    r#"
package smoke

import "fmt"

func greet() { fmt.Println("hi") }
func pingTwice() { greet(); greet() }
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn go_method_callers_finds_receiver_method_caller() {
  // Method on a receiver type: pingTwice() calls g.greet(). Selector
  // expression's `field` carries the bare name; pass A maps it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module smoke\n\ngo 1.21\n");
  write(
    &root.join("greeter.go"),
    r#"
package smoke

import "fmt"

type Greeter struct{}

func (g *Greeter) greet() { fmt.Println("hi") }
func pingTwice() {
    g := &Greeter{}
    g.greet()
    g.greet()
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn go_callers_on_struct_returns_composite_literals() {
  // Issue #131: `&Cart{}` is how Go constructs a `Cart`, and `callers Cart`
  // and `impact Cart` reported nothing.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("cart.go"),
    "package shop\n\ntype Cart struct {\n\tItems []string\n}\n\nfunc NewCart() *Cart { return &Cart{} }\n",
  );
  write(
    &root.join("checkout.go"),
    "package shop\n\nfunc Checkout(c *Cart) int {\n\treturn len(c.Items)\n}\n",
  );
  // One literal is one caller: a construction, not also a call of a
  // function named `Cart`.
  let (out, code) = run_in(root, &["callers", "Cart", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(out.starts_with("# 1 caller(s)"), "{}", out);
  assert!(out.contains("1 construction(s) of struct Cart"), "{}", out);
  assert!(out.contains("NewCart"), "{}", out);

  // `Cart` is one symbol, a struct, and the literal names it exactly, so
  // it survives `--hide-ambiguous`.
  let (out, code) = run_in(
    root,
    &[
      "impact",
      "Cart",
      ".",
      "--hide-ambiguous",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "{}", out);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["candidates"], 1, "{out}");
  let impact = &doc["impacts"][0];
  assert_eq!(impact["target_kind"], "struct", "{out}");
  let callers: Vec<String> = impact["sections"]
    .as_array()
    .expect("sections")
    .iter()
    .filter(|s| s["title"].as_str().is_some_and(|t| t.contains("called by")))
    .flat_map(|s| s["entries"].as_array().cloned().unwrap_or_default())
    .filter_map(|e| e["qn"].as_str().map(str::to_string))
    .collect();
  assert_eq!(callers, vec!["cart.go::shop::NewCart"], "{out}");
}

#[test]
fn go_composite_literal_of_a_named_type_is_a_construction() {
  // A literal constructs the type it names: bare in its package, through
  // the package's import name, or instantiated. A slice, array, map or
  // anonymous struct literal constructs its untyped elements only.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("model/model.go"),
    "package model\n\ntype Item struct{ Name string }\n",
  );
  write(
    &root.join("cart.go"),
    r#"package shop

import (
	"net/http"

	m "shop/model"
)

type Cart struct{ Items []m.Item }

type Box[T any] struct{ V T }

func (c Cart) Client() {}

func Make() {
	_ = Cart{}
	_ = &Cart{Items: nil}
	_ = m.Item{Name: "x"}
	_ = Box[int]{V: 1}
	_ = http.Client{}
}

func Collections() {
	_ = []Cart{}
	_ = map[string]Cart{}
	_ = [2]int{1, 2}
	_ = struct{ X int }{X: 1}
}

func Elided() {
	_ = []Cart{{}, {Items: nil}}
	_ = map[string]*Cart{"a": {}}
	_ = [][]m.Item{{{Name: "x"}}}
	_ = map[Cart]int{{}: 1}
	_ = [...]Cart{0: {}}
}
"#,
  );
  let exact = |t: &str| (t.to_string(), "Exact".to_string());
  assert_eq!(
    callee_targets(root, "Make", true),
    vec![
      ("[unresolved] Client".to_string(), "Ambiguous".to_string()),
      exact("cart.go::shop::Box"),
      exact("cart.go::shop::Cart"),
      exact("cart.go::shop::Cart"),
      exact("model/model.go::model::Item"),
    ]
  );
  assert_eq!(callee_targets(root, "Collections", false), vec![]);
  // `http.Client{}` stays unresolved, and is no possible call of a method
  // of that name.
  let (out, code) = run_in(
    root,
    &["callers", "Cart.Client", ".", "--json", "--compact"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["unattributed_total"], 0, "{out}");
  assert_eq!(
    callee_targets(root, "Elided", false),
    vec![
      exact("cart.go::shop::Cart"),
      exact("cart.go::shop::Cart"),
      exact("cart.go::shop::Cart"),
      exact("cart.go::shop::Cart"),
      exact("cart.go::shop::Cart"),
      exact("model/model.go::model::Item"),
    ]
  );
}

#[test]
fn go_external_test_file_that_sorts_first_imports_its_directory() {
  // An external test package imports its own directory. The dep graph
  // points a Go import at one file of the directory; when the importing
  // file sorts first, that file must not be itself, or the import is lost.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(&root.join("a/a.go"), "package a\n\ntype Config struct{}\n");
  write(
    &root.join("a/0_ext_test.go"),
    "package a_test\n\nimport \"shop/a\"\n\nfunc TestFirst() { _ = a.Config{} }\n",
  );
  write(
    &root.join("a/00_dot_test.go"),
    "package a_test\n\nimport . \"shop/a\"\n\nfunc TestFirstDot() { _ = Config{} }\n",
  );
  let exact = vec![("a/a.go::a::Config".to_string(), "Exact".to_string())];
  assert_eq!(callee_targets(root, "TestFirst", true), exact);
  assert_eq!(callee_targets(root, "TestFirstDot", false), exact);

  // `deps` keeps the import of the file that sorts first, which it dropped
  // as a self-edge before, and points it at the package, not at the other
  // test file: two test files pointing at each other made a false cycle.
  for test_file in ["a/00_dot_test.go", "a/0_ext_test.go"] {
    let (out, code) = run_in(root, &["deps", test_file, "--depth", "1"]);
    assert_eq!(code, 0, "{}", out);
    assert!(out.contains("a/a.go (import)"), "{test_file}: {}", out);
  }
  let (out, code) = run_in(root, &["cycles", "."]);
  assert_eq!(code, 0, "{}", out);
}

#[test]
fn go_composite_literal_constructs_its_own_package_type() {
  // Two packages each declare a `Config`. A literal constructs the one in
  // its package, or the one its qualifier imports, and `callers` of each
  // lists its own constructions only.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("a/a.go"),
    "package a\n\ntype Config struct{}\n\nfunc NewA() Config { return Config{} }\n",
  );
  write(
    &root.join("b/b.go"),
    "package b\n\ntype Config struct{}\n\nfunc NewB() Config { return Config{} }\n",
  );
  write(
    &root.join("main.go"),
    "package main\n\nimport (\n\t\"shop/a\"\n\tbee \"shop/b\"\n)\n\nfunc UseA() { _ = a.Config{} }\n\nfunc UseB() { _ = bee.Config{} }\n",
  );
  let exact = |t: &str| vec![(t.to_string(), "Exact".to_string())];
  assert_eq!(
    callee_targets(root, "NewA", true),
    exact("a/a.go::a::Config")
  );
  assert_eq!(
    callee_targets(root, "NewB", false),
    exact("b/b.go::b::Config")
  );
  assert_eq!(
    callee_targets(root, "UseA", false),
    exact("a/a.go::a::Config")
  );
  assert_eq!(
    callee_targets(root, "UseB", false),
    exact("b/b.go::b::Config")
  );

  // A dot import brings the package's types in bare.
  write(
    &root.join("dot/dot.go"),
    "package dot\n\nimport . \"shop/a\"\n\nfunc Dot() { _ = Config{} }\n",
  );
  assert_eq!(
    callee_targets(root, "Dot", false),
    exact("a/a.go::a::Config")
  );

  // An external test package shares the directory and declares its own
  // `Config`: a bare name there is its own, and an import of the directory
  // names `a`, never `a_test`.
  write(
    &root.join("a/a_ext_test.go"),
    "package a_test\n\nimport \"shop/a\"\n\ntype Config struct{}\n\nfunc TestOwn() { _ = Config{} }\n\nfunc TestImport() { _ = a.Config{} }\n",
  );
  assert_eq!(
    callee_targets(root, "TestOwn", false),
    exact("a/a_ext_test.go::a_test::Config")
  );
  for function in ["TestImport", "NewA", "UseA", "Dot"] {
    assert_eq!(
      callee_targets(root, function, false),
      exact("a/a.go::a::Config"),
      "{function}"
    );
  }

  let (out, code) = run_in(root, &["callers", "a/a.go:Config", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    ["NewA", "UseA", "Dot", "TestImport"]
      .iter()
      .all(|f| out.contains(f)),
    "{}",
    out
  );
  assert!(!out.contains("NewB") && !out.contains("UseB"), "{}", out);
  assert!(!out.contains("TestOwn"), "{}", out);
}

#[test]
fn go_composite_literal_follows_the_import_that_names_its_package() {
  // A second alias of one import path names the same package, although
  // the dep graph keeps one edge per target file. A regular file can
  // declare `package odd_test`: only a `_test.go` file is outside the
  // package an import compiles. A dot import brings in exported names
  // only, so a local `cart` is the one `cart{}` constructs.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("model/model.go"),
    "package model\n\ntype Cart struct{}\n",
  );
  write(
    &root.join("model/model_internal_test.go"),
    "package model\n\ntype Fixture struct{}\n",
  );
  write(
    &root.join("odd/odd.go"),
    "package odd_test\n\ntype Config struct{}\n",
  );
  write(
    &root.join("dot/dot.go"),
    "package dot\n\ntype cart struct{}\n\ntype Item struct{}\n",
  );
  write(
    &root.join("use/use.go"),
    "package use\n\nimport (\n\ta \"shop/model\"\n\tb \"shop/model\"\n\to \"shop/odd\"\n\t. \"shop/dot\"\n)\n\n\
     type cart struct{}\n\n\
     func First() { _ = a.Cart{} }\n\n\
     func Second() { _ = b.Cart{} }\n\n\
     func Odd() { _ = o.Config{} }\n\n\
     func Local() { _ = cart{} }\n\n\
     func Dotted() { _ = Item{} }\n\n\
     func Hidden() { _ = a.Fixture{} }\n",
  );
  let exact = |t: &str| vec![(t.to_string(), "Exact".to_string())];
  assert_eq!(
    callee_targets(root, "First", true),
    exact("model/model.go::model::Cart")
  );
  assert_eq!(
    callee_targets(root, "Second", false),
    exact("model/model.go::model::Cart")
  );
  assert_eq!(
    callee_targets(root, "Odd", false),
    exact("odd/odd.go::odd_test::Config")
  );
  assert_eq!(
    callee_targets(root, "Local", false),
    exact("use/use.go::use::cart")
  );
  assert_eq!(
    callee_targets(root, "Dotted", false),
    exact("dot/dot.go::dot::Item")
  );
  assert_eq!(
    callee_targets(root, "Hidden", false),
    vec![("[unresolved] Fixture".to_string(), "Ambiguous".to_string())]
  );
  // Imports on one line are told apart by path: `aa` names `shop/model`,
  // not the other package of the line, whose `Cart` is no candidate.
  write(
    &root.join("other/other.go"),
    "package other\n\ntype Cart struct{}\n",
  );
  write(
    &root.join("line/line.go"),
    "package line\n\nimport (\"shop/model\"; \"shop/other\"; aa \"shop/model\")\n\n\
     var _, _ = model.Cart{}, other.Cart{}\n\n\
     func OneLine() { _ = aa.Cart{} }\n",
  );
  assert_eq!(
    callee_targets(root, "OneLine", false),
    exact("model/model.go::model::Cart")
  );
  // `go test` compiles `model_internal_test.go` into the package that
  // the directory's external tests import, so they see `Fixture`.
  write(
    &root.join("model/api_test.go"),
    "package model_test\n\nimport \"shop/model\"\n\nfunc TestFixture() { _ = model.Fixture{} }\n",
  );
  assert_eq!(
    callee_targets(root, "TestFixture", false),
    exact("model/model_internal_test.go::model::Fixture")
  );
  // The external test package's own `Cart` is no type of `model`, which
  // `m` imports.
  write(
    &root.join("model/cart_test.go"),
    "package model_test\n\nimport m \"shop/model\"\n\ntype Cart struct{}\n\nfunc TestCart() { _ = m.Cart{} }\n",
  );
  assert_eq!(
    callee_targets(root, "TestCart", false),
    exact("model/model.go::model::Cart")
  );
  // A package can itself be named `odd_test`: its own test files belong
  // to it, and its external tests (`odd_test_test`) see their types.
  write(
    &root.join("odd/odd_internal_test.go"),
    "package odd_test\n\ntype Fixture struct{}\n",
  );
  write(
    &root.join("odd/api_test.go"),
    "package odd_test_test\n\nimport o \"shop/odd\"\n\nfunc TestOdd() { _ = o.Fixture{} }\n",
  );
  assert_eq!(
    callee_targets(root, "TestOdd", false),
    exact("odd/odd_internal_test.go::odd_test::Fixture")
  );
  assert_eq!(
    callee_targets(root, "Hidden", false),
    vec![("[unresolved] Fixture".to_string(), "Ambiguous".to_string())]
  );
}

#[test]
fn go_elided_element_type_ignores_parentheses_and_comments() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("m.go"),
    "package shop\n\ntype Cart struct{}\n\n\
     func Paren() { _ = [](Cart){{}} }\n\n\
     func Comment() { _ = []* /* c */ Cart{{}} }\n\n\
     func ParenPointer() { _ = [](*Cart){{}} }\n",
  );
  let exact = vec![("m.go::shop::Cart".to_string(), "Exact".to_string())];
  assert_eq!(callee_targets(root, "Paren", true), exact);
  assert_eq!(callee_targets(root, "Comment", false), exact);
  assert_eq!(callee_targets(root, "ParenPointer", false), exact);
}

#[test]
fn go_unresolved_composite_literal_constructs_only_its_candidates() {
  // `http.Client{}` names no project type, so no `Client` lists it, in Go or
  // in another language. `Cart{}` beside two build-tag declarations of `Cart`
  // names one of them, so each lists it, and another package's `Cart` does
  // not.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("ext/ext.go"),
    "package ext\n\nimport \"net/http\"\n\nfunc Ext() { _ = http.Client{} }\n",
  );
  write(
    &root.join("a/a.go"),
    "package a\n\ntype Client struct{}\n\ntype Cart struct{}\n",
  );
  write(&root.join("web/client.ts"), "export class Client {}\n");
  write(
    &root.join("tags/cart_linux.go"),
    "//go:build linux\n\npackage tags\n\ntype Cart struct{}\n",
  );
  write(
    &root.join("tags/cart_darwin.go"),
    "//go:build darwin\n\npackage tags\n\ntype Cart struct{}\n",
  );
  write(
    &root.join("tags/use.go"),
    "package tags\n\nfunc Use() { _ = Cart{} }\n",
  );
  let lists = |target: &str, source: &str| {
    let (out, code) = run_in(root, &["callers", target, ".", "--json", "--compact"]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
    doc["types"]
      .as_array()
      .expect("types array")
      .iter()
      .flat_map(|g| g["constructions"].as_array().cloned().unwrap_or_default())
      .any(|c| c["source"].as_str().is_some_and(|s| s.ends_with(source)))
  };
  run_in(root, &["callers", "Client", ".", "--rebuild"]);
  assert!(!lists("a/a.go:Client", "::Ext"), "Go type");
  assert!(!lists("web/client.ts:Client", "::Ext"), "TS type");
  assert!(lists("tags/cart_linux.go:Cart", "::Use"), "candidate");
  assert!(lists("tags/cart_darwin.go:Cart", "::Use"), "candidate");
  assert!(!lists("a/a.go:Cart", "::Use"), "another package");
}

#[test]
fn go_composite_literal_never_binds_to_a_function_of_its_name() {
  // A getter often shares its type's name (`func (d *DB) Message() Message`).
  // A literal names a type, so `Message{}` binds to the type, never to the
  // method: in the method's file, elsewhere in its package, through the
  // package name, and after an incremental update.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("database/models.go"),
    "package database\n\ntype Message struct{ ID int }\n\nfunc Other() Message { return Message{} }\n",
  );
  write(
    &root.join("database/messages.go"),
    "package database\n\ntype DB struct{}\n\nfunc (d *DB) Message() Message { return Message{ID: 1} }\n\nfunc Local() Message { return Message{} }\n",
  );
  write(
    &root.join("web/web.go"),
    "package web\n\nimport \"shop/database\"\n\nfunc Show() database.Message { return database.Message{} }\n",
  );
  let message = vec![(
    "database/models.go::database::Message".to_string(),
    "Exact".to_string(),
  )];
  assert_eq!(callee_targets(root, "Local", true), message, "same file");
  assert_eq!(
    callee_targets(root, "Other", false),
    message,
    "same package"
  );
  assert_eq!(callee_targets(root, "Show", false), message, "qualified");

  // Nor is a literal a possible call of the method: nothing calls it.
  let (out, code) = run_in(root, &["callers", "DB.Message", ".", "--json", "--compact"]);
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["total"], 0, "{out}");
  assert_eq!(doc["unattributed_total"], 0, "{out}");

  write(
    &root.join("database/messages.go"),
    "package database\n\ntype DB struct{}\n\nfunc (d *DB) Message() Message { return Message{ID: 2} }\n\nfunc Local() Message { return Message{} }\n",
  );
  assert_eq!(
    callee_targets(root, "Local", false),
    message,
    "after an edit"
  );
  assert_eq!(
    callee_targets(root, "Other", false),
    message,
    "after an edit"
  );
  assert_eq!(
    callee_targets(root, "Show", false),
    message,
    "after an edit"
  );
}

#[test]
fn go_composite_literal_is_no_call_of_a_getter_of_the_same_qn() {
  // `(d *DB) Message()` is declared in message.go, apart from its type, and
  // beside the type `Message`. It used to take a package-level qn, the
  // type's own; since #183 it is named under `DB`. The literal in `Build`
  // constructs the type; only `Use` calls the getter.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("store/db.go"),
    "package store\n\ntype DB struct{}\n",
  );
  write(
    &root.join("store/message.go"),
    "package store\n\ntype Message struct{ ID int }\n\nfunc (d *DB) Message() Message { return Message{} }\n\nfunc Build() Message { return Message{ID: 1} }\n\nfunc Use(d *DB) { d.Message() }\n",
  );
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "store/message.go:Message",
      ".",
      "--rebuild",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let sources = |rows: &serde_json::Value| -> Vec<String> {
    let mut v: Vec<String> = rows
      .as_array()
      .into_iter()
      .flatten()
      .filter_map(|r| {
        r["source"]
          .as_str()
          .map(|s| s.rsplit("::").next().unwrap().to_string())
      })
      .collect();
    v.sort();
    v
  };
  assert_eq!(
    sources(&doc["matches"]),
    vec!["Use"],
    "calls of the getter: {out}"
  );
  assert_eq!(
    sources(&doc["types"][0]["constructions"]),
    vec!["Build", "Message"],
    "constructions of the type: {out}"
  );

  let (out, code) = run_in(root, &["impact", "store/message.go:Message", "."]);
  assert_eq!(code, 0, "{out}");
  let getter = out
    .split("⊕ ")
    .find(|r| r.starts_with("method"))
    .unwrap_or_default();
  assert!(
    getter.contains("Use") && !getter.contains("Build"),
    "impact: {out}"
  );

  // Nor is the literal a hop of a call path from `Build` to the getter.
  let (out, code) = run_in(root, &["trace", "Build", "store/message.go:Message", "."]);
  assert_eq!(code, 0, "{out}");
  assert!(out.contains("no static call path found"), "trace: {out}");

  // The literal is the type's, and `context` does not inline the getter
  // for it.
  assert_eq!(
    callee_targets(root, "Build", false),
    vec![(
      "store/message.go::store::Message".to_string(),
      "Exact".to_string()
    )]
  );
  let (out, code) = run_in(root, &["context", "Build", "."]);
  assert_eq!(code, 0, "{out}");
  assert!(!out.contains("func (d *DB) Message()"), "context: {out}");

  // Without the getter, the qn names the type alone, after an update too.
  write(
    &root.join("store/message.go"),
    "package store\n\ntype Message struct{ ID int }\n\nfunc Build() Message { return Message{ID: 1} }\n",
  );
  assert_eq!(
    callee_targets(root, "Build", false),
    vec![(
      "store/message.go::store::Message".to_string(),
      "Exact".to_string()
    )]
  );
}

#[test]
fn go_composite_literal_follows_its_type_through_incremental_updates() {
  // A type that moves, disappears and comes back takes its constructions
  // with it, in files that did not change, as a cold build would.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module shop\n\ngo 1.21\n");
  write(
    &root.join("cart.go"),
    "package shop\n\ntype Cart struct{}\n",
  );
  write(
    &root.join("use.go"),
    "package shop\n\nfunc Make() Cart { return Cart{} }\n",
  );
  let target = |t: &str, c: &str| vec![(t.to_string(), c.to_string())];
  assert_eq!(
    callee_targets(root, "Make", true),
    target("cart.go::shop::Cart", "Exact")
  );

  std::fs::remove_file(root.join("cart.go")).unwrap();
  write(
    &root.join("types.go"),
    "package shop\n\ntype Cart struct{}\n",
  );
  assert_eq!(
    callee_targets(root, "Make", false),
    target("types.go::shop::Cart", "Exact"),
    "after a move"
  );
  assert_eq!(
    callee_targets(root, "Make", true),
    target("types.go::shop::Cart", "Exact"),
    "a cold build of the same content"
  );

  std::fs::remove_file(root.join("types.go")).unwrap();
  assert_eq!(
    callee_targets(root, "Make", false),
    target("[unresolved] Cart", "Ambiguous"),
    "after a delete"
  );
}

#[test]
fn php_callers_finds_intra_file_caller() {
  // Single-file PHP: pingTwice() invokes helper() and $g->greet().
  // Pass A promotes both bare names to same-file qns.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  // composer.json marks the dir as a PHP project root (mirrors the C++/Go
  // marker convention used elsewhere in this file).
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Greeter.php"),
    r#"<?php
class Greeter {
    public function greet(): int { return 42; }
}
function helper(): void {}
function pingTwice(): void {
    $g = new Greeter();
    $g->greet();
    helper();
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "helper", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("pingTwice"),
    "expected `pingTwice` in callers, got:\n{}",
    out
  );
}

#[test]
fn php_callees_lists_construct_member_and_scoped() {
  // `run()` exercises three PHP call shapes:
  //   `new Greeter()` → CallKind::Construct, name="Greeter"
  //   `$g->greet()`   → CallKind::Call,      name="greet" (member_call_expression)
  //   `Greeter::greet()` → CallKind::Call,   name="greet" (scoped_call_expression)
  // JSON output is asserted so substring overlap between target qns can't
  // mask a missing edge (see cpp_callees_lists_construct_and_invocation).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
class Greeter {
    public function greet(): int { return 42; }
    public static function greetStatic(): int { return 7; }
}
function run(): int {
    $g = new Greeter();
    $a = $g->greet();
    $b = Greeter::greetStatic();
    return $a + $b;
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value =
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("invalid JSON ({}):\n{}", e, out));
  let matches = v["matches"].as_array().expect("matches array");

  let has_construct = matches
    .iter()
    .any(|m| m["kind"] == "construct" && m["target"].as_str() == Some("[unresolved] Greeter"));
  assert!(
    has_construct,
    "expected a construct edge targeting `Greeter`, got:\n{}",
    out
  );

  let has_member_call = matches
    .iter()
    .any(|m| m["kind"] == "call" && m["target"].as_str() == Some("src/Demo.php::Greeter::greet"));
  assert!(
    has_member_call,
    "expected a member call edge resolved to `Greeter::greet`, got:\n{}",
    out
  );

  let has_scoped_call = matches.iter().any(|m| {
    m["kind"] == "call" && m["target"].as_str() == Some("src/Demo.php::Greeter::greetStatic")
  });
  assert!(
    has_scoped_call,
    "expected a scoped call edge resolved to `Greeter::greetStatic`, got:\n{}",
    out
  );
}

#[test]
fn ruby_callers_finds_intra_file_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/greeter.rb"),
    r#"
class Greeter
  def greet
    42
  end
  def ping_twice
    g = Greeter.new
    g.greet
    g.greet()
  end
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("ping_twice"),
    "expected `ping_twice` in callers, got:\n{}",
    out
  );
}

#[test]
fn ruby_callees_lists_construct_and_method_call() {
  // `run` exercises both Ruby call kinds the adapter classifies:
  //   `Greeter.new` → CallKind::Construct, name="Greeter" (constant receiver
  //                    triggers Construct classification, mirroring `new T()`
  //                    in C++/C#/TS — Ruby has no separate `new` expression)
  //   `g.greet`     → CallKind::Call,      name="greet"
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
class Greeter
  def greet
    42
  end
end
def run
  g = Greeter.new
  g.greet
end
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value =
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("invalid JSON ({}):\n{}", e, out));
  let matches = v["matches"].as_array().expect("matches array");

  let has_construct = matches
    .iter()
    .any(|m| m["kind"] == "construct" && m["target"].as_str() == Some("[unresolved] Greeter"));
  assert!(
    has_construct,
    "expected a construct edge targeting `Greeter`, got:\n{}",
    out
  );

  let has_call = matches
    .iter()
    .any(|m| m["kind"] == "call" && m["target"].as_str() == Some("lib/demo.rb::Greeter::greet"));
  assert!(
    has_call,
    "expected a call edge resolved to `Greeter::greet`, got:\n{}",
    out
  );
}

#[test]
fn php_namespaced_call_resolves_as_free_function() {
  // `\App\bar()` and `bar()` are both free-function calls — the namespace
  // prefix is a *qualifier*, not a method receiver. The adapter must drop
  // the namespace so pass B in resolve.rs (which gates single-match
  // promotion on `!has_receiver`) can resolve the bare name.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/App.php"),
    r#"<?php
namespace App;
function bar(): int { return 1; }
function caller(): int {
    return \App\bar() + bar();
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "bar", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("caller"),
    "expected `caller` in callers (qualified+bare both resolve), got:\n{}",
    out
  );
}

#[test]
fn php_dynamic_new_is_skipped() {
  // `new $cls()` names a runtime value, not a callable — emitting a `$cls`
  // Construct edge would create perpetually-unresolved noise. The adapter
  // returns None for variable_name class refs, so only the static
  // `new Greeter()` shows up.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
class Greeter {}
function run(): void {
    $cls = "Greeter";
    $a = new $cls();
    $b = new Greeter();
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value =
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("invalid JSON ({}):\n{}", e, out));
  let matches = v["matches"].as_array().expect("matches array");

  let constructs: Vec<&serde_json::Value> = matches
    .iter()
    .filter(|m| m["kind"] == "construct")
    .collect();
  assert_eq!(
    constructs.len(),
    1,
    "expected exactly one Construct edge (static `new Greeter()`), got {}:\n{}",
    constructs.len(),
    out
  );
  assert_eq!(
    constructs[0]["target"].as_str(),
    Some("[unresolved] Greeter"),
    "expected Construct target=Greeter, got:\n{}",
    out
  );

  let dollar_targets = matches
    .iter()
    .any(|m| m["target"].as_str().is_some_and(|s| s.contains('$')));
  assert!(
    !dollar_targets,
    "no edge should reference a `$variable` class name, got:\n{}",
    out
  );
}

#[test]
fn ruby_class_method_call_resolves() {
  // `Greeter.shout` — class-method invocation via dot syntax. The receiver
  // is the class constant `Greeter`, not an instance. Pass A should still
  // promote `shout` to the same-file qn since the class defines it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
class Greeter
  def self.shout
    "HEY"
  end
end
def run
  Greeter.shout
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "shout", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("run"),
    "expected `run` to be a caller of `shout`, got:\n{}",
    out
  );
}

#[test]
fn php_dynamic_function_call_is_skipped() {
  // `$func()` calls a runtime value — no static target exists. The adapter
  // should drop the edge entirely rather than emit a `$func` name that
  // can't match any declaration.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
function helper(): int { return 1; }
function run(): int {
    $func = "helper";
    return $func() + helper();
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value =
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("invalid JSON ({}):\n{}", e, out));
  let matches = v["matches"].as_array().expect("matches array");

  // Only the static `helper()` call should appear; `$func()` must not.
  let has_helper = matches
    .iter()
    .any(|m| m["target"].as_str() == Some("src/Demo.php::helper"));
  assert!(has_helper, "expected `helper` callee, got:\n{}", out);

  let has_dollar_target = matches.iter().any(|m| {
    m["name"].as_str().is_some_and(|s| s.contains('$'))
      || m["target"].as_str().is_some_and(|s| s.contains('$'))
  });
  assert!(
    !has_dollar_target,
    "no edge should reference a `$variable` callable, got:\n{}",
    out
  );
}

#[test]
fn php_self_static_parent_keywords_drop_receiver() {
  // `self::method()`, `static::method()`, and `parent::method()` use
  // late-binding keywords as the scope. They aren't class names, so the
  // adapter drops them — pass B in resolve.rs then promotes the bare
  // method name against the global symbol table (gated on `!has_receiver`).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
class Base {
    public static function shared(): int { return 1; }
}
class Greeter extends Base {
    public static function inner(): int { return 2; }
    public static function caller(): int {
        return self::inner() + static::inner() + parent::shared();
    }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "shared", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("caller"),
    "expected `parent::shared()` to find caller via dropped receiver, got:\n{}",
    out
  );

  // `self::inner()` and `static::inner()` should both resolve to inner —
  // verify by counting the callees of `caller`.
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "caller",
      ".",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
  let matches = v["matches"].as_array().unwrap();
  let inner_calls = matches
    .iter()
    .filter(|m| m["target"].as_str() == Some("src/Demo.php::Greeter::inner"))
    .count();
  assert_eq!(
    inner_calls, 2,
    "expected both `self::inner()` and `static::inner()` to resolve, got:\n{}",
    out
  );
}

#[test]
fn php_anonymous_class_emits_no_construct_edge() {
  // `new class { ... }` has no name — there's nothing to record as a target.
  // The adapter filters `anonymous_class` from the children search, so
  // such expressions emit no Construct edge.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
function run(): object {
    return new class {
        public function ping(): int { return 1; }
    };
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "run",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
  let matches = v["matches"].as_array().unwrap();
  let has_construct = matches.iter().any(|m| m["kind"] == "construct");
  assert!(
    !has_construct,
    "anonymous class should not emit a Construct edge, got:\n{}",
    out
  );
}

#[test]
fn ruby_self_receiver_resolves_via_pass_b() {
  // `self.greet` uses the `self` keyword as receiver. The resolver in
  // resolve.rs:142 explicitly treats `self` as a non-receiver, letting
  // pass B promote the bare name against the global symbol table.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
class Greeter
  def greet
    42
  end
  def via_self
    self.greet
  end
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "greet", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("via_self"),
    "expected `via_self` (uses self.greet) in callers, got:\n{}",
    out
  );
}

/// A Ruby project where `Shop::Cart.total` calls `File.join` and
/// `Pricing.price`, and two modules named `Pricing` define `price`.
fn ruby_scope_receiver_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/shop/cart.rb"),
    r#"
module Shop
  class Cart
    def self.total(items)
      File.join("a", "b")
      Pricing.price(items)
    end

    def join(other); end
  end
end
"#,
  );
  write(
    &root.join("lib/shop/pricing.rb"),
    "module Shop\n  module Pricing\n    def self.price(items); end\n  end\nend\n",
  );
  write(
    &root.join("lib/other/pricing.rb"),
    "module Other\n  module Pricing\n    def self.price(items); end\n  end\nend\n",
  );
  tmp
}

fn callee_targets(root: &std::path::Path, symbol: &str, rebuild: bool) -> Vec<(String, String)> {
  let mut args = vec!["callees", symbol, ".", "--json", "--compact"];
  if rebuild {
    args.push("--rebuild");
  }
  let (out, code) = run_in(root, &args);
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let mut targets: Vec<(String, String)> = doc["matches"]
    .as_array()
    .expect("matches array")
    .iter()
    .map(|m| {
      (
        m["target"].as_str().unwrap_or_default().to_string(),
        m["confidence"].as_str().unwrap_or_default().to_string(),
      )
    })
    .collect();
  targets.sort();
  targets
}

#[test]
fn ruby_constant_receiver_binds_only_in_that_scope() {
  // `File.join` names Ruby's `File`, which the project does not define, so
  // it is external — not the project's `Cart#join`, which the name-based
  // passes used to pick. `Pricing` is looked up from the caller's scope
  // outward, so it is `Shop::Pricing`, not `Other::Pricing`.
  let tmp = ruby_scope_receiver_project();
  let root = tmp.path();
  assert_eq!(
    callee_targets(root, "Shop.Cart.total", true),
    vec![
      ("[external] File.join".to_string(), "Exact".to_string()),
      (
        "lib/shop/pricing.rb::Shop::Pricing::price".to_string(),
        "Exact".to_string()
      ),
    ]
  );
  let (out, code) = run_in(
    root,
    &["callers", "Shop.Cart.join", ".", "--json", "--compact"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(
    doc["total"], 0,
    "`File.join` is not a caller of `Cart#join`: {out}"
  );
}

#[test]
fn ruby_absolute_constant_receiver_skips_nearer_scopes() {
  // `::Pricing` names the top-level `Pricing`, even inside `Shop`, where
  // a plain `Pricing` would be `Shop::Pricing`.
  let tmp = ruby_scope_receiver_project();
  let root = tmp.path();
  write(
    &root.join("lib/pricing.rb"),
    "module Pricing\n  def self.price(items); end\nend\n",
  );
  write(
        &root.join("lib/shop/checkout.rb"),
        "module Shop\n  class Checkout\n    def self.run(items)\n      ::Pricing.price(items)\n    end\n  end\nend\n",
    );
  assert_eq!(
    callee_targets(root, "Shop.Checkout.run", true),
    vec![(
      "lib/pricing.rb::Pricing::price".to_string(),
      "Exact".to_string()
    )]
  );
}

#[test]
fn ruby_constant_receiver_found_through_an_include_is_not_external() {
  // Ruby also finds a constant through ancestors: after `include Jekyll`,
  // `Utils` is `Jekyll::Utils`. The lexical lookup misses it, but a scope
  // of that name exists, so the calls stay unresolved instead of wrong
  // externals, also for a method that `Utils` inherits.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/jekyll/utils.rb"),
    r#"
module Jekyll
  class Base
    def self.slugify(s); end
  end

  class Utils < Base
    def self.deep_merge_hashes(a, b); end
  end
end
"#,
  );
  write(
    &root.join("test/helper.rb"),
    r#"
include Jekyll
def merged
  Utils.deep_merge_hashes({}, {})
  Utils.slugify("x")
end
"#,
  );
  assert_eq!(
    callee_targets(root, "merged", true),
    vec![
      (
        "[unresolved] deep_merge_hashes".to_string(),
        "Ambiguous".to_string()
      ),
      ("[unresolved] slugify".to_string(), "Ambiguous".to_string()),
    ]
  );
}

#[test]
fn ruby_module_with_no_extracted_methods_is_a_scope() {
  // `Config` declares a constant and no method, so it encloses no callable.
  // It is still a project scope, so the call stays unresolved instead of a
  // wrong external. (A `class << self` block used to stand in for "no
  // extracted method"; since #85 its methods are extracted.)
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/config.rb"),
    r#"
module Config
  VERSION = "1"
end
def boot
  Config.load
end
"#,
  );
  assert_eq!(
    callee_targets(root, "boot", true),
    vec![("[unresolved] load".to_string(), "Ambiguous".to_string())]
  );
}

#[test]
fn ruby_constant_path_split_across_lines_resolves() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
        &root.join("lib/foo.rb"),
        "module Foo\n  class Bar\n    def self.x(n); end\n  end\nend\ndef go\n  Foo::\n    Bar.x(1)\nend\n",
    );
  assert_eq!(
    callee_targets(root, "go", true),
    vec![("lib/foo.rb::Foo::Bar::x".to_string(), "Exact".to_string())]
  );
}

#[test]
fn impact_shows_the_callers_file_for_an_external_callee() {
  // `[external] Missing::Thing.call` names no file; the text must not
  // read `Missing` as one.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/go.rb"),
    "def go\n  Missing::Thing.call\nend\n",
  );
  let (out, code) = run_in(root, &["impact", "go", ".", "--rebuild"]);
  assert_eq!(code, 0, "{out}");
  let row = out
    .lines()
    .find(|l| l.contains("Missing::Thing.call"))
    .unwrap_or_else(|| panic!("no external row: {out}"));
  assert!(row.contains("(lib/go.rb)"), "{row}");
}

#[test]
fn scope_receiver_binds_only_in_the_callers_language() {
  // A Ruby `User` and a TypeScript `User` are different scopes: the Ruby
  // call stays unresolved instead of binding to the TypeScript method, in
  // a cold build and after an update that adds the TypeScript file.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(&root.join("package.json"), "{\"name\": \"app\"}\n");
  write(&root.join("app/models/user.rb"), "class User\nend\n");
  write(
    &root.join("app/controllers/users_controller.rb"),
    "class UsersController\n  def show\n    User.find(1)\n  end\nend\n",
  );
  let expected = vec![("[unresolved] find".to_string(), "Ambiguous".to_string())];
  assert_eq!(callee_targets(root, "UsersController.show", true), expected);

  write(
    &root.join("app/javascript/models/user.ts"),
    "export class User {\n  static find(id: number) {}\n}\n",
  );
  let incremental = callee_targets(root, "UsersController.show", false);
  let cold = callee_targets(root, "UsersController.show", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert_eq!(cold, expected);
}

#[test]
fn ruby_all_caps_constant_receiver_is_not_a_scope() {
  // An all-caps constant may hold a value (`DEFAULT_PARSER = Parser.new`),
  // so its calls keep the name-based resolution of any other receiver.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
class Parser
  def parse(text); end
end
DEFAULT_PARSER = Parser.new
def run
  DEFAULT_PARSER.parse("x")
end
"#,
  );
  let targets = callee_targets(root, "run", true);
  assert!(
    targets
      .iter()
      .any(|(t, _)| t == "lib/demo.rb::Parser::parse"),
    "expected `DEFAULT_PARSER.parse` to reach `Parser#parse`, got {targets:?}"
  );
}

#[test]
fn incremental_scope_receiver_matches_a_cold_build() {
  // The scope a call names can appear in a later delta without the caller's
  // file changing: the external edge must then resolve as a cold build
  // resolves it.
  let tmp = ruby_scope_receiver_project();
  let root = tmp.path();
  std::fs::remove_file(root.join("lib/shop/pricing.rb")).unwrap();
  std::fs::remove_file(root.join("lib/other/pricing.rb")).unwrap();
  let before = callee_targets(root, "Shop.Cart.total", true);
  assert!(
    before.contains(&("[external] Pricing.price".to_string(), "Exact".to_string())),
    "premise: the project defines no `Pricing` yet: {before:?}"
  );

  write(
    &root.join("lib/shop/pricing.rb"),
    "module Shop\n  module Pricing\n    def self.price(items); end\n  end\nend\n",
  );
  let incremental = callee_targets(root, "Shop.Cart.total", false);
  let cold = callee_targets(root, "Shop.Cart.total", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert!(
    cold.contains(&(
      "lib/shop/pricing.rb::Shop::Pricing::price".to_string(),
      "Exact".to_string()
    )),
    "{cold:?}"
  );
}

#[test]
fn incremental_nearer_scope_matches_a_cold_build() {
  // A resolved edge is retried too: a delta that defines a scope nearer to
  // the caller changes what the receiver names.
  let tmp = ruby_scope_receiver_project();
  let root = tmp.path();
  std::fs::remove_file(root.join("lib/shop/pricing.rb")).unwrap();
  write(
    &root.join("lib/pricing.rb"),
    "module Pricing\n  def self.price(items); end\nend\n",
  );
  let before = callee_targets(root, "Shop.Cart.total", true);
  assert!(
    before.contains(&(
      "lib/pricing.rb::Pricing::price".to_string(),
      "Exact".to_string()
    )),
    "premise: only the top-level `Pricing` is in scope: {before:?}"
  );

  write(
    &root.join("lib/shop/pricing.rb"),
    "module Shop\n  module Pricing\n    def self.price(items); end\n  end\nend\n",
  );
  let incremental = callee_targets(root, "Shop.Cart.total", false);
  let cold = callee_targets(root, "Shop.Cart.total", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert!(
    cold.contains(&(
      "lib/shop/pricing.rb::Shop::Pricing::price".to_string(),
      "Exact".to_string()
    )),
    "{cold:?}"
  );
}

#[test]
fn incremental_removed_scope_matches_a_cold_build() {
  // Deleting the file that declares the scope leaves the caller's file
  // unchanged; its edge must still turn external, as a cold build does.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/config.rb"),
    "module Config\n  VERSION = \"1\"\nend\n",
  );
  write(&root.join("lib/boot.rb"), "def boot\n  Config.load\nend\n");
  let before = callee_targets(root, "boot", true);
  assert_eq!(
    before,
    vec![("[unresolved] load".to_string(), "Ambiguous".to_string())],
    "premise: `Config` is a project scope"
  );

  std::fs::remove_file(root.join("lib/config.rb")).unwrap();
  let incremental = callee_targets(root, "boot", false);
  let cold = callee_targets(root, "boot", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert_eq!(
    cold,
    vec![("[external] Config.load".to_string(), "Exact".to_string())]
  );
}

#[test]
fn incremental_added_module_scope_matches_a_cold_build() {
  // An update that adds a module with no extracted method still declares
  // its scope, so the external edge must turn unresolved, as a cold build
  // makes it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(&root.join("lib/boot.rb"), "def boot\n  Config.load\nend\n");
  let before = callee_targets(root, "boot", true);
  assert_eq!(
    before,
    vec![("[external] Config.load".to_string(), "Exact".to_string())],
    "premise: the project defines no `Config` yet"
  );

  write(
    &root.join("lib/config.rb"),
    "module Config\n  VERSION = \"1\"\nend\n",
  );
  let incremental = callee_targets(root, "boot", false);
  let cold = callee_targets(root, "boot", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert_eq!(
    cold,
    vec![("[unresolved] load".to_string(), "Ambiguous".to_string())]
  );
}

#[test]
fn ruby_scope_reopened_in_two_files_goes_to_pass_c() {
  // `Shop::Pricing` defines `price` in two files, so the scope rule hands
  // both to pass C. Removing one leaves a single callable, which a
  // partial update must bind as a cold build does.
  let tmp = ruby_scope_receiver_project();
  let root = tmp.path();
  write(
    &root.join("lib/shop/pricing_ext.rb"),
    "module Shop\n  module Pricing\n    def self.price(items); end\n  end\nend\n",
  );
  let before = callee_targets(root, "Shop.Cart.total", true);
  assert!(
    !before
      .iter()
      .any(|(t, c)| t.contains("Pricing::price") && c == "Exact"),
    "two candidates are not an exact binding: {before:?}"
  );

  std::fs::remove_file(root.join("lib/shop/pricing_ext.rb")).unwrap();
  let incremental = callee_targets(root, "Shop.Cart.total", false);
  let cold = callee_targets(root, "Shop.Cart.total", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert!(
    cold.contains(&(
      "lib/shop/pricing.rb::Shop::Pricing::price".to_string(),
      "Exact".to_string()
    )),
    "{cold:?}"
  );
}

#[test]
fn ruby_block_calls_attributed_to_enclosing_method() {
  // Ruby blocks (`do ... end`, `{ ... }`) are closures, not separate
  // methods — calls inside them belong to the enclosing method, not to
  // some anonymous block scope. The adapter walker deliberately does NOT
  // bail on `block`/`do_block`, so `each` and `inner` here are both
  // attributed to `outer`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
class Greeter
  def inner
    42
  end
  def outer
    [1, 2, 3].each do |_x|
      inner()
    end
  end
end
"#,
  );
  let (out, code) = run_in(root, &["callers", "inner", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("outer"),
    "expected `outer` (calls `inner()` inside a do_block) to be a caller, got:\n{}",
    out
  );
}

#[test]
fn php_uppercase_self_normalizes_to_lowercase_keyword() {
  // tree-sitter-php's `keyword()` helper aliases case-insensitive matches
  // to the lowercase canonical form, so `SELF::method` parses with the
  // scope text already normalized to `self`. Our adapter relies on that:
  // the late-binding check matches lowercase only. Pin this assumption
  // with three `shared` candidates so the test fails loudly if a future
  // grammar version stops normalizing — the case-mismatched receiver
  // would then escape pass A/B and force `Ambiguous`/`Inferred` instead
  // of `Exact`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("composer.json"), "{}\n");
  write(
    &root.join("src/Demo.php"),
    r#"<?php
class A { public static function shared(): int { return 1; } }
class B { public static function shared(): int { return 2; } }
class Greeter {
    public static function shared(): int { return 0; }
    public static function caller(): int {
        return SELF::shared() + Self::shared() + STATIC::shared();
    }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "caller",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
  let matches = v["matches"].as_array().unwrap();
  let exact_self_resolutions = matches
    .iter()
    .filter(|m| {
      m["target"].as_str() == Some("src/Demo.php::Greeter::shared")
        && m["confidence"].as_str() == Some("Exact")
    })
    .count();
  assert_eq!(
    exact_self_resolutions, 3,
    "all three case variants should resolve Exact to `Greeter::shared`, got:\n{}",
    out
  );
}

#[test]
fn ruby_paren_less_calls_with_args_are_captured() {
  // tree-sitter-ruby 0.23.1 unifies `puts "x"`, `require "y"`, and
  // `log_event :z` into the `call` node kind (no separate `command`
  // grammar). Lock this in: if a future grammar split them out, the
  // adapter would silently drop these and this test fails.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Gemfile"), "source 'https://rubygems.org'\n");
  write(
    &root.join("lib/demo.rb"),
    r#"
def caller_method
  puts "literal arg"
  require "some_lib"
  log_event :start
end
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "caller_method",
      ".",
      "--rebuild",
      "--external",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
  let matches = v["matches"].as_array().unwrap();
  let names: Vec<&str> = matches
    .iter()
    .filter_map(|m| m["target"].as_str())
    .collect();
  for needle in ["puts", "require", "log_event"] {
    assert!(
      names.iter().any(|t| t.contains(needle)),
      "expected paren-less `{}` to be captured as a callee, got:\n{}",
      needle,
      out
    );
  }
}

#[test]
fn cpp_out_of_line_method_signature_keeps_scope() {
  // `int Greeter::greet()` defined out-of-line. The adapter splits the
  // bare name (`greet`, used for symbol lookup) from the qualified name
  // (`Greeter::greet`, used for the rendered signature). The map output
  // must show the scope-qualified form — losing it produced the misleading
  // `int greet()` signature for years before the qname helper landed.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("CMakeLists.txt"),
    "cmake_minimum_required(VERSION 3.10)\nproject(smoke)\n",
  );
  write(
    &root.join("src/demo.cpp"),
    r#"
class Greeter {
public:
    int greet();
};
int Greeter::greet() { return 42; }
"#,
  );
  let out = Command::new(bin())
    .args(["map", "src/demo.cpp"])
    .current_dir(root)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert_eq!(out.status.code(), Some(0));
  let stdout = String::from_utf8_lossy(&out.stdout);
  assert!(
    stdout.contains("Greeter::greet"),
    "expected scope-qualified `Greeter::greet` in signature, got:\n{}",
    stdout
  );
}

#[test]
fn callers_unknown_symbol_returns_error() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub fn a() {}\n");
  let out = Command::new(bin())
    .args(["callers", "nonexistent_sym_xyz", "."])
    .current_dir(root)
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert_eq!(
    out.status.code(),
    Some(2),
    "expected exit 2 for unknown symbol"
  );
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.contains("no symbol matches"),
    "expected hint, got stderr:\n{}",
    stderr
  );
}

// ---------- Per-file invalidation tests ----------
//
// Each of these builds the cache by running a query, mutates a single file,
// re-runs the query (without `--rebuild`), and asserts the in-memory graph
// reflects the change without the user opting into a rebuild. The cache file
// is written to `.ast-bro/deps/graph.bin` under each fixture root.

fn cache_mtime(root: &std::path::Path) -> Option<std::time::SystemTime> {
  std::fs::metadata(root.join(".ast-bro/deps/graph.bin"))
    .ok()?
    .modified()
    .ok()
}

// All per-file invalidation tests below mutate file *content* between the
// prime and re-query steps, with the new size differing from the old.
// Delta detection in `src/search/cache.rs` triggers on mismatched
// `(mtime, size)` and (when only mtime matched) on a content-hash mismatch
// — so a size-bumping edit always fires the delta path regardless of
// filesystem mtime resolution. No explicit sleep needed.

#[test]
fn deps_partial_invalidation_picks_up_new_import() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a; pub mod b;\n");
  write(&root.join("src/a.rs"), "pub fn ping() {}\n");
  write(&root.join("src/b.rs"), "// no imports yet\n");

  // Prime the cache.
  let (out, code) = run_in(root, &["deps", "src/b.rs"]);
  assert_eq!(code, 0, "first deps call failed: {out}");
  let cache_before = cache_mtime(root).expect("cache should exist after first call");

  // Edit b.rs to import a. Bump mtime so delta detection fires reliably.
  write(
    &root.join("src/b.rs"),
    "use crate::a;\npub fn pong() { a::ping(); }\n",
  );

  // Same query without --rebuild should pick up the new edge.
  let (out2, code2) = run_in(root, &["deps", "src/b.rs"]);
  assert_eq!(code2, 0, "second deps call failed: {out2}");
  assert!(
    out2.contains("a.rs"),
    "expected new edge to a.rs after partial invalidation, got:\n{out2}"
  );
  let cache_after = cache_mtime(root).expect("cache should still exist");
  assert!(
    cache_after >= cache_before,
    "cache should have been re-saved after delta",
  );
}

#[test]
fn deps_partial_invalidation_drops_removed_file() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a; pub mod gone;\n");
  write(
    &root.join("src/a.rs"),
    "use crate::gone;\npub fn run() { gone::say(); }\n",
  );
  write(&root.join("src/gone.rs"), "pub fn say() {}\n");

  // Prime + verify the edge exists.
  let (out, _) = run_in(root, &["deps", "src/a.rs"]);
  assert!(out.contains("gone.rs"), "baseline missing gone.rs: {out}");

  // Remove gone.rs and the lib mod declaration so it's truly gone from the index.
  std::fs::remove_file(root.join("src/gone.rs")).unwrap();
  write(&root.join("src/lib.rs"), "pub mod a;\n");

  // Re-query reverse-deps on a.rs — the partial update should have dropped
  // gone.rs entirely; asking reverse-deps for it should error out.
  let (_, code) = run_in(root, &["reverse-deps", "src/gone.rs"]);
  assert_eq!(
    code, 2,
    "removed file should not be part of dep graph anymore"
  );
}

#[test]
fn calls_partial_invalidation_demotes_stale_target() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a; pub mod b;\n");
  write(&root.join("src/a.rs"), "pub fn helper() {}\n");
  write(
    &root.join("src/b.rs"),
    "use crate::a::helper;\npub fn caller() { helper(); }\n",
  );

  // Prime the calls graph.
  let (out, code) = run_in(root, &["callers", "helper", "."]);
  assert_eq!(code, 0, "first callers failed: {out}");
  assert!(out.contains("caller"), "baseline missing caller: {out}");

  // Rename helper -> renamed in a.rs; b.rs's edge to helper now points to
  // a qn that doesn't exist anymore. The partial path demotes it to Bare.
  write(&root.join("src/a.rs"), "pub fn renamed() {}\n");

  // After invalidation, `helper` no longer matches any callable — query
  // for it should now fail (the qn is gone from symbol_table).
  let (_, code2) = run_in(root, &["callers", "helper", "."]);
  assert_eq!(
    code2, 2,
    "helper should be unknown after rename; got exit {code2}"
  );

  // The renamed function should be discoverable.
  let (out3, code3) = run_in(root, &["callers", "renamed", "."]);
  assert_eq!(code3, 0, "renamed lookup failed: {out3}");
}

/// A Rust struct literal, a TS `new` and a JS `new`, each in another file than
/// its type. All three constructions resolve to the type's qn, not to a
/// callable. The JS pair has a directory of its own: from a JS file beside
/// `web/a.ts`, `./a` resolves to the `.ts`.
fn construction_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a;\npub mod b;\n");
  write(&root.join("src/a.rs"), "pub struct Foo { pub x: u8 }\n");
  write(
    &root.join("src/b.rs"),
    "use crate::a::Foo;\npub fn make() -> Foo { Foo { x: 1 } }\n",
  );
  write(&root.join("web/a.ts"), "export class Bar {}\n");
  write(
    &root.join("web/b.ts"),
    "import { Bar } from \"./a\"\nexport function build() { return new Bar() }\n",
  );
  write(&root.join("js/a.js"), "export class Baz {}\n");
  write(
    &root.join("js/b.js"),
    "import { Baz } from \"./a\"\nexport function create() { return new Baz() }\n",
  );
  tmp
}

#[test]
fn a_resolved_construction_counts_for_its_own_type_only() {
  // `make` constructs `a::Foo` and `build` constructs `a.ts`'s `Bar`, each
  // through its import. Another module's type of the same name is not
  // constructed, though the names match.
  let tmp = construction_project();
  let root = tmp.path();
  write(
    &root.join("src/lib.rs"),
    "pub mod a;\npub mod b;\npub mod c;\n",
  );
  write(&root.join("src/c.rs"), "pub struct Foo { pub y: u8 }\n");
  write(&root.join("web/c.ts"), "export class Bar {}\n");
  for (target, constructor) in [("src/a.rs:Foo", "make"), ("web/a.ts:Bar", "build")] {
    let (out, code) = run_in(root, &["callers", target, ".", "--rebuild"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(constructor), "{target}: {out}");
  }
  for target in ["src/c.rs:Foo", "web/c.ts:Bar"] {
    let (out, code) = run_in(root, &["callers", target, "."]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("# 0 caller(s)"), "{target}: {out}");
  }
}

#[test]
fn a_construction_resolved_to_a_shared_function_qn_still_matches_by_name() {
  // `B\Plain` is a class and a function of one qn. When a `new Plain()`
  // resolves to that qn, it may have named the function, so it is not
  // evidence of the class alone: it keeps the name match, as on `main`, and
  // `A\Plain` still lists it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("A/Foo.php"),
    "<?php\nnamespace App\\A;\nclass Plain {}\n",
  );
  write(
    &root.join("B/Foo.php"),
    "<?php\nnamespace App\\B;\nclass Plain {}\nfunction Plain() {}\n",
  );
  write(
    &root.join("use.php"),
    "<?php\nuse App\\A\\Plain;\nfunction make() { return new Plain(); }\n",
  );
  let (out, code) = run_in(root, &["callers", "A/Foo.php:Plain", ".", "--rebuild"]);
  assert_eq!(code, 0, "{out}");
  assert!(out.contains("make"), "{out}");
}

#[test]
fn an_import_bound_rust_tuple_struct_keeps_its_callers() {
  // `TFoo(3)` is a call resolved to the type through the import. It reaches
  // `callers`, `impact` and `trace` through the function side, which stays
  // open for a Rust type (only a Go or Elixir literal's type is a type
  // alone).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a;\npub mod b;\n");
  write(&root.join("src/a.rs"), "pub struct TFoo(pub i32);\n");
  write(
    &root.join("src/b.rs"),
    "use crate::a::TFoo;\npub fn other2() -> TFoo { TFoo(3) }\n",
  );
  let (out, code) = run_in(root, &["callers", "TFoo", ".", "--rebuild"]);
  assert_eq!(code, 0, "{out}");
  assert!(out.contains("other2"), "callers: {out}");
  let (out, code) = run_in(root, &["impact", "TFoo", "."]);
  assert_eq!(code, 0, "{out}");
  assert!(out.contains("other2"), "impact: {out}");
  let (out, code) = run_in(root, &["trace", "other2", "TFoo", "."]);
  assert_eq!(code, 0, "trace: {out}");
  assert!(out.contains("(1 hop)"), "trace: {out}");
}

#[test]
fn incremental_update_keeps_constructions_of_types() {
  // Step 8 of `apply_delta_to_calls` checked `Resolved` targets against the
  // callables alone, so after any change it took every construction for one
  // of a deleted type and demoted it, in every file, until `--rebuild`
  // (#128). Java and C# `new` resolve to the constructor, a callable, and
  // were never affected.
  let tmp = construction_project();
  let root = tmp.path();
  let rust = vec![("src/a.rs::Foo".to_string(), "Exact".to_string())];
  let ts = vec![("web/a.ts::Bar".to_string(), "Exact".to_string())];
  let js = vec![("js/a.js::Baz".to_string(), "Exact".to_string())];
  assert_eq!(callee_targets(root, "make", true), rust, "premise");
  assert_eq!(callee_targets(root, "build", false), ts, "premise");
  assert_eq!(callee_targets(root, "create", false), js, "premise");

  // A new file that has nothing to do with any of the types.
  write(&root.join("src/z.rs"), "pub fn z() {}\n");
  assert_eq!(
    callee_targets(root, "make", false),
    rust,
    "after an added file"
  );
  assert_eq!(
    callee_targets(root, "build", false),
    ts,
    "after an added file"
  );
  assert_eq!(
    callee_targets(root, "create", false),
    js,
    "after an added file"
  );

  // An edit to the constructing file itself.
  write(
    &root.join("src/b.rs"),
    "use crate::a::Foo;\n\npub fn make() -> Foo { Foo { x: 2 } }\n",
  );
  assert_eq!(callee_targets(root, "make", false), rust, "after an edit");
  assert_eq!(callee_targets(root, "build", false), ts, "after an edit");
  assert_eq!(callee_targets(root, "create", false), js, "after an edit");

  assert_eq!(
    callee_targets(root, "make", true),
    rust,
    "a cold build of the same content"
  );
}

#[test]
fn incremental_update_demotes_a_construction_of_a_deleted_type() {
  // Types count as targets only while they exist: step 3 drops a changed
  // file's types before step 8 runs, so a struct that is gone takes its
  // constructions' target with it. The construction itself stays, by name,
  // as an unresolved call site. (A cold build still names `src/a.rs::Foo`
  // here, from the import alone: #127.)
  let tmp = construction_project();
  let root = tmp.path();
  assert_eq!(
    callee_targets(root, "make", true),
    vec![("src/a.rs::Foo".to_string(), "Exact".to_string())],
    "premise"
  );

  write(&root.join("src/a.rs"), "pub struct Renamed { pub x: u8 }\n");
  assert_eq!(
    callee_targets(root, "make", false),
    vec![("[unresolved] Foo".to_string(), "Ambiguous".to_string())],
    "a deleted struct's construction keeps no target, and is still listed"
  );
}

#[test]
fn calls_partial_invalidation_picks_up_new_caller() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod a;\n");
  write(
    &root.join("src/a.rs"),
    "pub fn helper() {}\npub fn first() { helper(); }\n",
  );

  // Prime — `helper` has one caller.
  let (out, _) = run_in(root, &["callers", "helper", "."]);
  assert!(out.contains("first"), "baseline missing first: {out}");
  assert!(
    !out.contains("second"),
    "second should not exist yet: {out}"
  );

  // Add a second caller in the same file.
  write(
    &root.join("src/a.rs"),
    "pub fn helper() {}\npub fn first() { helper(); }\npub fn second() { helper(); }\n",
  );

  let (out2, code2) = run_in(root, &["callers", "helper", "."]);
  assert_eq!(code2, 0, "second callers failed: {out2}");
  assert!(
    out2.contains("first") && out2.contains("second"),
    "expected both first and second after partial invalidation, got:\n{out2}"
  );
}

#[test]
fn rust_callers_on_struct_finds_struct_literal_construction() {
  // `Foo { .. }` literal syntax goes through `_call_site_from_struct`
  // (struct_expression), unlike the receiver-based `Foo.method()` path
  // covered above.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"
pub struct Config { pub debug: bool }

pub fn load_config() -> Config {
    Config { debug: false }
}
"#,
  );
  let (out, code) = run_in(root, &["callers", "Config", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("construction(s)"),
    "expected constructions group, got:\n{}",
    out
  );
  assert!(
    out.contains("load_config"),
    "expected `load_config` (constructs Config via struct literal), got:\n{}",
    out
  );
}

#[test]
fn callers_tests_flag_reaches_tests_through_production_intermediate() {
  // tests/it_test.rs::t → wrapper (production) → target. With `--tests`
  // the depth-1 hop fails the filter, but the traversal must still pass
  // through it so the depth-2 test caller is found: the predicate gates
  // output, not reachability.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn target() {}\npub fn wrapper() { target(); }\n",
  );
  write(
    &root.join("tests/it_test.rs"),
    "use x::wrapper;\n#[test]\nfn t() { wrapper(); }\n",
  );
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "target",
      ".",
      "--depth",
      "2",
      "--tests",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("it_test.rs") && out.contains("depth=2"),
    "expected the depth-2 test caller reached through a non-test intermediate, got:\n{}",
    out
  );
  assert!(
    !out.contains("wrapper ") && !out.contains("src/lib.rs:"),
    "wrapper (non-test) must not be reported under --tests, got:\n{}",
    out
  );
}

// ---------------------------------------------------------------------------
// Issue #31 — a same-name method in the calling file must not shadow an
// explicit receiver, and `callers` must surface call sites the resolver
// could not attribute instead of silently dropping them.
// ---------------------------------------------------------------------------

/// vlsi's minimal reproduction: `Caller` declares its own `getCtx()` while
/// `viaChain()` calls `connection.getCtx().getPrefs().forDate()`. The head
/// of the chain has an explicit receiver (`connection`), so pass A must not
/// bind it to the local `getCtx` — and the rest of the chain must keep
/// resolving.
fn issue31_fixture(root: &std::path::Path) {
  write(
        &root.join("pom.xml"),
        "<project><modelVersion>4.0.0</modelVersion><groupId>x</groupId><artifactId>x</artifactId><version>0.0.0</version></project>\n",
    );
  write(
        &root.join("src/main/java/com/example/api/Prefs.java"),
        "package com.example.api;\npublic class Prefs {\n  public boolean forDate() { return true; }\n}\n",
    );
  write(
        &root.join("src/main/java/com/example/api/Ctx.java"),
        "package com.example.api;\npublic class Ctx {\n  private final Prefs prefs = new Prefs();\n  public Prefs getPrefs() { return prefs; }\n}\n",
    );
  write(
        &root.join("src/main/java/com/example/api/Conn.java"),
        "package com.example.api;\npublic class Conn {\n  private final Ctx ctx = new Ctx();\n  public Ctx getCtx() { return ctx; }\n}\n",
    );
  write(
    &root.join("src/main/java/com/example/impl/Caller.java"),
    r#"package com.example.impl;

import com.example.api.Conn;
import com.example.api.Ctx;

public class Caller {
  private final Conn connection = new Conn();

  protected Ctx getCtx() {
    return connection.getCtx();
  }

  public boolean viaChain() {
    return connection.getCtx().getPrefs().forDate();
  }
}
"#,
  );
}

#[test]
fn java_local_homonym_does_not_shadow_explicit_receiver() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  issue31_fixture(root);

  // The chain head `connection.getCtx()` must not be claimed by the local
  // `Caller::getCtx` with Exact confidence, and the mid-chain `getPrefs`
  // must keep resolving to `Ctx::getPrefs`.
  // Asserted over JSON, not rendered text: a text `contains` check for
  // "Caller::getCtx  (Exact)" passes the moment the renderer changes its
  // column spacing, which would hide the very regression this pins.
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "viaChain",
      ".",
      "--rebuild",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "callees exited non-zero: {}", out);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let matches = doc["matches"].as_array().expect("matches array");
  assert!(
    !matches.iter().any(|m| {
      m["target"]
        .as_str()
        .unwrap_or("")
        .ends_with("Caller::getCtx")
        && m["confidence"] == "Exact"
    }),
    "local homonym must not claim the explicit-receiver call as Exact, got:\n{}",
    out
  );
  assert!(
    matches
      .iter()
      .any(|m| m["target"].as_str().unwrap_or("").contains("Ctx::getPrefs")),
    "mid-chain link should still resolve, got:\n{}",
    out
  );

  // And the mid-chain caller relationship is visible from the other side.
  let (out, code) = run_in(root, &["callers", "getPrefs", "."]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("viaChain"),
    "expected viaChain as a caller of getPrefs, got:\n{}",
    out
  );
}

#[test]
fn callers_surfaces_unattributed_call_sites() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  issue31_fixture(root);

  // `forDate` is called at the end of a chain whose receiver type is not
  // statically known to the resolver; the edge stays unattributed. It must
  // still show up in `callers` output instead of reading as "0 callers".
  let (out, code) = run_in(root, &["callers", "forDate", ".", "--rebuild"]);
  assert_eq!(code, 0, "callers exited non-zero: {}", out);
  assert!(
    out.contains("unresolved call site(s)") && out.contains("viaChain"),
    "expected the unattributed call site in viaChain to be surfaced, got:\n{}",
    out
  );

  // JSON carries the same information under `unattributed`.
  let (out, code) = run_in(root, &["callers", "forDate", ".", "--json", "--compact"]);
  assert_eq!(code, 0);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let unattributed = doc["unattributed"].as_array().expect("unattributed array");
  assert_eq!(unattributed.len(), 1, "one unattributed site, got: {}", out);
  assert!(
    unattributed[0]["source"]
      .as_str()
      .unwrap_or("")
      .contains("viaChain"),
    "unattributed source should be viaChain, got: {}",
    out
  );
  assert_eq!(doc["unattributed_hidden"], 0, "{}", out);

  // With --hide-ambiguous the sites leave the list but the count stays in
  // the body — JSON consumers (MCP especially) have no stderr to read the
  // note from.
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "forDate",
      ".",
      "--hide-ambiguous",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["unattributed"].as_array().unwrap().len(), 0, "{}", out);
  assert_eq!(
    doc["unattributed_hidden"], 1,
    "hidden count must survive in the JSON body: {}",
    out
  );
}

// ---------------------------------------------------------------------------
// Issue #32 — a capped result must be distinguishable from a complete one.
// ---------------------------------------------------------------------------

#[test]
fn callers_limit_reports_true_total() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
        &root.join("src/lib.rs"),
        "pub fn target() {}\npub fn a() { target(); }\npub fn b() { target(); }\npub fn c() { target(); }\n",
    );

  let (out, code) = run_in(
    root,
    &["callers", "target", ".", "--limit", "1", "--rebuild"],
  );
  assert_eq!(code, 0, "{out}");
  assert!(
    out.contains("# 3 caller(s)") && out.contains("showing 1") && out.contains("--limit"),
    "header must carry the true total and the flag that lifts the cap:\n{out}"
  );

  let (out, code) = run_in(
    root,
    &[
      "callers",
      "target",
      ".",
      "--limit",
      "1",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["total"], 3, "json total must be pre-limit: {out}");
  assert_eq!(doc["truncated"], true);
  assert_eq!(doc["matches"].as_array().unwrap().len(), 1);
}

#[test]
fn callers_depth_cutoff_reports_frontier() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn target() {}\npub fn mid() { target(); }\npub fn top() { mid(); }\n",
  );
  // depth 1 stops at `mid`, which still has an incoming edge from `top`:
  // the JSON must say the walk stopped, not the graph.
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "target",
      ".",
      "--depth",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0);
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["frontier_truncated"], true, "{out}");

  // depth 2 exhausts the graph — the flag must clear.
  let (out, _) = run_in(
    root,
    &[
      "callers",
      "target",
      ".",
      "--depth",
      "2",
      "--json",
      "--compact",
    ],
  );
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["frontier_truncated"], false, "{out}");
}

#[test]
fn callees_limit_is_available_and_reported() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn x() {}\npub fn y() {}\npub fn z() {}\npub fn top() { x(); y(); z(); }\n",
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "top",
      ".",
      "--depth",
      "2",
      "--limit",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["total"], 3, "{out}");
  assert_eq!(doc["truncated"], true);
}

#[test]
fn callers_limit_bounds_the_unattributed_section_too() {
  // The unattributed section has its own UNATTRIBUTED_SAMPLE (25) cap,
  // which --limit can only *lower*: `min(--limit, 25)`. A capped query
  // must not be followed by an unbounded list, but raising --limit past 25
  // doesn't widen this section either (review finding on issue #31/#32).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  // Three call sites in lib.rs whose receivers can't be typed; the
  // homonym in other.rs is in lib.rs's dep closure, so pass C keeps
  // both candidates and every site stays honestly Ambiguous —
  // unattributed from T.target's point of view.
  write(
    &root.join("src/lib.rs"),
    "pub mod other;\npub struct T;\nimpl T { pub fn target(&self) {} }\n\
         pub fn direct1<X>(t: &X) { t.target(); }\n\
         pub fn direct2<X>(t: &X) { t.target(); }\n\
         pub fn direct3<X>(t: &X) { t.target(); }\n",
  );
  write(
    &root.join("src/other.rs"),
    "pub struct U;\nimpl U { pub fn target(&self) {} }\n",
  );

  let (out, code) = run_in(
    root,
    &[
      "callers",
      "T.target",
      ".",
      "--limit",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let shown = doc["unattributed"].as_array().unwrap().len();
  let total = doc["unattributed_total"].as_u64().unwrap() as usize;
  // The fixture exists to exercise the budget: if the resolver ever
  // starts attributing these sites, this must fail loudly, not pass
  // vacuously with an empty section.
  assert!(
    total >= 2,
    "fixture must yield enough unattributed sites to exercise truncation: {out}"
  );
  assert!(
    shown <= 1,
    "unattributed section must respect the remaining --limit budget: {out}"
  );
  assert_eq!(doc["unattributed_truncated"], true, "{out}");
}

#[test]
fn parameter_named_parent_is_not_self_like() {
  // `parent`/`static` are PHP scope keywords that the PHP adapter already
  // strips before the resolver sees them; as bare receiver strings they
  // are ordinary variable names and must NOT get same-file Exact binding.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("pyproject.toml"),
    "[project]\nname=\"x\"\nversion=\"0\"\n",
  );
  write(
    &root.join("tree.py"),
    r#"class Node:
    def add_child(self, c):
        pass

    def attach(self, parent):
        parent.add_child(self)

    def attach_static(self, static):
        static.add_child(self)

class Other:
    def add_child(self, c):
        pass
"#,
  );
  // Pin that both call sites are actually reported before checking their
  // labels — a resolver that dropped them entirely would also contain no
  // "(Exact)", passing the label check vacuously.
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "Node.add_child",
      ".",
      "--rebuild",
      "--json",
      "--compact",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(
    doc["unattributed_total"], 2,
    "both keyword-named-receiver sites must be reported: {out}"
  );
  for site in doc["unattributed"].as_array().unwrap() {
    assert_ne!(
      site["confidence"], "Exact",
      "receivers named `parent`/`static` must not bind Exact: {out}"
    );
  }

  let (out, code) = run_in(root, &["callers", "Node.add_child", "."]);
  assert_eq!(code, 0, "{out}");
  assert!(
    !out.contains("(Exact)"),
    "receivers named `parent`/`static` must not bind Exact to a same-file homonym:\n{out}"
  );
}

// ---------------------------------------------------------------------------
// PR #38 review — frontier reporting on the callees one-hop path, and the
// --limit budget applied to type-caller groups.
// ---------------------------------------------------------------------------

#[test]
fn callees_depth1_reports_frontier_in_json() {
  // a → b → c: at the default depth 1, `callees a` shows only b, and the
  // JSON flag must say the walk stopped with edges left (b calls c).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn c() {}\npub fn b() { c(); }\npub fn a() { b(); }\n",
  );
  let (out, code) = run_in(
    root,
    &["callees", "a", ".", "--json", "--compact", "--rebuild"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(
    doc["frontier_truncated"], true,
    "depth-1 one-hop path must still report the frontier: {out}"
  );

  // A leaf callee (c calls nothing): flag stays false.
  let (out, code) = run_in(root, &["callees", "b", ".", "--json", "--compact"]);
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["frontier_truncated"], false, "{out}");
}

#[test]
fn hide_external_frontier_counts_only_visible_continuations() {
  // `frontier_truncated` is the promise that raising --depth shows more.
  // Under --hide-external an external continuation is not more to see, so
  // counting one makes the promise false — on both the depth-1 fast path
  // and the deeper walk, which used to compute the flag before applying
  // the filter.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub mod a;\npub mod b;\npub mod c;\n",
  );
  write(
    &root.join("src/a.rs"),
    "use crate::b;\npub fn a() { b::b(); }\n",
  );
  write(
    &root.join("src/b.rs"),
    "use crate::c;\npub fn b() { c::c(); }\n",
  );
  // `c`'s only outgoing call leaves the project.
  write(
    &root.join("src/c.rs"),
    "pub fn c() { some_external_thing(); }\n",
  );

  let frontier = |args: &[&str]| -> bool {
    let (out, code) = run_in(root, args);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
    doc["frontier_truncated"].as_bool().expect("frontier flag")
  };

  // Depth-1 fast path: one hop from `b` is `c`, whose continuation is
  // external.
  assert!(
    frontier(&[
      "callees",
      "b",
      ".",
      "--depth",
      "1",
      "--json",
      "--compact",
      "--rebuild"
    ]),
    "the external continuation is real when externals are shown"
  );
  assert!(
    !frontier(&[
      "callees",
      "b",
      ".",
      "--depth",
      "1",
      "--hide-external",
      "--json",
      "--compact"
    ]),
    "with externals hidden, raising --depth would show nothing new"
  );

  // Deeper walk: the depth-2 cap lands on `c`, same asymmetry.
  assert!(frontier(&[
    "callees",
    "a",
    ".",
    "--depth",
    "2",
    "--json",
    "--compact"
  ]));
  assert!(!frontier(&[
    "callees",
    "a",
    ".",
    "--depth",
    "2",
    "--hide-external",
    "--json",
    "--compact"
  ]));

  // A resolved continuation past the cap still counts with externals
  // hidden — the fix must not silence the flag wholesale.
  assert!(
    frontier(&[
      "callees",
      "a",
      ".",
      "--depth",
      "1",
      "--hide-external",
      "--json",
      "--compact"
    ]),
    "b → c is a visible continuation beyond depth 1"
  );
}

#[test]
fn callers_limit_bounds_type_groups_too() {
  // A trait with three implementors and three construction sites: --limit 2
  // must bound the *combined* display, with true totals in the JSON.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub trait Widget { fn go(&self); }\n\
         pub struct A; impl Widget for A { fn go(&self) {} }\n\
         pub struct B; impl Widget for B { fn go(&self) {} }\n\
         pub struct C; impl Widget for C { fn go(&self) {} }\n",
  );
  let (out, code) = run_in(
    root,
    &[
      "callers",
      "Widget",
      ".",
      "--limit",
      "2",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let group = &doc["types"][0];
  let impls_shown = group["implementations"].as_array().unwrap().len();
  let impls_total = group["implementations_total"].as_u64().unwrap() as usize;
  assert_eq!(impls_total, 3, "true total must survive truncation: {out}");
  assert!(
    impls_shown <= 2,
    "type-group rows must respect --limit (got {impls_shown}): {out}"
  );
  assert_eq!(group["truncated"], true, "{out}");
  assert_eq!(
    doc["truncated"], true,
    "top-level truncated must reflect the combined shown count: {out}"
  );

  // Text: the section header carries the true total plus a showing note.
  let (out, code) = run_in(root, &["callers", "Widget", ".", "--limit", "2"]);
  assert_eq!(code, 0, "{out}");
  assert!(
    out.contains("3 implementation(s)") && out.contains("showing 2"),
    "capped section must say so:\n{out}"
  );
}

#[test]
fn qualified_receiver_does_not_rebind_to_local_homonym() {
  // `other::Type::method()` explicitly names another scope's `Type`;
  // a same-file `Type` with the same terminal name must not claim the
  // edge as Exact (PR #38 review: no terminal-segment fallback).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub mod other;\npub struct Type;\nimpl Type { pub fn method() {} }\n\
         pub fn caller() { crate::other::Type::method(); }\n",
  );
  write(
    &root.join("src/other.rs"),
    "pub struct Type;\nimpl Type { pub fn method() {} }\n",
  );
  let (out, code) = run_in(
    root,
    &["callees", "caller", ".", "--json", "--compact", "--rebuild"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let exact_to_local = doc["matches"].as_array().unwrap().iter().any(|m| {
    m["confidence"] == "Exact"
      && m["target"].as_str().unwrap_or("").contains("src/lib.rs")
      && m["target"].as_str().unwrap_or("").contains("method")
  });
  assert!(
    !exact_to_local,
    "qualified receiver must not bind Exact to the same-file homonym: {out}"
  );
}

#[test]
fn type_qualified_call_resolves_to_the_callers_lexical_scope() {
  // Two modules each declare `Foo::method`. An unqualified `Foo::method()`
  // inside `mod a` means a's Foo — never whichever suffix match came
  // first — and a caller outside both scopes must get an honest
  // non-Exact edge instead of an arbitrary pick.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub struct Foo;
    impl Foo { pub fn method() {} }
    pub fn caller_in_a() { Foo::method(); }
}
pub mod b {
    pub struct Foo;
    impl Foo { pub fn method() {} }
}
pub fn caller_outside() { Foo::method(); }
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "caller_in_a",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  assert!(
    m["target"]
      .as_str()
      .unwrap_or("")
      .contains("::a::Foo::method"),
    "must bind to the enclosing scope's Foo, got: {out}"
  );

  let (out, code) = run_in(
    root,
    &["callees", "caller_outside", ".", "--json", "--compact"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let outside_exact = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .any(|m| m["confidence"] == "Exact");
  assert!(
    !outside_exact,
    "a caller outside both scopes must not get an arbitrary Exact pick: {out}"
  );
}

#[test]
fn single_same_file_decoy_does_not_bind_exact() {
  // Same rule as above with only ONE same-file candidate: a lone
  // `Foo::method` in a sibling module must not get same-file Exact
  // binding just for being alone — the caller's scope does not enclose
  // it, so the edge defers to pass B/C.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod b {
    pub struct Foo;
    impl Foo { pub fn method() {} }
}
pub fn caller_outside() { Foo::method(); }
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "caller_outside",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let decoy_exact = doc["matches"].as_array().unwrap().iter().any(|m| {
    m["confidence"] == "Exact"
      && m["target"]
        .as_str()
        .unwrap_or("")
        .contains("::b::Foo::method")
  });
  assert!(
    !decoy_exact,
    "a single same-file decoy in a sibling module must not bind Exact: {out}"
  );
}

#[test]
fn rust_self_relative_receiver_prefixes_resolve_against_caller_scope() {
  // `crate::a::Foo::method()`, `self::Foo::method()`, and
  // `super::Foo::method()` never match a qn textually (qns start with
  // the file path). Each must resolve against the caller's scope chain
  // by anchored equality and bind Exact to `a`'s Foo — not fall through
  // as ambiguous, and never bind `b`'s decoy.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub struct Foo;
    impl Foo { pub fn method() {} }
    pub fn via_self() { self::Foo::method(); }
    pub mod deep {
        pub fn via_super() { super::Foo::method(); }
    }
}
pub mod b {
    pub struct Foo;
    impl Foo { pub fn method() {} }
}
pub fn via_crate() { crate::a::Foo::method(); }
"#,
  );
  for (caller, first) in [
    ("via_crate", true),
    ("via_self", false),
    ("via_super", false),
  ] {
    let mut args = vec!["callees", caller, ".", "--json", "--compact"];
    if first {
      args.push("--rebuild");
    }
    let (out, code) = run_in(root, &args);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
    let m = &doc["matches"][0];
    assert_eq!(
      m["confidence"], "Exact",
      "{caller} must bind Exact via its scope chain: {out}"
    );
    assert!(
      m["target"]
        .as_str()
        .unwrap_or("")
        .contains("::a::Foo::method"),
      "{caller} must bind a's Foo, not b's: {out}"
    );
  }
}

#[test]
fn super_prefix_skips_the_callers_own_scope() {
  // An ancestor decoy: `deep` declares its own `Foo::method`, but
  // `super::Foo::method()` from inside `deep` means the *parent*'s Foo.
  // The walk must skip the caller's own level, not bind the first
  // anchored match it finds on the way up.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub struct Foo;
    impl Foo { pub fn method() {} }
    pub mod deep {
        pub struct Foo;
        impl Foo { pub fn method() {} }
        pub fn via_super() { super::Foo::method(); }
    }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "via_super",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    target.contains("::a::Foo::method") && !target.contains("::deep::"),
    "super:: must bind the parent's Foo, not the caller-level decoy: {out}"
  );
}

#[test]
fn multi_level_super_chain_binds_the_right_ancestor() {
  // `super::super::helper()` arrives with receiver "super::super" — the
  // last keyword has no trailing `::`, so a prefix-only strip loop leaves
  // a literal "super" segment behind and the lookup can never match. The
  // chain must count both levels and bind the grandparent's helper, not
  // fall through, and not bind either decoy on the way up.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub fn helper() {}
pub mod a {
    pub fn helper() {}
    pub mod deep {
        pub fn helper() {}
        pub fn two_level() { super::super::helper(); }
    }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "two_level",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    target.ends_with("src/lib.rs::helper"),
    "super::super must bind the crate-root helper, not a::helper or deep::helper: {out}"
  );
}

#[test]
fn bare_crate_prefix_binds_the_root_not_the_callers_scope() {
  // `crate::helper()` from inside `mod a` names the crate-root helper.
  // The receiver arrives as the single keyword "crate" — it must take
  // the anchored walk, not self-like sibling preference, which would
  // hand the edge to `a::helper` tagged Exact.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub fn helper() {}
pub mod a {
    pub fn helper() {}
    pub fn via_crate() { crate::helper(); }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "via_crate",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    target.ends_with("src/lib.rs::helper"),
    "crate:: must bind the root helper, not the caller-scope sibling: {out}"
  );
}

#[test]
fn scope_keywords_do_not_promote_a_single_match_from_a_ruled_out_scope() {
  // `crate::helper()` names `src/lib.rs::helper`, which does not exist —
  // the only `helper` lives in a sibling module the keyword explicitly
  // rules out. Pass B's single-global-match promotion must not claim it
  // Exact (pass A already declines); the edge defers to pass C, whose
  // dep filter can at most call it Inferred. Same for a bare `super::`
  // whose parent scope lacks the name.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub fn helper() {}
    pub fn via_crate() { crate::helper(); }
}
pub mod b {
    pub mod deep {
        pub fn via_super() { super::sibling_only(); }
    }
}
pub mod c {
    pub fn sibling_only() {}
}
"#,
  );
  for (caller, first) in [("via_crate", true), ("via_super", false)] {
    let mut args = vec!["callees", caller, ".", "--json", "--compact"];
    if first {
      args.push("--rebuild");
    }
    let (out, code) = run_in(root, &args);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
    let any_exact = doc["matches"]
      .as_array()
      .unwrap()
      .iter()
      .any(|m| m["confidence"] == "Exact");
    assert!(
      !any_exact,
      "{caller}: a single match in a scope the keyword rules out must not bind Exact: {out}"
    );
  }
}

#[test]
fn bare_super_prefix_binds_the_parent_not_the_callers_scope() {
  // `super::helper()` from inside `a::deep` names the *parent* module's
  // helper. Sibling preference would bind the caller-level decoy
  // `deep::helper` — the walk must skip the caller's own scope.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub fn helper() {}
    pub mod deep {
        pub fn helper() {}
        pub fn via_super() { super::helper(); }
    }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "via_super",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    target.contains("::a::helper") && !target.contains("::deep::"),
    "super:: must bind the parent's helper, not the caller-level decoy: {out}"
  );
}

#[test]
fn crate_prefix_anchors_at_the_file_root_only() {
  // `crate::a::Foo` from inside `a::deep` must anchor at the file root —
  // an intermediate scope declaring the same `a::Foo` path (here,
  // `a::deep::a::Foo`) must not shadow it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    r#"pub mod a {
    pub struct Foo;
    impl Foo { pub fn method() {} }
    pub mod deep {
        pub mod a {
            pub struct Foo;
            impl Foo { pub fn method() {} }
        }
        pub fn via_crate() { crate::a::Foo::method(); }
    }
}
"#,
  );
  let (out, code) = run_in(
    root,
    &[
      "callees",
      "via_crate",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let m = &doc["matches"][0];
  assert_eq!(m["confidence"], "Exact", "{out}");
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    target.contains("src/lib.rs::a::Foo::method") && !target.contains("::deep::"),
    "crate:: must bind the file-root path, not an intermediate decoy: {out}"
  );
}

// ---------------------------------------------------------------------------
// PR #38 review round 2 — the unattributed section must be usable on common
// method names, and `callees` must report truncation on stdout.
// ---------------------------------------------------------------------------

/// Five project types each declaring `close()`, plus call sites on receivers
/// of unknowable type. The shape of `PgConnection.close` on pgjdbc (39
/// declarers, 1124 sites) and `CliError.new` in this repo (9, 1020).
fn many_declarers_fixture(root: &std::path::Path) {
  write(&root.join("pom.xml"), "<project/>\n");
  for t in ["Conn", "Stream", "Blob", "Cursor", "Socket"] {
    write(
      &root.join(format!("src/{t}.java")),
      &format!("public class {t} {{ public void close() {{}} }}\n"),
    );
  }
  write(
    &root.join("src/Use.java"),
    "public class Use {\n  void a(Object os) { os.close(); }\n  \
         void b(Object lo) { lo.close(); }\n  \
         void c(Object connection) { connection.close(); }\n}\n",
  );
}

#[test]
fn unattributed_section_collapses_when_the_name_does_not_discriminate() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  many_declarers_fixture(root);

  let (out, code) = run_in(root, &["callers", "Conn.close", ".", "--rebuild"]);
  assert_eq!(code, 0, "{out}");
  // The count is still reported — dropping it would undercount a rename
  // (issue #31) — but with the reason attached and no rows, because every
  // site names all five `close` declarations equally.
  assert!(
    out.contains("declared by 5 symbols"),
    "header must carry the reason:\n{out}"
  );
  assert!(
    !out.contains("recv=os"),
    "rows must be withheld for a non-discriminating name:\n{out}"
  );

  let (out, code) = run_in(root, &["callers", "Conn.close", ".", "--json", "--compact"]);
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert!(
    doc["unattributed_total"].as_u64().unwrap() >= 3,
    "the sites are still counted: {out}"
  );
  assert_eq!(doc["unattributed_declarers"], 5, "{out}");
  assert_eq!(doc["unattributed_suppressed"], true, "{out}");
  assert_eq!(
    doc["unattributed"].as_array().unwrap().len(),
    0,
    "a machine consumer must not receive rows it cannot attribute: {out}"
  );
}

#[test]
fn unattributed_rows_carry_the_receiver_when_the_name_is_specific() {
  // One declarer, so the sites are real evidence — and each row shows the
  // receiver as written, which is the only triage signal available without
  // type inference.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pom.xml"), "<project/>\n");
  write(
    &root.join("src/Prefs.java"),
    "public class Prefs { public void prefersJavaTime() {} }\n",
  );
  write(
    &root.join("src/Use.java"),
    "public class Use { void a(Object cfg) { cfg.prefersJavaTime(); } }\n",
  );

  let (out, code) = run_in(root, &["callers", "prefersJavaTime", ".", "--rebuild"]);
  assert_eq!(code, 0, "{out}");
  assert!(
    out.contains("unresolved call site(s) naming") && out.contains("recv=cfg"),
    "a discriminating name keeps its rows, receiver included:\n{out}"
  );

  let (out, code) = run_in(
    root,
    &["callers", "prefersJavaTime", ".", "--json", "--compact"],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["unattributed_suppressed"], false, "{out}");
  assert_eq!(doc["unattributed"][0]["receiver"], "cfg", "{out}");
}

#[test]
fn unattributed_sample_is_capped_independently_of_limit() {
  // `--limit` sizes the resolved list; the leftover budget must not flow
  // into the unattributed section, or the worse the resolver did the more
  // noise a caller gets.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pom.xml"), "<project/>\n");
  write(
    &root.join("src/Prefs.java"),
    "public class Prefs { public void forDate() {} }\n",
  );
  let mut body = String::from("public class Use {\n");
  for i in 0..40 {
    body.push_str(&format!("  void m{i}(Object c) {{ c.forDate(); }}\n"));
  }
  body.push_str("}\n");
  write(&root.join("src/Use.java"), &body);

  let (out, code) = run_in(
    root,
    &[
      "callers",
      "forDate",
      ".",
      "--limit",
      "500",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let total = doc["unattributed_total"].as_u64().unwrap();
  assert!(total >= 30, "fixture must exceed the sample cap: {out}");
  assert_eq!(
    doc["unattributed"].as_array().unwrap().len(),
    25,
    "a generous --limit must not widen the sample past its own cap: {out}"
  );
  assert_eq!(doc["unattributed_truncated"], true, "{out}");
}

#[test]
fn unattributed_drops_sites_whose_receiver_names_another_project_type() {
  // Pass A's rule, applied one layer later: `Other.shared()` explicitly
  // named `Other`, so it is not evidence about `Target.shared`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pom.xml"), "<project/>\n");
  write(
    &root.join("src/Target.java"),
    "public class Target { public static void shared() {} }\n",
  );
  write(
    &root.join("src/Other.java"),
    "public class Other { public static void shared() {} }\n",
  );
  write(
    &root.join("src/Use.java"),
    "public class Use { void a() { Other.shared(); } }\n",
  );

  let (out, code) = run_in(
    root,
    &[
      "callers",
      "Target.shared",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let rows = doc["unattributed"].as_array().unwrap();
  assert!(
    !rows.iter().any(|r| r["receiver"] == "Other"),
    "a receiver naming another project type must not be listed: {out}"
  );
  assert_eq!(
    doc["unattributed_total"], 0,
    "and it must not be counted either: {out}"
  );
}

#[test]
fn callees_text_header_reports_the_true_total_when_limit_trims() {
  // stdout is where `callees` gets read; a `# 2 callee(s)` header on a
  // capped list reads as complete even though stderr and JSON said 7.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn a() {}\npub fn b() {}\npub fn c() {}\npub fn d() {}\n\
         pub fn caller() { a(); b(); c(); d(); }\n",
  );

  let (out, code) = run_in(
    root,
    &["callees", "caller", ".", "--limit", "2", "--rebuild"],
  );
  assert_eq!(code, 0, "{out}");
  assert!(
    out.contains("# 4 callee(s)") && out.contains("showing 2"),
    "header must report the true total and that it was cut:\n{out}"
  );
}

#[test]
fn callees_type_ancestor_groups_count_toward_total_and_limit() {
  // Ancestor groups were neither bounded by --limit nor counted in
  // `total`, so `truncated` described only `matches`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pom.xml"), "<project/>\n");
  write(&root.join("src/A.java"), "public interface A {}\n");
  write(&root.join("src/B.java"), "public interface B {}\n");
  write(
    &root.join("src/C.java"),
    "public class C implements A, B {}\n",
  );

  let (out, code) = run_in(
    root,
    &[
      "callees",
      "C",
      ".",
      "--limit",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(doc["total"], 2, "both ancestors count toward total: {out}");
  assert_eq!(doc["truncated"], true, "{out}");
  assert_eq!(
    doc["types"][0]["ancestors"].as_array().unwrap().len(),
    1,
    "ancestor groups share the --limit display budget: {out}"
  );
  assert_eq!(doc["types"][0]["ancestors_total"], 2, "{out}");

  // The text header carries the same facts.
  let (out, code) = run_in(root, &["callees", "C", ".", "--limit", "1"]);
  assert_eq!(code, 0, "{out}");
  assert!(
    out.contains("# 2 ancestor(s)") && out.contains("showing 1"),
    "text header must report the true total:\n{out}"
  );
}

#[test]
fn crate_prefix_arm_only_fires_from_the_crate_root() {
  // `crate::` anchors at the crate root, not at the caller's file, so the
  // arm must not bind `crate::inner::Foo::method()` in src/other.rs to a
  // same-file `mod inner` decoy — that is precisely where anchoring at the
  // caller's file is wrong. Off the crate root the edge falls through to
  // pass B/C, which may still guess, but never claims `Exact`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod inner;\npub mod other;\n");
  write(
    &root.join("src/inner.rs"),
    "pub struct Foo;\nimpl Foo { pub fn method() {} }\n",
  );
  write(
    &root.join("src/other.rs"),
    "pub mod inner {\n    pub struct Foo;\n    impl Foo { pub fn method() {} }\n}\n\
         pub fn caller() { crate::inner::Foo::method(); }\n",
  );

  let (out, code) = run_in(
    root,
    &[
      "callees",
      "other.rs:caller",
      ".",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  let matches = doc["matches"].as_array().expect("matches array");
  assert_eq!(
    matches.len(),
    1,
    "the call site must still be reported at all: {out}"
  );
  let m = &matches[0];
  let target = m["target"].as_str().unwrap_or("");
  assert!(
    !(m["confidence"] == "Exact" && target.contains("other.rs::inner::Foo::method")),
    "the crate:: arm must not claim a same-file decoy as Exact: {out}"
  );
}

#[test]
fn incremental_update_matches_a_cold_build_of_the_same_content() {
  // A partial update used to assign each bare edge the *unfiltered* global
  // symbol-table entry as its candidate set, while a cold build assigns
  // only the candidates the caller's file can reach through the dep graph.
  // One edit to an unrelated file therefore changed answers project-wide:
  // measured on this repo, `callers CliError.new` reported 1023 unresolved
  // sites cold and 1073 after touching src/adapters/sql.rs, with no source
  // change behind the difference.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub mod target;\npub mod other;\npub mod third;\npub mod caller;\npub mod unrelated;\n",
  );
  // Three project types declare `shared`, so a bare `shared()` site is
  // ambiguous across all three and pass C's dep filter is the only thing
  // that narrows it.
  write(
    &root.join("src/target.rs"),
    "pub struct T;\nimpl T { pub fn shared(&self) {} }\n",
  );
  write(
    &root.join("src/other.rs"),
    "pub struct U;\nimpl U { pub fn shared(&self) {} }\n",
  );
  write(
    &root.join("src/third.rs"),
    "pub struct V;\nimpl V { pub fn shared(&self) {} }\n",
  );
  // `caller.rs` imports two of the three, so pass C's filter leaves two
  // survivors and drops `V::shared` — the site is not evidence about `V`.
  // The pre-fix updater overwrote that filtered set with all three global
  // matches, so after any unrelated edit the site started counting as a
  // possible caller of `V::shared` too.
  write(
    &root.join("src/caller.rs"),
    "use crate::target;\nuse crate::other;\n\
         pub fn calls<W>(v: &W) { v.shared(); }\n\
         pub fn touch(t: &target::T, u: &other::U) { let _ = (t, u); }\n",
  );
  write(&root.join("src/unrelated.rs"), "pub fn noop() {}\n");

  let query = |args: &[&str]| -> serde_json::Value {
    let (out, code) = run_in(root, args);
    assert_eq!(code, 0, "{out}");
    serde_json::from_str(out.trim()).expect("valid json")
  };

  let cold = query(&[
    "callers",
    "V.shared",
    ".",
    "--json",
    "--compact",
    "--rebuild",
  ]);
  assert_eq!(
    cold["unattributed_total"], 0,
    "premise: the dep filter excludes V::shared from that site's candidates:\n{cold}"
  );

  // Touch a file that has nothing to do with the query, then re-query
  // *without* --rebuild so the delta path runs.
  write(
    &root.join("src/unrelated.rs"),
    "pub fn noop() {}\n// an edit that changes nothing about V::shared\n",
  );
  let incremental = query(&["callers", "V.shared", ".", "--json", "--compact"]);
  let cold_again = query(&[
    "callers",
    "V.shared",
    ".",
    "--json",
    "--compact",
    "--rebuild",
  ]);

  for key in [
    "total",
    "unattributed_total",
    "unattributed_declarers",
    "unattributed_suppressed",
  ] {
    assert_eq!(
      incremental[key], cold_again[key],
      "{key} diverged between a partial update and a cold build of the same content:\n\
             incremental={incremental}\ncold={cold_again}"
    );
    assert_eq!(
      cold[key], cold_again[key],
      "{key} changed across an edit that touched no relevant file:\n\
             before={cold}\nafter={cold_again}"
    );
  }
}

#[test]
fn incremental_promotion_matches_cold_build_confidence() {
  // Parity covers the confidence tag, not just the target. A bare edge in
  // an *unchanged* file that a later delta finally resolves is promoted by
  // `apply_delta_to_calls`, and that promotion used to tag `Inferred`
  // where pass B tags the same single-global-match-no-receiver case
  // `Exact` — so the same content answered differently depending on
  // whether you had rebuilt.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(&root.join("src/lib.rs"), "pub mod b;\n");
  write(
    &root.join("src/b.rs"),
    "pub fn caller() { only_one_of_these(); }\n",
  );

  // Nothing declares the name yet: the edge is bare, and the query is a
  // legitimate miss.
  let (_, code) = run_in(root, &["callers", "only_one_of_these", ".", "--rebuild"]);
  assert_eq!(code, 2, "premise: the symbol does not exist yet");

  // The definition arrives in a later delta; b.rs is untouched.
  write(&root.join("src/lib.rs"), "pub mod a;\npub mod b;\n");
  write(&root.join("src/a.rs"), "pub fn only_one_of_these() {}\n");

  let query = |args: &[&str]| -> serde_json::Value {
    let (out, code) = run_in(root, args);
    assert_eq!(code, 0, "{out}");
    serde_json::from_str(out.trim()).expect("valid json")
  };
  let incremental = query(&["callers", "only_one_of_these", ".", "--json", "--compact"]);
  let cold = query(&[
    "callers",
    "only_one_of_these",
    ".",
    "--json",
    "--compact",
    "--rebuild",
  ]);

  let edges = |doc: &serde_json::Value| -> Vec<(String, String)> {
    doc["matches"]
      .as_array()
      .expect("matches array")
      .iter()
      .map(|m| {
        (
          m["target"].as_str().unwrap_or_default().to_string(),
          m["confidence"].as_str().unwrap_or_default().to_string(),
        )
      })
      .collect()
  };
  assert_eq!(
    edges(&incremental),
    edges(&cold),
    "per-edge confidence diverged between a partial update and a cold build:\n\
         incremental={incremental}\ncold={cold}"
  );
  assert_eq!(
    incremental["matches"][0]["confidence"], "Exact",
    "a single global match with no receiver is pass B's `Exact`:\n{incremental}"
  );
}

#[test]
fn trace_separates_a_depth_cutoff_from_a_broken_chain() {
  // Both a capped walk and an exhausted graph produce "no path"; only the
  // second one justifies blaming dynamic dispatch (issue #32).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  );
  write(
    &root.join("src/lib.rs"),
    "pub fn deep() {}\npub fn mid() { deep(); }\npub fn top() { mid(); }\npub fn island() {}\n",
  );

  // top → mid → deep is two hops; --depth 1 stops one short of it.
  let (out, code) = run_in(
    root,
    &[
      "trace",
      "top",
      "deep",
      ".",
      "--depth",
      "1",
      "--json",
      "--compact",
      "--rebuild",
    ],
  );
  assert_eq!(code, 0, "{out}");
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(v["found"], false, "{out}");
  assert_eq!(v["frontier_truncated"], true, "{out}");

  // The text must say the walk stopped rather than assert a dynamic-dispatch
  // boundary the evidence doesn't support.
  let (out, _) = run_in(root, &["trace", "top", "deep", ".", "--depth", "1"]);
  assert!(out.contains("within --depth 1"), "{out}");
  assert!(out.contains("raise --depth"), "{out}");
  assert!(
    !out.contains("dynamic-dispatch"),
    "a capped walk is not evidence of a dispatch boundary: {out}"
  );

  // Raising the cap finds the path.
  let (out, _) = run_in(
    root,
    &[
      "trace",
      "top",
      "deep",
      ".",
      "--depth",
      "2",
      "--json",
      "--compact",
    ],
  );
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(v["found"], true, "{out}");
  assert_eq!(
    v["frontier_truncated"], false,
    "a found path was never cut short: {out}"
  );

  // A genuinely unreachable target keeps the original diagnosis.
  let (out, _) = run_in(
    root,
    &["trace", "top", "island", ".", "--json", "--compact"],
  );
  let v: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
  assert_eq!(v["found"], false, "{out}");
  assert_eq!(
    v["frontier_truncated"], false,
    "the graph ended, not the walk: {out}"
  );
  let (out, _) = run_in(root, &["trace", "top", "island", "."]);
  assert!(out.contains("dynamic-dispatch"), "{out}");
}

/// A Python call beside a Ruby method of the same name (issue #96), plus
/// whatever else the test adds.
fn python_beside_ruby() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("pyproject.toml"),
    "[project]\nname = \"mixed\"\nversion = \"0.0.0\"\n",
  );
  write(&root.join("app.py"), "def main():\n    helper()\n");
  write(&root.join("util.rb"), "def helper\n  1\nend\n");
  tmp
}

#[test]
fn a_bare_call_does_not_bind_into_another_language() {
  // Pass B used to take the one project `helper`, a Ruby method, as the
  // Python call's target, tagged `Exact` (issue #96).
  let tmp = python_beside_ruby();
  let root = tmp.path();
  let (out, code) = run_in(root, &["callees", "main", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    !out.contains("util.rb"),
    "the Python call bound into Ruby:\n{}",
    out
  );
  let (out, code) = run_in(root, &["callers", "helper", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("# 0 caller(s)"), "{}", out);
  // Nor is it offered as a possible caller: Python cannot reach it.
  assert!(!out.contains("app.py"), "{}", out);
}

#[test]
fn a_bare_call_takes_its_own_language_over_another() {
  // Two `helper`s, one per language: the Python one is the only candidate
  // the Python call has, so it binds as a single match does.
  let tmp = python_beside_ruby();
  let root = tmp.path();
  write(&root.join("lib.py"), "def helper():\n    pass\n");
  let (out, code) = run_in(root, &["callees", "main", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("lib.py::helper  (Exact)"), "{}", out);
  assert!(!out.contains("util.rb"), "{}", out);
}

#[test]
fn a_bare_call_binds_within_a_language_family() {
  // TypeScript, TSX and JavaScript call each other, and so do Java,
  // Kotlin and Scala: a single match in the same family still binds.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("package.json"), "{\"name\": \"mixed\"}\n");
  write(
    &root.join("src/app.tsx"),
    "export function App() {\n  return formatName();\n}\n",
  );
  write(
    &root.join("src/util.js"),
    "export function formatName() {\n  return 1;\n}\n",
  );
  write(
    &root.join("jvm/Run.kt"),
    "fun runKt() {\n    javaHelper()\n}\n",
  );
  write(
    &root.join("jvm/Util.java"),
    "class Util {\n    static void javaHelper() {}\n}\n",
  );
  let (out, code) = run_in(root, &["callees", "App", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  assert!(out.contains("src/util.js::formatName  (Exact)"), "{}", out);
  let (out, code) = run_in(root, &["callees", "runKt", "."]);
  assert_eq!(code, 0, "{}", out);
  assert!(
    out.contains("jvm/Util.java::Util::javaHelper  (Exact)"),
    "{}",
    out
  );
}

#[test]
fn an_incremental_update_keeps_a_bare_call_in_its_language() {
  // The updater re-resolves bare calls itself, so it must apply the same
  // language rule as a cold build, whichever language's file comes or goes.
  let tmp = python_beside_ruby();
  let root = tmp.path();
  let callees = |rebuild: bool| {
    let mut args = vec!["callees", "main", ".", "--json", "--compact"];
    if rebuild {
      args.push("--rebuild");
    }
    run_in(root, &args).0
  };
  assert!(!callees(true).contains("util.rb"));
  // A Python `helper` arrives: the call binds to it.
  write(&root.join("lib.py"), "def helper():\n    pass\n");
  let warm = callees(false);
  assert!(warm.contains("lib.py::helper"), "{}", warm);
  assert_eq!(warm, callees(true), "incremental and cold builds disagree");
  // It goes again: the call must not fall back to the Ruby method.
  std::fs::remove_file(root.join("lib.py")).unwrap();
  let warm = callees(false);
  assert!(!warm.contains("util.rb"), "{}", warm);
  assert_eq!(warm, callees(true), "incremental and cold builds disagree");
  // Two Python `helper`s leave the call ambiguous between them; once both
  // are gone it names neither, and still not the Ruby one.
  write(&root.join("lib.py"), "def helper():\n    pass\n");
  write(&root.join("lib2.py"), "def helper():\n    pass\n");
  let warm = callees(false);
  assert!(warm.contains("lib2.py::helper"), "{}", warm);
  assert_eq!(warm, callees(true), "incremental and cold builds disagree");
  std::fs::remove_file(root.join("lib.py")).unwrap();
  std::fs::remove_file(root.join("lib2.py")).unwrap();
  let warm = callees(false);
  assert!(
    !warm.contains("lib") && !warm.contains("util.rb"),
    "{}",
    warm
  );
  assert_eq!(warm, callees(true), "incremental and cold builds disagree");
}

#[test]
fn unresolved_sites_count_declarers_in_the_targets_language_only() {
  // Four Python `shutdown_now`s used to push the declarer count past the
  // listing cap, hiding the one Rust call that can reach `Conn` (#96).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("Cargo.toml"),
    "[package]\nname = \"mixed\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
  );
  write(
    &root.join("src/conn.rs"),
    "pub struct Conn;\nimpl Conn {\n    pub fn shutdown_now(&self) {}\n}\n",
  );
  write(
    &root.join("src/stop.rs"),
    "pub fn stop(x: &Thing) {\n    x.shutdown_now();\n}\n",
  );
  for n in ["a", "b", "c", "d"] {
    write(
      &root.join(format!("py/{n}.py")),
      "def shutdown_now():\n    pass\n",
    );
  }
  let (out, code) = run_in(root, &["callers", "Conn.shutdown_now", ".", "--rebuild"]);
  assert_eq!(code, 0, "{}", out);
  // The row's qn, which uses `/` on every platform (its file column is native).
  assert!(
    out.contains("in src/stop.rs::stop"),
    "the Rust site is not listed:\n{}",
    out
  );
  assert!(!out.contains("declared by"), "{}", out);
}

/// A project whose modules Elixir names apart from where they are written:
/// `defmodule __MODULE__.Sub` and `defmodule Elixir.Top` inside `Outer`
/// define `Outer.Sub` and `Top`, and a `defimpl` inside `Outer` defines
/// `String.Chars.Outer` — as `Kernel.ParallelCompiler.compile/2` lists them.
fn elixir_named_apart_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule App.MixProject do\nend\n");
  write(
    &root.join("lib/outer.ex"),
    r#"defmodule Outer do
  defmodule __MODULE__.Sub do
    def a(x), do: x
  end

  defmodule Elixir.Top do
    def b(x), do: x
  end

  defimpl String.Chars, for: Outer do
    def to_string(_), do: "outer"
  end

  defmodule Inner do
    def c(x), do: x
  end
end
"#,
  );
  write(
    &root.join("lib/user.ex"),
    r#"defmodule User do
  def go(x) do
    Outer.Sub.a(x)
    Top.b(x)
    Outer.Inner.c(x)
    String.Chars.Outer.to_string(x)
  end
end
"#,
  );
  tmp
}

#[test]
fn elixir_modules_are_named_where_elixir_defines_them() {
  let tmp = elixir_named_apart_project();
  let root = tmp.path();
  let targets = callee_targets(root, "User.go", true);
  let want = [
    "lib/outer.ex::Outer::Inner::c",
    "lib/outer.ex::Outer::Sub::a",
    "lib/outer.ex::String.Chars.Outer::to_string",
    "lib/outer.ex::Top::b",
  ];
  let got: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
  assert_eq!(got, want, "{targets:?}");
  // An incremental update names them the same way: `Top.b` renamed is
  // still in `Top`.
  for file in ["lib/outer.ex", "lib/user.ex"] {
    let body = std::fs::read_to_string(root.join(file)).unwrap();
    write(
      &root.join(file),
      &body
        .replace("def b(x)", "def bb(x)")
        .replace("Top.b(x)", "Top.bb(x)"),
    );
  }
  let targets = callee_targets(root, "User.go", false);
  let got: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
  let mut want = want.to_vec();
  want[3] = "lib/outer.ex::Top::bb";
  assert_eq!(got, want, "{targets:?}");
}

#[test]
fn elixir_a_listed_defimpl_expands_module_per_type() {
  // `defimpl P, for: [A, B]` defines `P.A` and `P.B`; in each, `__MODULE__`
  // is that module, so `P.B.f` calls `P.B.helper`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule App.MixProject do\nend\n");
  write(
    &root.join("lib/p.ex"),
    r#"defprotocol P do
  def f(x)
end

defimpl P, for: [A, B] do
  def f(x), do: __MODULE__.helper(x)
  def helper(x), do: x
end
"#,
  );
  for (caller, want) in [
    ("P.A.f", "lib/p.ex::P.A::helper"),
    ("P.B.f", "lib/p.ex::P.B::helper"),
  ] {
    let targets = callee_targets(root, caller, true);
    assert_eq!(
      targets,
      vec![(want.to_string(), "Exact".to_string())],
      "{caller}"
    );
  }
}

#[test]
fn elixir_digest_and_show_name_modules_as_elixir_does() {
  // The outline keeps the source nesting; the qualified names that
  // `digest` and `show` build from it are the modules Elixir defines.
  let tmp = elixir_named_apart_project();
  let root = tmp.path();
  let (out, code) = run_in(root, &["digest", "lib/outer.ex"]);
  assert_eq!(code, 0, "{out}");
  for line in [
    "module Outer.Sub  L2-4",
    "module Top  L6-8",
    "impl String.Chars.Outer : String.Chars  L10-12",
    "module Outer.Inner  L14-16",
  ] {
    assert!(out.contains(line), "missing {line:?}:\n{out}");
  }
  for (symbol, header) in [
    ("Outer.Sub.a", "# lib/outer.ex:3-3 Outer.Sub.a (function)"),
    ("Top.b", "# lib/outer.ex:7-7 Top.b (function)"),
    (
      "String.Chars.Outer.to_string",
      "# lib/outer.ex:11-11 String.Chars.Outer.to_string (function)",
    ),
  ] {
    let (out, code) = run_in(root, &["show", "lib/outer.ex", symbol]);
    assert_eq!(code, 0, "{symbol}: {out}");
    let first = out.lines().next().unwrap_or_default().replace('\\', "/");
    assert_eq!(first, header, "{symbol}:\n{out}");
  }
  // `map` outlines the source: each module where it is written.
  let (out, _) = run_in(root, &["map", "lib/outer.ex"]);
  assert!(out.contains("    defmodule Elixir.Top  L6-8"), "{out}");
  assert!(
    out.contains("    defimpl String.Chars, for: Outer  L10-12"),
    "{out}"
  );
}

#[test]
fn elixir_an_except_reimport_brings_in_the_kind_the_only_list_named_nothing_of() {
  // After `import M, only: [f: 1]`, `import M, except: [g: 1]` keeps the
  // functions to `f` and brings in every macro: the list named no macro.
  // With `only: [m: 1]` it is the other way round. As the compiler has it.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("mix.exs"), "defmodule App.MixProject do\nend\n");
  write(
    &root.join("lib/m.ex"),
    "defmodule M do\n  def f(x), do: x\n  def g(x), do: x\n  def h(x), do: x\n  defmacro m(x), do: x\n  defmacro n(x), do: x\nend\n",
  );
  write(
    &root.join("lib/u.ex"),
    r#"defmodule U do
  import M, only: [f: 1]
  import M, except: [g: 1]
  def macro_in(x), do: m(x)
  def function_out(x), do: h(x)
  def listed(x), do: f(x)
end

defmodule V do
  import M, only: [m: 1]
  import M, except: [g: 1]
  def function_in(x), do: h(x)
  def macro_out(x), do: n(x)
end

defmodule W do
  import M, only: [f: 1]
  import M, except: [m: 1]
  import M, except: [n: 1]
  def excluded_first(x), do: m(x)
  def excluded_second(x), do: n(x)
end

defmodule X do
  import M, only: []
  import M, except: [g: 1]
  import M, except: [h: 1]
  def excluded_first(x), do: g(x)
  def excluded_second(x), do: h(x)
  def kept(x), do: f(x)
end
"#,
  );
  let target = |symbol: &str, rebuild: bool| -> String {
    let t = callee_targets(root, symbol, rebuild);
    assert_eq!(t.len(), 1, "{symbol}: {t:?}");
    t[0].0.clone()
  };
  // The second pass is the incremental update after `M.h` is removed,
  // so the call that bound to it no longer does (`elixirc` agrees).
  for (rebuild, h) in [(true, "lib/m.ex::M::h"), (false, "[external] h")] {
    assert_eq!(target("U.macro_in", rebuild), "lib/m.ex::M::m");
    assert_eq!(target("U.function_out", rebuild), "[external] h");
    assert_eq!(target("U.listed", rebuild), "lib/m.ex::M::f");
    assert_eq!(target("V.function_in", rebuild), h);
    assert_eq!(target("V.macro_out", rebuild), "[external] n");
    // A second `except:` re-import filters the first one's result.
    assert_eq!(target("W.excluded_first", rebuild), "[external] m");
    assert_eq!(target("W.excluded_second", rebuild), "[external] n");
    // After `only: []`, the first `except:` imports everything but `g`,
    // and the second filters that.
    assert_eq!(target("X.excluded_first", rebuild), "[external] g");
    assert_eq!(target("X.excluded_second", rebuild), "[external] h");
    assert_eq!(target("X.kept", rebuild), "lib/m.ex::M::f");
    write(
      &root.join("lib/m.ex"),
      &std::fs::read_to_string(root.join("lib/m.ex"))
        .unwrap()
        .replace("  def h(x), do: x\n", ""),
    );
  }
}

#[test]
fn ruby_a_class_named_from_the_top_is_not_in_its_module() {
  // `class ::Top` inside `module Outer` defines `Top`, not `Outer::Top`
  // (`ruby -e` agrees). `map` keeps it where it is written; the names the
  // call graph, `digest` and `show` build are Ruby's.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(
    &root.join("lib/outer.rb"),
    "module Outer\n  class ::Top\n    def self.b(x)\n      x\n    end\n  end\n\n  class Inner\n    def self.c(x)\n      x\n    end\n  end\n\n  module ::Space\n    class K\n    end\n  end\nend\n",
  );
  write(
    &root.join("lib/user.rb"),
    "class User\n  def go(x)\n    Top.b(x)\n    Outer::Inner.c(x)\n  end\nend\n",
  );
  let targets = callee_targets(root, "User.go", true);
  let got: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
  assert_eq!(
    got,
    vec!["lib/outer.rb::Outer::Inner::c", "lib/outer.rb::Top::b"],
    "{targets:?}"
  );
  let (out, _) = run_in(root, &["digest", "lib/outer.rb"]);
  assert!(out.contains("class Top  L2-6"), "{out}");
  // A module named from the top names what is inside it too.
  assert!(out.contains("class Space.K  L15-16"), "{out}");
  let (out, code) = run_in(root, &["show", "lib/outer.rb", "Top.b"]);
  assert_eq!(code, 0, "{out}");
  let first = out.lines().next().unwrap_or_default().replace('\\', "/");
  assert_eq!(first, "# lib/outer.rb:3-5 Top.b (method)", "{out}");
  let (out, _) = run_in(root, &["map", "lib/outer.rb"]);
  assert!(out.contains("    class ::Top  L2-6"), "{out}");
  // The incremental update names them the same way: `Top.b` renamed is
  // still in `Top`.
  for file in ["lib/outer.rb", "lib/user.rb"] {
    let body = std::fs::read_to_string(root.join(file)).unwrap();
    write(
      &root.join(file),
      &body
        .replace("def self.b(x)", "def self.bb(x)")
        .replace("Top.b(x)", "Top.bb(x)"),
    );
  }
  let targets = callee_targets(root, "User.go", false);
  let got: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
  assert_eq!(
    got,
    vec!["lib/outer.rb::Outer::Inner::c", "lib/outer.rb::Top::bb"],
    "{targets:?}"
  );
}

#[test]
fn ruby_a_class_named_from_the_top_looks_up_constants_where_it_is_written() {
  // Inside `class ::Top` in `module Outer`, `Module.nesting` is
  // `[Top, Outer]`: `Util` is `Top::Util` before `Outer::Util`, and
  // `Helpers` is `Outer::Helpers` before the top-level one (`ruby -e`
  // agrees).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(
    &root.join("lib/top.rb"),
    "module Helpers\n  def self.go\n  end\nend\n\nmodule Util\n  def self.u\n  end\nend\n\nclass Top\n  module Util\n    def self.u\n    end\n  end\nend\n",
  );
  let helpers = "module Outer\n  module Helpers\n    def self.go\n    end\n  end\nend\n";
  write(&root.join("lib/helpers.rb"), helpers);
  write(
    &root.join("lib/outer.rb"),
    "module Outer\n  module Util\n    def self.u\n    end\n  end\n\n  class ::Top\n    def run\n      Helpers.go\n      Util.u\n    end\n  end\nend\n",
  );
  let got = |rebuild: bool| -> Vec<String> {
    callee_targets(root, "Top.run", rebuild)
      .into_iter()
      .map(|(t, _)| t)
      .collect()
  };
  let nested = vec![
    "lib/helpers.rb::Outer::Helpers::go",
    "lib/top.rb::Top::Util::u",
  ];
  let top = vec!["lib/top.rb::Helpers::go", "lib/top.rb::Top::Util::u"];
  assert_eq!(got(true), nested);
  // The incremental update looks up the same scopes when another file
  // changes them: without `Outer::Helpers`, `Helpers` is the top-level
  // one; with it back, it is `Outer::Helpers` again.
  write(&root.join("lib/helpers.rb"), "module Outer\nend\n");
  assert_eq!(got(false), top);
  write(&root.join("lib/helpers.rb"), helpers);
  assert_eq!(got(false), nested);
}

#[test]
fn incremental_update_sees_a_call_change_in_a_hidden_file() {
  // The graph reads hidden files; the change check used to skip them, so
  // an edit to one alone kept the old call edge (#123).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(
    &root.join(".tools/m.py"),
    "def g():\n    return 1\n\ndef h():\n    return 2\n\ndef f():\n    return g()\n",
  );
  let before = callee_targets(root, "f", true);
  assert!(
    before.iter().any(|(t, _)| t.ends_with("::g")),
    "premise: f calls g: {before:?}"
  );

  write(
    &root.join(".tools/m.py"),
    "def g():\n    return 1\n\ndef h():\n    return 2\n\ndef f():\n    return h()\n",
  );
  let incremental = callee_targets(root, "f", false);
  let cold = callee_targets(root, "f", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert!(
    cold.iter().any(|(t, _)| t.ends_with("::h")),
    "f now calls h: {cold:?}"
  );
}

#[test]
fn incremental_update_parses_only_files_the_graph_holds() {
  // A delta also carries files whose existence alone counts. Parsing one
  // of them into the call graph would add what a cold build never has: a
  // SQL file's tables, for one.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("a.py"), "def users():\n    return 1\n");
  let (_, code) = run_in(root, &["callers", "users", ".", "--rebuild"]);
  assert_eq!(code, 0);
  write(&root.join("schema.sql"), "CREATE TABLE orders (id INT);\n");
  let (incremental, code) = run_in(root, &["callers", "orders", "."]);
  assert_eq!(code, 2, "a table no cold build holds:\n{incremental}");
  let (_, code) = run_in(root, &["callers", "orders", ".", "--rebuild"]);
  assert_eq!(code, 2);
}

/// `callee_targets` before and after an unrelated file is added: the
/// incremental update must give the cold build's answer (#91).
fn callee_targets_cold_and_after_a_change(
  root: &std::path::Path,
  symbol: &str,
  unrelated: &str,
) -> Vec<(String, String)> {
  std::fs::create_dir_all(root.join(".git")).unwrap();
  let cold = callee_targets(root, symbol, true);
  write(&root.join(unrelated), "\n");
  let incremental = callee_targets(root, symbol, false);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  cold
}

fn pair(target: &str, confidence: &str) -> (String, String) {
  (target.to_string(), confidence.to_string())
}

#[test]
fn rust_an_import_binds_to_the_declaration_it_names() {
  // `real as alias` calls `real`, and `helper` imported through a
  // `pub use` calls the `helper` the re-export names, under its own name
  // or another. Each used to bind `Exact` to a qn that names nothing:
  // `src/a.rs::alias` and `src/b.rs::helper` (#127).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(&root.join("src/lib.rs"), "mod a;\nmod b;\nmod c;\n");
  write(
    &root.join("src/a.rs"),
    "pub fn real() {}\npub fn helper() {}\n",
  );
  write(&root.join("src/b.rs"), "pub use crate::a::helper;\n");
  write(
    &root.join("src/c.rs"),
    "use crate::a::real as alias;\nuse crate::b::helper;\nuse crate::b::helper as other;\n\npub fn go() {\n    alias();\n    helper();\n    other();\n}\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/d.rs"),
    vec![
      pair("src/a.rs::helper", "Exact"),
      pair("src/a.rs::helper", "Exact"),
      pair("src/a.rs::real", "Exact"),
    ]
  );
}

#[test]
fn rust_a_re_exported_name_is_not_taken_from_an_unrelated_file() {
  // With a second `helper` the name alone does not decide. The dep graph
  // does: `src/c.rs` reaches `src/a.rs` through `src/b.rs`, and never
  // reaches `src/other.rs`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(
    &root.join("src/lib.rs"),
    "mod a;\nmod b;\nmod c;\nmod other;\n",
  );
  write(&root.join("src/a.rs"), "pub fn helper() {}\n");
  write(&root.join("src/other.rs"), "pub fn helper() {}\n");
  write(&root.join("src/b.rs"), "pub use crate::a::helper;\n");
  write(
    &root.join("src/c.rs"),
    "use crate::b::helper;\n\npub fn go() {\n    helper();\n}\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/d.rs"),
    vec![pair("src/a.rs::helper", "Inferred")]
  );
}

#[test]
fn rust_a_call_through_a_module_reaches_the_function_it_re_exports() {
  // `util::f()` names the module `util`, which re-exports `f` from its
  // child `helpers` (#151), also as `f as f`, through a glob, beside an
  // `f` nested in the child, beside `mod tests { use super::*; }`, and
  // with `src/util.rs` for the module.
  // `util.f()` is a call on a value, which reaches no free function.
  let cases = [
    (
      "src/util/mod.rs",
      "mod helpers;\npub use helpers::f;\n",
      "pub fn f() {}\n",
    ),
    (
      "src/util.rs",
      "mod helpers;\npub use helpers::f;\n",
      "pub fn f() {}\n",
    ),
    (
      "src/util/mod.rs",
      "mod helpers;\npub use helpers::f as f;\n",
      "pub fn f() {}\n",
    ),
    (
      "src/util/mod.rs",
      "mod helpers;\npub use helpers::*;\n",
      "pub fn f() {}\n",
    ),
    (
      "src/util/mod.rs",
      "mod helpers;\npub use helpers::f;\n",
      "pub fn f() {}\nmod inner {\n    pub fn f() {}\n}\n",
    ),
    (
      "src/util/mod.rs",
      "mod helpers;\npub use helpers::f;\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n",
      "pub fn f() {}\n",
    ),
  ];
  for (util, module, child) in cases {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
    write(
      &root.join("src/lib.rs"),
      "mod util;\npub struct S;\npub fn go() { util::f(); }\npub fn on_value() { let util = S; util.f(); }\n",
    );
    write(&root.join(util), module);
    write(&root.join("src/util/helpers.rs"), child);
    assert_eq!(
      callee_targets_cold_and_after_a_change(root, "go", "src/d.rs"),
      vec![pair("src/util/helpers.rs::f", "Inferred")],
      "{util}: {module}"
    );
    assert_eq!(
      callee_targets_cold_and_after_a_change(root, "on_value", "src/e.rs"),
      vec![pair("[unresolved] f", "Ambiguous")],
      "{util}: {module}"
    );
  }
}

#[test]
fn rust_a_call_through_a_module_takes_no_child_function_it_does_not_re_export() {
  // `util::f()` never reaches `src/util/helpers.rs::f` when `util`
  // re-exports another `f`, also beside a `use` of the child's `f` inside
  // an inline module, or when `util` declares no `mod helpers;`, so that
  // `helpers` is the crate root's module. A `use` through `super` or
  // `self` inside an inline module alone gives `util` no `f` either.
  // Reaching the other `f` is not covered.
  let cases = [
    ("mod helpers;\npub use crate::other::f;\n", "fn f() {}\n"),
    (
      "mod helpers;\npub use crate::other::f;\nmod inner {\n    use self::helpers::f;\n}\n",
      "pub fn f() {}\n",
    ),
    (
      "mod helpers;\npub use crate::other::f;\nmod inner {\n    use super::helpers;\n    use helpers::f;\n}\n",
      "pub fn f() {}\n",
    ),
    ("pub use helpers::f;\n", "pub fn f() {}\n"),
    (
      "mod helpers;\nmod inner {\n    use super::helpers::f;\n}\n",
      "pub fn f() {}\n",
    ),
    (
      "mod helpers;\nmod inner {\n    use super::helpers;\n    use self::helpers::f;\n}\n",
      "pub fn f() {}\n",
    ),
  ];
  for (module, child) in cases {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
    write(
      &root.join("src/lib.rs"),
      "mod util;\nmod other;\nmod helpers;\npub fn go() { util::f(); }\n",
    );
    write(&root.join("src/util/mod.rs"), module);
    write(&root.join("src/other.rs"), "pub fn f() {}\n");
    write(&root.join("src/helpers.rs"), "pub fn f() {}\n");
    write(&root.join("src/util/helpers.rs"), child);
    assert!(
      !callee_targets_cold_and_after_a_change(root, "go", "src/d.rs")
        .iter()
        .any(|(target, _)| target.starts_with("src/util/helpers.rs")),
      "{module}"
    );
  }
}

#[test]
fn rust_a_call_through_a_module_takes_no_function_of_another_module_of_its_name() {
  // `util::f()` in `src/a/mod.rs` names `src/a/util/`, not `src/b/util/`,
  // whose `helpers.rs::f` the caller's imports also reach.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(&root.join("src/lib.rs"), "mod a;\nmod b;\nmod other;\n");
  write(
    &root.join("src/a/mod.rs"),
    "mod util;\nuse crate::b::util::helpers;\npub fn go() { util::f(); }\n",
  );
  write(
    &root.join("src/a/util/mod.rs"),
    "pub use crate::other::f;\n",
  );
  write(&root.join("src/other.rs"), "pub fn f() {}\n");
  write(&root.join("src/b/mod.rs"), "pub mod util;\n");
  write(
    &root.join("src/b/util/mod.rs"),
    "pub mod helpers;\npub use helpers::f;\n",
  );
  write(&root.join("src/b/util/helpers.rs"), "pub fn f() {}\n");
  assert!(
    !callee_targets_cold_and_after_a_change(root, "go", "src/d.rs")
      .iter()
      .any(|(target, _)| target.starts_with("src/b/"))
  );
}

#[test]
fn typescript_an_import_binds_to_the_declaration_it_names() {
  // `real as alias` calls `real`. `"react"` is a package, not the Python
  // script that happens to be called `scripts/react.py` (#127). The default
  // export has no declared name to look up, so `{ default as d }` is no
  // call of a function called `default`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/a.ts"),
    "export function real() {}\nexport default function () {}\n",
  );
  write(
    &root.join("scripts/react.py"),
    "def useState():\n    pass\n",
  );
  write(
    &root.join("src/c.ts"),
    "import { real as alias } from \"./a\"\nimport { useState } from \"react\"\nimport { default as d } from \"./a\"\n\nexport function go() {\n  alias()\n  d()\n  return useState(0)\n}\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/d.ts"),
    vec![
      pair("[unresolved] d", "Ambiguous"),
      pair("[unresolved] useState", "Ambiguous"),
      pair("src/a.ts::real", "Exact"),
    ]
  );
}

#[test]
fn python_an_import_binds_to_the_declaration_it_names() {
  // `from a import real` names `real` in `a.py`, aliased or not, and
  // `b.py` defines a `real` of its own.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("a.py"), "def real():\n    pass\n");
  write(&root.join("b.py"), "def real():\n    pass\n");
  write(
    &root.join("c.py"),
    "from a import real as alias\nfrom a import real\n\ndef go():\n    alias()\n    real()\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "d.py"),
    vec![pair("a.py::real", "Exact"), pair("a.py::real", "Exact")]
  );
}

#[test]
fn typescript_a_construction_binds_to_the_imported_class() {
  // A construction targets its type's qn, so an imported class counts as
  // a declaration of the module: `new Foo()` is the `Foo` of `./a`, not
  // the one in `./b`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("src/a.ts"), "export class Foo {}\n");
  write(&root.join("src/b.ts"), "export class Foo {}\n");
  write(
    &root.join("src/c.ts"),
    "import { Foo } from \"./a\"\n\nexport function go() {\n  return new Foo()\n}\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/d.ts"),
    vec![pair("src/a.ts::Foo", "Exact")]
  );
}

#[test]
fn typescript_an_import_never_binds_to_a_method_of_the_same_name() {
  // A module exports its top-level declarations: `real` from `./a` is the
  // function, not `A`'s method that shares its name.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/a.ts"),
    "export class A {\n  real() {}\n}\nexport function real() {}\n",
  );
  write(
    &root.join("src/c.ts"),
    "import { real as alias } from \"./a\"\nimport { real } from \"./a\"\n\nexport function go() {\n  alias()\n  real()\n}\n",
  );
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/d.ts"),
    vec![
      pair("src/a.ts::real", "Exact"),
      pair("src/a.ts::real", "Exact")
    ]
  );
}

#[test]
fn typescript_an_aliased_import_of_a_deleted_file_matches_a_cold_build() {
  // `real as alias` from `./a`, while `b.ts` has a `real` of its own. The
  // update used to demote the edge to its target's name, `real`, and bind
  // it to `b.ts::real`; a cold build knows the call by the import. Now
  // the update resolves the import again: while `a.ts` is there without
  // a `real` the call is to some other `real`, and once it is gone the
  // call is to `alias`, which nothing declares.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("src/a.ts"), "export function real() {}\n");
  write(&root.join("src/b.ts"), "export function real() {}\n");
  write(
    &root.join("src/c.ts"),
    "import { real as alias } from \"./a\"\n\nexport function go() {\n  alias()\n}\n",
  );
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("src/a.ts::real", "Exact")]
  );
  let after = |root: &std::path::Path| {
    let incremental = callee_targets(root, "go", false);
    let cold = callee_targets(root, "go", true);
    assert_eq!(
      incremental, cold,
      "a partial update and a cold build diverged"
    );
    cold
  };
  write(&root.join("src/a.ts"), "export function other() {}\n");
  assert_eq!(after(root), vec![pair("src/b.ts::real", "Exact")]);
  // The edge now targets `b.ts::real`, which outlives `a.ts`: the import
  // decides, not whether the target is still there.
  std::fs::remove_file(root.join("src/a.ts")).unwrap();
  assert_eq!(after(root), vec![pair("[unresolved] alias", "Ambiguous")]);
  // An edge the update itself re-extracted carries its binding too.
  write(&root.join("src/a.ts"), "export function real() {}\n");
  callee_targets(root, "go", true);
  write(
    &root.join("src/c.ts"),
    "import { real as alias } from \"./a\"\n\nexport function go() {\n  alias()\n}\n// edited\n",
  );
  assert_eq!(
    callee_targets(root, "go", false),
    vec![pair("src/a.ts::real", "Exact")]
  );
  std::fs::remove_file(root.join("src/a.ts")).unwrap();
  assert_eq!(after(root), vec![pair("[unresolved] alias", "Ambiguous")]);
}

#[test]
fn rust_an_import_names_a_module_level_declaration_not_a_nested_one() {
  // `src/a.rs` re-exports `real` from `src/b.rs` and also has a `real`
  // nested in `mod inner`. `use crate::a::real` names the re-export; the
  // nested one is `crate::a::inner::real`, which a second import names.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(&root.join("src/lib.rs"), "mod a;\nmod b;\nmod c;\nmod d;\n");
  write(
    &root.join("src/a.rs"),
    "pub mod inner {\n    pub fn real() {}\n}\npub use crate::b::real;\n",
  );
  write(&root.join("src/b.rs"), "pub fn real() {}\n");
  write(
    &root.join("src/c.rs"),
    "use crate::a::real as alias;\n\npub fn go() {\n    alias();\n}\n",
  );
  write(
    &root.join("src/d.rs"),
    "use crate::a::inner::real;\n\npub fn nested() {\n    real();\n}\n",
  );
  // The re-export leaves two `real`s that `src/c.rs` reaches, and the
  // name alone does not pick between them: an honest `Ambiguous`, where
  // the import used to bind `Exact` to `src/a.rs::inner::real`.
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "go", "src/e.rs"),
    vec![pair("[unresolved] real", "Ambiguous")]
  );
  assert_eq!(
    callee_targets(root, "nested", true),
    vec![pair("src/a.rs::inner::real", "Exact")]
  );
}

#[test]
fn typescript_a_barrel_that_starts_declaring_a_name_takes_its_importers() {
  // `b.ts` re-exports `real` from `a.ts`, then declares its own. The
  // importer is unchanged and its target still exists, so only resolving
  // the import again finds that `./b` now declares the name (#91).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("src/a.ts"), "export function real() {}\n");
  write(&root.join("src/b.ts"), "export { real } from \"./a\"\n");
  write(
    &root.join("src/c.ts"),
    "import { real } from \"./b\"\n\nexport function go() {\n  real()\n}\n",
  );
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("src/a.ts::real", "Exact")]
  );
  write(&root.join("src/b.ts"), "export function real() {}\n");
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  assert_eq!(cold, vec![pair("src/b.ts::real", "Exact")]);
}

#[test]
fn typescript_an_aliased_import_finds_its_file_again_after_a_restore() {
  // `a.ts` is deleted and restored, with only updates in between. The
  // importer is never re-extracted, so its edge must keep the binding
  // while the file is gone, as a cold build does.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("src/a.ts"), "export function real() {}\n");
  write(
    &root.join("src/c.ts"),
    "import { real as alias } from \"./a\"\n\nexport function go() {\n  alias()\n}\n",
  );
  let after = |root: &std::path::Path| {
    let incremental = callee_targets(root, "go", false);
    let cold = callee_targets(root, "go", true);
    assert_eq!(
      incremental, cold,
      "a partial update and a cold build diverged"
    );
    cold
  };
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("src/a.ts::real", "Exact")]
  );
  std::fs::remove_file(root.join("src/a.ts")).unwrap();
  assert_eq!(
    callee_targets(root, "go", false),
    vec![pair("[unresolved] alias", "Ambiguous")]
  );
  write(&root.join("src/a.ts"), "export function real() {}\n");
  assert_eq!(after(root), vec![pair("src/a.ts::real", "Exact")]);
  // A cold build that starts without the file keeps the binding too.
  std::fs::remove_file(root.join("src/a.ts")).unwrap();
  assert_eq!(after(root), vec![pair("[unresolved] alias", "Ambiguous")]);
  write(&root.join("src/a.ts"), "export function real() {}\n");
  assert_eq!(after(root), vec![pair("src/a.ts::real", "Exact")]);
}

#[test]
fn typescript_a_quoted_import_name_is_the_name_it_quotes() {
  // `import { "real" as alias }` (ES2022) names `real`, and a quoted
  // `"default"` is the default export, as the unquoted forms are.
  for (quoted, plain) in [
    ("\"real\" as alias", "real as alias"),
    ("\"default\" as alias", "default as alias"),
  ] {
    let answer = |spec: &str| {
      let tmp = tempfile::tempdir().unwrap();
      let root = tmp.path();
      std::fs::create_dir_all(root.join(".git")).unwrap();
      write(
        &root.join("src/a.ts"),
        "export function real() {}\nexport default function alias() {}\n",
      );
      write(&root.join("src/b.ts"), "export function real() {}\n");
      write(
        &root.join("src/c.ts"),
        &format!("import {{ {spec} }} from \"./a\"\n\nexport function go() {{\n  alias()\n}}\n"),
      );
      callee_targets(root, "go", true)
    };
    assert_eq!(answer(quoted), answer(plain), "{quoted}");
  }
}

#[test]
fn rust_an_import_through_a_nested_module_is_not_a_top_level_declaration() {
  // `src/a.rs` has a top-level `real`, and `mod inner` re-exports the one
  // in `src/b.rs`. `use crate::a::inner::real` names the re-export.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(&root.join("src/lib.rs"), "mod a;\nmod b;\nmod c;\nmod d;\n");
  write(
    &root.join("src/a.rs"),
    "pub fn real() {}\npub mod inner {\n    pub use crate::b::real;\n}\n",
  );
  write(&root.join("src/b.rs"), "pub fn real() {}\n");
  write(
    &root.join("src/c.rs"),
    "use crate::a::real as alias;\n\npub fn go() {\n    alias();\n}\n",
  );
  write(
    &root.join("src/d.rs"),
    "use crate::a::inner::real;\n\npub fn nested() {\n    real();\n}\n",
  );
  // Two `real`s are left, and the name alone does not pick between them:
  // an honest `Ambiguous`, where the import used to bind `Exact` to the
  // top-level `src/a.rs::real`.
  assert_eq!(
    callee_targets_cold_and_after_a_change(root, "nested", "src/e.rs"),
    vec![pair("[unresolved] real", "Ambiguous")]
  );
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("src/a.rs::real", "Exact")]
  );
}

/// The targets of `go`'s calls on `line`, cold and after an unrelated
/// edit (the two must agree).
fn call_targets_on_line(root: &std::path::Path, line: u64) -> Vec<(String, String)> {
  call_targets_of_on_line(root, "go", line)
}

/// `call_targets_on_line` for the caller `symbol`.
fn call_targets_of_on_line(
  root: &std::path::Path,
  symbol: &str,
  line: u64,
) -> Vec<(String, String)> {
  std::fs::create_dir_all(root.join(".git")).unwrap();
  let read = |rebuild: bool| {
    let mut args = vec!["callees", symbol, ".", "--json", "--compact"];
    if rebuild {
      args.push("--rebuild");
    }
    let (out, code) = run_in(root, &args);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(out.trim()).expect("valid json");
    let mut v: Vec<(String, String)> = doc["matches"]
      .as_array()
      .expect("matches array")
      .iter()
      .filter(|m| m["line"].as_u64() == Some(line))
      .map(|m| {
        (
          m["target"].as_str().unwrap_or_default().to_string(),
          m["confidence"].as_str().unwrap_or_default().to_string(),
        )
      })
      .collect();
    v.sort();
    v
  };
  let cold = read(true);
  write(&root.join("unrelated.txt"), "\n");
  write(&root.join("zz_unrelated.ts"), "export const z = 1;\n");
  let incremental = read(false);
  assert_eq!(
    incremental, cold,
    "a partial update and a cold build diverged"
  );
  cold
}

#[test]
fn typescript_a_call_on_an_object_is_not_a_call_to_a_free_function() {
  // `seen.add(x)` on a `Set` is not the project's free function `add`,
  // which the dep graph reaches. `ns.add(x)` through `import * as ns`
  // is. `scene.mutate()` is the one method of that name once the free
  // function `mutate` is out of the way.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/math.ts"),
    "export function add(a: number) { return a; }\nexport function mutate() {}\n",
  );
  write(
    &root.join("src/scene.ts"),
    "export class Scene {\n  mutate() {}\n}\n",
  );
  write(
    &root.join("src/main.ts"),
    "import * as ns from \"./math\";\nimport { Scene } from \"./scene\";\n\nexport function go(scene: Scene) {\n  const seen = new Set<number>();\n  seen.add(1);\n  ns.add(2);\n  scene.mutate();\n}\n",
  );
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("[unresolved] add", "Ambiguous")]
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("src/math.ts::add", "Exact")]
  );
  // `scene: Scene` names the type, so the call is `Exact` (#277).
  assert_eq!(
    call_targets_on_line(root, 8),
    vec![pair("src/scene.ts::Scene::mutate", "Exact")]
  );
}

#[test]
fn python_a_call_on_an_object_is_not_a_call_to_a_free_function() {
  // `s.helper()` is not `utils.helper`; `utils.helper()` and `u.helper()`
  // (`import utils as u`) are.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("utils.py"), "def helper():\n    pass\n");
  write(
    &root.join("main.py"),
    "import utils\nimport utils as u\n\ndef go(s):\n    s.helper()\n    utils.helper()\n    u.helper()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("[unresolved] helper", "Ambiguous")]
  );
  for line in [6, 7] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("utils.py::helper", "Exact")],
      "line {line}"
    );
  }
}

#[test]
fn go_a_call_on_an_object_is_not_a_call_to_a_package_function() {
  // `s.Helper()` is not `util.Helper`. `x.Helper()` through the alias
  // `x` is, and so is `foo.Run()` from the folder `go-foo`, whose package
  // is `foo`.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module example.com/m\n");
  write(
    &root.join("util/u.go"),
    "package util\n\nfunc Helper() {}\n",
  );
  write(&root.join("go-foo/f.go"), "package foo\n\nfunc Run() {}\n");
  write(
    &root.join("main.go"),
    "package main\n\nimport x \"example.com/m/util\"\nimport \"example.com/m/go-foo\"\n\ntype T struct{}\n\nfunc Start(s T) {\n\ts.Helper()\n\tx.Helper()\n\tfoo.Run()\n}\n",
  );
  assert_eq!(
    call_targets_of_on_line(root, "Start", 9),
    vec![pair("[unresolved] Helper", "Ambiguous")]
  );
  assert_eq!(
    call_targets_of_on_line(root, "Start", 10),
    vec![pair("util/u.go::util::Helper", "Inferred")]
  );
  assert_eq!(
    call_targets_of_on_line(root, "Start", 11),
    vec![pair("go-foo/f.go::foo::Run", "Inferred")]
  );
}

#[test]
fn rust_a_method_call_is_not_a_call_to_a_free_function() {
  // `v.reverse()` is not the free function `walk::reverse`.
  // `walk::reverse()` names the module `walk`, so it is that one of the
  // two free functions of that name.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
  write(
    &root.join("src/lib.rs"),
    "mod walk;\nmod other;\n\npub fn go(mut v: Vec<u8>) {\n    v.reverse();\n    walk::reverse();\n}\n",
  );
  write(&root.join("src/walk.rs"), "pub fn reverse() {}\n");
  write(&root.join("src/other.rs"), "pub fn reverse() {}\n");
  let on5 = call_targets_on_line(root, 5);
  assert!(
    on5
      .iter()
      .all(|(t, c)| c == "Ambiguous" && t.starts_with("[unresolved]")),
    "{on5:?}"
  );
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("src/walk.rs::reverse", "Exact")]
  );
}

#[test]
fn a_free_function_added_by_an_update_does_not_take_a_call_on_an_object() {
  // The caller is not extracted again, so the update reads the flag the
  // cold build stored on the edge.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(
    &root.join("src/scene.ts"),
    "export class Scene {\n  mutate() {}\n}\n",
  );
  write(
    &root.join("src/main.ts"),
    "import { Scene } from \"./scene\";\nimport { mutate as m } from \"./math\";\n\nexport function go(scene: Scene) {\n  scene.mutate();\n}\n",
  );
  let _ = callee_targets(root, "go", true);
  write(&root.join("src/math.ts"), "export function mutate() {}\n");
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(incremental, cold);
  assert!(
    !cold.iter().any(|(t, _)| t == "src/math.ts::mutate"),
    "{cold:?}"
  );
}

#[test]
fn go_an_alias_whose_package_is_added_later_matches_a_cold_build() {
  // The alias `x` names a package no file declares yet. The update that
  // adds it does not extract `main.go` again, so the flag stored on the
  // edge must already treat `x` as an import.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("go.mod"), "module example.com/m\n");
  write(
    &root.join("main.go"),
    "package main\n\nimport x \"example.com/m/util\"\n\nfunc Start() {\n\tx.Helper()\n}\n",
  );
  write(
    &root.join("other.go"),
    "package other\n\nfunc Helper() {}\n",
  );
  let _ = callee_targets(root, "Start", true);
  write(
    &root.join("util/u.go"),
    "package util\n\nfunc Helper() {}\n",
  );
  let incremental = callee_targets(root, "Start", false);
  let cold = callee_targets(root, "Start", true);
  assert_eq!(incremental, cold);
  assert_eq!(cold, vec![pair("util/u.go::util::Helper", "Inferred")]);
}

#[test]
fn go_an_alias_of_an_external_package_does_not_take_a_package_function() {
  // `e` names the standard library's `errors`, not a project package, so
  // `e.New()` is not `store.New` from the other import.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module example.com/m\n");
  write(
    &root.join("store/s.go"),
    "package store\n\nfunc New() {}\n\nfunc Open() {}\n",
  );
  write(
    &root.join("main.go"),
    "package main\n\nimport (\n\te \"errors\"\n\t\"example.com/m/store\"\n)\n\nfunc Start() {\n\te.New(\"x\")\n\tstore.Open()\n}\n",
  );
  assert_eq!(
    call_targets_of_on_line(root, "Start", 9),
    vec![pair("[unresolved] New", "Ambiguous")]
  );
  assert_eq!(
    call_targets_of_on_line(root, "Start", 10),
    vec![pair("store/s.go::store::Open", "Inferred")]
  );
}

#[test]
fn go_a_package_imported_under_two_aliases_keeps_both() {
  // The dep graph keeps one edge per target file, so it records only `x`;
  // `y` names the same package.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("go.mod"), "module example.com/m\n");
  write(
    &root.join("util/u.go"),
    "package util\n\nfunc Helper() {}\n",
  );
  write(
    &root.join("main.go"),
    "package main\n\nimport (\n\tx \"example.com/m/util\"\n\ty \"example.com/m/util\"\n)\n\nfunc Start() {\n\tx.Helper()\n\ty.Helper()\n}\n",
  );
  for line in [9, 10] {
    assert_eq!(
      call_targets_of_on_line(root, "Start", line),
      vec![pair("util/u.go::util::Helper", "Inferred")]
    );
  }
}

#[test]
fn an_import_that_stops_resolving_matches_a_cold_build() {
  // `pkg/sub.py` re-exports `other.helper`, so `pkg.sub.helper()` goes to
  // `other.py::helper` while `pkg` is a project import. Deleting
  // `pkg/sub.py` leaves the target in place, but `pkg` no longer names a
  // project file, so the call is on an object again.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  write(&root.join("pkg/__init__.py"), "");
  write(&root.join("other.py"), "def helper():\n    pass\n");
  write(&root.join("pkg/sub.py"), "from other import helper\n");
  write(
    &root.join("main.py"),
    "import pkg.sub\nimport other\n\n\ndef go():\n    pkg.sub.helper()\n",
  );
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("other.py::helper", "Inferred")]
  );
  std::fs::remove_file(root.join("pkg/sub.py")).unwrap();
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(incremental, cold);
  assert_eq!(cold, vec![pair("[unresolved] helper", "Ambiguous")]);
}

#[test]
fn python_a_dotted_module_call_keeps_its_free_function() {
  // `import pkg.sub` binds `pkg`, so `pkg.sub.helper()` is a call through
  // a module, not on an object. `import ext.utils` names no project file. The file is not `mod.py`, whose folder
  // would name the module anyway.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pkg/__init__.py"), "");
  write(&root.join("pkg/sub.py"), "def helper():\n    pass\n");
  write(&root.join("other.py"), "def helper():\n    pass\n");
  write(
    &root.join("main.py"),
    "import pkg.sub\nimport ext.utils\n\ndef go():\n    pkg.sub.helper()\n    ext.utils.helper()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("pkg/sub.py::helper", "Inferred")]
  );
  // `ext` is not a project package, so its call takes no project function.
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("[unresolved] helper", "Ambiguous")]
  );
}

#[test]
fn python_a_module_in_parentheses_keeps_its_free_function() {
  // `(utils).run()` is `utils.run()`, and so is `( utils ).run()` or a
  // module name on a line of its own between the parentheses (#149).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("utils.py"), "def run():\n    pass\n");
  write(&root.join("other.py"), "def run():\n    pass\n");
  write(
    &root.join("main.py"),
    "import utils\n\ndef go():\n    (utils).run()\n    ( utils ).run()\n    (\n        utils\n    ).run()\n    (a + b).run()\n",
  );
  for line in [4, 5, 6] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("utils.py::run", "Inferred")],
      "line {line}"
    );
  }
  // An expression in parentheses is still an object.
  assert_eq!(
    call_targets_on_line(root, 9),
    vec![pair("[unresolved] run", "Ambiguous")]
  );
}

#[test]
fn typescript_a_namespace_in_parentheses_keeps_its_free_function() {
  // `( utils ).helper()` is `utils.helper()` through `import * as utils`
  // (#149).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("utils.ts"), "export function helper() {}\n");
  write(&root.join("other.ts"), "export function helper() {}\n");
  write(
    &root.join("main.ts"),
    "import * as utils from \"./utils\";\n\nexport function go() {\n  (utils).helper();\n  ( utils ).helper();\n  (\n    utils\n  ).helper();\n}\n",
  );
  for line in [4, 5, 6] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("utils.ts::helper", "Inferred")],
      "line {line}"
    );
  }
}

#[test]
fn python_a_call_on_a_literal_is_not_a_call_to_an_imported_free_function() {
  // `"x"` has no name at its head, so nothing it names can be an import:
  // `"x".upper()` is a call on an object even with `upper` imported.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("util.py"), "def upper(s):\n    pass\n");
  write(
    &root.join("main.py"),
    "from util import upper\n\ndef go():\n    \"x\".upper()\n    \"a::b\".upper()\n    'a\\\\b'.upper()\n",
  );
  // A literal is no path, whatever it holds.
  for line in [4, 5, 6] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("[unresolved] upper", "Ambiguous")],
      "line {line}"
    );
  }
}

/// A project whose `main.py` calls `get` on `client`, imported from
/// `vendor`, beside an import of a project module with a free `get`.
fn python_vendor_client_project() -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(
    &root.join("main.py"),
    "from vendor import client\nimport helpers\n\ndef go():\n    client.get()\n    helpers.get()\n",
  );
  tmp
}

#[test]
fn python_a_value_from_an_external_module_is_an_object() {
  // `vendor` is not in the project, so `client` cannot be a project module
  // and `client.get()` is not `helpers.get`.
  let tmp = python_vendor_client_project();
  let root = tmp.path();
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("helpers.py::get", "Exact")]
  );
}

#[test]
fn python_an_external_module_is_an_object() {
  // `import requests` binds a module the project does not have.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(
    &root.join("main.py"),
    "import requests\nimport helpers\n\ndef go():\n    requests.get()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
}

#[test]
fn typescript_a_binding_from_an_external_package_is_an_object() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("helpers.ts"),
    "export function get() {}\nexport function other() {}\n",
  );
  write(
    &root.join("main.ts"),
    "import { client } from \"vendor\";\nimport * as api from \"vendor-api\";\nimport { other } from \"./helpers\";\n\nexport function go() {\n  client.get();\n  api.get();\n  other();\n}\n",
  );
  for line in [6, 7] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("[unresolved] get", "Ambiguous")],
      "line {line}"
    );
  }
}

#[test]
fn python_a_value_from_a_project_module_keeps_its_candidates() {
  // `api` is a project module, so what `client` is stays open: the rule
  // does not apply and pass C decides as before.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(&root.join("api.py"), "client = None\n");
  write(
    &root.join("main.py"),
    "from api import client\nimport helpers\n\ndef go():\n    client.get()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("helpers.py::get", "Inferred")]
  );
}

#[test]
fn python_an_external_module_added_later_matches_a_cold_build() {
  // The update that adds `vendor.py` does not extract `main.py` again.
  let tmp = python_vendor_client_project();
  let root = tmp.path();
  let _ = callee_targets(root, "go", true);
  write(&root.join("vendor.py"), "client = None\n");
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(incremental, cold);
  assert!(
    cold.iter().filter(|t| t.0 == "helpers.py::get").count() == 2,
    "with vendor.py in the project both calls may reach helpers.get: {cold:?}"
  );
}

#[test]
fn python_a_project_module_removed_later_matches_a_cold_build() {
  let tmp = python_vendor_client_project();
  let root = tmp.path();
  write(&root.join("vendor.py"), "client = None\n");
  let _ = callee_targets(root, "go", true);
  std::fs::remove_file(root.join("vendor.py")).unwrap();
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(incremental, cold);
  assert!(
    cold.iter().filter(|t| t.0 == "helpers.py::get").count() == 1,
    "with vendor.py gone only helpers.get() reaches helpers.get: {cold:?}"
  );
}

#[test]
fn python_a_value_from_a_relative_import_keeps_its_candidates() {
  // `.globals` is a project module, so `current_app` counts as an import
  // the rule does not apply to: the call keeps its free-function
  // candidate, as before the rule.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("pkg/__init__.py"), "");
  write(&root.join("pkg/globals.py"), "current_app = None\n");
  write(
    &root.join("pkg/helpers.py"),
    "from .globals import current_app\n\ndef make_response():\n    current_app.make_response()\n",
  );
  assert_eq!(
    call_targets_of_on_line(root, "make_response", 4),
    vec![pair("pkg/helpers.py::make_response", "Inferred")]
  );
}

#[test]
fn python_one_line_importing_an_external_and_a_project_module() {
  // `import requests, helpers` is one line with two modules: only
  // `requests` is external.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(
    &root.join("main.py"),
    "import requests, helpers\n\ndef go():\n    requests.get()\n    helpers.get()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 4),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
  assert_eq!(
    call_targets_on_line(root, 5),
    vec![pair("helpers.py::get", "Exact")]
  );
}

#[test]
fn python_a_value_from_an_external_module_on_several_lines_is_an_object() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(
    &root.join("main.py"),
    "from vendor import (\n    client,\n)\nimport helpers\n\ndef go():\n    client.get()\n",
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
}

#[test]
fn python_an_external_module_added_later_keeps_no_method_a_cold_build_drops() {
  // While `vendor` is external, `client.get()` can only be a method, and
  // `Client.get` is the one the dep graph leaves. Once `vendor.py` is in
  // the project, `client` may be a module and `helpers.get` comes back:
  // the update must not keep the method a cold build no longer picks.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("cli.py"),
    "class Client:\n    def get(self):\n        pass\n",
  );
  write(&root.join("helpers.py"), "def get():\n    pass\n");
  write(
    &root.join("main.py"),
    "from vendor import client\nimport cli\nimport helpers\n\ndef go():\n    client.get()\n",
  );
  let before = callee_targets(root, "go", true);
  assert_eq!(before, vec![pair("cli.py::Client::get", "Inferred")]);
  write(&root.join("vendor.py"), "client = None\n");
  let incremental = callee_targets(root, "go", false);
  let cold = callee_targets(root, "go", true);
  assert_eq!(incremental, cold);
}

#[test]
fn python_a_same_file_override_of_an_imported_class_survives_an_update() {
  // `Client.get()` names the local `class Client(Client)`, which pass A
  // finds in the file (Exact). The import binding of `Client` does not
  // change that, so an update elsewhere must keep it, as a cold build does.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("base.py"),
    "class Client:\n    def get(self):\n        pass\n",
  );
  write(
    &root.join("other.py"),
    "class Other:\n    def get(self):\n        pass\n",
  );
  write(
    &root.join("main.py"),
    "from base import Client\nimport other\n\nclass Client(Client):\n    def get(self):\n        pass\n\ndef go():\n    Client.get(None)\n",
  );
  let cold = callee_targets(root, "go", true);
  assert_eq!(cold, vec![pair("main.py::Client::get", "Exact")]);
  write(
    &root.join("other.py"),
    "class Other:\n    def get(self):\n        pass\n# edit\n",
  );
  assert_eq!(callee_targets(root, "go", false), cold);
}

/// A module-level object of imported functions (`const api = { fetchUser }`)
/// for `typescript_a_call_through_a_local_object_*`: `lib` holds the
/// functions, `main` the object and the calls.
fn local_object_project(main: &str) -> tempfile::TempDir {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/lib.ts"),
    "export function fetchUser() {}\nexport function other() {}\n",
  );
  write(&root.join("src/main.ts"), main);
  tmp
}

#[test]
fn typescript_a_call_through_a_local_object_reaches_the_imported_function() {
  // `api.fetchUser()` calls the imported `fetchUser`, which the object
  // holds under its own name (#147). `api.other()` names no property of
  // the object, so it is no call to the imported `other`.
  let tmp = local_object_project(
    "import { fetchUser, other } from \"./lib\";\n\nconst api = { fetchUser };\n\nexport function go() {\n  api.fetchUser();\n  api.other();\n}\n",
  );
  let root = tmp.path();
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("[unresolved] other", "Ambiguous")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_follows_a_keyed_property() {
  // `{ get: fetchUser }` holds `fetchUser` under the key `get`; an
  // exported object is the same object.
  let tmp = local_object_project(
    "import { fetchUser } from \"./lib\";\n\nexport const api = { get: fetchUser };\n\nexport function go() {\n  api.get();\n  api.fetchUser();\n}\n",
  );
  let root = tmp.path();
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("[unresolved] fetchUser", "Ambiguous")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_keeps_only_what_the_object_holds() {
  // A later spread or a computed key may replace any property before it,
  // a later key replaces an earlier one of that name, and a `let` object
  // can be assigned another, so none of these calls names an import.
  let tmp = local_object_project(
    "import { fetchUser, other } from \"./lib\";\n\nconst spread = { fetchUser, ...extra };\nconst computed = { fetchUser, [key]: other };\nconst replaced = { fetchUser, fetchUser: () => 1 };\nlet mutable = { fetchUser };\n\nexport function go() {\n  spread.fetchUser();\n  computed.fetchUser();\n  replaced.fetchUser();\n  mutable.fetchUser();\n}\n",
  );
  let root = tmp.path();
  for line in 9..=12 {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("[unresolved] fetchUser", "Ambiguous")],
      "line {line}"
    );
  }
}

#[test]
fn javascript_a_call_through_a_local_object_reaches_the_imported_function() {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("src/lib.js"), "export function fetchUser() {}\n");
  write(
    &root.join("src/main.js"),
    "import { fetchUser } from \"./lib\";\n\nconst api = { fetchUser, load: fetchUser };\n\nexport function go() {\n  api.fetchUser();\n  api.load();\n}\n",
  );
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("src/lib.js::fetchUser", "Exact")]
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("src/lib.js::fetchUser", "Exact")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_follows_its_import_on_update() {
  // The update re-resolves the call when only `lib.ts` changes, as a cold
  // build does: through a re-export, and back.
  let tmp = local_object_project(
    "import { fetchUser } from \"./lib\";\n\nconst api = { fetchUser };\n\nexport function go() {\n  api.fetchUser();\n}\n",
  );
  let root = tmp.path();
  std::fs::create_dir_all(root.join(".git")).unwrap();
  assert_eq!(
    callee_targets(root, "go", true),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
  write(
    &root.join("src/users.ts"),
    "export function fetchUser() {}\n",
  );
  write(
    &root.join("src/lib.ts"),
    "export { fetchUser } from \"./users\";\n",
  );
  let incremental = callee_targets(root, "go", false);
  assert_eq!(incremental, callee_targets(root, "go", true));
  assert_eq!(
    incremental,
    vec![pair("src/users.ts::fetchUser", "Inferred")]
  );
  write(
    &root.join("src/lib.ts"),
    "\nexport function fetchUser() {}\n",
  );
  let incremental = callee_targets(root, "go", false);
  assert_eq!(incremental, callee_targets(root, "go", true));
  assert_eq!(incremental, vec![pair("src/lib.ts::fetchUser", "Exact")]);
}

#[test]
fn typescript_a_call_through_a_local_object_follows_an_alias_and_an_earlier_spread() {
  // A spread before the property cannot replace it, and an aliased import
  // held under a key calls the function its module declares.
  let tmp = local_object_project(
    "import { fetchUser as fu } from \"./lib\";\n\nconst api = { ...extra, get: fu };\n\nexport function go() {\n  api.get();\n}\n",
  );
  let root = tmp.path();
  assert_eq!(
    call_targets_on_line(root, 6),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_named_cls_is_not_a_call_on_the_class() {
  // `cls` is a self keyword in Python, not in TypeScript: `cls.get()` calls
  // the imported `fetchUser`, not the class's own method of that name.
  let tmp = local_object_project(
    "import { fetchUser } from \"./lib\";\n\nconst cls = { get: fetchUser };\n\nexport class C {\n  fetchUser() {}\n  go() {\n    cls.get();\n  }\n}\n",
  );
  let root = tmp.path();
  assert_eq!(
    call_targets_of_on_line(root, "C.go", 8),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_of_an_external_import_takes_no_project_function() {
  // `get` comes from an external package, so `api.get()` is no call to the
  // project's `util.ts::get`, which the dep graph reaches.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/util.ts"),
    "export function get() {}\nexport const x = 1;\n",
  );
  write(
    &root.join("src/main.ts"),
    "import { get } from \"axios\";\nimport { x } from \"./util\";\n\nconst api = { get };\n\nexport function go() {\n  api.get();\n}\n",
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_reads_keys_as_javascript_does() {
  // `"\u0067et"` is the key `get`, so it replaces the property before it,
  // and so does an escaped shorthand name; a number key replaces no name key; `__proto__: x` sets the prototype and
  // holds no property.
  let tmp = local_object_project(
    "import { fetchUser, other } from \"./lib\";\n\nconst escaped = { get: fetchUser, \"\\u0067et\": other };\nconst numbered = { get: fetchUser, 404: other };\nconst proto = { __proto__: fetchUser };\nconst shorthand = { other: fetchUser, \\u006fther };\n\nexport function go() {\n  escaped.get();\n  numbered.get();\n  proto.__proto__();\n  shorthand.other();\n}\n",
  );
  let root = tmp.path();
  assert_eq!(
    call_targets_on_line(root, 9),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
  assert_eq!(
    call_targets_on_line(root, 10),
    vec![pair("src/lib.ts::fetchUser", "Exact")]
  );
  assert_eq!(
    call_targets_on_line(root, 11),
    vec![pair("[unresolved] __proto__", "Ambiguous")]
  );
  // `\u006fther` is the shorthand `other: other`: an escaped name replaces
  // the key before it, as an escaped string key does.
  assert_eq!(
    call_targets_on_line(root, 12),
    vec![pair("[unresolved] other", "Ambiguous")]
  );
}

#[test]
fn typescript_a_call_through_a_local_object_reads_quoted_keys_and_methods() {
  // `"get"` and `'get'` are the key `get`. A method or a getter named `get`
  // replaces the property before it, so the object no longer holds the
  // import under that key.
  let tmp = local_object_project(
    "import { fetchUser } from \"./lib\";\n\nconst double = { \"get\": fetchUser };\nconst single = { 'get': fetchUser };\nconst method = { get: fetchUser, get() {} };\nconst getter = { get: fetchUser, get get() { return 1; } };\n\nexport function go() {\n  double.get();\n  single.get();\n  method.get();\n  getter.get();\n}\n",
  );
  let root = tmp.path();
  for line in [9, 10] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("src/lib.ts::fetchUser", "Exact")],
      "line {line}"
    );
  }
  for line in [11, 12] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("[unresolved] get", "Ambiguous")],
      "line {line}"
    );
  }
}

#[test]
fn typescript_a_held_external_import_takes_no_function_of_the_module_the_object_is_named_after() {
  // `util` is an object, not the module `util.ts`: a project function is no
  // candidate for `get` from "axios" because the object shares a file's name.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(
    &root.join("src/util.ts"),
    "export function get() {}\nexport const x = 1;\n",
  );
  write(
    &root.join("src/main.ts"),
    "import { get } from \"axios\";\nimport { x } from \"./util\";\n\nconst util = { fetch: get };\n\nexport function go() {\n  util.fetch();\n}\n",
  );
  assert_eq!(
    call_targets_on_line(root, 7),
    vec![pair("[unresolved] get", "Ambiguous")]
  );
}

#[test]
fn typescript_a_held_import_its_module_does_not_declare_resolves_as_a_call_with_a_receiver() {
  // `./lib` does not declare `fetchUser`, so the call goes on to pass C,
  // which the dep graph limits to what `main.ts` reaches: `other.ts` is not
  // reached. An object named `cls` is no self keyword here.
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  write(&root.join("src/lib.ts"), "export const y = 1;\n");
  write(
    &root.join("src/other.ts"),
    "export function fetchUser() {}\n",
  );
  write(
    &root.join("src/main.ts"),
    "import { fetchUser } from \"./lib\";\n\nconst cls = { load: fetchUser };\nconst api = { load: fetchUser };\n\nexport function go() {\n  cls.load();\n  api.load();\n}\n",
  );
  for line in [7, 8] {
    assert_eq!(
      call_targets_on_line(root, line),
      vec![pair("[unresolved] fetchUser", "Ambiguous")],
      "line {line}"
    );
  }
}
