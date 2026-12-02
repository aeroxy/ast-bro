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
