//! End-to-end smoke tests for `ast-bro surface`. These shell out
//! to the built binary so they exercise the same code path users hit.
//!
//! Fixtures live in `tests/fixtures/surface/<name>/`. Each test asserts
//! a small set of invariants on the output (presence/absence of names,
//! re-export chains, etc.) rather than full snapshots — snapshots are
//! brittle to colour/whitespace changes and these are quick to read.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> PathBuf {
  // CARGO_BIN_EXE_<bin name> is set by cargo for integration tests.
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn surface(args: &[&str]) -> String {
  let out = Command::new(bin())
    .args(args)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro");
  assert!(
    out.status.success(),
    "ast-bro surface failed: stderr={}",
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8(out.stdout).expect("utf8 stdout")
}

/// `surface` on `fixture`, failing the test when it runs past `limit`: a
/// re-export cycle used to overflow the stack or run for minutes (#162), and
/// a test that waits forever reports neither.
fn surface_within(fixture: &str, limit: Duration) -> String {
  let mut child = Command::new(bin())
    .args(["surface", fixture])
    .env("NO_COLOR", "1")
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("run ast-bro");
  let start = Instant::now();
  while child.try_wait().expect("poll ast-bro").is_none() {
    if start.elapsed() > limit {
      let _ = child.kill();
      panic!("ast-bro surface {fixture} ran past {limit:?}");
    }
    std::thread::sleep(Duration::from_millis(20));
  }
  let out = child.wait_with_output().expect("collect ast-bro output");
  assert!(
    out.status.success(),
    "ast-bro surface {fixture} failed ({}): stderr={}",
    out.status,
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8(out.stdout).expect("utf8 stdout")
}

#[test]
fn rust_chained_glob_reexport() {
  let s = surface(&["surface", "tests/fixtures/surface/rust_chained"]);
  // `pub use net::client::*` should publish Client at the crate root.
  assert!(
    s.contains("rust_chained::Client"),
    "missing glob-reexported Client:\n{s}"
  );
  // Direct decls in lib.rs come through too.
  assert!(s.contains("rust_chained::Error"), "missing Error:\n{s}");
  // Canonical path through `pub mod net` chain.
  assert!(
    s.contains("rust_chained::net::client::Client"),
    "missing canonical Client path:\n{s}"
  );
  // Impl methods get lifted under the type.
  assert!(
    s.contains("rust_chained::net::client::Client::connect"),
    "missing impl method:\n{s}"
  );
  // Private helpers must not leak.
  assert!(!s.contains("private_helper"), "private leaked:\n{s}");
  assert!(!s.contains("_internal"), "_internal leaked:\n{s}");
}

#[test]
fn rust_rename_keeps_alias() {
  let s = surface(&["surface", "tests/fixtures/surface/rust_rename"]);
  assert!(s.contains("rust_rename::Quux"), "alias missing:\n{s}");
  // The original name `Bar` should NOT appear at the crate root —
  // it's not separately exported.
  assert!(
    !s.contains("rust_rename::Bar"),
    "unrenamed Bar leaked:\n{s}"
  );
}

#[test]
fn python_dunder_all_filters_imports() {
  let s = surface(&["surface", "tests/fixtures/surface/python_dunder"]);
  assert!(s.contains("python_dunder.Thing"));
  assert!(s.contains("python_dunder.help_me"));
  // `internal_too` is imported but NOT in __all__ — must be dropped.
  assert!(
    !s.contains("internal_too"),
    "internal_too leaked past __all__:\n{s}"
  );
  // `also_public` is defined in __init__.py but NOT in __all__ — drop.
  assert!(
    !s.contains("also_public"),
    "also_public leaked past __all__:\n{s}"
  );
}

#[test]
fn python_no_dunder_uses_underscore_convention() {
  let s = surface(&["surface", "tests/fixtures/surface/python_no_dunder"]);
  assert!(s.contains("python_no_dunder.public_fn"));
  assert!(s.contains("python_no_dunder.PublicClass"));
  assert!(
    !s.contains("_hidden"),
    "leading-underscore name leaked:\n{s}"
  );
  assert!(!s.contains("_HiddenClass"), "private class leaked:\n{s}");
}

#[test]
fn java_fallback_filters_visibility() {
  let s = surface(&[
    "surface",
    "tests/fixtures/surface/java_fallback",
    "--lang",
    "fallback",
  ]);
  assert!(s.contains("Greeter"), "public class missing:\n{s}");
  assert!(s.contains("greet"), "public method missing:\n{s}");
  assert!(!s.contains("internal"), "private method leaked:\n{s}");
}

#[test]
fn json_schema_present() {
  let s = surface(&[
    "surface",
    "tests/fixtures/surface/rust_chained",
    "--json",
    "--compact",
  ]);
  assert!(
    s.contains("\"schema\":\"ast-bro.surface.v1\""),
    "schema id missing:\n{s}"
  );
  assert!(s.contains("\"qualified_path\":\"rust_chained::Client\""));
}

#[test]
fn ts_barrel_resolves_named_glob_and_rename() {
  let s = surface(&["surface", "tests/fixtures/surface/ts_barrel"]);
  // Inline export class — picked up directly.
  assert!(s.contains("ts_barrel.Direct"), "Direct missing:\n{s}");
  // Lifted method.
  assert!(
    s.contains("ts_barrel.Direct.greet"),
    "Direct.greet missing:\n{s}"
  );
  // `export { Client } from './client'` — barrel resolution.
  assert!(
    s.contains("ts_barrel.Client"),
    "Client barrel missing:\n{s}"
  );
  assert!(
    s.contains("ts_barrel.Client.connect"),
    "Client.connect missing:\n{s}"
  );
  // Rename via `export { Util as Helper }`.
  assert!(
    s.contains("ts_barrel.Helper"),
    "Helper rename missing:\n{s}"
  );
  assert!(!s.contains("ts_barrel.Util"), "unrenamed Util leaked:\n{s}");
  // `export *` glob — type and interface.
  assert!(s.contains("ts_barrel.Id"), "Id glob missing:\n{s}");
  assert!(s.contains("ts_barrel.Spec"), "Spec glob missing:\n{s}");
  assert!(s.contains("[via *]"), "glob marker missing:\n{s}");
}

#[test]
fn ts_exports_field_picks_types_condition() {
  let s = surface(&["surface", "tests/fixtures/surface/ts_exports_field"]);
  // The `exports` field's `types` condition points at index.d.ts —
  // both `FromTypes` (with method) and `topLevel` should surface.
  assert!(
    s.contains("ts_exports_field.FromTypes"),
    "FromTypes missing:\n{s}"
  );
  assert!(
    s.contains("ts_exports_field.FromTypes.hello"),
    "lifted hello() missing:\n{s}"
  );
  assert!(
    s.contains("ts_exports_field.topLevel"),
    "topLevel missing:\n{s}"
  );
}

#[test]
fn scala_export_clauses_republish() {
  let s = surface(&["surface", "tests/fixtures/surface/scala_exports"]);
  // Direct top-level decls (visibility fallback path).
  assert!(s.contains("mypkg.Api"), "Api missing:\n{s}");
  assert!(s.contains("mypkg.PublicClass"), "PublicClass missing:\n{s}");
  assert!(
    s.contains("mypkg.PublicClass.publicMethod"),
    "lifted publicMethod missing:\n{s}"
  );
  // `export internal.Helper` — relative path, should land at mypkg.Helper.
  assert!(s.contains("mypkg.Helper"), "Helper re-export missing:\n{s}");
  // `export internal.utils.*` — glob expands util1 and util2.
  assert!(s.contains("mypkg.util1"), "util1 glob missing:\n{s}");
  assert!(s.contains("mypkg.util2"), "util2 glob missing:\n{s}");
  // private class is filtered.
  assert!(
    !s.contains("HiddenClass"),
    "private HiddenClass leaked:\n{s}"
  );
}

#[test]
fn unknown_lang_errors_cleanly() {
  // Unknown --lang is a rejected call under the error contract (#36):
  // exit 2, message on stderr, nothing on stdout.
  let out = Command::new(bin())
    .args(["surface", ".", "--lang", "cobol"])
    .env("NO_COLOR", "1")
    .output()
    .expect("run");
  assert_eq!(out.status.code(), Some(2), "rejected call must exit 2");
  let stdout = String::from_utf8_lossy(&out.stdout);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stdout.is_empty(), "stdout must be empty:\n{stdout}");
  assert!(
    stderr.contains("unknown --lang") && stderr.contains("rust|python|fallback"),
    "expected error + expected-values hint on stderr:\n{stderr}"
  );
}

#[test]
fn ts_star_cycle_ends_and_keeps_what_it_reaches() {
  // `a.ts` and `b.ts` re-export each other with `export *`. Looking for a
  // name neither declares (`ghost`) went round the cycle until the stack
  // overflowed (#162); a name across the cycle (`fb`) is still found.
  let s = surface_within(
    "tests/fixtures/surface/ts_star_cycle",
    Duration::from_secs(30),
  );
  assert!(s.contains("ts_star_cycle.fa"), "fa missing:\n{s}");
  assert!(
    s.contains("ts_star_cycle.fb"),
    "fb, reached through the cycle, missing:\n{s}"
  );
  assert!(!s.contains("ghost"), "ghost has no declaration:\n{s}");
}

#[test]
fn ts_star_mesh_is_walked_once_per_barrel() {
  // Four barrels that each `export *` from the other three: walking every
  // path down to the depth cap took minutes (#162).
  let s = surface_within(
    "tests/fixtures/surface/ts_star_mesh",
    Duration::from_secs(30),
  );
  for f in ["f0", "f1", "f2", "f3"] {
    assert!(
      s.contains(&format!("ts_star_mesh.{f}")),
      "{f} missing:\n{s}"
    );
  }
}

#[test]
fn ts_star_mesh_across_folders_is_walked_once_per_file() {
  // Barrels in sibling folders that `export *` from one another through
  // `../` reach each file by a longer spelling on every lap
  // (`a/../b/../a/…`), which memo keys taken from the spelling never
  // matched: the walk ran to the depth cap down every route (#162).
  let s = surface_within(
    "tests/fixtures/surface/ts_star_dirs",
    Duration::from_secs(30),
  );
  for f in ["fa", "fb", "fc", "fd"] {
    assert!(
      s.contains(&format!("ts_star_dirs.{f}")),
      "{f} missing:\n{s}"
    );
  }
  assert!(
    s.matches("../").count() < 8,
    "a file reached by a lap of the cycle:\n{s}"
  );
}

#[cfg(unix)]
#[test]
fn a_file_reached_through_a_link_is_parsed_as_the_file_it_is() {
  // `a.ts` links to `b.tsx`. The walk keys a file by its identity and
  // parsed it under whichever name reached it first, so this JSX was read
  // as TypeScript and the export after it was lost. `c.ts` links to a file
  // with no extension, which only the link's name can parse.
  let dir = tempfile::tempdir().expect("tempdir");
  let root = dir.path();
  std::fs::create_dir(root.join(".git")).unwrap();
  std::fs::write(
    root.join("package.json"),
    r#"{ "name": "pkg", "main": "index.ts" }"#,
  )
  .unwrap();
  std::fs::write(
    root.join("index.ts"),
    "export * from \"./a\";\nexport * from \"./c\";\n",
  )
  .unwrap();
  std::fs::write(
    root.join("b.tsx"),
    "export const el = <div>hi</div>;\nexport function after(): number { return 1; }\n",
  )
  .unwrap();
  std::fs::write(
    root.join("generated"),
    "export function gen(): number { return 2; }\n",
  )
  .unwrap();
  std::os::unix::fs::symlink("b.tsx", root.join("a.ts")).unwrap();
  std::os::unix::fs::symlink("generated", root.join("c.ts")).unwrap();
  let s = surface_within(root.to_str().unwrap(), Duration::from_secs(30));
  assert!(
    s.contains("pkg.after"),
    "the export after the JSX is missing:\n{s}"
  );
  assert!(
    s.contains("pkg.gen"),
    "the export of the file with no extension is missing:\n{s}"
  );
}

#[test]
fn a_named_re_export_is_chased_through_stars_no_deeper_than_max_depth() {
  // The chase through `export *` files for a named re-export took no depth
  // bound, unlike the other walks, and recursed once per file of a chain.
  // It stops where `export *` itself does: 16 files deep, the default.
  for (files, found) in [(5, true), (16, true), (17, false), (40, false)] {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(
      root.join("package.json"),
      r#"{ "name": "pkg", "main": "index.ts" }"#,
    )
    .unwrap();
    std::fs::write(root.join("index.ts"), "export { deep } from \"./a0\";\n").unwrap();
    for i in 0..files - 1 {
      std::fs::write(
        root.join(format!("a{i}.ts")),
        format!("export * from \"./a{}\";\n", i + 1),
      )
      .unwrap();
    }
    std::fs::write(
      root.join(format!("a{}.ts", files - 1)),
      "export const deep = 1;\n",
    )
    .unwrap();
    let s = surface_within(root.to_str().unwrap(), Duration::from_secs(30));
    assert_eq!(s.contains("pkg.deep"), found, "{files} files:\n{s}");
  }
}
