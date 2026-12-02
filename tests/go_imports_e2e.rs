//! A Go import path written as a raw string (`` `example.com/shop/model` ``),
//! which `go build` accepts, resolves like the same path in double quotes
//! (#207): the backquotes were kept as part of the path, so the import read
//! as external, `deps` lost the edge and calls through it lost their target.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

#[test]
fn a_raw_string_import_path_resolves() {
  let r = Repo::new();
  r.write("go.mod", "module example.com/shop\n\ngo 1.22\n");
  r.write("model/m.go", "package model\n\nfunc Load() {}\n");
  r.write(
    "use/u.go",
    "package use\n\nimport (\n\tm `example.com/shop/model`\n)\n\nfunc Use() {\n\tm.Load()\n}\n",
  );
  let deps = ok(r.run(&["deps", "use/u.go"]));
  assert!(deps.contains("model/m.go (import) [as m]"), "{deps}");
  assert!(!deps.contains("[external]"), "{deps}");
  // A resolved caller, not the same call left in the unresolved section.
  let callers = ok(r.run(&["callers", "Load", "."]));
  assert!(callers.contains("# 1 caller(s)"), "{callers}");
  assert!(callers.contains("depth=1 use/u.go::use::Use"), "{callers}");
  assert!(!callers.contains("unresolved"), "{callers}");
}
