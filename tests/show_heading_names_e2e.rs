//! `show` finds a Markdown heading by its own name when that name holds a
//! `/` (#55) or a dot (#146). A heading is prose: paths, dates, `and/or` and
//! version numbers are routine in it, and `map` lists such headings that
//! `show` refused or failed to look up.

mod common;

use common::{stderr, stdout, Repo};

fn repo() -> Repo {
  let r = Repo::new();
  r.write(
    "doc.md",
    "# Title\n\n## Config (src/main.rs)\n\nconfig body\n\n## Read and/or write\n\nio body\n\n\
     ## See docs/setup.md first\n\nsetup body\n\n## Plain Heading\n\nplain body\n",
  );
  r.write(
    "CHANGELOG.md",
    "# Release 1.2\n\nFirst cut.\n\n## Notes\n\nSome.\n\n# 4.7.2\n\nPatch.\n",
  );
  r.write("a.rs", "pub fn greet() {}\n");
  r
}

/// `show` answers `args` with the one heading `header` names, holding `body`.
fn shows(r: &Repo, args: &[&str], header: &str, body: &str) {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  let text = stdout(&out);
  let headers: Vec<&str> = text
    .lines()
    .filter(|l| l.starts_with("# ") && l.ends_with(" (heading)"))
    .collect();
  assert_eq!(headers.len(), 1, "{args:?}: one heading: {text}");
  assert!(headers[0].contains(header), "{args:?}: {text}");
  assert!(text.contains(body), "{args:?}: {text}");
}

#[test]
fn a_heading_holding_a_slash_is_a_symbol_not_a_path() {
  let r = repo();
  shows(
    &r,
    &["show", "doc.md", "Config (src/main.rs)"],
    " Title.Config (src/main.rs) (heading)",
    "config body",
  );
  shows(
    &r,
    &["show", "doc.md", "Read and/or write"],
    " Title.Read and/or write (heading)",
    "io body",
  );
  // The name `show` prints for a heading finds it again.
  shows(
    &r,
    &["show", "doc.md", "Title.Config (src/main.rs)"],
    " Title.Config (src/main.rs) (heading)",
    "config body",
  );
}

#[test]
fn a_mistyped_path_is_still_rejected_as_a_path() {
  let r = repo();
  for args in [
    ["show", "a.rs", "missing.rs", "greet"],
    // Only inside a heading's text, not a heading's name: still a path.
    ["show", "doc.md", "docs/setup.md", "Plain Heading"],
    // A declared heading first does not let a later mistyped path through.
    ["show", "doc.md", "Read and/or write", "missing.rs"],
  ] {
    let out = r.run(&args);
    assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stdout(&out));
    assert!(
      stderr(&out).contains("path not found"),
      "{args:?}: {}",
      stderr(&out)
    );
  }
}

#[test]
fn a_missing_path_that_only_matches_heading_prose_is_a_path_error() {
  let r = repo();
  r.write("path.md", "# Configuration from src/config\n\nbody\n");
  let args = ["show", "path.md", "src/config", "--json"];
  let out = r.run(&args);
  assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stdout(&out));
  assert!(
    stderr(&out).contains("path not found: src/config"),
    "{}",
    stderr(&out)
  );
  shows(
    &r,
    &["show", "path.md", "Configuration from src/config"],
    " Configuration from src/config (heading)",
    "body",
  );
}

#[test]
fn a_path_shaped_heading_is_recognized_when_rendering_is_capped() {
  let r = repo();
  r.write("path.md", "# Configuration\n\n## src/config\n\nbody\n");
  let args = ["show", ".", "src/config", "--limit", "0"];
  let out = r.run(&args);
  assert!(out.status.success(), "{args:?}: {}", stderr(&out));
  assert!(stdout(&out).contains("1 match(es)"), "{}", stdout(&out));
}

#[test]
fn a_heading_holding_a_dot_is_found_by_its_name() {
  let r = repo();
  shows(
    &r,
    &["show", "CHANGELOG.md", "Release 1.2"],
    ":1-8 Release 1.2 (heading)",
    "First cut.",
  );
  shows(
    &r,
    &["show", "CHANGELOG.md", "4.7.2"],
    " 4.7.2 (heading)",
    "Patch.",
  );
  // The trail `show` prints for the subheading finds it too.
  shows(
    &r,
    &["show", "CHANGELOG.md", "Release 1.2.Notes"],
    " Release 1.2.Notes (heading)",
    "Some.",
  );
  shows(
    &r,
    &["show", "CHANGELOG.md", "Notes"],
    " Release 1.2.Notes (heading)",
    "Some.",
  );
}
