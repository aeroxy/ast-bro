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
/// `target  (Confidence)`.
fn rows(out: &str, file: &str, line: u32) -> Vec<String> {
  let at = format!("{file}:{line} ");
  out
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
