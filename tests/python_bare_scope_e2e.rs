//! A Python call without a receiver that no import binds reaches no other
//! module's function (#166). Python looks a bare name up in the module, its
//! imports and the builtins, and pass A has tried the module and imports,
//! so pass B no longer promotes the project's one function of that name:
//! `open()` is the builtin and `callback()` the parameter.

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
    "def open(path):\n    return path\n\n\ndef callback():\n    return 1\n\n\n\
     def helper():\n    return 2\n",
  );
  r
}

#[test]
fn a_builtin_or_a_parameter_binds_no_other_module() {
  let r = repo();
  r.write(
    "config.py",
    "def read_config():\n    return open(\"app.toml\")\n\n\n\
     def run(callback):\n    return callback()\n",
  );
  for caller in ["read_config", "run"] {
    let callees = ok(&r, &["callees", caller, "."]);
    assert!(!callees.contains("helpers.py"), "{caller}: {callees}");
  }
}

#[test]
fn an_import_or_a_star_import_still_reaches_the_module() {
  let r = repo();
  r.write(
    "named.py",
    "from helpers import helper\n\n\ndef named():\n    return helper()\n",
  );
  r.write(
    "star.py",
    "from helpers import *\n\n\ndef starred():\n    return helper()\n",
  );
  for caller in ["named", "starred"] {
    let callees = ok(&r, &["callees", caller, "."]);
    assert!(
      callees.contains("helpers.py::helper  (Exact)"),
      "{caller}: {callees}"
    );
  }
}
