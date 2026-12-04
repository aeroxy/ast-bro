//! `implements` resolves a supertype reference to one declaration.
//!
//! Two packages may declare the same simple name. Matching a supertype
//! reference against that name alone merges the two declarations, and every
//! subtype of either is then reported as a subtype of both. The fixture
//! under `tests/fixtures/implements_collision` builds that shape in five
//! languages: `TextCodec` is declared twice, one of them inside the
//! `BinaryCodec` hierarchy and one outside it, and `PrimitiveText` extends
//! the outside one. Before the fix `PrimitiveText` was reported as a
//! `BinaryCodec` in every language that reported anything at all.
//!
//! The languages are not interchangeable here, because each reaches the
//! answer by a different rule. C#, Java and Kotlin pick by namespace, and
//! the latter two also have to let a single-type import outrank the file's
//! own package. Python and TypeScript have no namespace, so their answer
//! comes from the import alone.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn fixture(lang: &str) -> String {
  format!("tests/fixtures/implements_collision/{lang}")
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

/// One `implements` call over the MCP transport, returning the raw
/// response line. MCP has a single channel, so a qualification the CLI
/// sends to stderr has to ride on the body here.
fn mcp_implements(target: &str, path: &str, json: bool) -> String {
  let req = serde_json::json!({
      "jsonrpc": "2.0",
      "id": 1,
      "method": "tools/call",
      "params": {"name": "implements", "arguments": {"target": target, "paths": [path], "json": json}},
  });
  let out = Command::new(bin())
    .arg("mcp")
    .env("NO_COLOR", "1")
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .spawn()
    .and_then(|mut child| {
      use std::io::Write;
      child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(format!("{req}\n").as_bytes())?;
      child.wait_with_output()
    })
    .expect("run mcp");
  String::from_utf8(out.stdout).expect("utf8")
}

/// The rendered text of that response. The transport puts the whole body on
/// one JSON line, so counting lines on the raw response counts one.
fn mcp_text(target: &str, path: &str) -> String {
  let raw = mcp_implements(target, path, false);
  let doc: serde_json::Value = serde_json::from_str(raw.trim()).expect("valid json-rpc");
  doc["result"]["content"][0]["text"]
    .as_str()
    .expect("text content")
    .to_string()
}

fn assert_unrelated_subtree_stays_out_of_the_closure(lang: &str) {
  let (code, stdout, stderr) = run(&["implements", "BinaryCodec", &fixture(lang)]);
  assert_eq!(code, Some(0), "{lang}: {stderr}");
  assert!(
    stdout.contains("AbstractCodec") && stdout.contains("TextCodec"),
    "{lang}: the real closure went missing:\n{stdout}"
  );
  assert!(
    !stdout.contains("PrimitiveText"),
    "{lang}: a subtype of the other TextCodec joined the closure:\n{stdout}"
  );
}

#[test]
fn java_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("java");
}

#[test]
fn csharp_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("csharp");
}

#[test]
fn kotlin_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("kotlin");
}

#[test]
fn python_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("python");
}

#[test]
fn typescript_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("typescript");
}

/// C# `using Example.Api;` names a namespace, and Python's `from .base
/// import X` names a sibling file. Both are the only thing that can decide
/// between two same-named declarations when neither the qualifier nor the
/// referring scope does.
#[test]
fn a_namespace_using_and_a_relative_import_both_decide() {
  let (code, stdout, _) = run(&["implements", "Example.Api.TextCodec", &fixture("csharp")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("UsingCodec"),
    "the C# using directive did not select its namespace:\n{stdout}"
  );

  let (code, stdout, _) = run(&["implements", "BinaryCodec", &fixture("python")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("BoxCodec"),
    "the relative import did not select the sibling module:\n{stdout}"
  );
}

/// A single-type import outranks the referring file's own package (JLS
/// 6.4.1, and Kotlin's rule too). `BoxCodec` sits in `org.example.jdbc`,
/// which declares its own `TextCodec`, and still means the one it imported
/// from `org.example.api`.
#[test]
fn an_import_outranks_the_files_own_package() {
  for lang in ["java", "kotlin"] {
    let (code, stdout, _) = run(&["implements", "org.example.api.TextCodec", &fixture(lang)]);
    assert_eq!(code, Some(0), "{lang}");
    assert!(
      stdout.contains("BoxCodec"),
      "{lang}: the imported interface lost to the same-package one:\n{stdout}"
    );

    // The other side of the same claim: nothing extends the class in
    // `jdbc`, and `BoxCodec` writing the bare name does not make it one.
    let (code, stdout, _) = run(&["implements", "org.example.jdbc.TextCodec", &fixture(lang)]);
    assert_eq!(
      code,
      Some(0),
      "{lang}: an existing type with no subtypes exits 0"
    );
    assert!(
      stdout.contains("0 match(es)") && !stdout.contains("BoxCodec"),
      "{lang}: the same-package name captured an imported reference:\n{stdout}"
    );
  }
}

/// Kotlin reported no supertypes at all until the adapter stopped looking
/// for a `delegation_specifiers` container the grammar does not emit, so
/// `implements` had no Kotlin edges to walk and answered 0 for everything.
#[test]
fn kotlin_records_its_supertypes() {
  let (code, stdout, _) = run(&["implements", "Codec", "--direct", &fixture("kotlin")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("BinaryCodec") && stdout.contains("TextCodec"),
    "kotlin supertypes are missing from the IR:\n{stdout}"
  );
}

/// A qualifier that fits no declaration is a rejected query, not an answer
/// for every declaration of the bare name.
#[test]
fn an_unmatched_qualifier_is_rejected() {
  let (code, stdout, stderr) = run(&["implements", "no.such.TextCodec", &fixture("java")]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(
    stdout.is_empty(),
    "a rejected call writes nothing to stdout"
  );
  assert!(stderr.contains("no type named"), "{stderr}");
}

/// A reference the resolver could not pin is a dropped edge, and a dropped
/// edge is reported rather than guessed at — the reasoning `--limit` and
/// `--depth` already follow. `Orphan` lives in a third package that neither
/// declares `TextCodec` nor imports one.
#[test]
fn an_unpinnable_reference_is_reported_not_guessed() {
  let (code, stdout, stderr) = run(&["implements", "BinaryCodec", &fixture("java")]);
  assert_eq!(code, Some(0), "a qualified answer is still an answer");
  assert!(
    !stdout.contains("Orphan"),
    "an unpinnable edge was taken anyway:\n{stdout}"
  );
  assert!(
    stderr.contains("Orphan") && stderr.contains("left out of the answer"),
    "the dropped edge went unreported:\n{stderr}"
  );
  // Both candidates named, each with where it is declared: in a language
  // with no namespace the qualified names alone are identical.
  assert!(
    stderr.contains("api/TextCodec.java") && stderr.contains("jdbc/TextCodec.java"),
    "the note does not say which declarations collided:\n{stderr}"
  );
}

/// `--json` carries the same qualifications, so a machine consumer does not
/// have to parse the stderr notes.
#[test]
fn json_carries_the_dropped_edges() {
  let (code, stdout, _) = run(&[
    "implements",
    "BinaryCodec",
    &fixture("java"),
    "--json",
    "--compact",
  ]);
  assert_eq!(code, Some(0));
  let doc: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
  let ambiguous = doc["ambiguous"].as_array().expect("ambiguous array");
  assert_eq!(ambiguous.len(), 1, "{stdout}");
  assert_eq!(ambiguous[0]["name"], "Orphan");
  assert_eq!(ambiguous[0]["base"], "TextCodec");
  assert_eq!(
    ambiguous[0]["candidates"]
      .as_array()
      .expect("candidates")
      .len(),
    2
  );
  assert!(
    doc["matches"]
      .as_array()
      .expect("matches")
      .iter()
      .all(|m| m["name"] != "PrimitiveText"),
    "{stdout}"
  );
}

/// An unqualified target that several packages declare answers for all of
/// them, and says so — the alternative is picking one silently.
#[test]
fn an_ambiguous_target_is_answered_for_and_reported() {
  let (code, stdout, stderr) = run(&["implements", "TextCodec", &fixture("java")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("PrimitiveText") && stdout.contains("BoxCodec"),
    "the answer dropped one of the two hierarchies:\n{stdout}"
  );
  assert!(
    stderr.contains("is declared in 2 places"),
    "the merged target went unreported:\n{stderr}"
  );
}

/// MCP has one channel, so the notes ride on the response body instead of
/// stderr. Same wording either way.
#[test]
fn mcp_puts_the_same_notes_in_the_body() {
  let body = mcp_implements("BinaryCodec", &fixture("java"), false);
  assert!(
    body.contains("Orphan") && body.contains("left out of the answer"),
    "the note is missing from the MCP body:\n{body}"
  );
  assert!(
    !body.contains("PrimitiveText"),
    "MCP took the unpinnable edge:\n{body}"
  );
}

fn mcp_json(target: &str, path: &str) -> serde_json::Value {
  let raw = mcp_implements(target, path, true);
  let reply: serde_json::Value = serde_json::from_str(raw.trim()).expect("valid json-rpc");
  assert_ne!(reply["result"]["isError"], true, "{reply}");
  let body = reply["result"]["content"][0]["text"]
    .as_str()
    .expect("text content");
  serde_json::from_str(body).unwrap_or_else(|error| panic!("{error}: {body}"))
}

#[test]
fn mcp_json_reports_the_exact_omitted_base_candidates() {
  let doc = mcp_json("BinaryCodec", &fixture("java"));
  assert_eq!(doc["schema"], "ast-bro.implements.v1", "{doc}");
  let ambiguous = doc["ambiguous"].as_array().expect("ambiguous array");
  assert_eq!(ambiguous.len(), 1, "{doc}");
  assert_eq!(ambiguous[0]["name"], "Orphan", "{doc}");
  let mut candidates: Vec<_> = ambiguous[0]["candidates"]
    .as_array()
    .unwrap()
    .iter()
    .map(|candidate| candidate["qname"].as_str().unwrap())
    .collect();
  candidates.sort_unstable();
  assert_eq!(
    candidates,
    ["org.example.api.TextCodec", "org.example.jdbc.TextCodec"],
    "{doc}"
  );
}

#[test]
fn mcp_json_accepts_a_qualified_declaration_with_no_subtypes() {
  let doc = mcp_json("org.example.api.PrimitiveText", &fixture("java"));
  assert_eq!(doc["schema"], "ast-bro.implements.v1", "{doc}");
  assert_eq!(doc["matches"], serde_json::json!([]), "{doc}");
}

/// The supertype the caller asks about is very often not in the walk at
/// all: `implements Runnable` over an application tree means the JDK's.
/// Rooting the closure on a resolved declaration dropped every one of those
/// answers, and the whole suite stayed green because nothing pinned it.
#[test]
fn a_supertype_outside_the_walk_is_still_a_target() {
  let (code, stdout, _) = run(&["implements", "Runnable", &fixture("external")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class A") && stdout.contains("class B"),
    "the closure of an out-of-walk supertype went missing:\n{stdout}"
  );

  // `--direct` still means one level.
  let (_, stdout, _) = run(&["implements", "Runnable", "--direct", &fixture("external")]);
  assert!(
    stdout.contains("class A") && !stdout.contains("class B"),
    "--direct walked past the first level:\n{stdout}"
  );

  // A name nothing declares and nothing references is still a rejection.
  let (code, _, stderr) = run(&["implements", "ZzNoSuchType", &fixture("external")]);
  assert_eq!(code, Some(2), "{stderr}");
}

#[test]
fn a_qualified_external_target_respects_the_qualifier() {
  let (code, stdout, stderr) = run(&["implements", "mylib.Runnable", &fixture("external")]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("1 match(es)") && stdout.contains("class F"),
    "{stdout}"
  );
}

#[test]
fn an_implicit_java_platform_base_has_its_qualified_hierarchy() {
  let (code, stdout, stderr) = run(&["implements", "java.lang.Runnable", &fixture("external")]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("2 match(es)") && stdout.contains("class A") && stdout.contains("class B"),
    "{stdout}"
  );
}

/// A renamed import is the one case where the name in the inheritance
/// clause is not a declaration name anywhere, so the lookup misses and only
/// the import can say what was meant.
#[test]
fn a_renamed_import_still_names_its_target() {
  for lang in ["kotlin", "csharp", "rust"] {
    let dir = format!("{}/{lang}", fixture("rename"));
    let (code, stdout, _) = run(&["implements", "Base", &dir]);
    assert_eq!(code, Some(0), "{lang}");
    assert!(
      stdout.contains("Child"),
      "{lang}: the rename hid the edge:\n{stdout}"
    );
  }
}

/// Enums and C# delegates are declared types. Answering "no subtypes" for
/// one is a real answer; rejecting the query is not — and the qualified
/// spelling has to agree with the bare one.
#[test]
fn every_declared_kind_can_be_a_target() {
  for target in ["Color", "app.Color", "Handler", "App.Handler"] {
    let (code, stdout, stderr) = run(&["implements", target, &fixture("kinds")]);
    assert_eq!(code, Some(0), "{target} was rejected:\n{stderr}");
    assert!(stdout.contains("0 match(es)"), "{target}:\n{stdout}");
  }
  // And an enum belongs in a closure as a subtype, which is what it is.
  let (_, stdout, _) = run(&["implements", "Paint", &fixture("kinds")]);
  assert!(
    stdout.contains("enum Color"),
    "an enum implementing an interface is an implementor:\n{stdout}"
  );
}

/// The note is a qualification, not the answer, so its list is capped like
/// every other. Three cases, because a threshold has three: below it, on
/// it, and above it — the middle one is where a cap that fires on
/// "strictly more" quietly does not.
fn assert_dropped_edge_note_cap(orphans: usize) {
  const SHOWN: usize = 10;
  let tmp = tempfile::tempdir().expect("tempdir");
  let dir = tmp.path();
  std::fs::create_dir_all(dir.join("api")).expect("mkdir");
  std::fs::create_dir_all(dir.join("jdbc")).expect("mkdir");
  std::fs::create_dir_all(dir.join("other")).expect("mkdir");
  std::fs::write(
    dir.join("api/Widget.java"),
    "package api;\npublic interface Widget {}\n",
  )
  .expect("write");
  std::fs::write(
    dir.join("jdbc/Widget.java"),
    "package jdbc;\npublic interface Widget {}\n",
  )
  .expect("write");
  for i in 0..orphans {
    std::fs::write(
      dir.join(format!("other/Orphan{i}.java")),
      format!("package other;\npublic interface Orphan{i} extends Widget {{}}\n"),
    )
    .expect("write");
  }
  let (code, _, stderr) = run(&["implements", "api.Widget", dir.to_str().expect("utf8")]);
  assert_eq!(code, Some(0));

  // The header always reports the true total, capped or not.
  assert!(
    stderr.contains(&format!("# note: {orphans} supertype reference(s)")),
    "orphans={orphans}: wrong total:\n{stderr}"
  );
  let listed = stderr.lines().filter(|l| l.contains("Orphan")).count();
  assert_eq!(
    listed,
    orphans.min(SHOWN),
    "orphans={orphans}: wrong number of detail lines:\n{stderr}"
  );
  assert_eq!(
    stderr.contains("more (the full list is in --json)"),
    orphans > SHOWN,
    "orphans={orphans}: the overflow line disagrees with the cap:\n{stderr}"
  );

  // JSON is uncapped — the note points at it, so it has to be.
  let (_, stdout, _) = run(&[
    "implements",
    "api.Widget",
    dir.to_str().expect("utf8"),
    "--json",
    "--compact",
  ]);
  let doc: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
  assert_eq!(
    doc["ambiguous"].as_array().expect("ambiguous").len(),
    orphans,
    "orphans={orphans}: json dropped edges:\n{stdout}"
  );

  // MCP has one channel, so the same cap has to hold on the body.
  let body = mcp_text("api.Widget", dir.to_str().expect("utf8"));
  assert_eq!(
    body.lines().filter(|l| l.contains("Orphan")).count(),
    orphans.min(SHOWN),
    "orphans={orphans}: the MCP body is not capped:\n{body}"
  );
  assert_eq!(
    body.contains("set json: true for the full list"),
    orphans > SHOWN,
    "{body}"
  );
  let doc = mcp_json("api.Widget", dir.to_str().expect("utf8"));
  assert_eq!(
    doc["ambiguous"].as_array().expect("ambiguous").len(),
    orphans,
    "{doc}"
  );
}

#[test]
fn dropped_edge_notes_show_every_entry_below_the_cap() {
  assert_dropped_edge_note_cap(9);
}

#[test]
fn dropped_edge_notes_show_every_entry_at_the_cap() {
  assert_dropped_edge_note_cap(10);
}

#[test]
fn dropped_edge_notes_point_to_json_one_entry_over_the_cap() {
  assert_dropped_edge_note_cap(11);
}

#[test]
fn dropped_edge_notes_point_to_json_two_entries_over_the_cap() {
  assert_dropped_edge_note_cap(12);
}

/// A qualifier is checked whenever one is written, however many candidates
/// carry the simple name. Gating it on "two or more" made the single-
/// candidate case the silent one: `implements java.lang.Runnable` was
/// rejected outright, and `mylib.Runnable` claimed the class that spelled
/// out the JDK's — with one candidate there is no second one to make the
/// merge visible.
#[test]
fn one_local_declaration_does_not_capture_a_qualified_reference() {
  let dir = fixture("external_shadowed");

  let (code, stdout, _) = run(&["implements", "java.lang.Runnable", &dir]);
  assert_eq!(code, Some(0), "a qualified out-of-walk target was rejected");
  assert!(
    stdout.contains("class D") && !stdout.contains("class E"),
    "the JDK's Runnable answered for the wrong classes:\n{stdout}"
  );

  let (code, stdout, _) = run(&["implements", "mylib.Runnable", &dir]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class E") && !stdout.contains("class D"),
    "the local Runnable claimed a reference that names another:\n{stdout}"
  );
}

/// A rename shadows a declaration of the same name elsewhere, in the
/// resolver as in the language, and the alias syntax is recognised however
/// it is spaced — `using Alias=A.B.Base;` is valid C#.
#[test]
fn a_rename_outranks_a_same_named_declaration() {
  let dir = format!("{}/csharp", fixture("rename"));

  let (code, stdout, _) = run(&["implements", "Base", &dir]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("Child") && stdout.contains("Compact"),
    "a rename lost to a same-named declaration, or the compact spelling \
         was not recognised:\n{stdout}"
  );

  let (code, stdout, _) = run(&["implements", "Zz.Alias", &dir]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("0 match(es)"),
    "the declaration named Alias captured the renamed references:\n{stdout}"
  );
}

/// A bare out-of-walk target covers every spelling of the name, and those
/// spellings can name different types. Merging them is the defect this
/// resolver exists to stop, so the answer reports what it merged.
#[test]
fn a_bare_external_target_reports_the_spellings_it_merged() {
  let (code, stdout, stderr) = run(&["implements", "Runnable", &fixture("external")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class A") && stdout.contains("class C") && stdout.contains("class F"),
    "{stdout}"
  );
  assert!(
    stderr.contains("written 3 different ways")
      && stderr.contains("java.lang.Runnable")
      && stderr.contains("otherlib.Runnable")
      && stderr.contains("mylib.Runnable"),
    "the merged spellings went unreported:\n{stderr}"
  );
}

#[test]
fn a_mixed_bare_and_qualified_spelling_counts_one_java_platform_type() {
  let temp = tempfile::tempdir().unwrap();
  let extra = temp.path().join("Explicit.java");
  std::fs::write(&extra, "class Explicit implements java.lang.Runnable {}").unwrap();
  let (code, stdout, stderr) = run(&[
    "implements",
    "Runnable",
    &format!("{}/A.java", fixture("external")),
    extra.to_str().unwrap(),
  ]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("2 match(es)")
      && stdout.contains("class A")
      && stdout.contains("class Explicit"),
    "{stdout}"
  );
  assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn an_assignment_does_not_change_the_imported_java_base() {
  let repo = tempfile::tempdir().unwrap();
  let dir = repo.path();
  std::fs::write(
    dir.join("Api.java"),
    "package api; public interface Base {}",
  )
  .unwrap();
  std::fs::write(
    dir.join("Local.java"),
    "package app; public interface Base {}",
  )
  .unwrap();
  std::fs::write(
    dir.join("Child.java"),
    "package app; import api.Base; public class Child implements Base { private int n = 1; }",
  )
  .unwrap();
  assert_qualified_child(dir, "api.Base", "app.Base");
}

fn assert_qualified_child(dir: &Path, selected: &str, competing: &str) {
  let path = dir.to_str().unwrap();
  let (selected_code, selected_output, selected_stderr) = run(&["implements", selected, path]);
  let (competing_code, competing_output, competing_stderr) = run(&["implements", competing, path]);
  assert_eq!(
    (selected_code, selected_output.contains("class Child"), competing_code, competing_output.contains("class Child")),
    (Some(0), true, Some(0), false),
    "{selected}: {selected_output} {selected_stderr}\n{competing}: {competing_output} {competing_stderr}"
  );
}

#[test]
fn typescript_module_alias_selects_its_own_export() {
  let repo = tempfile::tempdir().unwrap();
  let dir = repo.path();
  std::fs::write(dir.join("base.ts"), "export interface Base {}").unwrap();
  std::fs::write(dir.join("api.ts"), "export interface Base {}").unwrap();
  std::fs::write(
    dir.join("child.ts"),
    "import * as api from './base'; export class Child implements api.Base {}",
  )
  .unwrap();
  assert_qualified_child(dir, "base.Base", "api.Base");
}

#[test]
fn python_module_alias_selects_its_own_export() {
  let repo = tempfile::tempdir().unwrap();
  let dir = repo.path();
  std::fs::write(dir.join("base.py"), "class Base: pass").unwrap();
  std::fs::write(dir.join("api.py"), "class Base: pass").unwrap();
  std::fs::write(
    dir.join("child.py"),
    "import base as api\nclass Child(api.Base): pass",
  )
  .unwrap();
  assert_qualified_child(dir, "base.Base", "api.Base");
}

#[test]
fn csharp_namespace_alias_selects_its_own_declaration() {
  let repo = tempfile::tempdir().unwrap();
  let dir = repo.path();
  std::fs::write(dir.join("Bases.cs"), "namespace Example.Other { public interface Base {} } namespace Competing.Other { public interface Base {} }").unwrap();
  std::fs::write(
    dir.join("Child.cs"),
    "using Api = Example.Other; namespace X { public class Child : Api.Base {} }",
  )
  .unwrap();
  assert_qualified_child(dir, "Example.Other.Base", "Competing.Other.Base");
}

/// A qualifier that fits several declarations narrows rather than decides,
/// so the rules below it still have to run. `Outer.Inner` fits both
/// packages; the referring file's own package is what picks one.
#[test]
fn a_partial_qualifier_still_reaches_the_package_rule() {
  let (code, stdout, stderr) = run(&["implements", "p1.Outer.Inner", &fixture("partial")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Sub"),
    "the qualifier ended resolution instead of narrowing it:\n{stdout}\n{stderr}"
  );

  // The other package's identically-named type has no subtypes.
  let (_, stdout, _) = run(&["implements", "p2.Outer.Inner", &fixture("partial")]);
  assert!(stdout.contains("0 match(es)"), "{stdout}");
}

#[test]
fn wrapped_and_visibility_qualified_rust_imports_bind_their_aliases() {
  let dir = format!("{}/rust", fixture("rename"));
  let (code, stdout, _) = run(&["implements", "Base", &dir]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("Child"),
    "`pub use … as …` was skipped:\n{stdout}"
  );
  assert!(
    stdout.contains("Wrap"),
    "a rename wrapped onto its own line was skipped:\n{stdout}"
  );
}

/// An edge never crosses a language, and a fixture that holds one language
/// per directory cannot see whether it does. Walking the whole fixture tree
/// is the scope this suite was blind to: a Java `extends com.acme.Widget`
/// took a TypeScript `Widget` as its supertype, and the round-3 rule that
/// spared an unevaluable qualifier let three cross-language declarations
/// survive into the ambiguity note.
#[test]
fn an_edge_never_crosses_a_language() {
  let (code, stdout, _) = run(&["implements", "Widget", &fixture("mixed")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Child"),
    "the TypeScript subtype went missing:\n{stdout}"
  );
  assert!(
    !stdout.contains("class Sub"),
    "a Java class became a subtype of a TypeScript interface:\n{stdout}"
  );

  // The whole tree at once: every per-language answer has to survive being
  // walked next to the others, and nothing may be reported as ambiguous.
  let (code, stdout, stderr) = run(&["implements", "Base", &fixture("")]);
  assert_eq!(code, Some(0));
  for lang in ["csharp", "python", "typescript", "kotlin", "rust"] {
    assert!(
      stdout.contains(
        &Path::new("alias_qualifier")
          .join(lang)
          .display()
          .to_string()
      ) || stdout.contains(&Path::new("rename").join(lang).display().to_string()),
      "{lang} lost its edge in a multi-language walk:\n{stdout}"
    );
  }
  assert!(
    !stderr.contains("could be"),
    "a cross-language name collision was reported as ambiguity:\n{stderr}"
  );
}

/// A file with no package clause is still a file in a language that has
/// package clauses. Keying the qualifier's escape hatch on the *string*
/// being empty let a default-package Java interface capture a reference
/// that spelled out `java.lang`.
#[test]
fn a_default_package_file_is_not_a_namespaceless_language() {
  let (code, stdout, _) = run(&["implements", "Runnable", &fixture("default_package")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("0 match(es)"),
    "a default-package declaration captured a qualified reference:\n{stdout}"
  );
}

/// The remaining shapes an import can take between a reference and its
/// declaration: an aliased module used as a qualifier where the name
/// collides, a NodeNext specifier naming the emitted extension, and an
/// out-of-walk target reached through a rename.
#[test]
fn an_import_still_decides_in_its_awkward_spellings() {
  let (code, stdout, stderr) = run(&[
    "implements",
    "Root",
    &format!("{}/python_collision", fixture("alias_qualifier")),
  ]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Child"),
    "an expanded module alias did not pick between two declarations:\n{stdout}\n{stderr}"
  );

  let (code, stdout, _) = run(&["implements", "Base", &fixture("nodenext")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Child"),
    "a `./base.js` specifier did not reach `base.ts`:\n{stdout}"
  );

  let (code, stdout, _) = run(&["implements", "com.api.Base", &fixture("external_rename")]);
  assert_eq!(code, Some(0), "an out-of-walk target through a rename");
  assert!(
    stdout.contains("class Child"),
    "the rename hid an out-of-walk implementor:\n{stdout}"
  );
}

/// Spellings that agree collapse however they sort. Comparing only
/// neighbours reported three claims where the outer two were one.
#[test]
fn qualified_java_spellings_with_a_shared_suffix_name_distinct_types() {
  let tmp = tempfile::tempdir().expect("tempdir");
  let dir = tmp.path();
  for (name, base) in [
    ("A", "p.Runnable"),
    ("B", "q.Runnable"),
    ("C", "z.p.Runnable"),
  ] {
    std::fs::write(
      dir.join(format!("{name}.java")),
      format!("package app;\npublic class {name} implements {base} {{}}\n"),
    )
    .expect("write");
  }
  let (code, _, stderr) = run(&["implements", "Runnable", dir.to_str().expect("utf8")]);
  assert_eq!(code, Some(0));
  assert!(
    stderr.contains("written 3 different ways there (p.Runnable, q.Runnable, z.p.Runnable)"),
    "{stderr}"
  );
}

/// A rename is scoped, and the scope is recoverable from the line it was
/// written on: a Rust `use … as …` inside `mod a` is not in scope in `mod
/// b`, and a C# file-scope alias loses to a type the enclosing namespace
/// declares — Kotlin and Rust read that precedence the other way, so it is
/// one language's rule rather than a general one.
#[test]
fn a_rename_reaches_only_its_own_scope() {
  for lang in ["csharp", "rust"] {
    let dir = format!("{}/{lang}", fixture("scope"));
    let (code, stdout, _) = run(&["implements", "Target", &dir]);
    assert_eq!(code, Some(0), "{lang}");
    assert!(
      stdout.contains("AChild"),
      "{lang}: the rename did not reach its own scope:\n{stdout}"
    );
    assert!(
      !stdout.contains("BChild"),
      "{lang}: the rename leaked into a sibling scope:\n{stdout}"
    );
  }

  // The sibling's own declaration is what its subtype means.
  let (_, stdout, _) = run(&[
    "implements",
    "B.Alias",
    &format!("{}/csharp", fixture("scope")),
  ]);
  assert!(stdout.contains("BChild"), "{stdout}");
  let (_, stdout, _) = run(&["implements", "Alias", &format!("{}/rust", fixture("scope"))]);
  assert!(stdout.contains("BChild"), "{stdout}");
}

/// The merged-spellings note has to see a spelling the clause reached
/// through a rename, or two distinct out-of-walk types merge in silence —
/// the clause itself says only `A`.
#[test]
fn merged_spellings_include_the_ones_a_rename_hid() {
  let (code, stdout, stderr) = run(&["implements", "External", &fixture("external_rename")]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class One") && stdout.contains("class Two"),
    "{stdout}"
  );
  assert!(
    stderr.contains("written 2 different ways")
      && stderr.contains("a.External")
      && stderr.contains("b.External"),
    "two aliased external types merged with no note:\n{stderr}"
  );
}

/// Every import lookup is scoped, not the two that remembered to ask.
/// Sibling Rust modules can bind the same alias to different modules, and
/// an out-of-walk rename in one module is not in scope in the next.
#[test]
fn every_import_lookup_is_scoped() {
  let dir = format!("{}/rust_qualifier", fixture("scope"));
  let (_, stdout, _) = run(&["implements", "one.Base", &dir]);
  assert!(
    stdout.contains("AChild") && !stdout.contains("BChild"),
    "a sibling module's alias expanded this qualifier:\n{stdout}"
  );
  let (_, stdout, _) = run(&["implements", "two.Base", &dir]);
  assert!(
    stdout.contains("BChild") && !stdout.contains("AChild"),
    "a sibling module's alias expanded this qualifier:\n{stdout}"
  );

  // The out-of-walk path asks the same question.
  let (_, stdout, _) = run(&[
    "implements",
    "external.Target",
    &format!("{}/rust", fixture("scope")),
  ]);
  assert!(
    stdout.contains("AOutside") && !stdout.contains("BChild"),
    "an out-of-walk rename was taken outside its scope:\n{stdout}"
  );
}

/// A relative alias knows the one file it lands on, and that is stronger
/// than the segment it happens to end with: `from . import base as b`
/// names the sibling `base.py`, not every `base.py` in the tree.
#[test]
fn a_relative_module_alias_names_one_file() {
  let (code, stdout, stderr) = run(&[
    "implements",
    "Relative",
    &format!("{}/python_relative", fixture("scope")),
  ]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Child"),
    "the relative alias was left ambiguous:\n{stdout}\n{stderr}"
  );
  assert!(
    !stderr.contains("could be"),
    "the edge was dropped rather than resolved:\n{stderr}"
  );
}

/// C# searches the whole enclosing namespace chain before its aliases, so
/// a type in an ancestor namespace outranks a file-scope alias too.
#[test]
fn csharp_prefers_an_ancestor_namespace_over_an_alias() {
  let dir = format!("{}/csharp_nested", fixture("scope"));
  let (_, stdout, _) = run(&["implements", "X.Real.Target", &dir]);
  assert!(
    stdout.contains("0 match(es)"),
    "the file-scope alias beat an ancestor namespace's type:\n{stdout}"
  );
  let (_, stdout, _) = run(&["implements", "A.Alias", &dir]);
  assert!(stdout.contains("Child"), "{stdout}");
}

/// A nested type can be written several ways, and each has to reach the
/// declaration it names rather than the nearest same-shaped nesting.
///
/// The forms are the ones OpenRewrite enumerated for the same problem in
/// its Kotlin type attribution (openrewrite/rewrite#8238): fully qualified,
/// relative to an imported outer type, through a rename, and relative to an
/// imported *nested* type. The fixture declares one nesting path twice, in
/// `org.example` and `org.other`, so nothing but the import separates them.
#[test]
fn a_nested_type_resolves_however_the_import_shortened_it() {
  let dir = fixture("nested");
  let subtypes = |target: &str, dir: &str| -> Vec<String> {
    let (code, stdout, stderr) = run(&["implements", target, dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut names: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    names.sort();
    names
  };

  // Java: the outer type imported, and one level in imported.
  let java = format!("{dir}/java");
  assert_eq!(
    subtypes("org.example.TestClass.NestedClass.SubNestedClass", &java),
    ["ChildNested", "ChildOuter"],
    "an imported outer or nested type did not pin the reference"
  );
  // The identically-shaped path in the other package keeps none of them.
  assert_eq!(
    subtypes("org.other.TestClass.NestedClass.SubNestedClass", &java),
    Vec::<String>::new(),
  );

  // Kotlin: the same two forms plus a rename, against their own pair.
  let kt = format!("{dir}/kotlin");
  assert_eq!(
    subtypes("org.example.TestClass.NestedClass.SubNestedClass", &kt),
    ["ChildAliased", "ChildOuter"],
    "a renamed nested import did not pin the reference"
  );
  assert_eq!(
    subtypes("org.other.TestClass.NestedClass.SubNestedClass", &kt),
    Vec::<String>::new(),
  );

  // An imported nested type whose leaf repeats deeper: `B.A.C` is a
  // trailing run of `A.B.A.C`, and the bare receiver `A` must still mean
  // the outer type rather than the one repeating inside it.
  assert_eq!(subtypes("foo.bar.A.B.A.C", &dir), ["Deep"]);
  assert_eq!(subtypes("foo.bar.A", &dir), ["Shallow"]);

  // The same simple name under two outers in one package.
  assert_eq!(subtypes("org.two.Outer1.Item", &dir), ["PickOne"]);
  assert_eq!(subtypes("org.two.Outer2.Item", &dir), ["PickTwo"]);

  // None of this is reached by guessing: nothing is reported as dropped.
  let (_, _, stderr) = run(&["implements", "SubNestedClass", &dir]);
  assert!(
    !stderr.contains("could be"),
    "an import that pinned the reference went unused:\n{stderr}"
  );
}

/// A namespace can be several segments in one declaration — PHP writes
/// `namespace App\Base`, C++17 writes `namespace A::B` — and a reference to
/// it splits on those separators. The declaration's own qualified name did
/// not, so the two sides never agreed: the qualifier rejected every
/// candidate, the edge vanished, and it was not even reported as dropped,
/// since a rule that rejects everything leaves nothing to be ambiguous
/// about. That is essentially every PSR-4 project.
#[test]
fn a_namespace_written_in_one_declaration_still_has_segments() {
  let php = format!("{}/php", fixture("namespace_separators"));
  // The reference spells `\App\Base\Root`, and the two spellings of the
  // target have to agree with each other as well as with it.
  for target in ["App\\Base\\Root", "App.Base.Root"] {
    let (code, stdout, stderr) = run(&["implements", target, &php]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert!(
      stdout.contains("class Child"),
      "{target}: a multi-segment namespace lost its edge:\n{stdout}"
    );
  }
  // And the qualifier still discriminates, which is what says the
  // segments are compared rather than ignored.
  let (code, stdout, _) = run(&["implements", "App\\Other\\Root", &php]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("0 match(es)"),
    "the sibling namespace claimed the reference:\n{stdout}"
  );

  let cpp = format!("{}/cpp", fixture("namespace_separators"));
  let (code, stdout, stderr) = run(&["implements", "A::B::Root", &cpp]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class Child"),
    "a C++17 nested namespace lost its edge:\n{stdout}"
  );
  let (_, stdout, _) = run(&["implements", "A::C::Root", &cpp]);
  assert!(
    stdout.contains("0 match(es)"),
    "the sibling namespace claimed the reference:\n{stdout}"
  );
}

/// A name the file rebinds is bound whether or not the walk holds what it
/// was bound to. An external dependency normally is *not* in the walk, so
/// treating "the rename resolved to nothing" as "there was no rename" sent
/// the alias on to whatever unrelated declaration carried the same simple
/// name — the silent merge this resolver exists to stop, in the case where
/// it is most likely to happen.
///
/// Two shapes rebind: the type itself (`import com.external.Thing as
/// Widget`) and the head of a qualifier (`use external::stuff as api`,
/// making `api::Handle` mean `external::stuff::Handle`). Both are checked
/// in both directions, because suppressing an edge under the wrong name is
/// only half an answer if the right name cannot find it either.
#[test]
fn a_rebinding_the_walk_cannot_follow_still_claims_the_name() {
  let kt = format!("{}/kotlin", fixture("unresolved_rename"));
  for target in ["Widget", "api.Widget"] {
    let (code, stdout, stderr) = run(&["implements", target, &kt]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert!(
      stdout.contains("0 match(es)"),
      "{target}: an alias bound to an out-of-walk type claimed a local declaration:\n{stdout}"
    );
  }
  let (code, stdout, _) = run(&["implements", "com.external.Thing", &kt]);
  assert_eq!(code, Some(0));
  assert!(
    stdout.contains("class Child"),
    "the alias's real target lost its implementor:\n{stdout}"
  );

  let rs = format!("{}/rust", fixture("unresolved_rename"));
  let (code, stdout, stderr) = run(&["implements", "Handle", &rs]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("0 match(es)"),
    "an aliased qualifier claimed a local declaration:\n{stdout}"
  );
  let (code, stdout, _) = run(&["implements", "external.stuff.Handle", &rs]);
  assert_eq!(code, Some(0), "the aliased qualifier's real target");
  assert!(
    stdout.contains("struct Child"),
    "the aliased qualifier's real target lost its implementor:\n{stdout}"
  );
  // The alias names one module, not any module ending in that segment.
  let (code, _, _) = run(&["implements", "other.stuff.Handle", &rs]);
  assert_eq!(
    code,
    Some(2),
    "an unrelated qualifier was answered for by the alias"
  );
}

/// A target the walk declares more than once answers for all of them, and one
/// of those declarations can inherit from another. Seeding the walk's visited
/// set with the roots deleted exactly that answer: `implements Base` over
/// `a.Base` and `b.Base extends a.Base` reported `Leaf` and not `b.Base`,
/// while the note beside it claimed to cover both declarations. The bare
/// answer is the union of the qualified ones, which is what the note
/// promises.
#[test]
fn a_root_that_inherits_from_a_sibling_root_is_still_an_answer() {
  let dir = fixture("root_chain");
  let names = |target: &str, extra: &[&str]| -> Vec<String> {
    let mut args = vec!["implements", target, &dir];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = run(&args);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut out: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    out.sort();
    out
  };
  assert_eq!(
    names("Base", &[]),
    ["Base", "Leaf"],
    "the root that inherits from the other root went missing"
  );
  // The union of what each qualified target answers, which is what the
  // bare one covers: `a.Base` reaches both, `b.Base` reaches `Leaf`.
  assert_eq!(names("a.Base", &[]), ["Base", "Leaf"]);
  assert_eq!(names("b.Base", &[]), ["Leaf"]);
  // A direct-only answer keeps both for the same reason: each is a direct
  // subtype of one of the two roots.
  assert_eq!(names("Base", &["--direct"]), ["Base", "Leaf"]);
}

/// A dropped edge is reported when pinning it would have grown *this* answer.
/// Under `--direct` a reference pinned to a direct subtype would have made
/// the referring type transitive, which a direct-only answer does not report
/// at all — so the note asked the reader to disambiguate something that could
/// not change what they saw.
#[test]
fn the_dropped_edge_note_respects_a_direct_only_answer() {
  let dir = fixture("direct_ambiguity");
  let (code, stdout, stderr) = run(&["implements", "R", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stderr.contains("could be"),
    "the reference that would have joined a transitive answer went unreported:\n{stderr}"
  );
  assert!(stdout.contains("2 match(es)"), "{stdout}");

  let (code, stdout, stderr) = run(&["implements", "R", &dir, "--direct"]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    !stderr.contains("could be"),
    "a direct-only answer reported an edge that could not have joined it:\n{stderr}"
  );
  assert!(
    stdout.contains("2 match(es)"),
    "the direct subtypes themselves went missing:\n{stdout}"
  );
}

/// Where two visible imports bind one name, the inner one is in force.
///
/// Visibility alone cannot answer that: a `using Base = B.Root` inside
/// `namespace N` and a file-scope `using Base = A.Root` are both visible to a
/// class in `N`, and taking both made the reference ambiguous where the
/// language has an answer. It was worse than ambiguity in C#, because a
/// `using` written inside a namespace *body* was not extracted at all — the
/// walker stopped at the namespace node, whose own children are the name and
/// a `declaration_list` — so the outer binding won unopposed and the class
/// was reported under a type it does not implement.
#[test]
fn the_inner_binding_of_a_name_shadows_the_outer_one() {
  let cs = format!("{}/csharp_shadow", fixture("scope"));
  let subtypes = |target: &str, dir: &str| -> Vec<String> {
    let (code, stdout, stderr) = run(&["implements", target, dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut out: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    out.sort();
    out
  };
  // `Child` takes the nested binding, and nothing else takes the outer one.
  assert_eq!(subtypes("B.Root", &cs), ["Child"]);
  // `InnerOnly` goes through an alias that is its namespace body's only
  // binding. `NamedChild` goes through one named after the type it aliases
  // — `using Root = A.Root`, the shape C# aliases exist for — under an
  // outer binding of the same name: the resolver reads that as an ordinary
  // import rather than a rename, and it is still the binding in force.
  assert_eq!(subtypes("A.Root", &cs), ["InnerOnly", "NamedChild"]);

  // Rust reads it the same way through a `mod` block, and the same holds
  // when the inner binding is the ordinary import and the outer one the
  // rename: `Plain` takes `api::Root`, not `other::Widget`.
  let rs = format!("{}/rust_shadow", fixture("scope"));
  assert_eq!(subtypes("other.Root", &rs), ["Child"]);
  assert_eq!(subtypes("api.Root", &rs), ["Plain"]);
  assert_eq!(subtypes("other.Widget", &rs), Vec::<String>::new());

  // And it is decided, not dropped: nothing is reported as ambiguous.
  for dir in [&cs, &rs] {
    let (_, _, stderr) = run(&["implements", "Root", dir]);
    assert!(
      !stderr.contains("could be"),
      "a shadowed binding was reported as ambiguous:\n{stderr}"
    );
  }
}

/// A type is not its own subtype, whatever the graph says.
///
/// Not a self-edge — a reference never resolves to the type it is written on
/// — but a cycle: `class A extends B` beside `class B extends A` walks out of
/// `A` and back into it, and the answer named `A` as an implementor of
/// itself. Everything else below the cycle is still an answer, so the guard
/// has to be the root of the branch rather than the cycle.
#[test]
fn a_cycle_does_not_make_a_type_its_own_subtype() {
  let dir = fixture("cycle");
  for (target, want) in [("A", vec!["B", "Leaf"]), ("B", vec!["A", "Leaf"])] {
    let (code, stdout, stderr) = run(&["implements", target, &dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut names: Vec<&str> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2))
      .collect();
    names.sort_unstable();
    assert_eq!(names, want, "{target}:\n{stdout}");
  }
}

/// A subtype two roots both name is two branches of the walk, not one.
///
/// The cycle guard is per branch — a branch may not arrive back at the root
/// it started from — so sharing one visited set across branches stopped the
/// second at the node the first had already taken, leaving everything past
/// it reachable only through the origin that branch is barred from. Here `C`
/// is direct under both `Base`es and `a.Base` sits past it, so a bare target
/// dropped `a.Base` while `implements b.Base` reported it.
#[test]
fn a_shared_direct_subtype_does_not_close_the_other_root_s_branch() {
  let dir = fixture("multi_root");
  let names = |target: &str| -> Vec<String> {
    let (code, stdout, stderr) = run(&["implements", target, &dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut out: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    out.sort();
    out.dedup();
    out
  };
  // The bare target covers both declarations, so its answer is the union
  // of theirs — computed from the fixture: a.Base reaches C and D, b.Base
  // reaches C, a.Base (through C) and D (through a.Base).
  assert_eq!(names("ma.Base"), ["C", "D"]);
  assert_eq!(names("mb.Base"), ["Base", "C", "D"]);
  assert_eq!(names("Base"), ["Base", "C", "D"]);
}

/// A leading `global::` names where to start looking, not a namespace.
///
/// C# writes it to escape namespace lookup, and generated code writes it on
/// nearly every reference. Read as a namespace segment it agreed with no
/// declaration, so the qualifier rule rejected the very type it names and
/// the edge went out as external — silently, since a rule that rejects every
/// candidate leaves nothing to report. Rust's `crate`, `super` and `self`
/// were already treated this way; `global` is the same kind of word.
#[test]
fn a_leading_anchor_is_not_a_namespace_segment() {
  let dir = fixture("anchors");
  let names = |target: &str| -> Vec<String> {
    let (code, stdout, stderr) = run(&["implements", target, &dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut out: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    out.sort();
    out
  };
  for target in ["Root", "Anchored.Root", "global::Anchored.Root"] {
    assert_eq!(
      names(target),
      ["GlobalChild", "PlainChild"],
      "{target}: the anchored reference lost its edge"
    );
  }
  // The anchor does not make the rest of the qualifier optional.
  let (code, _, _) = run(&["implements", "global::Other.Root", &dir]);
  assert_eq!(code, Some(2), "an anchor let a wrong namespace through");

  // And which word is an anchor is a fact about the language: `global` is
  // an ordinary directory name everywhere else, so a TypeScript import
  // through one still pins its declaration rather than losing the segment.
  let ts = format!("{dir}/ts");
  for (target, want) in [
    ("global.base.Anchor", "FromGlobal"),
    ("other.base.Anchor", "FromOther"),
  ] {
    let (code, stdout, stderr) = run(&["implements", target, &ts]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert!(
      stdout.contains(want) && stdout.contains("1 match(es)"),
      "{target}: a directory named like an anchor lost its import:\n{stdout}"
    );
  }
}

/// Two bindings of one name at the *same* scope are ordered by nothing the
/// source states, so the answer is the reference, not a coin toss.
///
/// Shadowing ranks bindings by how wide a scope each serves, and two written
/// at one scope tie. Reading the earlier one as decisive is backwards in the
/// language where it happens: Python's `from a.mod import Base` followed by
/// `from b.mod import Base` rebinds the name, so the class below inherits
/// from `b.mod.Base` — and the rule answered `a.mod.Base`. It was
/// order-dependent rather than target-dependent, which is the tell.
#[test]
fn two_bindings_at_one_scope_decide_nothing() {
  let dir = format!("{}/python_rebind", fixture("scope"));
  // Two ordinary imports, and — the shape that reached past the tie rule —
  // an ordinary import beside a rename. Deferring the second to the rules
  // below answered the ordinary import's target silently, because those
  // rules look for declarations named `Rebound` and the rename's target is
  // called something else.
  for target in ["a.mod.Rebound", "b.mod.Rebound", "b.aliased.Aliased"] {
    let (code, stdout, stderr) = run(&["implements", target, &dir]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert!(
      stdout.contains("0 match(es)"),
      "{target}: a tie was read as evidence:\n{stdout}"
    );
    assert!(
      stderr.contains("could be"),
      "{target}: the dropped edge went unreported:\n{stderr}"
    );
  }
  // Both subtypes are reported as dropped, not just the plain-tie one.
  let (_, _, stderr) = run(&["implements", "a.mod.Rebound", &dir]);
  assert!(
    stderr.contains("Child ->") && stderr.contains("Mixed ->"),
    "a competing binding went unreported:\n{stderr}"
  );
}

/// Where a namespace is the scope, a type that only shares the referring
/// file is not in scope: `namespace B { class Child : Shared }` means the
/// `B.Shared` declared in another file, not the `A.Shared` beside it.
fn assert_the_namespace_outranks_the_file(lang: &str) {
  let dir = format!("{}/same_file/{lang}", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "B.Shared", &dir]);
  assert_eq!(code, Some(0), "{lang}: {stderr}");
  assert!(
    stdout.contains("1 match(es)") && stdout.contains("class Child"),
    "implements B.Shared over {dir} lost the edge to its own namespace:\n{stdout}"
  );
  let (code, stdout, stderr) = run(&["implements", "A.Shared", &dir]);
  assert_eq!(code, Some(0), "{lang}: {stderr}");
  assert!(
    stdout.contains("0 match(es)"),
    "implements A.Shared over {dir} took the type that only shares the file:\n{stdout}"
  );
}

#[test]
fn csharp_resolves_a_name_in_its_namespace_rather_than_its_file() {
  assert_the_namespace_outranks_the_file("csharp");
}

#[test]
fn cpp_resolves_a_name_in_its_namespace_rather_than_its_file() {
  assert_the_namespace_outranks_the_file("cpp");
}

#[test]
fn php_resolves_a_name_in_its_namespace_rather_than_its_file() {
  assert_the_namespace_outranks_the_file("php");
}

/// C# and C++ look a name up in each enclosing namespace, innermost first,
/// so in `namespace A.B` a bare `Enclosed` is `A.Enclosed` and not the
/// `C.Enclosed` beside it.
fn assert_an_enclosing_namespace_is_searched(lang: &str) {
  let dir = format!("{}/enclosing/{lang}", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.Enclosed", &dir]);
  assert_eq!(code, Some(0), "{lang}: {stderr}");
  assert!(
    stdout.contains("class Child") && !stderr.contains("could be"),
    "implements A.Enclosed over {dir} did not reach the enclosing namespace:\n{stdout}\n{stderr}"
  );
  let (_, stdout, _) = run(&["implements", "C.Enclosed", &dir]);
  assert!(
        stdout.contains("0 match(es)"),
        "implements C.Enclosed over {dir} took a namespace that does not enclose the reference:\n{stdout}"
    );
}

#[test]
fn csharp_searches_the_enclosing_namespaces() {
  assert_an_enclosing_namespace_is_searched("csharp");
}

#[test]
fn cpp_searches_the_enclosing_namespaces() {
  assert_an_enclosing_namespace_is_searched("cpp");
}

/// `from .. import Parent as Renamed` names the parent package, the way
/// `from ..mod import Parent` names a module in it.
#[test]
fn a_rename_imported_from_the_parent_package_resolves() {
  let dir = format!("{}/python_parent", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "pkg.Parent", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class Child"),
    "implements pkg.Parent over {dir} lost the renamed parent import:\n{stdout}\n{stderr}"
  );
  let (_, stdout, _) = run(&["implements", "other.Parent", &dir]);
  assert!(
    stdout.contains("0 match(es)"),
    "implements other.Parent over {dir} took the wrong package:\n{stdout}"
  );
}

/// Two imports of one name, one of them from outside the walk, leave the
/// reference undecided and say so, whether or not the file renames anything
/// else.
#[test]
fn a_tie_with_an_import_outside_the_walk_is_reported() {
  let dir = format!("{}/python_rebind_external", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "a.mod.Rebound", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("0 match(es)"),
    "implements a.mod.Rebound over {dir} read the tie as evidence:\n{stdout}"
  );
  let reported: Vec<&str> = ["Plain", "Renaming"]
    .into_iter()
    .filter(|subtype| {
      stderr.lines().any(|l| {
        l.contains(&format!("{subtype} ->"))
          && l.contains("a/mod.py")
          && l.contains("or a type outside the given path(s)")
      })
    })
    .collect();
  assert_eq!(reported, ["Plain", "Renaming"], "notes:\n{stderr}");
}

/// The JSON entry for such a reference says that its other meaning is
/// outside the given paths.
#[test]
fn json_marks_a_meaning_outside_the_walk() {
  let dir = format!("{}/python_rebind_external", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "a.mod.Rebound", &dir, "--json"]);
  assert_eq!(code, Some(0), "{stderr}");
  let doc: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
  let marked: Vec<(&str, &serde_json::Value)> = doc["ambiguous"]
    .as_array()
    .expect("ambiguous array")
    .iter()
    .map(|a| (a["name"].as_str().unwrap_or("?"), &a["outside_walk"]))
    .collect();
  assert_eq!(
    marked,
    [
      ("Plain", &serde_json::json!(true)),
      ("Renaming", &serde_json::json!(true))
    ]
  );
}

/// The walk may include only one of two same-scope imports. An unrelated
/// alias in the file does not decide which imported name a base refers to.
#[test]
fn an_unrelated_rename_does_not_change_how_a_tie_resolves() {
  let dir = format!("{}/python_rebind_single", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "a.mod.Rebound", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains("0 match(es)"), "{stdout}");
  for name in ["Plain", "Renaming"] {
    assert!(
      stderr
        .lines()
        .any(|line| line.contains(name) && line.contains("outside")),
      "{stderr}"
    );
  }
}

/// C# looks a name up one namespace at a time, outward from the reference:
/// the types a namespace declares, then the `using` directives in its body.
/// The global namespace's types come before the file-scope directives.
fn assert_the_csharp_alias_level(dir: &str, meant: &str, other: &str) {
  let dir = format!("{}/csharp_alias_levels/{dir}", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", meant, &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class Child"),
    "implements {meant} over {dir} lost the edge:\n{stdout}\n{stderr}"
  );
  let (_, stdout, _) = run(&["implements", other, &dir]);
  assert!(
    stdout.contains("0 match(es)"),
    "implements {other} over {dir} took the binding not in force:\n{stdout}"
  );
}

#[test]
fn a_csharp_alias_in_the_namespace_body_outranks_an_enclosing_namespace() {
  assert_the_csharp_alias_level("in_body", "X.Picked", "A.Picked");
}

#[test]
fn an_enclosing_csharp_namespace_outranks_a_file_scope_alias() {
  assert_the_csharp_alias_level("file_scope", "A.Picked", "X.Picked");
}

/// C++ ends its outward lookup at the global namespace, so in `namespace N`
/// a bare `Global` is `::Global` and not the `M::Global` in another file.
#[test]
fn cpp_reaches_the_global_namespace() {
  let dir = format!("{}/global/cpp", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "Global", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class Child") && !stderr.contains("could be"),
    "implements Global over {dir} did not reach the global namespace:\n{stdout}\n{stderr}"
  );
  let (_, stdout, _) = run(&["implements", "M.Global", &dir]);
  assert!(
        stdout.contains("0 match(es)"),
        "implements M.Global over {dir} took a namespace that does not enclose the reference:\n{stdout}"
    );
}

/// The parts of a C# `partial class` are one type, so a reference to it is
/// not ambiguous and a target naming it is not declared twice.
#[test]
fn a_partial_class_is_one_type() {
  let dir = format!("{}/csharp_partial", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.Part", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("1 match(es)") && stdout.contains("class Child"),
    "implements A.Part over {dir}:\n{stdout}\n{stderr}"
  );
  assert!(
    !stderr.contains("could be") && !stderr.contains("declared in"),
    "the parts of one class were reported as two:\n{stderr}"
  );
}

/// A subtype of one part is a subtype of every part, including the part that
/// wrote the base clause; here that part sorts after the one a reference
/// resolves to.
#[test]
fn a_base_clause_on_any_part_reaches_the_subtypes_of_the_class() {
  let dir = format!("{}/csharp_partial_base", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.IFoo", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class Split") && stdout.contains("class Child [via Split]"),
    "implements A.IFoo over {dir}:\n{stdout}\n{stderr}"
  );
}

/// The parts of a `partial` class in the global namespace are one type too.
#[test]
fn a_partial_class_in_the_global_namespace_is_one_type() {
  let dir = format!("{}/csharp_partial_global", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "IWhole", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("class WholeChild [via Whole]"),
    "implements IWhole over {dir}:\n{stdout}\n{stderr}"
  );
}

/// `Crate<T>` and `Crate` are two C# types, `partial` or not, so a subtype of
/// one is not a subtype of what the other implements.
#[test]
fn partial_classes_of_different_generic_arity_are_two_types() {
  let dir = format!("{}/csharp_partial_arity", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.ICrate", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("1 match(es)") && !stdout.contains("class Plain"),
    "implements A.ICrate over {dir}:\n{stdout}\n{stderr}"
  );
}

/// A Scala class and its companion `object` share a qualified name and are
/// two types, so a subtype of the class is not a subtype of what the object
/// extends.
#[test]
fn a_scala_companion_does_not_lend_its_supertypes_to_the_class() {
  let dir = format!("{}/scala_companion", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "Maker", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("1 match(es)") && !stdout.contains("CompanionSub"),
    "implements Maker over {dir}:\n{stdout}\n{stderr}"
  );
}

/// One Java class name declared in two modules is two classes, so a subtype
/// of one is not a subtype of what the other implements.
#[test]
fn one_java_name_in_two_modules_is_two_classes() {
  let dir = format!("{}/java_two_modules", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "p.Marked", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stdout.contains("1 match(es)") && !stdout.contains("TwinSub"),
    "implements p.Marked over {dir}:\n{stdout}\n{stderr}"
  );
}

/// A Rust `mod m` is a different module in every file that writes it, so
/// two `m::Twice` declarations in two files stay two types.
#[test]
fn rust_modules_of_one_name_in_two_files_are_two_types() {
  let dir = format!("{}/rust_same_mod", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "Twice", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    stderr.contains("'Twice' is declared in 2 places"),
    "implements Twice over {dir} counted the two traits as one target:\n{stderr}"
  );
  assert!(
    stderr.contains("Z -> 'Twice' could be"),
    "implements Twice over {dir} resolved a reference the two traits share:\n{stdout}\n{stderr}"
  );
}

#[test]
fn a_generic_base_does_not_change_a_partial_class_arity() {
  let dir = format!("{}/csharp_partial_parameters", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.Handler", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains("class Child"), "{stdout}\n{stderr}");
  assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn partial_types_with_the_same_parameters_allow_whitespace_after_the_name() {
  let dir = format!("{}/csharp_partial_parameters", fixture("scope"));
  let (code, stdout, stderr) = run(&["implements", "A.Pair", &dir]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains("class PairChild"), "{stdout}\n{stderr}");
  assert!(stderr.is_empty(), "{stderr}");
}
