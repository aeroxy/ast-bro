use std::path::Path;
use std::process::Command;

fn hierarchy(dir: &Path, target: &str) -> Vec<(String, String)> {
  let output = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .current_dir(dir)
    .args(["implements", target, ".", "--json"])
    .output()
    .unwrap();
  assert_eq!(
    output.status.code(),
    Some(0),
    "{target}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
  let mut matches: Vec<_> = document["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|hit| {
      let file = Path::new(hit["path"].as_str().unwrap())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
      (hit["name"].as_str().unwrap().to_string(), file)
    })
    .collect();
  matches.sort_unstable();
  matches
}

#[test]
fn unnamed_namespace_bases_belong_to_their_translation_unit() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(
    dir.path().join("one.cpp"),
    "struct FirstSource {}; namespace { struct Base : FirstSource {}; struct Child : Base {}; }",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("two.cpp"),
    "struct SecondSource {}; namespace { struct Base : SecondSource {}; struct OtherChild : Base {}; }",
  )
  .unwrap();

  let first = hierarchy(dir.path(), "FirstSource");
  let second = hierarchy(dir.path(), "SecondSource");
  assert_eq!(
    (first, second),
    (
      vec![
        ("Base".to_string(), "one.cpp".to_string()),
        ("Child".to_string(), "one.cpp".to_string()),
      ],
      vec![
        ("Base".to_string(), "two.cpp".to_string()),
        ("OtherChild".to_string(), "two.cpp".to_string()),
      ],
    )
  );
}
