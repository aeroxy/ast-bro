//! A Python call of a builtin's name that no import binds is the builtin
//! (#166). Python looks a bare name up in the module, its imports and then
//! the builtins, so `open("app.toml")` is not the project's `open` in
//! another module, which pass B used to promote as the one function of
//! that name.

mod common;

use common::{stderr, stdout, Repo};

fn ok(r: &Repo, args: &[&str]) -> String {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  stdout(&out)
}

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "helpers.py",
    "def open(path):\n    return path\n\n\ndef helper():\n    return 2\n",
  );
  r
}

#[test]
fn a_builtin_s_name_binds_no_other_module() {
  let r = repo();
  r.write(
    "config.py",
    "def read_config():\n    return open(\"app.toml\")\n",
  );
  let callees = ok(&r, &["callees", "read_config", "."]);
  assert!(!callees.contains("helpers.py"), "{callees}");
}

#[test]
fn an_import_or_a_star_import_brings_the_name_in() {
  let r = repo();
  r.write(
    "named.py",
    "from helpers import open\n\n\ndef named():\n    return open(\"x\")\n",
  );
  r.write(
    "star.py",
    "from helpers import *\n\n\ndef starred():\n    return open(\"x\")\n",
  );
  for caller in ["named", "starred"] {
    let callees = ok(&r, &["callees", caller, "."]);
    assert!(
      callees.contains("helpers.py::open  (Exact)"),
      "{caller}: {callees}"
    );
  }
}

#[test]
fn an_import_inside_a_function_still_reaches_its_module() {
  // Only module-level imports record a binding, so a missing binding is no
  // proof for a name that is not a builtin.
  let r = repo();
  r.write(
    "local.py",
    "def local():\n    from helpers import helper\n    return helper()\n",
  );
  let callees = ok(&r, &["callees", "local", "."]);
  assert!(callees.contains("helpers.py::helper  (Exact)"), "{callees}");
}
