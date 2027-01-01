//! `show` takes a target *list*: one file, several files, a directory, or a
//! quoted glob.
//!
//! The regression that motivated this: an unquoted `show src/*.java greet` is
//! expanded by the shell before the process starts, so the extra files landed
//! in the symbol slot. The symbol resolved against the first file only, its
//! definitions elsewhere were dropped, and the exit code stayed 0 — a silent
//! false negative. `first_file_only_is_not_an_answer` is that case.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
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

/// Same, with `cwd` set. A relative target is the only way to spell a leading
/// `./`, and cwd is process-global — so the tests that need one drive it
/// through the subprocess rather than through `set_current_dir`, which would
/// race the rest of the suite.
fn run_in(cwd: &std::path::Path, args: &[&str]) -> (Option<i32>, String, String) {
  let out = Command::new(bin())
    .args(args)
    .current_dir(cwd)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro");
  (
    out.status.code(),
    String::from_utf8(out.stdout).expect("utf8"),
    String::from_utf8(out.stderr).expect("utf8"),
  )
}

/// Two Java files that each declare `greet`, plus a third file that doesn't.
fn fixture() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("Greeter.java"),
    "public class Greeter {\n    public String greet() { return \"hi\"; }\n}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("Second.java"),
    "public class Second {\n    public void greet() {}\n}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("Unrelated.java"),
    "public class Unrelated {\n    public void other() {}\n}\n",
  )
  .unwrap();
  dir
}

#[test]
fn first_file_only_is_not_an_answer() {
  // The shell hands `show a.java b.java greet` to us; both definitions must
  // come back, and neither file may be reported as a missing symbol.
  let dir = fixture();
  let a = dir.path().join("Greeter.java");
  let b = dir.path().join("Second.java");
  let (code, stdout, stderr) = run(&["show", a.to_str().unwrap(), b.to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("Greeter.greet") && stdout.contains("Second.greet"),
    "both definitions must be shown:\n{stdout}"
  );
  assert!(
    !stderr.contains("no symbol matching 'Second.java")
      && !stderr.contains("no symbol matching '/"),
    "a file argument must never be reported as a missing symbol:\n{stderr}"
  );
  assert!(
    stderr.contains("quote it"),
    "an expanded glob should be named as such:\n{stderr}"
  );
}

#[test]
fn quoted_glob_is_a_valid_target() {
  let dir = fixture();
  let pattern = dir.path().join("*.java");
  let (code, stdout, stderr) = run(&["show", pattern.to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("Greeter.greet") && stdout.contains("Second.greet"),
    "stdout:\n{stdout}"
  );
}

#[test]
fn directory_target_locates_the_symbol_and_reports_coverage() {
  let dir = fixture();
  let (code, stdout, stderr) = run(&["show", dir.path().to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("2 match(es) for 'greet' in 2 of 3 file(s) searched"),
    "coverage header missing or wrong:\n{stdout}"
  );
  assert!(
    stdout.contains("Greeter.greet") && stdout.contains("Second.greet"),
    "stdout:\n{stdout}"
  );
}

#[test]
fn limit_caps_the_display_but_not_the_reported_total() {
  let dir = fixture();
  let (code, stdout, stderr) = run(&[
    "show",
    dir.path().to_str().unwrap(),
    "greet",
    "--limit",
    "1",
  ]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  // The true total and the true matched-file count survive the cap; only
  // the rendered body count shrinks (issue #32).
  assert!(
    stdout.contains("2 match(es) for 'greet' in 2 of 3 file(s) searched"),
    "a capped answer must not understate its coverage:\n{stdout}"
  );
  assert!(
    stdout.contains("showing 1") && stdout.contains("raise --limit"),
    "truncation must be reported on stdout:\n{stdout}"
  );
  assert!(
    !stdout.contains("Second.greet"),
    "the cap should have trimmed the second body:\n{stdout}"
  );
}

#[test]
fn single_file_output_keeps_its_old_shape() {
  // No coverage header for a single explicit file: the caller named the
  // file, so there is no scope question to answer.
  let dir = fixture();
  let a = dir.path().join("Greeter.java");
  let (code, stdout, stderr) = run(&["show", a.to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(stdout.starts_with("# "), "stdout:\n{stdout}");
  assert!(
    !stdout.contains("file(s) searched"),
    "single-file show must not grow a coverage header:\n{stdout}"
  );
}

#[test]
fn every_argument_a_file_is_rejected_not_guessed() {
  let dir = fixture();
  let a = dir.path().join("Greeter.java");
  let b = dir.path().join("Second.java");
  let (code, stdout, stderr) = run(&["show", a.to_str().unwrap(), b.to_str().unwrap()]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty(), "stdout must be empty:\n{stdout}");
  assert!(
    stderr.contains("no symbol"),
    "expected an explicit no-symbol rejection:\n{stderr}"
  );
}

#[test]
fn absent_symbol_in_a_directory_reports_the_scan_size() {
  let dir = fixture();
  let (code, stdout, stderr) = run(&["show", dir.path().to_str().unwrap(), "ZzNoSuchZz"]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty(), "stdout must be empty:\n{stdout}");
  assert!(
    stderr.contains("3 file(s) searched"),
    "a zero must say how much ground it covers:\n{stderr}"
  );
}

#[test]
fn absent_symbol_json_envelope_carries_files_scanned() {
  let dir = fixture();
  let (code, _, stderr) = run(&["show", dir.path().to_str().unwrap(), "ZzNoSuchZz", "--json"]);
  assert_eq!(code, Some(2));
  let line = stderr
    .lines()
    .find(|l| l.starts_with('{'))
    .expect("json envelope on stderr");
  let doc: serde_json::Value = serde_json::from_str(line).expect("valid json");
  assert_eq!(doc["kind"], "symbol_not_found");
  assert_eq!(doc["files_scanned"], 3);
}

#[test]
fn json_is_show_v2_with_a_files_array() {
  let dir = fixture();
  let (code, stdout, stderr) = run(&[
    "show",
    dir.path().to_str().unwrap(),
    "greet",
    "--json",
    "--compact",
  ]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid json");
  assert_eq!(doc["schema"], "ast-bro.show.v2");
  assert_eq!(doc["files_scanned"], 3);
  assert_eq!(doc["files_matched"], 2);
  assert_eq!(doc["total"], 2);
  assert_eq!(doc["truncated"], false);
  assert_eq!(doc["files"].as_array().expect("files array").len(), 2);
}

#[test]
fn a_symbol_that_collides_with_a_bare_file_stays_a_symbol() {
  // Run from inside the fixture, where a plain file named `greet` sits next
  // to the sources: `show Greeter.java greet` must still search for the
  // *symbol*. Only parseable files count as targets, which is what makes
  // that the default rather than a coin flip.
  let dir = fixture();
  std::fs::write(dir.path().join("greet"), "not source, no shebang\n").unwrap();
  let (code, stdout, stderr) = run_in(dir.path(), &["show", "Greeter.java", "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("Greeter.greet"),
    "the colliding file name should have been read as the symbol:\n{stdout}"
  );
}

#[test]
fn a_symbol_colliding_with_a_parseable_file_fails_loudly_and_has_an_escape_hatch() {
  // The other side of `a_symbol_that_collides_with_a_bare_file_stays_a_symbol`:
  // when the colliding file *is* parseable (here by shebang), it is a target,
  // so every argument is a target and nothing is left to search for. That is
  // the documented tradeoff — guessing which argument was meant as the symbol
  // would be a coin flip — and it has to stay loud rather than silently
  // resolving against one file. `Type.method` is the way out, so the test
  // pins both halves.
  let dir = fixture();
  std::fs::write(
    dir.path().join("greet"),
    "#!/usr/bin/env python3\ndef greet(): pass\n",
  )
  .unwrap();

  let (code, stdout, stderr) = run_in(dir.path(), &["show", "Greeter.java", "greet"]);
  assert_eq!(code, Some(2), "stdout:\n{stdout}");
  assert!(
    stdout.is_empty(),
    "a rejection puts nothing on stdout:\n{stdout}"
  );
  assert!(
    stderr.contains("file argument(s) and no symbol"),
    "the collision must be named, not guessed at:\n{stderr}"
  );
  assert!(
    stderr.contains("qualify it"),
    "the hint must name the escape hatch:\n{stderr}"
  );

  // And the escape hatch the hint names actually works.
  let (code, stdout, stderr) = run_in(dir.path(), &["show", "Greeter.java", "Greeter.greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(stdout.contains("Greeter.greet"), "stdout:\n{stdout}");
}

#[test]
fn a_symbol_that_shares_a_directorys_name_is_still_a_symbol() {
  // `tests` / `core` / `utils` name directories as often as they name
  // symbols. Only an all-files argument list is read as an expanded glob,
  // so the trailing argument here stays the symbol.
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("lib.rs"),
    "pub fn a() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n",
  )
  .unwrap();
  std::fs::create_dir(dir.path().join("tests")).unwrap();
  let (code, stdout, stderr) = run_in(dir.path(), &["show", "lib.rs", "tests"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("mod tests"),
    "the directory must not consume the symbol slot:\n{stdout}"
  );
}

#[test]
fn a_missing_path_in_the_symbol_slot_is_a_path_error() {
  // `show a.java missing.java greet` must not report "no symbol matching
  // 'missing.java'" — that diagnoses the wrong thing about the wrong
  // argument and sends the caller looking for a symbol they never named.
  let dir = fixture();
  let a = dir.path().join("Greeter.java");
  let missing = dir.path().join("Absent.java");
  let (code, stdout, stderr) = run(&[
    "show",
    a.to_str().unwrap(),
    missing.to_str().unwrap(),
    "greet",
  ]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty(), "stdout must be empty:\n{stdout}");
  assert!(
    stderr.contains("path not found") && stderr.contains("Absent.java"),
    "expected a path diagnosis:\n{stderr}"
  );
  assert!(
    !stderr.contains("no symbol matching"),
    "a path must not be reported as an absent symbol:\n{stderr}"
  );
}

#[test]
fn a_dotted_symbol_is_not_mistaken_for_a_path() {
  // The suffix form `Type.method` has a dot but no source extension, so it
  // must survive the path check above.
  let dir = fixture();
  let a = dir.path().join("Greeter.java");
  let (code, stdout, stderr) = run(&["show", a.to_str().unwrap(), "Greeter.greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(stdout.contains("Greeter.greet"), "stdout:\n{stdout}");
}

#[test]
fn limit_zero_renders_the_header_and_no_bodies() {
  let dir = fixture();
  let (code, stdout, stderr) = run(&[
    "show",
    dir.path().to_str().unwrap(),
    "greet",
    "--limit",
    "0",
  ]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("2 match(es)") && stdout.contains("showing 0"),
    "an explicit zero cap still reports the true total:\n{stdout}"
  );
  assert!(!stdout.contains("public String greet"), "stdout:\n{stdout}");
}

#[test]
fn a_directory_of_only_unparseable_files_is_not_a_missing_symbol() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join("notes.txt"), "nothing parseable here\n").unwrap();
  let (code, stdout, stderr) = run(&["show", dir.path().to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty(), "stdout:\n{stdout}");
  assert!(
    stderr.contains("no parseable file"),
    "an unsearchable target is not an absent symbol:\n{stderr}"
  );
}

#[test]
fn a_glob_matching_nothing_is_a_path_error_not_a_symbol_error() {
  let dir = fixture();
  let pattern = dir.path().join("*.zzz");
  let (code, stdout, stderr) = run(&["show", pattern.to_str().unwrap(), "greet"]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty(), "stdout:\n{stdout}");
  assert!(
    stderr.contains("path not found") && !stderr.contains("no symbol"),
    "an empty expansion is a wrong path, not an absent symbol:\n{stderr}"
  );
}

#[test]
fn overlapping_targets_do_not_search_the_same_file_twice() {
  // `Greeter.java` and `./Greeter.java` are one file, and a walk of `.`
  // reaches it by the second spelling while the explicit target names it by
  // the first. It must be rendered once, and the coverage header must count
  // the three files on disk, not four.
  let dir = fixture();
  let (code, stdout, stderr) = run_in(dir.path(), &["show", "Greeter.java", ".", "greet"]);
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("2 match(es) for 'greet' in 2 of 3 file(s) searched"),
    "an overlapping target must not inflate coverage:\n{stdout}"
  );
  assert_eq!(
    stdout.matches("Greeter.greet").count(),
    1,
    "the shared file must be rendered once:\n{stdout}"
  );
}

#[test]
fn overlapping_targets_keep_the_explicitly_named_spelling() {
  // A file the caller typed is parsed directly, so it survives even when the
  // walk would have hidden it. Its spelling is also the one reported back,
  // but that falls out of the shortest-spelling tie-break rather than being
  // enforced separately: `Greeter.java` beats the walk's `./Greeter.java`.
  let dir = fixture();
  let (code, stdout, stderr) = run_in(
    dir.path(),
    &["show", "Greeter.java", ".", "greet", "--json", "--compact"],
  );
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  let doc: serde_json::Value = serde_json::from_str(&stdout).expect("json");
  assert_eq!(doc["files_scanned"], 3);
  assert_eq!(doc["files_matched"], 2);
  assert_eq!(doc["total"], 2);
  let paths: Vec<&str> = doc["files"]
    .as_array()
    .expect("files array")
    .iter()
    .map(|f| f["path"].as_str().expect("path"))
    .collect();
  assert!(
    paths.contains(&"Greeter.java"),
    "the explicit spelling is the one kept: {paths:?}"
  );
}

#[test]
fn two_spellings_of_one_file_are_one_target() {
  // The plainest form of the overlap: the same file named twice, once bare
  // and once `./`-prefixed. Comparing path spellings made that two files.
  let dir = fixture();
  let (code, stdout, stderr) = run_in(
    dir.path(),
    &["show", "Greeter.java", "./Greeter.java", "greet"],
  );
  assert_eq!(code, Some(0), "stderr:\n{stderr}");
  assert!(
    stdout.contains("1 match(es) for 'greet' in 1 of 1 file(s) searched"),
    "one file searched, not two:\n{stdout}"
  );
  assert_eq!(
    stdout.matches("Greeter.greet").count(),
    1,
    "stdout:\n{stdout}"
  );
}

#[test]
fn unparseable_single_target_still_says_unsupported() {
  // Unchanged contract: an existing file with no adapter is a bad argument,
  // not a missing path. Anchored at the manifest directory so the assertion
  // does not depend on where the test process happens to be running.
  let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
  let (code, stdout, stderr) = run(&["show", manifest.to_str().unwrap(), "package"]);
  assert_eq!(code, Some(2), "stderr:\n{stderr}");
  assert!(stdout.is_empty());
  assert!(
    stderr.contains("unsupported file type"),
    "stderr:\n{stderr}"
  );
}

/// A dotted declaration name — C# `namespace A.B`, Elixir `defmodule A.B` —
/// matches the query one segment per dot, the way the query itself is split.
/// Before, `A.B.C` and `B.C.M` named nothing although both are spelled in the
/// file.
#[test]
fn a_dotted_declaration_name_matches_segment_by_segment() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("x.cs");
  std::fs::write(&file, "namespace A.B {\n  class C { void M() {} }\n}\n").unwrap();
  let file = file.to_str().unwrap();
  for query in ["A.B.C", "B.C.M", "A.B"] {
    let (code, out, err) = run(&["show", file, query]);
    assert_eq!(code, Some(0), "{query}: {err}");
    assert!(out.contains("A.B"), "{query}:\n{out}");
  }
}

/// A qualified name another command prints is a name `show` takes back.
#[test]
fn a_qualified_name_surface_prints_resolves_in_show() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("Api.cs");
  std::fs::write(
    &file,
    "namespace Example.Api { public interface Codec {} }\n",
  )
  .unwrap();
  let file = file.to_str().unwrap();

  let (code, listed, stderr) = run(&["surface", file]);
  assert_eq!(code, Some(0), "{stderr}");
  let qualified = listed
    .lines()
    .next()
    .and_then(|l| l.split_whitespace().next())
    .expect("surface listed nothing")
    .to_string();
  assert_eq!(qualified, "Example.Api.Codec");

  let (code, stdout, stderr) = run(&["show", file, &qualified]);
  assert_eq!(code, Some(0), "{qualified}: {stderr}");
  assert!(
    stdout.contains("interface Codec"),
    "the qualified name did not resolve back:\n{stdout}"
  );

  // The segments still match on a suffix, so the short forms keep working.
  for target in ["Codec", "Api.Codec"] {
    let (code, stdout, _) = run(&["show", file, target]);
    assert_eq!(code, Some(0), "{target}");
    assert!(stdout.contains("interface Codec"), "{target}:\n{stdout}");
  }
}

/// The name `map` prints for a namespace is a name `show` takes back, in the
/// language's own spelling as well as in dots.
#[test]
fn a_namespace_resolves_in_its_own_spelling() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("a.cpp");
  std::fs::write(&file, "namespace A::B { struct Root {}; }\n").unwrap();
  let file = file.to_str().unwrap();

  let (code, stdout, stderr) = run(&["show", file, "A::B"]);
  assert_eq!(code, Some(0), "show {file} A::B: {stderr}");
  assert!(
    stdout.contains(" A.B (namespace)"),
    "the match is not reported under the dotted name `surface` prints:\n{stdout}"
  );
  for target in ["A::B::Root", "A.B.Root"] {
    let (code, stdout, stderr) = run(&["show", file, target]);
    assert_eq!(code, Some(0), "show {file} {target}: {stderr}");
    assert!(
      stdout.contains("struct Root {}"),
      "show {file} {target}:\n{stdout}"
    );
  }
}

#[test]
fn a_php_namespace_with_a_backslash_is_a_symbol() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("base.php");
  std::fs::write(&file, "<?php\nnamespace App\\Base;\nclass Root {}\n").unwrap();
  let file = file.to_str().unwrap();

  let (code, stdout, stderr) = run(&["show", file, "App\\Base\\Root"]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains("class Root"), "{stdout}");
}

/// The span ends where the next namespace or the file does, not at the last
/// declaration.
#[test]
fn a_php_statement_namespace_holds_what_follows_its_last_declaration() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("config.php");
  let source = "<?php\nnamespace App;\nclass Account {}\nreturn [\n  1,\n];\n";
  std::fs::write(&file, source).unwrap();

  let (code, stdout, stderr) = run(&["show", file.to_str().unwrap(), "App"]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains("return [\n  1,\n];"), "{stdout}");
}

/// A label is text, so a separator in it is none.
#[test]
fn an_exunit_label_keeps_its_spelling() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("fetch_test.exs");
  let source = r#"defmodule FetchTest do
  use ExUnit.Case
  describe "fetch(key \\ nil)" do
    test "works" do
      :ok
    end
  end
end
"#;
  std::fs::write(&file, source).unwrap();
  let label = r"FetchTest.describe fetch(key \\ nil)";

  let (code, stdout, stderr) = run(&["surface", dir.path().to_str().unwrap()]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains(label), "{stdout}");

  let query = r"describe fetch(key \\ nil)";
  let (code, stdout, stderr) = run(&["show", file.to_str().unwrap(), query]);
  assert_eq!(code, Some(0), "{stderr}");
  assert!(stdout.contains(label), "{stdout}");
}

fn cpp_conversion_fixture() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("types.cpp"),
    "namespace Widget { struct Handle { operator std::string() const; operator api::detail::token() const; }; }",
  )
  .unwrap();
  dir
}

fn assert_cpp_conversion(expected: &str, owner: &str) {
  let dir = cpp_conversion_fixture();
  let (code, out, err) = run_in(dir.path(), &["map", "types.cpp", "--json"]);
  assert_eq!(code, Some(0), "{err}");
  let outline: serde_json::Value = serde_json::from_str(&out).unwrap();
  let converters = outline["files"][0]["declarations"][0]["children"][0]["children"]
    .as_array()
    .unwrap();
  let name = converters
    .iter()
    .filter_map(|decl| decl["name"].as_str())
    .find(|name| *name == expected)
    .unwrap_or_else(|| panic!("map omitted {expected:?} from {converters:?}"));

  let query = format!("{owner}{name}");
  let (code, out, err) = run_in(dir.path(), &["show", "types.cpp", &query, "--json"]);
  assert_eq!(code, Some(0), "{query}: {err}");
  let shown: serde_json::Value = serde_json::from_str(&out).unwrap();
  assert_eq!(shown["total"], 1, "{shown}");
  assert_eq!(
    shown["files"][0]["matches"][0]["qualified_name"],
    format!("Widget.Handle.{name}"),
    "{shown}"
  );
}

#[test]
fn a_bare_cpp_conversion_operator_keeps_the_type_scope() {
  assert_cpp_conversion("operator std::string", "");
}

#[test]
fn a_dotted_cpp_owner_qualifies_a_conversion_operator() {
  assert_cpp_conversion("operator api::detail::token", "Widget.Handle.");
}

#[test]
fn a_native_cpp_owner_qualifies_a_conversion_operator() {
  assert_cpp_conversion("operator api::detail::token", "Widget::Handle::");
}

#[test]
fn a_cpp_conversion_type_keeps_its_literal_separators() {
  let dir = cpp_conversion_fixture();
  let query = "Handle.operator api.detail.token";
  let (code, _, err) = run_in(dir.path(), &["show", "types.cpp", query]);
  assert_eq!(code, Some(2), "{query}: {err}");
  assert!(err.contains("no symbol matching"), "{err}");
}

fn assert_show_names(file: &str, source: &str, query: &str, expected: &[&str]) {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join(file), source).unwrap();
  let (code, out, err) = run_in(dir.path(), &["show", file, query, "--json"]);
  assert_eq!(code, Some(0), "{query}: {err}");
  let shown: serde_json::Value = serde_json::from_str(&out).unwrap();
  let mut names: Vec<_> = shown["files"][0]["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|matched| matched["qualified_name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  assert_eq!(names, expected, "{query}: {shown}");
}

const CPP_NAMESPACES: &str =
  "namespace A::B { struct Root {}; } namespace Other::A::B { struct Root {}; }";
const PHP_NAMESPACES: &str =
  r"<?php namespace A\B { class Root {} } namespace Other\A\B { class Root {} }";

#[test]
fn a_cpp_global_scope_qualifier_requires_the_full_path() {
  assert_show_names("types.cpp", CPP_NAMESPACES, "::A::B::Root", &["A.B.Root"]);
}

#[test]
fn an_unanchored_cpp_name_matches_a_suffix() {
  assert_show_names(
    "types.cpp",
    CPP_NAMESPACES,
    "A::B::Root",
    &["A.B.Root", "Other.A.B.Root"],
  );
}

#[test]
fn a_php_global_scope_qualifier_requires_the_full_path() {
  assert_show_names("types.php", PHP_NAMESPACES, r"\A\B\Root", &["A.B.Root"]);
}

#[test]
fn an_unanchored_php_name_matches_a_suffix() {
  assert_show_names(
    "types.php",
    PHP_NAMESPACES,
    r"A\B\Root",
    &["A.B.Root", "Other.A.B.Root"],
  );
}

#[test]
fn a_dotted_php_name_matches_a_suffix() {
  assert_show_names(
    "types.php",
    PHP_NAMESPACES,
    "A.B.Root",
    &["A.B.Root", "Other.A.B.Root"],
  );
}

#[test]
fn a_heading_with_a_directory_separator_stays_a_symbol() {
  assert_show_names("guide.md", "## lib/module\n", "lib/module", &["lib/module"]);
}

#[test]
fn near_miss_suggestions_work_for_native_namespace_separators() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("types.cpp"),
    "namespace Geo::Core { struct Widget {}; }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("billing.php"),
    "<?php\nnamespace App\\Billing;\nclass Invoice {}\n",
  )
  .unwrap();

  let (code, _, err) = run_in(dir.path(), &["show", "types.cpp", "Geo::Core::Widgt"]);
  assert_eq!(code, Some(2), "{err}");
  assert!(err.contains("Geo.Core.Widget"), "{err}");

  let (code, _, err) = run_in(dir.path(), &["show", "billing.php", r"App\Billing\Invoce"]);
  assert_eq!(code, Some(2), "{err}");
  assert!(err.contains("App.Billing.Invoice"), "{err}");
}

#[test]
fn near_miss_suggestions_keep_double_colon_declaration_names() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("ops.cpp"),
    "struct Handle { operator std::string() const; };\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("lib.rs"),
    "mod a { pub struct Foo; }\nimpl a::Foo { pub fn run(&self) {} }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("mod.rb"),
    "class X::Y\n  def run; end\nend\n",
  )
  .unwrap();

  let (code, _, err) = run_in(dir.path(), &["show", "ops.cpp", "operator std::strng"]);
  assert_eq!(code, Some(2), "{err}");
  assert!(err.contains("operator std::string"), "{err}");

  let (code, _, err) = run_in(dir.path(), &["show", "lib.rs", "impl_a::Fo"]);
  assert_eq!(code, Some(2), "{err}");
  assert!(err.contains("impl_a::Foo"), "{err}");

  let (code, _, err) = run_in(dir.path(), &["show", "mod.rb", "X::Yy"]);
  assert_eq!(code, Some(2), "{err}");
  assert!(err.contains("X::Y"), "{err}");
}

#[test]
fn php_anonymous_namespace_and_multiple_statement_namespaces_resolve_in_show() {
  assert_show_names(
    "anon.php",
    r"<?php namespace { class Glob {} } namespace Sub { class Glob {} }",
    r"\Glob",
    &["Glob"],
  );
  let multi = "<?php\nnamespace First;\nclass Shared {}\nnamespace Second;\nclass Shared {}\n";
  assert_show_names("multi.php", multi, r"\First\Shared", &["First.Shared"]);
  assert_show_names("multi.php", multi, r"\Second\Shared", &["Second.Shared"]);
}
