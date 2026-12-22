//! A call through a binding of a whole module (`utils.run()` after
//! `import utils`, `a.helper()` after `import * as a from "./a"`) uses the
//! module the binding names (#203). Another imported module that declares
//! the same name does not make the call `Ambiguous`.

mod common;

use common::{stderr, stdout, Repo};

fn callees(r: &Repo, symbol: &str) -> String {
  let out = r.run(&["callees", symbol, ".", "--rebuild"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// The callee rows of `out` for calls on `line` of `file`, as
/// `target  (Confidence)`. Windows prints the file with `\`.
fn rows(out: &str, file: &str, line: u32) -> Vec<String> {
  let at = format!("{file}:{line} ");
  out
    .replace('\\', "/")
    .lines()
    .filter(|l| l.starts_with(&at))
    .map(|l| l[at.len()..].trim().to_string())
    .collect()
}

#[test]
fn a_python_module_import_names_its_module() {
  let r = Repo::new();
  r.write("utils.py", "def run():\n    pass\n");
  r.write("other.py", "def run():\n    pass\n");
  r.write(
    "main.py",
    "import utils\nimport other\n\ndef go():\n    utils.run()\n    other.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "main.py", 5),
    ["utils.py::run  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "main.py", 6),
    ["other.py::run  (Exact)"],
    "{out}"
  );
  let out = r.run(&["callers", "utils.py:run", "."]);
  assert!(stdout(&out).contains("main.py::go"), "{}", stdout(&out));
}

#[test]
fn a_python_aliased_module_import_names_its_module() {
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write("pkg/utils.py", "def run():\n    pass\n");
  r.write("other.py", "def run():\n    pass\n");
  r.write(
    "main.py",
    "import pkg.utils as u\nimport other\n\ndef go():\n    u.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "main.py", 5),
    ["pkg/utils.py::run  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_python_submodule_from_import_names_its_module() {
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write("pkg/a.py", "def run():\n    pass\n");
  r.write("pkg/b.py", "def run():\n    pass\n");
  r.write(
    "main.py",
    "from pkg import a, b\n\ndef go():\n    a.run()\n    b.run()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "main.py", 4),
    ["pkg/a.py::run  (Exact)"],
    "{out}"
  );
  assert_eq!(
    rows(&out, "main.py", 5),
    ["pkg/b.py::run  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_python_class_through_its_module_is_constructed() {
  let r = Repo::new();
  r.write("models.py", "class User:\n    pass\n");
  r.write("other.py", "class User:\n    pass\n");
  r.write(
    "main.py",
    "import models\nimport other\n\ndef go():\n    models.User()\n",
  );
  let out = callees(&r, "go");
  assert_eq!(
    rows(&out, "main.py", 5),
    ["models.py::User  (Exact)"],
    "{out}"
  );
}

#[test]
fn a_typescript_namespace_import_names_its_module() {
  let r = Repo::new();
  r.write("a.ts", "export function helper() {}\n");
  r.write("b.ts", "export function helper() {}\n");
  r.write(
    "main.ts",
    "import * as a from \"./a\";\nimport * as b from \"./b\";\n\n\
     export function go() {\n  a.helper();\n  b.helper();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(rows(&out, "main.ts", 5), ["a.ts::helper  (Exact)"], "{out}");
  assert_eq!(rows(&out, "main.ts", 6), ["b.ts::helper  (Exact)"], "{out}");
}

#[test]
fn a_commonjs_require_names_its_module() {
  let r = Repo::new();
  r.write(
    "a.js",
    "function helper() {}\nmodule.exports = { helper };\n",
  );
  r.write(
    "b.js",
    "function helper() {}\nmodule.exports = { helper };\n",
  );
  r.write(
    "main.js",
    "const a = require(\"./a\");\nconst b = require(\"./b\");\n\n\
     function go() {\n  a.helper();\n  b.helper();\n}\n",
  );
  let out = callees(&r, "go");
  assert_eq!(rows(&out, "main.js", 5), ["a.js::helper  (Exact)"], "{out}");
  assert_eq!(rows(&out, "main.js", 6), ["b.js::helper  (Exact)"], "{out}");
}

// ---- Guards: these answers must not change ----

#[test]
fn a_typescript_default_import_is_not_its_module() {
  // `Client` is the default export, not the module: `Client.create()` is no
  // call to the module's top-level `create`.
  let r = Repo::new();
  r.write(
    "client.ts",
    "export function create() {}\nexport default class Client {\n  static create() {}\n}\n",
  );
  r.write(
    "main.ts",
    "import Client from \"./client\";\n\nexport function go() {\n  Client.create();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "main.ts", 4).contains(&"client.ts::create  (Exact)".to_string()),
    "{out}"
  );
}

#[test]
fn a_python_name_from_a_package_is_not_a_module() {
  // `a` is a function `pkg/__init__.py` declares, which Python takes before
  // the submodule `pkg/a.py`: `a.run()` is no call into `pkg/a.py`.
  let r = Repo::new();
  r.write("pkg/__init__.py", "def a():\n    pass\n");
  r.write("pkg/a.py", "def run():\n    pass\n");
  r.write("main.py", "from pkg import a\n\ndef go():\n    a.run()\n");
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "main.py", 4).contains(&"pkg/a.py::run  (Exact)".to_string()),
    "{out}"
  );
}

#[test]
fn a_name_a_package_imports_is_not_its_submodule() {
  // `pkg/__init__.py` imports a name (`from .config import config`, or
  // `from .impl import a` beside `pkg/a.py`, or a star import), which
  // Python takes before the submodule: the call is not decided as a call
  // into the submodule, and goes to passes B and C.
  let r = Repo::new();
  r.write(
    "pkg/__init__.py",
    "from .config import config\nfrom .impl import a\nfrom .stars import *\n",
  );
  r.write(
    "pkg/config.py",
    "class config:\n    @staticmethod\n    def load():\n        pass\n\ndef load():\n    pass\n",
  );
  r.write(
    "pkg/impl.py",
    "class a:\n    @staticmethod\n    def run():\n        pass\n",
  );
  r.write("pkg/a.py", "def run():\n    pass\n");
  r.write("pkg/stars.py", "class b:\n    pass\n");
  r.write("pkg/b.py", "def go():\n    pass\n");
  r.write(
    "main.py",
    "from pkg import config\nfrom pkg import a\nfrom pkg import b\n\ndef go():\n    config.load()\n    a.run()\n    b.go()\n",
  );
  let out = callees(&r, "main.py:go");
  for (line, wrong) in [
    (6, "pkg/config.py::load  (Exact)"),
    (7, "pkg/a.py::run  (Exact)"),
    (8, "pkg/b.py::go  (Exact)"),
  ] {
    assert!(
      !rows(&out, "main.py", line).contains(&wrong.to_string()),
      "line {line}:\n{out}"
    );
  }
}

#[test]
fn a_variable_a_package_assigns_is_not_its_submodule() {
  // `a = …` at the top of `pkg/__init__.py` is an attribute of `pkg`, which
  // Python takes before the submodule `pkg/a.py`; so is an annotated `b`.
  let r = Repo::new();
  r.write("pkg/__init__.py", "a = object()\nb: object = object()\n");
  r.write("pkg/a.py", "def run():\n    pass\n");
  r.write("pkg/b.py", "def go():\n    pass\n");
  r.write(
    "main.py",
    "from pkg import a\nfrom pkg import b\n\ndef go():\n    a.run()\n    b.go()\n",
  );
  let out = callees(&r, "main.py:go");
  for (line, wrong) in [(5, "pkg/a.py::run  (Exact)"), (6, "pkg/b.py::go  (Exact)")] {
    assert!(
      !rows(&out, "main.py", line).contains(&wrong.to_string()),
      "line {line}:\n{out}"
    );
  }
}

#[test]
fn a_name_a_package_binds_in_any_module_level_statement_is_not_its_submodule() {
  // Python runs every module-level statement of `__init__.py`, also inside
  // `try`, `if`, `for` and `with`, and an assignment to several names binds
  // each. Each such name is an attribute of the package, which Python takes
  // before the submodule of that name.
  let r = Repo::new();
  let inits = [
    (
      "p1",
      "try:\n    from .impl import a\nexcept ImportError:\n    a = None\n",
    ),
    (
      "p2",
      "import sys\nif sys.version_info >= (3, 8):\n    from .impl import a\n",
    ),
    ("p3", "a, b = 1, 2\n"),
    ("p4", "for a in range(1):\n    pass\n"),
    ("p5", "with open(__file__) as a:\n    pass\n"),
    ("p6", "[a, *rest] = [1, 2]\n"),
  ];
  let mut main = String::new();
  for (pkg, init) in inits {
    r.write(&format!("{pkg}/__init__.py"), init);
    r.write(
      &format!("{pkg}/impl.py"),
      "class a:\n    @staticmethod\n    def run():\n        pass\n",
    );
    r.write(&format!("{pkg}/a.py"), "def run():\n    pass\n");
    main.push_str(&format!("from {pkg} import a as {pkg}a\n"));
  }
  main.push_str("\n\ndef go():\n");
  for (pkg, _) in inits {
    main.push_str(&format!("    {pkg}a.run()\n"));
  }
  r.write("main.py", &main);
  let out = callees(&r, "main.py:go");
  let first = inits.len() as u32 + 4;
  let wrong: Vec<String> = inits
    .iter()
    .enumerate()
    .filter(|(i, (pkg, _))| {
      rows(&out, "main.py", first + *i as u32).contains(&format!("{pkg}/a.py::run  (Exact)"))
    })
    .map(|(_, (pkg, _))| pkg.to_string())
    .collect();
  assert!(wrong.is_empty(), "bound to the submodule: {wrong:?}\n{out}");
}

#[test]
fn a_nested_function_is_not_what_a_module_exports() {
  // `run` in `utils.py` is a method of `Box`, not a module-level function.
  let r = Repo::new();
  r.write("utils.py", "class Box:\n    def run(self):\n        pass\n");
  r.write("other.py", "def run():\n    pass\n");
  r.write(
    "main.py",
    "import utils\nimport other\n\ndef go():\n    utils.run()\n",
  );
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "main.py", 5).contains(&"utils.py::Box::run  (Exact)".to_string()),
    "{out}"
  );
}

#[test]
fn a_re_export_is_not_bound_to_the_barrel() {
  // `lib.ts` re-exports `helper` from `a.ts` and declares none: the call is
  // not `Exact` to anything in `lib.ts`.
  let r = Repo::new();
  r.write("a.ts", "export function helper() {}\n");
  r.write("b.ts", "export function helper() {}\n");
  r.write("lib.ts", "export * from \"./a\";\n");
  r.write(
    "main.ts",
    "import * as lib from \"./lib\";\nimport * as b from \"./b\";\n\n\
     export function go() {\n  lib.helper();\n  b.helper();\n}\n",
  );
  let out = callees(&r, "go");
  assert!(
    !rows(&out, "main.ts", 5)
      .iter()
      .any(|row| row.starts_with("lib.ts")),
    "{out}"
  );
  assert_eq!(rows(&out, "main.ts", 6), ["b.ts::helper  (Exact)"], "{out}");
}

/// Every row of the callees of `symbol`, for the calls on `line`.
fn rows_of(r: &Repo, symbol: &str, file: &str, line: u32) -> Vec<String> {
  rows(&callees(r, symbol), file, line)
}

#[test]
fn a_python_local_named_like_a_module_is_no_module_call() {
  // A parameter, a local, a loop, `with` or `except` target named `a` is a
  // value that shadows `import a` in the function: `a.helper()` calls its
  // method, not the module's function.
  let r = Repo::new();
  r.write("a.py", "def helper():\n    pass\n");
  r.write(
    "foo.py",
    "class Foo:\n    def helper(self):\n        pass\n",
  );
  r.write(
    "main.py",
    "import a\nfrom foo import Foo\n\n\
     def mod_call():\n    a.helper()\n\n\
     def typed(a: Foo):\n    a.helper()\n\n\
     def local():\n    a = Foo()\n    a.helper()\n\n\
     def untyped(a):\n    a.helper()\n\n\
     def looped(xs):\n    for a in xs:\n        a.helper()\n\n\
     def withed(cm):\n    with cm as a:\n        a.helper()\n\n\
     def caught():\n    try:\n        pass\n    except Exception as a:\n        a.helper()\n",
  );
  assert_eq!(
    rows_of(&r, "mod_call", "main.py", 5),
    ["a.py::helper  (Exact)"]
  );
  for (symbol, line) in [("typed", 8), ("local", 12)] {
    assert_eq!(
      rows_of(&r, symbol, "main.py", line),
      ["foo.py::Foo::helper  (Exact)"],
      "{symbol}"
    );
  }
  for (symbol, line) in [
    ("untyped", 15),
    ("looped", 19),
    ("withed", 23),
    ("caught", 29),
  ] {
    let got = rows_of(&r, symbol, "main.py", line);
    assert!(
      !got.contains(&"a.py::helper  (Exact)".to_string()),
      "{symbol}: {got:?}"
    );
  }
}

#[test]
fn a_typescript_local_named_like_a_module_is_no_module_call() {
  // The same for a namespace import: a parameter, a `const`, a loop or
  // `catch` variable, or a callback's parameter named `a` shadows it.
  let r = Repo::new();
  r.write("a.ts", "export function helper() {}\n");
  r.write("foo.ts", "export class Foo {\n  helper(): void {}\n}\n");
  r.write(
    "main.ts",
    "import * as a from \"./a\";\nimport { Foo } from \"./foo\";\n\n\
     export function modCall() {\n  a.helper();\n}\n\
     export function typed(a: Foo) {\n  a.helper();\n}\n\
     export function local() {\n  const a = new Foo();\n  a.helper();\n}\n\
     export function untyped(a) {\n  a.helper();\n}\n\
     export function looped(xs) {\n  for (const a of xs) {\n    a.helper();\n  }\n}\n\
     export function caught() {\n  try {\n  } catch (a) {\n    a.helper();\n  }\n}\n\
     export function callback(xs) {\n  xs.forEach((a) => a.helper());\n  a.helper();\n}\n",
  );
  assert_eq!(
    rows_of(&r, "modCall", "main.ts", 5),
    ["a.ts::helper  (Exact)"]
  );
  for (symbol, line) in [("typed", 8), ("local", 12)] {
    assert_eq!(
      rows_of(&r, symbol, "main.ts", line),
      ["foo.ts::Foo::helper  (Exact)"],
      "{symbol}"
    );
  }
  for (symbol, line) in [("untyped", 15), ("looped", 19), ("caught", 25)] {
    let got = rows_of(&r, symbol, "main.ts", line);
    assert!(
      !got.contains(&"a.ts::helper  (Exact)".to_string()),
      "{symbol}: {got:?}"
    );
  }
  // The callback's `a` covers its own line only: the next line is the
  // module.
  let out = callees(&r, "callback");
  assert!(
    !rows(&out, "main.ts", 29).contains(&"a.ts::helper  (Exact)".to_string()),
    "{out}"
  );
  assert_eq!(
    rows(&out, "main.ts", 30),
    ["a.ts::helper  (Exact)"],
    "{out}"
  );
}

#[test]
fn more_python_bindings_named_like_a_module_shadow_it() {
  // `*a`, `**a`, a `case … as a`, a function-local `import other as a`,
  // and a local `def a` or `class a` bind `a` in the function too.
  let r = Repo::new();
  r.write("a.py", "def helper():\n    pass\n");
  r.write("other.py", "def helper():\n    pass\n");
  r.write(
    "main.py",
    "import a\n\n\
     def star(*a):\n    a.helper()\n\n\
     def stars(**a):\n    a.helper()\n\n\
     def matched(x):\n    match x:\n        case Foo() as a:\n            a.helper()\n\n\
     def imported():\n    import other as a\n    a.helper()\n\n\
     def defined():\n    def a():\n        pass\n    a.helper()\n\n\
     def classed():\n    class a:\n        pass\n    a.helper()\n",
  );
  for (symbol, line) in [
    ("star", 4),
    ("stars", 7),
    ("matched", 12),
    ("imported", 16),
    ("defined", 21),
    ("classed", 26),
  ] {
    let got = rows_of(&r, symbol, "main.py", line);
    assert!(
      !got.contains(&"a.py::helper  (Exact)".to_string()),
      "{symbol}: {got:?}"
    );
  }
}

#[test]
fn a_python_from_import_or_unpacked_name_in_the_function_shadows_a_module() {
  // A function-local `from other import a`, a starred or parenthesised
  // unpacking, and a `case [a, b]` bind `a` in the function too.
  let r = Repo::new();
  r.write("a.py", "def helper():\n    pass\n");
  r.write(
    "other.py",
    "class a:\n    @staticmethod\n    def helper():\n        pass\n",
  );
  r.write(
    "main.py",
    "import a\n\n\
     def from_import():\n    from other import a\n    a.helper()\n\n\
     def starred(xs):\n    *a, b = xs\n    a.helper()\n\n\
     def with_tuple():\n    with open(\"x\") as (a, b):\n        a.helper()\n\n\
     def case_list(x):\n    match x:\n        case [a, b]:\n            a.helper()\n\n\
     def case_keyword(x):\n    match x:\n        case Foo(y=a):\n            a.helper()\n",
  );
  let wrong: Vec<&str> = [
    ("from_import", 5),
    ("starred", 9),
    ("with_tuple", 13),
    ("case_list", 18),
    ("case_keyword", 23),
  ]
  .into_iter()
  .filter(|(symbol, line)| {
    rows_of(&r, symbol, "main.py", *line).contains(&"a.py::helper  (Exact)".to_string())
  })
  .map(|(symbol, _)| symbol)
  .collect();
  assert!(wrong.is_empty(), "bound to the module: {wrong:?}");
}

#[test]
fn a_typescript_local_function_or_class_named_like_a_module_shadows_it() {
  let r = Repo::new();
  r.write("a.ts", "export function helper() {}\n");
  r.write(
    "main.ts",
    "import * as a from \"./a\";\n\n\
     export function defined() {\n  function a() {}\n  a.helper();\n}\n\
     export function classed() {\n  class a {}\n  a.helper();\n}\n",
  );
  for (symbol, line) in [("defined", 5), ("classed", 9)] {
    let got = rows_of(&r, symbol, "main.ts", line);
    assert!(
      !got.contains(&"a.ts::helper  (Exact)".to_string()),
      "{symbol}: {got:?}"
    );
  }
}

#[test]
fn a_name_imported_from_a_module_is_not_that_module() {
  // `from .utils import Helper` names `Helper` in `pkg/utils.py`, a value
  // here, not a module: `Helper.run()` is no call to `utils.py::run`.
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write(
    "pkg/utils.py",
    "Helper = object()\n\n\ndef run():\n    pass\n",
  );
  r.write(
    "pkg/main.py",
    "from .utils import Helper\n\n\ndef go():\n    Helper.run()\n",
  );
  let got = rows_of(&r, "go", "pkg/main.py", 5);
  assert!(
    !got.contains(&"pkg/utils.py::run  (Exact)".to_string()),
    "{got:?}"
  );
}

#[test]
fn a_dotted_import_binds_no_module_of_its_last_name() {
  // `import pkg.utils` binds `pkg`; `utils` names nothing in the file.
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write("pkg/utils.py", "def helper():\n    pass\n");
  r.write(
    "main.py",
    "import pkg.utils\n\n\ndef go():\n    utils.helper()\n",
  );
  let got = rows_of(&r, "go", "main.py", 5);
  assert!(
    !got.contains(&"pkg/utils.py::helper  (Exact)".to_string()),
    "{got:?}"
  );
}
