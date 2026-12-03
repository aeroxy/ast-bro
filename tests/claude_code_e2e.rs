use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

fn run_in(root: &Path, args: &[&str]) -> Output {
  Command::new(binary())
    .args(args)
    .current_dir(root)
    .env("NO_COLOR", "1")
    .output()
    .expect("run ast-bro")
}

/// The `Explore.md` frontmatter that versions 1.0.1 to 4.10.0 wrote.
const OLD_FRONTMATTER: &str = "---\nname: Explore\ndescription: Fast read-only search agent for locating code. Use it to find files by pattern, grep for symbols or keywords, or answer \"where is X defined / which files reference Y.\" Do NOT use it for code review, design-doc auditing, cross-file consistency checks, or open-ended analysis — it reads excerpts rather than whole files and will miss content past its read window. When calling, specify search breadth: \"quick\" for a single targeted lookup, \"medium\" for moderate exploration, or \"very thorough\" to search across multiple locations and naming conventions.\n---\n";

#[test]
fn an_install_stopped_by_an_edited_block_names_the_old_frontmatter_it_kept() {
  let dir = tempfile::tempdir().unwrap();
  let root = dir.path();
  let install = ["install", "--target", "claude-code", "--local"];
  let first = run_in(root, &install);
  assert!(first.status.success(), "{first:?}");

  // An old install: the old frontmatter, and a marker block the user edited.
  let agent_path = root.join(".claude/agents/Explore.md");
  let current = std::fs::read_to_string(&agent_path).unwrap();
  let block = &current[current.find("<!-- ast-bro:begin").unwrap()..];
  let edited = block.replacen("Use `sb`", "Use my `sb`", 1);
  assert_ne!(edited, block);
  std::fs::write(&agent_path, format!("{OLD_FRONTMATTER}{edited}")).unwrap();

  let second = run_in(root, &install);
  let stderr = String::from_utf8_lossy(&second.stderr);
  assert_eq!(second.status.code(), Some(2), "{stderr}");
  assert!(
    stderr.contains("user edits inside marker block"),
    "{stderr}"
  );
  // The install kept the old frontmatter, which has no `tools` line.
  assert!(std::fs::read_to_string(&agent_path)
    .unwrap()
    .starts_with(OLD_FRONTMATTER));
  let note = stderr
    .lines()
    .find(|l| l.starts_with("# note:"))
    .unwrap_or_else(|| panic!("no note:\n{stderr}"));
  assert!(note.contains("Explore.md"), "{note}");
  assert!(note.contains("gets every tool"), "{note}");
}
