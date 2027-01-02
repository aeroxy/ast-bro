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
fn kotlin_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("kotlin");
}

#[test]
fn python_unrelated_subtree_stays_out_of_the_closure() {
  assert_unrelated_subtree_stays_out_of_the_closure("python");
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

    // The other side of the same claim: nothing definitely extends the class in
    // `jdbc`, and `BoxCodec` writing the bare name does not make it one.
    let (code, stdout, _) = run(&["implements", "org.example.jdbc.TextCodec", &fixture(lang)]);
    assert_eq!(
      code,
      Some(0),
      "{lang}: an existing type with no subtypes exits 0"
    );
    assert!(
      !stdout.contains("BoxCodec"),
      "{lang}: the same-package name captured an imported reference:\n{stdout}"
    );
    if lang == "kotlin" {
      assert!(stdout.contains("0 match(es)"), "{lang}:\n{stdout}");
    } else {
      // Java fixture includes Orphan (unimported bare TextCodec) marked (Ambiguous).
      assert!(
        stdout.contains("Orphan") && stdout.contains("(Ambiguous)"),
        "{lang}: expected Orphan marked (Ambiguous):\n{stdout}"
      );
    }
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

/// A reference the resolver could not pin is listed as `(Ambiguous)` rather
/// than dropped or guessed as definite, and explained in the notes. `Orphan`
/// lives in a third package that neither declares `TextCodec` nor imports one.
#[test]
fn an_unpinnable_reference_is_reported_not_guessed() {
  let (code, stdout, stderr) = run(&["implements", "BinaryCodec", &fixture("java")]);
  assert_eq!(code, Some(0), "a qualified answer is still an answer");
  assert!(
    stdout
      .lines()
      .any(|l| l.contains("Orphan") && l.contains("(Ambiguous)")),
    "an unpinnable edge should be listed as (Ambiguous):\n{stdout}"
  );
  assert!(
    stderr.contains("Orphan") && stderr.contains("marked (Ambiguous)"),
    "the ambiguous edge went unreported:\n{stderr}"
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
    body.contains("Orphan") && body.contains("marked (Ambiguous)"),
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
  for lang in ["kotlin", "rust"] {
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

  // MCP has one channel, so the same cap has to hold on the note lines in the body.
  let body = mcp_text("api.Widget", dir.to_str().expect("utf8"));
  assert_eq!(
    body
      .lines()
      .filter(|l| l.starts_with("#   ") && l.contains("Orphan"))
      .count(),
    orphans.min(SHOWN),
    "orphans={orphans}: the MCP body note is not capped:\n{body}"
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
  for lang in ["python", "kotlin", "rust"] {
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
  assert!(
    stdout.contains("3 match(es)")
      && stdout
        .lines()
        .any(|l| l.contains("class C") && l.contains("(Ambiguous)")),
    "{stdout}"
  );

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
      stdout.lines().skip(1).all(|l| l.contains("(Ambiguous)")),
      "{target}: a tie was read as definite evidence:\n{stdout}"
    );
    assert!(
      stderr.contains("could be"),
      "{target}: the ambiguous edge went unreported:\n{stderr}"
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
fn php_resolves_a_name_in_its_namespace_rather_than_its_file() {
  assert_the_namespace_outranks_the_file("php");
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
    stdout.lines().skip(1).all(|l| l.contains("(Ambiguous)"))
      && stdout.contains("Plain")
      && stdout.contains("Renaming"),
    "implements a.mod.Rebound over {dir} should list both as (Ambiguous):\n{stdout}"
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
  assert!(
    stdout.lines().skip(1).all(|l| l.contains("(Ambiguous)")),
    "{stdout}"
  );
  for name in ["Plain", "Renaming"] {
    assert!(
      stderr
        .lines()
        .any(|line| line.contains(name) && line.contains("outside")),
      "{stderr}"
    );
  }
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

/// Languages whose deep resolvers land in follow-up PRs keep legacy bare-name
/// matching in Core so existing edges (TS barrels, C++ aliases / ::Base,
/// C# generic arity, Rust #[path]) do not regress before those PRs land.
#[test]
fn deferred_languages_preserve_bare_name_matches() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join("base.ts"), "export class TsBase {}\n").unwrap();
  std::fs::write(
    dir.path().join("barrel.ts"),
    "export { TsBase } from \"./base\";\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("child.ts"),
    "import { TsBase } from \"./barrel\";\nclass TsChild extends TsBase {}\n",
  )
  .unwrap();

  std::fs::write(dir.path().join("a.h"), "class CppBase {};\n").unwrap();
  std::fs::write(
    dir.path().join("b.cpp"),
    "#include \"a.h\"\nnamespace k { class CppBase {}; class CppChild : public ::CppBase {}; }\n",
  )
  .unwrap();

  std::fs::write(
    dir.path().join("cs.cs"),
    "interface IHandler {} interface IHandler<T> {} class CsChild : IHandler<int> {}\n\
     class Control : System.Forms.Control {}\n",
  )
  .unwrap();

  std::fs::write(
    dir.path().join("display.ts"),
    "export interface Display {}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("display.rs"),
    "struct F;\nimpl std::fmt::Display for F {}\n",
  )
  .unwrap();

  std::fs::write(dir.path().join("x.rs"), "pub trait RsBase {}\n").unwrap();
  std::fs::write(dir.path().join("lib.rs"), "#[path = \"x.rs\"] mod a;\nuse crate::a::RsBase;\nstruct RsChild;\nimpl RsBase for RsChild {}\n").unwrap();

  let root = dir.path().to_str().unwrap();
  for (target, child) in [
    ("TsBase", "TsChild"),
    ("::CppBase", "CppChild"),
    ("IHandler", "CsChild"),
    ("Control", "Control"),
    ("std.fmt.Display", "F"),
    ("RsBase", "RsChild"),
  ] {
    let (code, stdout, stderr) = run(&["implements", target, root]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    assert!(
      stdout.contains(child),
      "{target}: expected {child}:\n{stdout}\n{stderr}"
    );
  }
}

#[test]
fn python_init_reexports_and_pyi_stubs_resolve() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(dir.path().join("pkg/sub")).unwrap();
  std::fs::write(dir.path().join("pkg/a.py"), "class Base:\n    pass\n").unwrap();
  std::fs::write(dir.path().join("pkg/a.pyi"), "class Base:\n    ...\n").unwrap();
  std::fs::write(dir.path().join("pkg/__init__.py"), "from .a import Base\n").unwrap();
  std::fs::write(
    dir.path().join("pkg/sub/__init__.py"),
    "from .. import Base\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/sub/child_rel.py"),
    "from . import Base\nclass RelChild(Base):\n    pass\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/sub/child_parent.py"),
    "from .. import Base\nclass ParentChild(Base):\n    pass\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("app.py"),
    "from pkg import Base\nclass AppChild(Base):\n    pass\n",
  )
  .unwrap();

  let root = dir.path().to_str().unwrap();
  let (code, stdout, stderr) = run(&["implements", "Base", root]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(
    !stderr.contains("could be") && !stderr.contains("declared in 2 places"),
    "stub or re-export caused ambiguity:\n{stderr}"
  );
  for child in ["AppChild", "ParentChild", "RelChild"] {
    assert!(stdout.contains(child), "missing {child}:\n{stdout}");
  }
}

#[test]
fn python_conditional_reexports_and_dot_root_resolve_and_dynamic_reexports_note_ambiguity() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir_all(dir.path().join("pkg/cond")).unwrap();
  std::fs::create_dir_all(dir.path().join("pkg/dyn")).unwrap();
  std::fs::write(dir.path().join("pkg/a.py"), "class Base:\n    pass\n").unwrap();
  std::fs::write(
    dir.path().join("pkg/cond/__init__.py"),
    "if TYPE_CHECKING:\n    from ..a import Base\nelse:\n    try:\n        from ..a import Base\n    except ImportError:\n        Base = None\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/dyn/__init__.py"),
    "def __getattr__(name):\n    pass\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/sub.py"),
    "from pkg.a import Base\nclass AbsChild(Base):\n    pass\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/cond_child.py"),
    "from pkg.cond import Base\nclass CondChild(Base):\n    pass\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("pkg/dyn_child.py"),
    "from pkg.dyn import Base\nclass DynChild(Base):\n    pass\n",
  )
  .unwrap();

  // Running from inside `pkg` with `.` still resolves absolute `pkg.*` imports
  // and conditional `if TYPE_CHECKING:` / `try:` re-exports, and reports the
  // dynamic `__getattr__` re-export in `ambiguous` instead of dropping it silently.
  let out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(["implements", "Base", "."])
    .current_dir(dir.path().join("pkg"))
    .output()
    .expect("run ast-bro inside pkg");
  let stdout = String::from_utf8_lossy(&out.stdout);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert_eq!(out.status.code(), Some(0), "{stderr}");
  assert!(
    stdout.contains("AbsChild"),
    "missing AbsChild:\n{stdout}\n{stderr}"
  );
  assert!(
    stdout.contains("CondChild"),
    "missing CondChild:\n{stdout}\n{stderr}"
  );
  assert!(
    stderr.contains("DynChild -> 'Base' could be"),
    "dynamic re-export was dropped without an ambiguity note:\n{stdout}\n{stderr}"
  );

  // `if TYPE_CHECKING:` imports stay out of `cycles` so type-only guards do not
  // report false runtime import cycles.
  let cyc = tempfile::tempdir().unwrap();
  std::fs::write(
    cyc.path().join("a.py"),
    "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from b import B\nclass A: pass\n",
  )
  .unwrap();
  std::fs::write(
    cyc.path().join("b.py"),
    "from a import A\nclass B(A): pass\n",
  )
  .unwrap();
  let (code, stdout, stderr) = run(&["cycles", cyc.path().to_str().unwrap()]);
  assert_eq!(
    code,
    Some(0),
    "TYPE_CHECKING import reported as a cycle:\n{stdout}\n{stderr}"
  );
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

#[test]
fn a_rename_reaches_only_its_own_scope() {
  let dir = format!("{}/rust", fixture("scope"));
  let (code, stdout, _) = run(&["implements", "Target", &dir]);
  assert_eq!(code, Some(0), "rust");
  assert!(
    stdout.contains("AChild"),
    "rust: the rename did not reach its own scope:\n{stdout}"
  );
  assert!(
    !stdout.contains("BChild"),
    "rust: the rename leaked into a sibling scope:\n{stdout}"
  );
  let (_, stdout, _) = run(&["implements", "Alias", &dir]);
  assert!(stdout.contains("BChild"), "{stdout}");
}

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
  assert!(
    stdout.contains("struct Z") && stdout.contains("(Ambiguous)"),
    "implements Twice over {dir} omitted ambiguous match Z:\n{stdout}\n{stderr}"
  );
}

#[test]
fn the_inner_binding_of_a_name_shadows_the_outer_one() {
  let rs = format!("{}/rust_shadow", fixture("scope"));
  let subtypes = |target: &str| -> Vec<String> {
    let (code, stdout, stderr) = run(&["implements", target, &rs]);
    assert_eq!(code, Some(0), "{target}: {stderr}");
    let mut out: Vec<String> = stdout
      .lines()
      .skip(1)
      .filter_map(|l| l.split_whitespace().nth(2).map(str::to_string))
      .collect();
    out.sort();
    out
  };
  assert_eq!(subtypes("other.Root"), ["Child"]);
  assert_eq!(subtypes("api.Root"), ["Plain"]);
  assert_eq!(subtypes("other.Widget"), Vec::<String>::new());
  let (_, _, stderr) = run(&["implements", "Root", &rs]);
  assert!(
    !stderr.contains("could be"),
    "a shadowed binding was reported as ambiguous:\n{stderr}"
  );
}
