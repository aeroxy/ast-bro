//! What the value of a variable or a field calls has that variable as its caller, in
//! TypeScript, JavaScript and Python (#287), and a class field that holds a function is a
//! method.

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
  let rows = out
    .lines()
    .filter_map(|l| l.split(&format!(" {file}::")).nth(1));
  let mut names: Vec<_> = rows
    .map(|l| l.split_whitespace().next().unwrap_or_default().to_string())
    .collect();
  names.sort();
  names
}

const PY: &str = "\
def now():
    return 0


API = now()
now = API or now()


class Box:
    first = _make()

    def _make():
        return 1

    made = _make()
    each = [_make() for _ in range(2)]
    both = (_make(), lambda: _make())
    at: int = now()

    def go(self):
        return _make()


def _make():
    return 2
";

#[test]
fn a_python_value_is_a_caller() {
  assert_eq!(callers("a.py", PY, "now"), ["API", "Box::at", "now"]);
  // The body of a class sees what it has bound by then. A comprehension and a lambda in it
  // and its methods do not.
  assert_eq!(callers("a.py", PY, "Box._make"), ["Box::both", "Box::made"]);
  let of_file = ["Box::both", "Box::each", "Box::first", "Box::go"];
  assert_eq!(callers("a.py", PY, "a.py::_make"), of_file);
}

/// What the body of a class gives a name hides the file's function of it, and a method that
/// had the name before.
#[test]
fn a_call_in_the_body_of_a_class_is_of_its_last_binding() {
  let text = "\
def make():
    return 2


def rate():
    return 3


class Box:
    make: int
    before = make()

    def make():
        return 1

    each = [x for x in make()]
    late = lambda at=make(): make()
    make = other
    after = make()
    del make
    again = make()

    class rate:
        pass

    last = rate()
";
  assert_eq!(
    callers("a.py", text, "Box.make"),
    ["Box::each", "Box::late"]
  );
  let of_file = ["Box::again", "Box::before", "Box::late"];
  assert_eq!(callers("a.py", text, "a.py::make"), of_file);
  assert!(callers("a.py", text, "a.py::rate").is_empty());
}

/// The default of a lambda is read where the lambda stands.
#[test]
fn a_default_of_a_lambda_is_a_call_of_the_value() {
  let text = "def helper():\n    return 1\n\n\nrun = lambda helper=helper(): helper()\n";
  assert_eq!(callers("a.py", text, "helper"), ["run"]);
}

const JS: &str = "\
function now() { return 0; }
function memo(f) { return f; }
class Cli {
  made = now();
  static late = async () => { now(); };
  #own = function () { return now(); };
  @log() run() {}
  @log() again = (at = 1) => this.run();
}
export const api = now(), other = 1;
export const Button = memo((props) => { now(); });
const object = { get: () => now() };
export default class extends Cli {}
";

#[test]
fn a_typescript_value_is_a_caller() {
  for file in ["a.ts", "a.js"] {
    assert_eq!(
      callers(file, JS, "now"),
      [
        "Button",
        "Cli::#own",
        "Cli::late",
        "Cli::made",
        "api",
        "object"
      ],
      "{file}"
    );
    assert_eq!(callers(file, JS, "memo"), ["Button"], "{file}");
    assert_eq!(callers(file, JS, "Cli.run"), ["Cli::again"], "{file}");
    let r = Repo::new();
    r.write(file, JS);
    let map = ok(&r, &["map", file]);
    for row in [
      "    made  L4",
      "    static late = async () =>  L5",
      "    #own = function ()  L6",
      "    @log() again = (at = 1) =>  L8",
    ] {
      assert!(map.contains(row), "{file}: {row}: {map}");
    }
    let map = ok(&r, &["map", file, "--no-private"]);
    assert!(map.contains(" made") && !map.contains("#own"), "{map}");
    let map = ok(&r, &["map", file, "--json", "--compact"]);
    assert!(map.contains(r#""kind":"method","name":"late""#), "{map}");
  }
}

/// Parentheses and a cast around a function change nothing, and a generator is one too.
#[test]
fn a_wrapped_function_is_a_function() {
  let text = "\
function now() { return 0; }
class Cli {
  run = ((at: number) => { now(); }) as Handler;
  each = function* () { now(); };
  go() { this.run(1); this.each(); }
}
export const draw = ((n: number) => now()) satisfies Draw;
export const walk = function* () { now(); };
function use() { draw(1); walk(); }
";
  let of_now = ["Cli::each", "Cli::run", "draw", "walk"];
  assert_eq!(callers("a.ts", text, "now"), of_now);
  for name in ["Cli.run", "Cli.each"] {
    assert_eq!(callers("a.ts", text, name), ["Cli::go"], "{name}");
  }
  for name in ["draw", "walk"] {
    assert_eq!(callers("a.ts", text, name), ["use"], "{name}");
  }
  let r = Repo::new();
  r.write("a.ts", text);
  let map = ok(&r, &["map", "a.ts"]);
  for row in [
    "    run = (at: number) =>  L3",
    "    each = function* ()  L4",
    "export const draw = (n: number) =>  L7",
    "export const walk = function* ()  L8",
  ] {
    assert!(map.contains(row), "{row}: {map}");
  }
}

/// What is imported from a module that exports a variable of the name is that variable, and no
/// function of another module.
#[test]
fn an_imported_variable_is_no_function_elsewhere() {
  let r = Repo::new();
  r.write(
    "dom.ts",
    "export const render = ((n: number) => n) as Render;\n",
  );
  r.write(
    "use.ts",
    "import { render } from './test';\nexport function go() { render(1); }\n",
  );
  let open = "[unresolved] render  (Ambiguous)";
  for (module, want) in [
    (
      "export * from './dom';\nexport const render = base as Render;\n",
      open,
    ),
    ("export function render() {}\n", "test.ts::render  (Exact)"),
    ("export const render = base as Render;\n", open),
    ("export * from './dom';\n", "dom.ts::render  (Exact)"),
    ("const render = make();\nexport { render };\n", open),
    (
      "export const render = make();\nexport interface render {}\n",
      open,
    ),
    // Of the same name it is that function.
    (
      "import * as dom from './dom';\nexport const render = dom.render;\n",
      "dom.ts::render  (Exact)",
    ),
    (
      "import * as dom from './dom';\nexport const render = (dom.render) as Render;\n",
      "dom.ts::render  (Exact)",
    ),
    (
      "import * as dom from './dom';\nexport const render:Render=dom.render;\n",
      "dom.ts::render  (Exact)",
    ),
  ] {
    r.write("test.ts", module);
    let updated = ok(&r, &["callees", "go", "."]);
    assert!(updated.contains(want), "{module}: {updated}");
    let built = ok(&r, &["callees", "go", ".", "--rebuild"]);
    assert_eq!(updated, built, "{module}");
  }
}

/// Nor is the variable that holds a module what the module exports.
#[test]
fn a_module_in_a_variable_is_what_it_exports() {
  let r = Repo::new();
  for (file, text) in [
    (
      "total.js",
      "function total() { return 1; }\nmodule.exports = total;\n",
    ),
    (
      "index.js",
      "const total = require('./total');\nmodule.exports = { total };\n",
    ),
    (
      "app.js",
      "const { total } = require('./index');\nfunction go() { total(); }\n",
    ),
  ] {
    r.write(file, text);
  }
  let found = ok(&r, &["callees", "go", "."]);
  assert!(found.contains("total.js::total"), "{found}");
}

#[test]
fn a_field_that_holds_a_function_is_called() {
  let r = Repo::new();
  r.write(
    "api.ts",
    "export class API {\n  static make = (n: number) => n;\n  size = 1;\n}\n",
  );
  r.write(
    "ui.ts",
    "export class UI {\n  static make(n: number) { return n; }\n}\n",
  );
  r.write(
    "use.ts",
    "import { API } from './api';\nimport { UI } from './ui';\n\n\
     export function use() {\n  API.make(1);\n  UI.make(2);\n}\n",
  );
  let out = ok(&r, &["callers", "API.make", "."]);
  assert!(out.contains("use.ts:5 "), "{out}");
  assert!(!out.contains("use.ts:6 "), "{out}");
}

/// The value of a type's namesake makes no function of it.
#[test]
fn a_type_beside_a_variable_of_its_name_is_still_a_type() {
  let r = Repo::new();
  r.write(
    "a.ts",
    "export interface Box { n: number }\nexport const Box = make();\n\
     export function make() { return 1; }\nclass Small implements Box { n = 1; }\n",
  );
  let out = ok(&r, &["callers", "Box", "."]);
  assert!(out.contains("class Small"), "{out}");
  // The variable is asked for by its calls.
  let out = ok(&r, &["callees", "Box", "."]);
  assert!(out.contains("# 1 callee(s)"), "{out}");
  assert!(out.contains("a.ts::make  (Exact)"), "{out}");
  let out = ok(&r, &["context", "Box", "."]);
  assert!(
    out.contains("interface Box") && !out.contains("const Box"),
    "{out}"
  );
  let out = ok(&r, &["context", "Box", ".", "--kind", "callable"]);
  assert!(
    out.contains("const Box") && !out.contains("interface Box"),
    "{out}"
  );
  r.write(
    "b.py",
    "def wrap(c):\n    return c\n\n\nclass Tax:\n    pass\n\n\nTax = wrap(Tax)\n\n\n\
     def use():\n    return Tax()\n",
  );
  let out = ok(&r, &["callers", "Tax", "."]);
  assert!(
    out.contains("b.py:13 ") && out.contains("b.py::use  (Exact)"),
    "{out}"
  );
}

/// An object's method is no declaration of the graph, so its calls are those of what is
/// around the object. Its `this` is the object.
#[test]
fn the_calls_in_an_objects_methods_have_a_caller() {
  let text = "\
function now() { return 0; }
function load() { return 1; }
class Page {
  load() {}
  open() {
    const load = 1;
    return { start() { now(); this.load(); const now2 = () => now(); } };
  }
  show(load) { return { go(now) { now(); load(); } }; }
}
export const store = make({ state: 1, actions: { async fetch(id) { now(); load(); } } });
describe('page', () => { mount({ setup() { now(); } }); });
";
  for file in ["a.ts", "a.js"] {
    let want = ["<module>", "Page::open", "store"];
    assert_eq!(callers(file, text, "now"), want, "{file}");
    assert_eq!(callers(file, text, &format!("{file}::load")), ["store"]);
    assert_eq!(callers(file, text, "Page.load"), [""; 0], "{file}");
  }
}

/// What such a method binds is its own too.
#[test]
fn a_local_of_an_objects_method_is_no_other_name() {
  let text = "\
class A { save() {} }
class B { save() {} }
function outer() {
  const x = new A();
  const o = { run() {
    const x = new B();
    x.save();
  } };
  x.save();
  const p = { run() { class A {} } };
  x.save(); const q = { run() { const x = new B(); } };
}
";
  for file in ["a.ts", "a.js"] {
    let r = Repo::new();
    r.write(file, text);
    let out = ok(&r, &["callees", "outer", "."]);
    let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
    let found: Vec<String> = out.lines().map(words).collect();
    for row in [
      format!("{file}:7 {file}::B::save (Exact)"),
      format!("{file}:9 {file}::A::save (Exact)"),
      // On one line with such a method it can be either's.
      format!("{file}:11 [unresolved] save (Ambiguous)"),
    ] {
      assert!(found.contains(&row), "{row}: {out}");
    }
  }
}
