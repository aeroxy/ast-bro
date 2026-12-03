//! A Python absolute import starts at an import root (#173): the root, or a
//! folder that is not a package. It was matched against the end of every
//! path, so `import time` became an import of a project `pkg/time.py`,
//! which Python calls `pkg.time`, and `time.time()` a call into it.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_module_inside_a_package_is_not_a_top_level_import() {
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write("pkg/time.py", "def time():\n    return 0\n");
  r.write(
    "app.py",
    "import time\n\n\ndef now():\n    return time.time()\n",
  );
  r.write(
    "good.py",
    "from pkg.time import time as t\n\n\ndef ok():\n    return t()\n",
  );

  let deps = ok(&r, &["deps", "app.py"]);
  assert!(!deps.contains("pkg/time.py"), "{deps}");
  assert!(deps.contains("[external] time"), "{deps}");
  let importers = ok(&r, &["reverse-deps", "pkg/time.py"]);
  assert!(!importers.contains("app.py"), "{importers}");
  let callees = ok(&r, &["callees", "now", "."]);
  assert!(!callees.contains("pkg/time.py"), "{callees}");

  // Named from the root, the same module still resolves.
  assert!(importers.contains("good.py"), "{importers}");
  let callees = ok(&r, &["callees", "ok", "."]);
  assert!(callees.contains("pkg/time.py::time  (Exact)"), "{callees}");
}

#[test]
fn a_folder_that_is_no_package_is_an_import_root() {
  let r = Repo::new();
  // `src/` layout: `src` holds no `__init__.py`.
  r.write("src/lay/__init__.py", "");
  r.write("src/lay/mod.py", "def x():\n    return 1\n");
  r.write("src/lay/sub/__init__.py", "def f():\n    return 1\n");
  // A test folder with no `__init__.py`, which pytest puts on the path.
  r.write("tests/helpers.py", "def h():\n    return 1\n");
  // A package whose name merely ends in `__init__`.
  r.write("odd__init__/__init__.py", "def o():\n    return 1\n");
  r.write(
    "tests/test_lay.py",
    "import lay.sub\nimport helpers\nimport odd__init__\nfrom lay.mod import x\n\n\n\
     def test_g():\n    return lay.sub.f() + helpers.h() + x()\n",
  );

  let deps = ok(&r, &["deps", "tests/test_lay.py"]);
  // A package is found by its `__init__.py` below a root too.
  assert!(deps.contains("src/lay/sub/__init__.py"), "{deps}");
  assert!(deps.contains("tests/helpers.py"), "{deps}");
  assert!(deps.contains("src/lay/mod.py"), "{deps}");
  assert!(deps.contains("odd__init__/__init__.py"), "{deps}");
  assert!(!deps.contains("[external]"), "{deps}");
}
