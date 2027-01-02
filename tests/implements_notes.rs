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
