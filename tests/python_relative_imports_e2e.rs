//! A Python relative import binding resolves in pass A as an absolute one
//! does (#150). The binding kept its leading dots (`.globals.helper`), which
//! the resolver did not read, so `from .globals import helper` got only an
//! `Inferred` target through pass C and an aliased one none at all.

mod common;

use common::{stderr, stdout, Repo};

#[test]
fn a_relative_binding_resolves_exact_like_an_absolute_one() {
  let r = Repo::new();
  r.write("pkg/__init__.py", "");
  r.write("pkg/globals.py", "def helper():\n    pass\n");
  // A homonym, so only the import can pick `globals.helper`.
  r.write("pkg/other.py", "def helper():\n    pass\n");
  r.write("pkg/sub/__init__.py", "");
  for (file, body) in [
    (
      "pkg/absolute.py",
      "from pkg.globals import helper\ndef go():\n    helper()\n",
    ),
    (
      "pkg/rel.py",
      "from .globals import helper\ndef go():\n    helper()\n",
    ),
    (
      "pkg/alias.py",
      "from .globals import helper as h\ndef go():\n    h()\n",
    ),
    (
      "pkg/sub/up.py",
      "from ..globals import helper as h2\ndef go():\n    h2()\n",
    ),
  ] {
    r.write(file, body);
  }
  for file in [
    "pkg/absolute.py",
    "pkg/rel.py",
    "pkg/alias.py",
    "pkg/sub/up.py",
  ] {
    let target = format!("{file}::go");
    let out = r.run(&["callees", &target, "."]);
    assert!(out.status.success(), "{file}: stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
      text.contains("pkg/globals.py::helper  (Exact)"),
      "{file}: {text}"
    );
  }
}

#[test]
fn a_dots_only_import_binds_the_package_s_own_name() {
  // `from . import helper` names `helper` in the package itself, here its
  // `__init__.py`. The binding module was `..helper`, a dot joined after the
  // dot, which reads as the parent package's; it is `.helper` now, and
  // `from .. import helper as hh` is `..helper`.
  let r = Repo::new();
  r.write("pkg/__init__.py", "def helper():\n    pass\n");
  r.write("pkg/other.py", "def helper():\n    pass\n");
  r.write("pkg/sub/__init__.py", "");
  r.write(
    "pkg/dot.py",
    "from . import helper\ndef go():\n    helper()\n",
  );
  r.write(
    "pkg/sub/up.py",
    "from .. import helper as hh\ndef go():\n    hh()\n",
  );
  for file in ["pkg/dot.py", "pkg/sub/up.py"] {
    let target = format!("{file}::go");
    let out = r.run(&["callees", &target, "."]);
    assert!(out.status.success(), "{file}: stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
      text.contains("pkg/__init__.py::helper  (Exact)"),
      "{file}: {text}"
    );
  }
}

#[test]
fn a_package_s_own_name_beats_a_submodule_of_that_name() {
  // Python reads `from X import name` as `X`'s attribute first and imports
  // the submodule `X.name` only when `X` has none: `helper` here is the
  // function in `pkg/__init__.py`, not anything in `pkg/helper.py`.
  let r = Repo::new();
  r.write("pkg/__init__.py", "def helper():\n    return 1\n");
  r.write("pkg/helper.py", "def helper():\n    return 2\n");
  r.write(
    "pkg/use.py",
    "from . import helper\n\n\ndef go():\n    return helper()\n",
  );
  r.write(
    "app.py",
    "from pkg import helper\n\n\ndef top():\n    return helper()\n",
  );
  for target in ["pkg/use.py::go", "app.py::top"] {
    let out = r.run(&["callees", target, "."]);
    assert!(out.status.success(), "{target}: stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
      text.contains("pkg/__init__.py::helper  (Exact)"),
      "{target}: {text}"
    );
  }
}

#[test]
fn a_name_from_a_submodule_is_the_submodule_s() {
  // `from .tools import helper` names the module `tools`, so its `helper`
  // is the one in `pkg/tools.py`, whatever the package itself defines.
  let r = Repo::new();
  r.write("pkg/__init__.py", "def helper():\n    return 1\n");
  r.write("pkg/tools.py", "def helper():\n    return 2\n");
  r.write(
    "pkg/use.py",
    "from .tools import helper\n\n\ndef go():\n    return helper()\n",
  );
  r.write(
    "app.py",
    "from pkg.tools import helper\n\n\ndef top():\n    return helper()\n",
  );
  for target in ["pkg/use.py::go", "app.py::top"] {
    let out = r.run(&["callees", target, "."]);
    assert!(out.status.success(), "{target}: stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
      text.contains("pkg/tools.py::helper  (Exact)"),
      "{target}: {text}"
    );
  }
}
