//! A doc comment longer than the walk steps back over one sibling at a time
//! is still collected whole, in order, and stops where it stopped before
//! (#196): the rest of a long run is read forward instead.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

/// `n` comment lines `prefix line i`, numbered from `start`.
fn lines(prefix: &str, start: usize, n: usize) -> String {
  (start..start + n)
    .map(|i| format!("{prefix} line {i}\n"))
    .collect()
}

/// The docs and attributes of the declaration named `name` in `file`.
fn docs_and_attrs(r: &Repo, file: &str, name: &str) -> (Vec<String>, Vec<String>) {
  let json: serde_json::Value = serde_json::from_str(&ok(r.run(&["map", file, "--json"]))).unwrap();
  let mut stack: Vec<&serde_json::Value> = json["files"][0]["declarations"]
    .as_array()
    .unwrap()
    .iter()
    .collect();
  while let Some(d) = stack.pop() {
    if d["name"] == name {
      let strings = |key: &str| -> Vec<String> {
        d[key]
          .as_array()
          .map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect())
          .unwrap_or_default()
      };
      return (strings("docs"), strings("attrs"));
    }
    if let Some(children) = d["children"].as_array() {
      stack.extend(children);
    }
  }
  panic!("no {name} in {json}");
}

/// `docs` runs from `line first` to `line last`, one line each.
fn spans(docs: &[String], first: usize, last: usize) {
  assert_eq!(docs.len(), last - first + 1, "{docs:?}");
  for (doc, i) in docs.iter().zip(first..) {
    let text = doc.trim_end().trim_end_matches("*/").trim_end();
    assert!(text.ends_with(&format!(" line {i}")), "{i}: {doc:?}");
  }
}

#[test]
fn a_long_doc_comment_is_collected_whole_and_in_order() {
  let r = Repo::new();
  r.write(
    "lib.rs",
    &format!("{}#[inline]\npub fn target() {{}}\n", lines("///", 0, 100)),
  );
  r.write(
    "a.ts",
    &format!(
      "{}export function target(): number {{ return 1; }}\n",
      lines("//", 0, 100)
    ),
  );
  let (docs, attrs) = docs_and_attrs(&r, "lib.rs", "target");
  spans(&docs, 0, 99);
  assert_eq!(attrs, ["#[inline]"]);
  spans(&docs_and_attrs(&r, "a.ts", "target").0, 0, 99);
}

#[test]
fn a_long_doc_comment_stops_where_it_did() {
  let r = Repo::new();
  // A plain comment ends a C#, Java or Scala doc comment, and a blank line
  // ends a Go one, however far up it sits.
  r.write(
    "Svc.cs",
    &format!(
      "public class Svc {{\n    /// far\n    // plain\n{}    public void Target() {{ }}\n}}\n",
      lines("    ///", 0, 70)
    ),
  );
  r.write(
    "A.java",
    &format!(
      "class A {{\n  /** far */\n  // plain\n{}  int target() {{ return 1; }}\n}}\n",
      (0..70)
        .map(|i| format!("  /** line {i} */\n"))
        .collect::<String>()
    ),
  );
  r.write(
    "S.scala",
    &format!(
      "object S {{\n  /** far */\n  // plain\n{}  def target(): Int = 1\n}}\n",
      (0..70)
        .map(|i| format!("  /** line {i} */\n"))
        .collect::<String>()
    ),
  );
  r.write(
    "p.go",
    &format!(
      "package p\n\n{}\n{}func Target() int {{ return 1 }}\n",
      lines("//", 0, 10),
      lines("//", 10, 70)
    ),
  );
  spans(&docs_and_attrs(&r, "Svc.cs", "Target").0, 0, 69);
  spans(&docs_and_attrs(&r, "A.java", "target").0, 0, 69);
  spans(&docs_and_attrs(&r, "S.scala", "target").0, 0, 69);
  spans(&docs_and_attrs(&r, "p.go", "Target").0, 10, 79);
}

/// Many long doc comments in one scope are read from one listing of it, and
/// each declaration keeps its own lines, in Rust at the top of a file and in
/// a C# class body.
#[test]
fn long_doc_comments_side_by_side_each_keep_their_own() {
  let r = Repo::new();
  let rust: String = (0..30)
    .map(|f| format!("{}pub fn f{f}() {{}}\n", lines(&format!("/// f{f}"), 0, 40)))
    .collect();
  r.write("many.rs", &rust);
  let cs: String = (0..10)
    .map(|m| {
      format!(
        "    // plain\n{}    public void M{m}() {{ }}\n",
        lines(&format!("    /// m{m}"), 0, 30)
      )
    })
    .collect();
  r.write("Many.cs", &format!("public class Many {{\n{cs}}}\n"));
  for f in [0, 1, 17, 29] {
    let docs = docs_and_attrs(&r, "many.rs", &format!("f{f}")).0;
    spans(&docs, 0, 39);
    assert!(
      docs.iter().all(|d| d.contains(&format!("/// f{f} "))),
      "f{f}: {docs:?}"
    );
  }
  for m in [0, 4, 9] {
    let docs = docs_and_attrs(&r, "Many.cs", &format!("M{m}")).0;
    spans(&docs, 0, 29);
    assert!(
      docs.iter().all(|d| d.contains(&format!("/// m{m} "))),
      "M{m}: {docs:?}"
    );
  }
}
