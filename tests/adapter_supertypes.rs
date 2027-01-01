//! Cross-language regression tests for adapter supertype extraction.
//!
//! Each language under `tests/fixtures/adapter_supertypes/` exercises both a
//! plain base clause and a harder clause (generic, qualified, or multi-base).

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn fixture_root() -> &'static str {
  "tests/fixtures/adapter_supertypes"
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
  let out = Command::new(bin())
    .args(args)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro");
  (
    out.status.code(),
    String::from_utf8(out.stdout).expect("utf8"),
    String::from_utf8(out.stderr).expect("utf8"),
  )
}

/// Every supported object-oriented language records supertypes for both
/// plain clauses and harder forms (generic, qualified, or multi-base).
#[test]
fn every_adapter_records_its_supertypes() {
  let root = fixture_root();
  // The list is checked against the directory rather than trusted, so a
  // fixture added without a line here fails instead of going unrun.
  let mut on_disk: Vec<String> = std::fs::read_dir(&root)
    .expect("fixture dir")
    .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
    .collect();
  on_disk.sort();
  let langs = [
    "cpp",
    "csharp",
    "go",
    "java",
    "javascript",
    "kotlin",
    "php",
    "python",
    "ruby",
    "rust",
    "scala",
    "typescript",
  ];
  assert_eq!(on_disk, langs, "the fixture set and the list disagree");

  for lang in langs {
    let dir = format!("{root}/{lang}");
    let (code, stdout, stderr) = run(&["implements", "Root", &dir]);
    assert_eq!(code, Some(0), "{lang}: {stderr}");
    let names: Vec<&str> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2))
      .collect();
    assert!(
      names.contains(&"Leaf"),
      "{lang}: the plain clause records no supertype:\n{stdout}"
    );
    // Ruby's `Hard` inherits from `Ns::Nested` rather than `Root`, verified
    // separately below.
    if !matches!(lang, "ruby") {
      assert!(
        names.contains(&"Hard"),
        "{lang}: the harder clause records no supertype:\n{stdout}"
      );
    }
    assert!(
      !names
        .iter()
        .any(|n| n.contains('<') || n.starts_with("impl_")),
      "{lang}: a synthetic or generic-spelled name reached the answer:\n{stdout}"
    );
  }

  // Ruby's `Hard` inherits through a scope resolution, with a comment
  // sitting between the operator and the name.
  let (_, stdout, _) = run(&["implements", "Nested", &format!("{root}/ruby")]);
  assert!(stdout.contains("Hard"), "ruby scope resolution:\n{stdout}");

  // PHP's `Hard` reaches `Root` through `Leaf`, so only a second target
  // exercises its `namespace\Other` clause — the relative spelling, which
  // is a `relative_name` node rather than a `name` or a `qualified_name`.
  let (_, stdout, _) = run(&["implements", "Other", &format!("{root}/php")]);
  assert!(
    stdout.contains("Hard"),
    "php namespace-relative clause:\n{stdout}"
  );
}

#[test]
fn a_recorded_base_reaches_the_signature() {
  let root = fixture_root();
  for (lang, file, want) in [
    ("php", "a.php", "class Leaf implements Root"),
    // `public` is an access specifier, not a type, so it stays out of
    // `bases` and therefore out of the signature the join builds.
    ("cpp", "a.cpp", "class Leaf : Root"),
    ("ruby", "a.rb", "class Leaf < Root"),
  ] {
    let (code, stdout, stderr) = run(&["map", &format!("{root}/{lang}/{file}")]);
    assert_eq!(code, Some(0), "{lang}: {stderr}");
    assert!(
      stdout.contains(want),
      "{lang}: the signature lost its supertype clause, expected {want:?}:\n{stdout}"
    );
  }

  // And nothing that is not a type reaches `bases`. A TypeScript type
  // argument sits beside its base in the clause rather than inside it, so
  // `extends Box<T>` used to record `<T>` as a base of its own — invisible
  // to `implements`, which normalises it to nothing, but printed in the
  // signature and carried to every other consumer of `bases`.
  let (code, stdout, stderr) = run(&[
    "map",
    &format!("{root}/typescript/a.ts"),
    "--json",
    "--compact",
  ]);
  assert_eq!(code, Some(0), "{stderr}");
  let doc: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
  let recorded: Vec<(&str, Vec<&str>)> = doc["files"][0]["declarations"]
    .as_array()
    .expect("declarations")
    .iter()
    .filter_map(|decl| {
      let bases = decl["bases"].as_array()?;
      let list = bases
        .iter()
        .map(|b| b.as_str().expect("string"))
        .collect::<Vec<_>>();
      Some((decl["name"].as_str().expect("name"), list))
    })
    .collect();
  assert_eq!(
    recorded,
    vec![
      ("Leaf", vec!["Root"]),
      ("Hard", vec!["Box<T>", "Root", "Other"]),
    ]
  );
}

/// A computed Ruby superclass (`Struct.new`, `Data.define`) is rendered as
/// written rather than prefixed with a stray `<` or dropped.
#[test]
fn a_computed_superclass_is_named_rather_than_dropped() {
  let file = format!("{}/ruby/computed.rb", fixture_root());
  let (code, stdout, stderr) = run(&["map", &file]);
  assert_eq!(code, Some(0), "{stderr}");
  for want in [
    "class Computed < Struct.new(:a, :b)",
    "class Shaped < Data.define(:x)",
  ] {
    assert!(
      stdout.contains(want),
      "a computed superclass was dropped, expected {want:?}:\n{stdout}"
    );
  }
}
