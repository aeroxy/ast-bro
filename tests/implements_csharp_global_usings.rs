use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  for (name, source) in files {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
  }
  dir
}

fn query(dir: &Path, target: &str, paths: &[&str], direct: bool) -> (Option<i32>, Value) {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_ast-bro"));
  cmd
    .current_dir(dir)
    .args(["implements", target, "--json"])
    .args(paths);
  if direct {
    cmd.arg("--direct");
  }
  let out = cmd.output().unwrap();
  let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
    panic!(
      "{target}: {error}: {}",
      String::from_utf8_lossy(&out.stderr)
    )
  });
  (out.status.code(), body)
}

fn match_names(body: &Value) -> Vec<&str> {
  let mut names: Vec<_> = body["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|entry| entry["name"].as_str().unwrap())
    .collect();
  names.sort_unstable();
  names
}

fn assert_matches(dir: &Path, target: &str, expected: &[&str]) {
  let (code, body) = query(dir, target, &["."], false);
  assert_eq!(
    (code, match_names(&body).as_slice()),
    (Some(0), expected),
    "{target}: {body}"
  );
}

#[test]
fn csharp_global_namespace_using_is_shared_across_files_in_the_project() {
  let dir = project(&[
    ("P/P.csproj", "<Project />"),
    ("P/Imports.cs", "global using N1;"),
    (
      "P/Bases.cs",
      "namespace N1 { class Base {} } namespace N2 { class Base {} }",
    ),
    ("P/Child.cs", "class Child : Base {}"),
  ]);
  assert_matches(dir.path(), "N1.Base", &["Child"]);
  assert_matches(dir.path(), "N2.Base", &[]);
}

#[test]
fn csharp_conditional_global_alias_is_visible_only_in_its_project() {
  let dir = project(&[
    ("A/A.csproj", "<Project />"),
    (
      "A/Imports.cs",
      "#define FEATURE\n#if FEATURE\nglobal using Alias = N1.Base;\n#endif",
    ),
    ("A/Child.cs", "class AChild : Alias {}"),
    ("B/B.csproj", "<Project />"),
    ("B/Imports.cs", "global using Alias = N2.Base;"),
    ("B/Child.cs", "class BChild : Alias {}"),
    (
      "Bases.cs",
      "namespace N1 { public class Base {} } namespace N2 { public class Base {} }",
    ),
  ]);
  assert_matches(dir.path(), "N1.Base", &["AChild"]);
  assert_matches(dir.path(), "N2.Base", &["BChild"]);
}

#[test]
fn csharp_global_aliases_do_not_cross_exclusive_branches_in_their_file() {
  let dir = project(&[
    ("P/P.csproj", "<Project />"),
    (
      "P/Bases.cs",
      "namespace N1 { class Base {} } namespace N2 { class Base {} }",
    ),
    (
      "P/Child.cs",
      "#if FEATURE\nglobal using Alias = N1.Base;\nclass First : Alias {}\n#else\nglobal using Alias = N2.Base;\nclass Second : Alias {}\n#endif",
    ),
  ]);
  assert_matches(dir.path(), "N1.Base", &["First"]);
  assert_matches(dir.path(), "N2.Base", &["Second"]);
}

#[test]
fn csharp_global_alias_branch_offsets_are_local_to_their_file() {
  let imports = "#if FEATURE\nglobal using Alias = N1.Base;\n#else\n// This arm is exclusive to the using.\n#endif";
  let other_file = format!(
    "{}class Child : Alias {{}}",
    " ".repeat(imports.find("exclusive").unwrap())
  );
  let dir = project(&[
    ("P/P.csproj", "<Project />"),
    ("P/Imports.cs", imports),
    ("P/Bases.cs", "namespace N1 { class Base {} }"),
    ("P/Child.cs", &other_file),
  ]);
  assert_matches(dir.path(), "N1.Base", &["Child"]);
}

#[test]
fn csharp_global_alias_is_local_to_the_project_that_declares_it() {
  let dir = project(&[
    ("A/A.csproj", "<Project />"),
    ("A/Imports.cs", "global using Alias = N1.Base;"),
    ("A/Child.cs", "class AChild : Alias {}"),
    ("B/B.csproj", "<Project />"),
    ("B/Imports.cs", "global using Alias = N2.Base;"),
    ("B/Child.cs", "class BChild : Alias {}"),
    (
      "Bases.cs",
      "namespace N1 { public class Base {} } namespace N2 { public class Base {} }",
    ),
  ]);
  assert_matches(dir.path(), "N1.Base", &["AChild"]);
  assert_matches(dir.path(), "N2.Base", &["BChild"]);
}
