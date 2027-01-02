//! A private function of Kotlin or Java takes calls from its own file alone, and so does one
//! that a TypeScript or JavaScript module does not export. A call of its name in another
//! file is to another function (#166).

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, name: &str, rebuild: bool) -> Vec<String> {
  let mut args = vec!["callees", name, "."];
  args.extend(rebuild.then_some("--rebuild"));
  let out = r.run(&args);
  assert!(out.status.success(), "{name}: {}", stderr(&out));
  let text = stdout(&out);
  let rows = text.lines().skip(1).filter(|l| !l.is_empty());
  let words = rows.map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "));
  words.collect()
}

#[test]
fn a_private_function_takes_calls_from_its_own_file_alone() {
  for (ext, head, own, other) in [
    (
      "kt",
      "package p\n\n",
      "class A {\n  private fun rate() = 1\n  fun own() = rate()\n}\n",
      "class B {\n  fun use() = rate()\n}\n",
    ),
    (
      "java",
      "package p;\n\n",
      "class A {\n  private int rate() { return 1; }\n  int own() { return rate(); }\n}\n",
      "class B {\n  int use() { return rate(); }\n}\n",
    ),
  ] {
    let r = Repo::new();
    let (a, b) = (format!("p/A.{ext}"), format!("p/B.{ext}"));
    r.write(&a, &format!("{head}{own}"));
    r.write(&b, &format!("{head}{other}"));
    let rate = format!("{a}::p::A::rate (Exact)");
    let open = "[unresolved] rate (Ambiguous)";
    assert_eq!(callees(&r, "own", false), [rate.as_str()]);
    assert_eq!(callees(&r, "use", false), [open]);
    // What is no longer private is called from there, in an update as in a rebuild, and
    // the other way round.
    for (text, want) in [
      (own.replace("private ", ""), rate.as_str()),
      (own.to_string(), open),
    ] {
      r.write(&a, &format!("{head}{text}"));
      for rebuild in [false, true] {
        assert_eq!(
          callees(&r, "use", rebuild),
          [want],
          "{ext} {rebuild}: {text}"
        );
      }
    }
  }
}

#[test]
fn a_function_that_a_module_keeps_takes_calls_from_its_own_file_alone() {
  let r = Repo::new();
  r.write("b.ts", "export function use() { return rate(); }\n");
  r.write("c.ts", "export function rest() { return 1; }\n");
  let (rate, open) = ("a.ts::rate (Exact)", "[unresolved] rate (Ambiguous)");
  let own = "function rate() { return 1; }\nfunction own() { return rate(); }\n";
  for (head, tail, want) in [
    ("", "export {};", open),
    ("import './c';", "", open),
    ("const c = require('./c');", "", open),
    ("", "export { rate } from './c';", open),
    ("", "export const go = () => { rate(); };", open),
    (
      "",
      "export const go = (xs: any[]) => { return xs.map(rate); };",
      open,
    ),
    ("", "export const go = (xs: any[]) => xs.map(rate);", open),
    ("", "export const go = rate => rate + 1;", open),
    (
      "import './c';",
      "rate.title = 'r'; type R = typeof rate;",
      open,
    ),
    (
      "import './c';",
      "const api = { get: function rate() {} }; api.go = () => [rate];",
      open,
    ),
    (
      "import './c';",
      "if (typeof rate === 'function') { (rate)(); } function set(o: any) { o[rate] = 1; }",
      open,
    ),
    ("export ", "", rate),
    ("", "export { rate };", rate),
    ("", "export default wrap(rate);", rate),
    ("", "export const api = { rate, own };", rate),
    ("", "module.exports = { rate, own };", rate),
    ("import './c';", "global.rate = rate;", rate),
    (
      "import './c';",
      "Object.assign(globalThis, { rate });",
      rate,
    ),
    ("import './c';", "if (ready) { register(rate); }", rate),
    (
      "import './c';",
      "on('load', () => { window.rate = rate; });",
      rate,
    ),
    // A script, whose functions every other one sees.
    ("", "window.onload = start;", rate),
  ] {
    let head = if head.ends_with(';') {
      format!("{head}\n")
    } else {
      head.to_string()
    };
    let text = format!("{head}{own}{tail}\n");
    r.write("a.ts", &text);
    for rebuild in [false, true] {
      assert_eq!(callees(&r, "use", rebuild), [want], "{rebuild}: {text}");
    }
    assert_eq!(callees(&r, "own", false), [rate], "{text}");
  }
}

/// An object can hold a function that its module does not export.
#[test]
fn a_function_that_a_module_keeps_is_still_called_on_an_object() {
  let r = Repo::new();
  r.write(
    "b.ts",
    "import { create } from './a';\nexport function use() { return create().rate(); }\n",
  );
  for head in ["", "export "] {
    r.write(
      "a.ts",
      &format!(
        "{head}function rate() {{ return 1; }}\nexport function create() {{ return {{ rate }}; }}\n"
      ),
    );
    for rebuild in [false, true] {
      let found = callees(&r, "use", rebuild);
      let want = ["a.ts::create (Exact)", "a.ts::rate (Inferred)"];
      assert_eq!(found, want, "{rebuild}: {head}");
    }
  }
  // `this` is none that the module could have handed the function to.
  r.write("a.ts", "import './b';\nfunction rate() { return 1; }\n");
  r.write("b.ts", "export function use() { return this.rate(); }\n");
  for rebuild in [false, true] {
    let found = callees(&r, "use", rebuild);
    assert_eq!(found, ["[unresolved] rate (Ambiguous)"], "{rebuild}");
  }
}

/// What a test framework's types export is called through an import alone.
#[test]
fn a_global_is_no_export_of_a_stub() {
  let r = Repo::new();
  r.write(
    "types/utils.d.ts",
    "export function check(name: string): void;\n",
  );
  r.write("a.ts", "export function f() { check('a'); }\n");
  r.write(
    "b.ts",
    "import { check } from './types/utils';\nexport function g() { check('b'); }\n",
  );
  // An import can lead there through another file.
  r.write("types/index.d.ts", "export { check } from './utils';\n");
  r.write(
    "c.ts",
    "import { check } from './types/index';\nexport function h() { check('c'); }\n",
  );
  for stub in [
    "function check(name: string): void;\nexport { check };\n",
    "export function check(name: string): void;\n",
  ] {
    r.write("types/utils.d.ts", stub);
    assert_eq!(callees(&r, "f", false), ["[unresolved] check (Ambiguous)"]);
    assert_eq!(callees(&r, "g", false), ["types/utils.d.ts::check (Exact)"]);
  }
  assert_eq!(callees(&r, "h", false), ["types/utils.d.ts::check (Exact)"]);
  // One without an import and an export is there for every file.
  r.write("globals.d.ts", "function track(name: string): void;\n");
  r.write("d.ts", "export function i() { track('d'); }\n");
  assert_eq!(callees(&r, "i", false), ["globals.d.ts::track (Exact)"]);
}

/// A record has the constructor of its components too, which is not written.
#[test]
fn a_record_with_a_private_constructor_is_built_from_elsewhere() {
  let r = Repo::new();
  let tax = "record Tax(int rate) {\n  private Tax() { this(0); }\n}\n";
  r.write("p/Tax.java", &format!("package p;\n\n{tax}"));
  let shop = "class Shop {\n  Object open() { return new Tax(5); }\n}\n";
  r.write("p/Shop.java", &format!("package p;\n\n{shop}"));
  assert_eq!(
    callees(&r, "open", false),
    ["p/Tax.java::p::Tax::Tax (Exact)"]
  );
}
