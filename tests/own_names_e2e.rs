//! A call of a name that the code around it binds itself, a parameter or a local, goes to
//! no function of another file that has the name too (#166).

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

/// Each name is a function of `util`, and the only one of the project.
const NAMES: [&str; 4] = ["render", "total", "wait", "Tax"];

fn repo() -> Repo {
  let r = Repo::new();
  let ts = NAMES.map(|n| format!("export function {n}() {{ return 1; }}\n"));
  r.write("util.ts", &ts.concat());
  let py = NAMES.map(|n| format!("def {n}():\n    return 1\n\n\n"));
  r.write("util.py", &py.concat());
  r
}

#[test]
fn a_typescript_name_is_the_one_of_the_nearest_scope() {
  let r = repo();
  for (name, body, want) in [
    (
      "given",
      "(render: () => void) { render(); }",
      "[unresolved] render (Ambiguous)",
    ),
    (
      "byDefault",
      "({ render = total }) { render(); }",
      "[unresolved] render (Ambiguous)",
    ),
    (
      "inDefault",
      "({ render = total }) { total(); }",
      "util.ts::total (Exact)",
    ),
    (
      "hoisted",
      "(o: any) { if (o) { var wait = o.wait; } wait(); }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "bare",
      "(o: any) { if (o) var wait = o.wait; wait(); }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "looped_over",
      "(xs: any[]) { for (var wait of xs) { } wait(); }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "above",
      "(o: any) { if (o) wait(); var wait = o.wait; }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "filledBelow",
      "() { const util = require('./util'); const go = () => total(); var { total } = util; go(); }",
      "util.ts::total (Exact)",
    ),
    (
      "inCallback",
      "(xs: any[]) { xs.map((x) => { var wait = x; }); wait(); }",
      "util.ts::wait (Exact)",
    ),
    (
      "filled",
      "() { let total; total = require('./util').total; total(); }",
      "util.ts::total (Exact)",
    ),
    (
      "shadowed",
      "(total: any) { { const { total } = require('./util'); total(); } }",
      "util.ts::total (Exact)",
    ),
    (
      "callback",
      "(xs: any[]) { xs.map((wait) => wait()); }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "caught",
      "() { try { } catch (wait) { wait(); } }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "looped",
      "(xs: any[]) { for (const wait of xs) { wait(); } }",
      "[unresolved] wait (Ambiguous)",
    ),
    (
      "made",
      "(make: any) { const { total } = make(); total(); }",
      "[unresolved] total (Ambiguous)",
    ),
    (
      "built",
      "(Tax: any) { return new Tax(); }",
      "[unresolved] Tax (Ambiguous)",
    ),
    (
      "other",
      "(o: any) { if (o) { const total = o; total(); } return total(); }",
      "util.ts::total (Exact)",
    ),
    (
      "beside",
      "(xs: any[]) { xs.map((total) => total); return total(); }",
      "util.ts::total (Exact)",
    ),
    (
      "imported",
      "() { const { total } = require('./util'); return total(); }",
      "util.ts::total (Exact)",
    ),
  ] {
    r.write("use.ts", &format!("export function {name}{body}\n"));
    let found = callees(&r, name, false);
    assert!(found.iter().any(|row| row == want), "{name}: {found:?}");
    assert_eq!(found, callees(&r, name, true), "{name}: the update");
  }
  // A function expression can have the name of its variable, which is the graph's.
  r.write(
    "use.ts",
    "export const wait = function wait(n: number) { if (n) wait(n - 1); };\n",
  );
  assert_eq!(callees(&r, "use.ts::wait", true), ["use.ts::wait (Exact)"]);
  // One that is declared around the call is no function of the graph, and neither is a
  // function that calls itself by a name of its own.
  r.write(
    "use.ts",
    "export function outer() {\n  const render = () => total();\n  function wait() {}\n  class Tax {}\n  \
     render();\n  wait();\n  new Tax();\n  return function render(n: number) { render(n - 1); };\n}\n",
  );
  assert_eq!(callees(&r, "outer", true), ["util.ts::total (Exact)"]);
}

#[test]
fn a_python_name_is_the_functions_own() {
  let r = repo();
  for (name, text, want) in [
    (
      "given",
      "(render):\n    render()",
      vec!["[unresolved] render (Ambiguous)"],
    ),
    (
      "looped",
      "(xs):\n    for wait in xs:\n        wait()",
      vec!["[unresolved] wait (Ambiguous)"],
    ),
    (
      "made",
      "(x):\n    total = x.total\n    total()",
      vec!["[unresolved] total (Ambiguous)"],
    ),
    (
      "declared",
      "():\n    def render():\n        pass\n    render()",
      vec![],
    ),
    (
      "imported",
      "():\n    from util import total\n    total()",
      vec!["util.py::total (Exact)"],
    ),
    (
      "plain",
      "(render):\n    total()",
      vec!["util.py::total (Exact)"],
    ),
    (
      "shared",
      "():\n    global total\n    total()\n    total = 1",
      vec!["util.py::total (Exact)"],
    ),
    (
      "called",
      "(xs):\n    return [render(wait) for render in xs]",
      vec!["[unresolved] render (Ambiguous)"],
    ),
    (
      "first",
      "():\n    return [total for total in total()]",
      vec!["util.py::total (Exact)"],
    ),
    (
      "listed",
      "(xs):\n    names = [render for render in xs]\n    return render(names)",
      vec!["util.py::render (Exact)"],
    ),
  ] {
    r.write("use.py", &format!("def {name}{text}\n"));
    assert_eq!(callees(&r, name, false), want, "{name}");
    assert_eq!(callees(&r, name, true), want, "{name}: the rebuild");
  }
}

/// What an import gives inside the code is the project's function all the same.
#[test]
fn a_typescript_name_from_an_import_is_the_projects() {
  let r = repo();
  let found = |r: &Repo, head: &str, body: &str| {
    let text = format!("{head}\nexport async function f() {{\n  {body}\n}}\n");
    r.write("use.ts", &text);
    callees(r, "f", false)
  };
  let want = "util.ts::total (Exact)";
  for body in [
    "const { total } = await vi.importActual<Util>('./util'); total();",
    "const { total } = jest.requireActual<Util>('./util'); total();",
    "const total = (await import('./util')).total; total();",
    "const mod = await import('./util'); const { total } = mod; total();",
    "const { total } = util; total();",
    "import('./util').then(({ total }) => total());",
    "const [{ total }] = await Promise.all([import('./util'), import('./m')]); total();",
    "const { total } = await import('./util').catch(stop); total();",
    "const { total } = fast ? require('./util') : require('./m'); total();",
    "const total = window.total || require('./util').total; total();",
    "let total = null; total = util.total; total();",
    "const { total } = await import('@acme/util'); total();",
    "const { total } = await import(/* chunk: 'cart' */ './util'); total();",
    "(total)();",
  ] {
    for head in [
      "import * as util from './util';",
      "import util = require('./util');",
    ] {
      let found = found(&r, head, body);
      assert!(found.iter().any(|row| row == want), "{body}: {found:?}");
    }
  }
  // A function that imports something is one all the same, and neither another part of a
  // module nor a part of a value is the function.
  for body in [
    "const total = async () => (await import('./m')).default; await total();",
    "const total = wait; total();",
    "const total = require('debug')('total'); total();",
    "const total = require('debug'); total();",
    "const { total } = require('debug'); total();",
    "const total = require('debug').total; total();",
    "const { total } = await import('vite'); total();",
    "const total = require('./util').wait; total();",
    "const total = (await import('./util')).wait; total();",
    "wait.then(({ total }) => total());",
    "import('./util').then(ok, (total) => total());",
  ] {
    let found = found(&r, "import { wait } from './util';", body);
    assert!(!found.iter().any(|row| row == want), "{body}: {found:?}");
  }
}

/// What an imported object holds is left to the resolver, as what a module does.
#[test]
fn a_part_of_an_imported_object_can_be_the_projects() {
  let r = repo();
  r.write(
    "tools.ts",
    "import { total } from './util';\nexport const tools = { total };\n",
  );
  for (body, want) in [
    (
      "const { total } = tools; total();",
      "util.ts::total (Exact)",
    ),
    (
      "const total = tools.total; total();",
      "util.ts::total (Exact)",
    ),
    (
      "const total = tools.wait; total();",
      "[unresolved] total (Ambiguous)",
    ),
    (
      "const total = tools; total();",
      "[unresolved] total (Ambiguous)",
    ),
  ] {
    let text = format!("import {{ tools }} from './tools';\nexport function f() {{ {body} }}\n");
    r.write("use.ts", &text);
    assert_eq!(callees(&r, "f", false), [want], "{body}");
  }
}

/// A `var` at the top is the file's, also beside one that gets its value later.
#[test]
fn a_function_in_a_var_has_its_callers() {
  let r = repo();
  r.write(
    "use.js",
    "var cache = null;\nvar run = function () { return cache; };\nvar walk = () => run();\n\
     function f() { run(); walk(); }\n",
  );
  let mut found = callees(&r, "f", false);
  found.sort();
  assert_eq!(found, ["use.js::run (Exact)", "use.js::walk (Exact)"]);
}

/// An import is there for the statements above it too.
#[test]
fn an_import_below_its_use_is_one() {
  let r = repo();
  r.write(
    "use.ts",
    "const { total } = util;\nexport function f() { total(); }\nimport * as util from './util';\n",
  );
  assert_eq!(callees(&r, "f", false), ["util.ts::total (Exact)"]);
}

/// `(f)()` calls `f`, and a function that is called where it is written has no name.
#[test]
fn a_call_in_parentheses_is_one_of_what_they_hold() {
  let r = repo();
  r.write("all.ts", "export function awaitAll() { return 1; }\n");
  r.write(
    "use.ts",
    "import { awaitAll } from './all';\nimport { total } from './util';\n\
     export function f() { (awaitAll)(); (async () => { await total(); })(); }\n",
  );
  let mut found = callees(&r, "f", false);
  found.sort();
  assert_eq!(
    found,
    ["all.ts::awaitAll (Exact)", "util.ts::total (Exact)"]
  );
}

/// The top of the file is around every call in it.
#[test]
fn a_value_of_the_file_is_what_is_called() {
  let r = repo();
  let callees = |name: &str| {
    let mut rows = callees(&r, name, false);
    rows.sort();
    rows
  };
  let open = ["render", "total", "wait"].map(|n| format!("[unresolved] {n} (Ambiguous)"));
  r.write(
    "use.ts",
    "const render = makeRenderer();\nexport const { wait } = setup();\nlet total: () => number;\n\
     total = fake;\nexport function f() { render(); wait(); total(); }\n\
     describe('x', () => { it('y', () => { render(); wait(); total(); }); });\n",
  );
  r.write(
    "use.py",
    "import util\n\nrender = make_renderer()\nfor wait in waits():\n    pass\ntotal = None\n\
     Tax = util.Tax\n\n\ndef g():\n    render()\n    wait()\n    total()\n\n\ndef h():\n    Tax()\n",
  );
  assert_eq!(callees("f"), open);
  assert_eq!(callees("g"), open);
  assert_eq!(callees("h"), ["util.py::Tax (Exact)"]);
  let module = callees("use.ts::<module>");
  assert!(open.iter().all(|row| module.contains(row)), "{module:?}");
  // It is no possible caller of the function either.
  let out = stdout(&r.run(&["callers", "util.ts::render", "."]));
  assert!(!out.contains("use."), "{out}");

  // A test fills one with the project's function.
  r.write(
    "use.test.ts",
    "export let total: any = null;\nlet wait: any;\nbeforeEach(async () => {\n  \
     const util = await import('./util');\n  total = util.total;\n  wait = fake();\n});\n\
     declare var render: () => void;\nit('adds', () => { total(); wait(); render(); });\n",
  );
  let module = callees("use.test.ts::<module>");
  for row in [
    "util.ts::total (Exact)",
    "util.ts::render (Exact)",
    &open[2],
  ] {
    assert!(module.iter().any(|m| m == row), "{row}: {module:?}");
  }
}

/// A statement at the top of a Python file binds the file's names.
#[test]
fn a_python_statement_at_the_top_binds_names_of_the_file() {
  let r = repo();
  r.write(
    "use.py",
    "from util import render, total, wait\n\nif __name__ == '__main__':\n    render = render()\n\ntry:\n    \
     total()\nexcept ValueError as total:\n    pass\n",
  );
  let module = callees(&r, "use.py::<module>", false);
  for row in ["util.py::render (Exact)", "util.py::total (Exact)"] {
    assert!(module.iter().any(|m| m == row), "{row}: {module:?}");
  }
}

/// A star import may bind any name, but one that has its value behind it. A function in a
/// block is one of the file.
#[test]
fn a_python_name_that_a_block_binds() {
  let r = repo();
  r.write(
    "use.py",
    "wait = None\ntry:\n    from util import *\nexcept ImportError:\n    total = None\n\
     other = render = make()\n\n\ndef f():\n    total()\n    wait()\n    render()\n",
  );
  r.write(
    "other.py",
    "if fast:\n    def render():\n        return 2\n\n\ndef g():\n    render()\n",
  );
  r.write(
    "late.py",
    "import util\n\nwait = total = None\n\n\ndef load():\n    global wait, total\n    \
     from util import wait\n    wait()\n\n\ndef h():\n    total()\n\n\ntotal = util.total\n",
  );
  let open = "[unresolved] render (Ambiguous)";
  let found = callees(&r, "f", false);
  assert_eq!(
    found,
    ["util.py::total (Exact)", "util.py::wait (Exact)", open]
  );
  assert_eq!(callees(&r, "g", false), ["other.py::render (Exact)"]);
  assert_eq!(callees(&r, "load", false), ["util.py::wait (Exact)"]);
  assert_eq!(callees(&r, "h", false), ["util.py::total (Exact)"]);
}

/// `review` names no call of a value: neither as one that a function starts to make nor
/// as one of a function that is gone.
#[test]
fn a_review_names_no_call_of_a_value() {
  let r = Repo::new();
  r.write("util.ts", "export function render() { return 1; }\n");
  r.write(
    "use.ts",
    "export function f(render: () => void) { return 0; }\n",
  );
  r.commit("first");
  r.write("util.ts", "export function other() { return 1; }\n");
  r.write(
    "use.ts",
    "export function f(render: () => void) { render(); return 0; }\n",
  );
  let review = stdout(&r.run(&["review"]));
  assert!(review.contains("f (use.ts:1)"), "{review}");
  assert!(!review.contains("still called"), "{review}");
  assert!(!review.contains("+ render"), "{review}");
}

/// The parameters count in Kotlin, Scala and Rust, and no other value: `val total = total()`
/// calls a function there.
#[test]
fn a_parameter_is_what_is_called_in_kotlin_scala_and_rust() {
  let open = "[unresolved] render (Ambiguous)";
  let kt = ("Util.kt", "package p\n\nfun render() = 1\n");
  let scala = (
    "Util.scala",
    "package p\n\nobject Util {\n  def render(): Int = 1\n}\n",
  );
  let rs = ("src/util.rs", "pub fn render() -> u8 { 1 }\n");
  for (util, file, text, want) in [
    (kt, "Use.kt", "fun f(render: () -> Unit) { render() }", open),
    (
      kt,
      "Use.kt",
      "fun f(render: Render, xs: Xs) = xs.each { render() }",
      open,
    ),
    (
      kt,
      "Use.kt",
      "fun f(render: kotlin.Int?) = render()",
      "Util.kt::p::render (Exact)",
    ),
    (
      kt,
      "Use.kt",
      "fun f() { val render = render() }",
      "Util.kt::p::render (Exact)",
    ),
    (
      kt,
      "Use.kt",
      "fun f(render: Render) { render(render) }",
      "Util.kt::p::render (Exact)",
    ),
    (
      kt,
      "Use.kt",
      "fun f(render: Render, other: Other) { render(other.render, render = 1) }",
      open,
    ),
    (
      scala,
      "Use.scala",
      "object A { def f(render: Int => Int) = render(1) }",
      open,
    ),
    (
      scala,
      "Use.scala",
      "class A(render: Int => Int) { def f = render(1) }",
      open,
    ),
    (
      scala,
      "Use.scala",
      "class A(render: Int => Int) { val f = render(1) }",
      open,
    ),
    (
      scala,
      "Use.scala",
      "object A { import Util.render; def f = render() }",
      "Util.scala::p::Util::render (Exact)",
    ),
    (
      scala,
      "Use.scala",
      "class A(render: Int) { def render(x: Int) = x; def f = render(1) }",
      "Use.scala::p::A::render (Exact)",
    ),
    (
      scala,
      "Use.scala",
      "class A(render: Int => Int) { class B { def render() = 1; def f = render() } }",
      "Use.scala::p::A::B::render (Exact)",
    ),
    (
      rs,
      "src/lib.rs",
      "fn f(mut render: impl FnMut() -> u8) { assert_eq!(render(), 1); }",
      open,
    ),
    (
      rs,
      "src/lib.rs",
      "fn f((_, render): (u8, fn() -> u8)) { render(); }",
      open,
    ),
    (
      rs,
      "src/lib.rs",
      "fn f(Page { render, .. }: Page) { render(); }",
      open,
    ),
    (
      rs,
      "src/lib.rs",
      "fn f() { let render = render(); }",
      "src/util.rs::render (Exact)",
    ),
  ] {
    let r = Repo::new();
    r.write(util.0, util.1);
    let head = if file.ends_with(".rs") {
      "mod util;\nuse util::render;"
    } else {
      "package p"
    };
    r.write(file, &format!("{head}\n\n{text}\n"));
    let found = callees(&r, "f", false);
    assert!(found.iter().any(|row| row == want), "{text}: {found:?}");
  }
}

/// A later function of the name does not take the call in an update either.
#[test]
fn an_update_leaves_such_a_call_open() {
  let r = Repo::new();
  r.write(
    "use.ts",
    "export function given(cb: () => void) { cb(); }\n",
  );
  assert_eq!(callees(&r, "given", false), ["[unresolved] cb (Ambiguous)"]);
  r.write("cb.ts", "export function cb() {}\n");
  assert_eq!(callees(&r, "given", false), ["[unresolved] cb (Ambiguous)"]);
  assert_eq!(callees(&r, "given", true), ["[unresolved] cb (Ambiguous)"]);
}
