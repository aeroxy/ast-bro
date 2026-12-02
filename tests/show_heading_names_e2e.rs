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

fn shows(r: &Repo, args: &[&str], body: &str) {
  let out = r.run(args);
  assert!(out.status.success(), "{args:?}: stderr: {}", stderr(&out));
  assert!(stdout(&out).contains(body), "{args:?}: {}", stdout(&out));
}

#[test]
fn a_heading_holding_a_slash_is_a_symbol_not_a_path() {
  let r = repo();
  shows(
    &r,
    &["show", "doc.md", "Config (src/main.rs)"],
    "config body",
  );
  shows(&r, &["show", "doc.md", "Read and/or write"], "io body");
}

#[test]
fn a_mistyped_path_is_still_rejected_as_a_path() {
  let r = repo();
  for args in [
    ["show", "a.rs", "missing.rs", "greet"],
    // Only inside a heading's text, not a heading's name: still a path.
    ["show", "doc.md", "docs/setup.md", "Plain Heading"],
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
fn a_heading_holding_a_dot_is_found_by_its_name() {
  let r = repo();
  shows(&r, &["show", "CHANGELOG.md", "Release 1.2"], "First cut.");
  shows(&r, &["show", "CHANGELOG.md", "4.7.2"], "Patch.");
  // The trail `show` prints for the subheading finds it too.
  shows(&r, &["show", "CHANGELOG.md", "Release 1.2.Notes"], "Some.");
  shows(&r, &["show", "CHANGELOG.md", "Notes"], "Some.");
}
