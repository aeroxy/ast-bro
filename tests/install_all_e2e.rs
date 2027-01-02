//! `install --all` acts on the agent CLIs this machine has, wherever the files
//! go. With `--local` it wrote the files of every agent there is (#64).
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

/// The agents that `args` acts on, run in `root` by someone with `home`, which
/// is also where programs are.
fn agents(root: &Path, home: &Path, args: &[&str]) -> Vec<String> {
  let out = Command::new(env!("CARGO_BIN_EXE_ast-bro"))
    .args(args)
    .current_dir(root)
    .env_clear()
    .env("HOME", home)
    .env("PATH", home)
    .env("NO_COLOR", "1")
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "{args:?}: {}",
    String::from_utf8_lossy(&out.stderr)
  );
  let mut names: Vec<String> = String::from_utf8(out.stdout)
    .unwrap()
    .lines()
    .filter(|l| !l.contains("not detected on this system"))
    .filter_map(|l| l.split_whitespace().next().map(str::to_string))
    .collect();
  names.dedup();
  names
}

#[test]
fn a_local_install_of_all_writes_for_the_agents_on_this_machine() {
  let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
  for dir in [".claude", ".gemini"] {
    std::fs::create_dir(home.path().join(dir)).unwrap();
  }
  let install = ["install", "--all", "--local"];
  let (root, home) = (root.path(), home.path());
  assert_eq!(agents(root, home, &install), ["claude-code", "gemini"]);
  let has = |file: &str| root.join(file).exists();
  assert!(has("CLAUDE.md") && has("GEMINI.md"));
  assert!(!has("AGENTS.md") && !has("CONVENTIONS.md"));

  // A program is enough, and a file that can't be run is none.
  use std::os::unix::fs::PermissionsExt;
  let found = |mode| {
    let (path, dry_run) = (home.join("aider"), [&install[..], &["--dry-run"]].concat());
    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
    agents(root, home, &dry_run).contains(&"aider".to_string())
  };
  assert!(!found(0o644) && found(0o755));
  std::fs::remove_file(home.join("aider")).unwrap();

  // An older version left files for agents that are not here.
  let old = ["install", "--target", "aider", "--local"];
  agents(root, home, &old);
  let has_block = || {
    let text = std::fs::read_to_string(root.join("CONVENTIONS.md"));
    text.is_ok_and(|t| t.contains("ast-bro:begin"))
  };
  assert!(has_block());
  agents(root, home, &["uninstall", "--all", "--local"]);
  assert!(!has_block());
}
