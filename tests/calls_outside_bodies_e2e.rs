//! A call that a declaration makes outside of a body has the declaration as its
//! caller: in a decorator, a parameter's default or a base's arguments (#333), and
//! in the value of a TypeScript or Python field or variable (#287).

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  stdout(&out)
}

/// The callers of `target` in a repo of one file, sorted.
fn callers(file: &str, text: &str, target: &str) -> Vec<String> {
  let r = Repo::new();
  r.write(file, text);
  let out = ok(&r, &["callers", target, "."]);
  let rows = out.lines().filter(|l| l.contains(&format!("{file}::")));
  let name = |l: &str| {
    let source = l.split(&format!("{file}::")).nth(1).unwrap_or_default();
    source
      .split_whitespace()
      .next()
      .unwrap_or_default()
      .to_string()
  };
  let mut names: Vec<_> = rows.filter(|l| l.starts_with(file)).map(name).collect();
  names.sort();
  names
}

const PY: &str = "\
def option(name):
    return lambda f: f


def cached(f):
    return f


def now():
    return 0


@option('--url')
@cached
def main(at=now(), *, by: option('by') = 1):
    return at


def base():
    return object


@cached
class Cli(base()):
    @staticmethod
    @option('x')
    def run(at=now()):
        pass


API = now()


class Box:
    def _make():
        return 1

    made = _make()
    at: int = now()

    def go(self):
        return _make()


def _make():
    return 2
";

#[test]
fn python_decorators_defaults_and_values() {
  let of = |target| callers("a.py", PY, target);
  assert_eq!(of("option"), ["Cli::run", "main"]);
  assert_eq!(of("cached"), ["Cli", "main"]);
  assert_eq!(of("now"), ["API", "Box::at", "Cli::run", "main"]);
  assert_eq!(of("base"), ["Cli"]);
  // The body of a class sees what it binds, which its methods do not.
  assert_eq!(of("Box._make"), ["Box::made"]);
  assert_eq!(of("a.py::_make"), ["Box::go"]);
}

/// A lambda in the decorator of a method is given the object.
#[test]
fn the_self_of_a_lambda_in_a_decorator_is_of_the_class() {
  let text = "\
class Box:
    def key(self):
        return 1

    @cached(key=lambda self: self.key())
    def run(self):
        return 2


class Cart:
    def key(self):
        return 3
";
  assert_eq!(callers("a.py", text, "Box.key"), ["Box::run"]);
}

const TS: &str = "\
function option(x: any): any { return x; }
function sealed(c: any) { return c; }
function now() { return 0; }
function mixed(c: any) { return c; }
class Root {}
export function main(at = now()) { return at; }
export const arrow = (at = now()) => at;
@option('--url') @sealed class Cli extends mixed(Root) {
  constructor(@option('x') private x: any) { super(); }
  @option('run') run(at = now()) { return at; }
  made = now();
  late = () => { now(); return this.run(); };
}
@option('out') export class Out {}
export const api = now();
const object = { get: () => now() };
enum Kind { A = now() }
";

#[test]
fn typescript_decorators_defaults_and_values() {
  let of = |target| callers("a.ts", TS, target);
  assert_eq!(of("option"), ["Cli", "Cli::constructor", "Cli::run", "Out"]);
  assert_eq!(of("sealed"), ["Cli"]);
  assert_eq!(of("mixed"), ["Cli"]);
  let mut all = [
    "main",
    "arrow",
    "Cli::run",
    "Cli::made",
    "Cli::late",
    "api",
    "object",
    "Kind::A",
  ];
  all.sort();
  assert_eq!(of("now"), all);
  assert_eq!(of("run"), ["Cli::late"]);
}

#[test]
fn other_languages_have_defaults_too() {
  for (file, text, caller) in [
    ("a.kt", "fun now() = 0\nfun main(at: Int = now()) = at\n", "main"),
    (
      "a.scala",
      "object O {\n  def now() = 0\n  def main(at: Int = now())(by: Int = 1) = at\n}\n",
      "O::main",
    ),
    (
      "a.cpp",
      "int now() { return 0; }\nint main(int at = now()) { return at; }\n",
      "main",
    ),
    (
      "b.cpp",
      "int now() { return 0; }\nstruct Box { int at; Box() : at(now()) {} };\n",
      "Box::Box",
    ),
    ("a.rb", "def now\n  0\nend\n\ndef main(at = now())\n  at\nend\n", "main"),
    (
      "a.php",
      "<?php\nclass now {}\nfunction main($at = new now()) { return $at; }\n",
      "main",
    ),
    (
      "a.cs",
      "class B { public B(int x) {} public static int now() { return 0; } }\nclass D : B { D() : base(B.now()) {} }\n",
      "D::D",
    ),
  ] {
    assert_eq!(callers(file, text, "now"), [caller], "{file}");
  }
}

#[test]
fn a_type_that_calls_is_still_a_type() {
  let r = Repo::new();
  r.write("a.py", PY);
  r.write(
    "b.py",
    "from a import cached\n\n\nclass Outer:\n    @cached\n    class Inner:\n        pass\n\n    def go(self):\n        return 1\n",
  );
  let callees = ok(&r, &["callees", "Cli", "."]);
  assert!(callees.starts_with("# 2 callee(s)"), "{callees}");
  for target in ["a.py::cached", "a.py::base"] {
    assert!(callees.contains(target), "{target}: {callees}");
  }
  let impact = ok(&r, &["impact", "cached", "."]);
  assert!(impact.contains("class Cli  (a.py)"), "{impact}");
  // As a caller it has its own kind and line.
  let context = ok(&r, &["context", "base", ".", "--json"]);
  let doc: serde_json::Value = serde_json::from_str(&context).unwrap();
  let entries = doc["report"]["entries"].as_array().unwrap();
  let class = entries.iter().find(|e| e["qn"] == "a.py::Cli").unwrap();
  assert_eq!(class["kind"], "class", "{context}");
  assert_eq!(class["line"], 23, "{context}");
  // A nested class is no method of the one around it.
  let context = ok(&r, &["context", "Outer", ".", "--json"]);
  assert!(
    !context.contains("\"qn\": \"b.py::Outer::Inner\""),
    "{context}"
  );
}
