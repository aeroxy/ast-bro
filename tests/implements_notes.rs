use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn query(dir: &Path, target: &str, json: bool) -> Output {
  let mut command = Command::new(env!("CARGO_BIN_EXE_ast-bro"));
  command.current_dir(dir).args(["implements", target, "."]);
  if json {
    command.arg("--json");
  }
  command.output().unwrap()
}

#[cfg(unix)]
#[test]
fn ambiguity_note_escapes_line_breaks_and_json_keeps_path_spelling() {
  let dir = tempfile::tempdir().unwrap();
  for (file, source) in [
    ("First\nPart.java", "package First; interface Base {}"),
    ("Second.java", "package Second; interface Base {}"),
    (
      "Child\nPart.java",
      "package App; class Child extends Base {}",
    ),
  ] {
    fs::write(dir.path().join(file), source).unwrap();
  }
  let text = query(dir.path(), "First.Base", false);
  let stderr = String::from_utf8_lossy(&text.stderr);
  assert_eq!(text.status.code(), Some(0), "{stderr}");
  let entries: Vec<_> = stderr
    .lines()
    .filter(|line| line.starts_with("#   "))
    .collect();
  assert_eq!(stderr.lines().count(), 2, "{stderr}");
  assert_eq!(entries.len(), 1, "{stderr}");
  assert!(
    entries[0].contains("Child\\nPart.java") && entries[0].contains("First\\nPart.java"),
    "{stderr}"
  );

  let json = query(dir.path(), "First.Base", true);
  let doc: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
  let ambiguity = &doc["ambiguous"][0];
  assert_eq!(ambiguity["path"], "./Child\nPart.java", "{doc}");
  assert_eq!(
    ambiguity["candidates"][0]["path"], "./First\nPart.java",
    "{doc}"
  );
}

fn assert_arity_guidance(target: &str) {
  let dir = tempfile::tempdir().unwrap();
  fs::write(
    dir.path().join("Sample.cs"),
    "namespace P { class Base {} class Base<T> {} class Plain : Base {} class Generic : Base<int> {} }",
  )
  .unwrap();
  let result = query(dir.path(), target, false);
  let stderr = String::from_utf8_lossy(&result.stderr);
  assert_eq!(result.status.code(), Some(0), "{stderr}");
  assert!(
    stderr.contains("P.Base (")
      && stderr.contains("P.Base<T> (")
      && stderr.contains("type arguments"),
    "{stderr}"
  );
  let result = query(dir.path(), "P.Base<int>", true);
  let doc: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
  assert_eq!(doc["matches"].as_array().unwrap().len(), 1, "{doc}");
  assert_eq!(doc["matches"][0]["name"], "Generic", "{doc}");
}

#[test]
fn bare_csharp_target_notes_describe_same_file_generic_arity() {
  assert_arity_guidance("Base");
}

#[test]
fn qualified_csharp_target_notes_describe_same_file_generic_arity() {
  assert_arity_guidance("P.Base");
}
