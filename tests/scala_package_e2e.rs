//! A Scala file's `package` line was read only as the first thing in the file,
//! so a license header above it left the whole file without a package (#325).

mod common;

use common::{stderr, stdout, Repo};

#[test]
fn a_comment_above_the_package_keeps_it() {
  let r = Repo::new();
  for (file, head) in [
    ("line.scala", "// License\n"),
    ("block.scala", "/*\n * License\n */\n\n"),
    ("none.scala", ""),
  ] {
    r.write(
      file,
      &format!("{head}package shop\n// then\npackage data\n\nclass Tax(x: Int)\n"),
    );
    let out = r.run(&["map", file, "--no-lines"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let out = stdout(&out);
    assert!(
      out.contains("namespace shop.data\n    class Tax(x: Int)"),
      "{file}: {out}"
    );
  }
  let out = stdout(&r.run(&["show", ".", "shop.data.Tax"]));
  assert_eq!(out.matches(" shop.data.Tax (class)").count(), 3, "{out}");
}
