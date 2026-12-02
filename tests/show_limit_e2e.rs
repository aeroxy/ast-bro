//! `show` with several names keeps at least one match of each name that
//! matched when `--limit` cuts the display, and says which names it cut
//! (#193): before, one common name could take every slot and a name the
//! caller asked for vanished, with nothing saying so.

mod common;

use common::{stderr, stdout, Repo};
use std::process::Output;

fn ok(out: Output) -> String {
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  stdout(&out)
}

fn project() -> Repo {
  let r = Repo::new();
  for x in ["a", "b", "c"] {
    let t = x.to_uppercase();
    r.write(
      &format!("src/{x}.rs"),
      &format!("pub struct {t};\nimpl {t} {{ pub fn new() -> Self {{ {t} }} }}\n"),
    );
  }
  r.write("src/policy.rs", "pub fn decide() -> bool { true }\n");
  r
}

#[test]
fn every_name_asked_for_keeps_a_match() {
  let r = project();
  let out = ok(r.run(&["show", "src", "decide", "new", "--limit", "3"]));
  assert!(out.contains("decide (function)"), "{out}");
  assert_eq!(out.matches("new (method)").count(), 2, "{out}");
  assert!(out.contains("(showing 3; new: 2 of 3;"), "{out}");

  let json: serde_json::Value = serde_json::from_str(&ok(
    r.run(&["show", "src", "decide", "new", "--limit", "3", "--json"]),
  ))
  .unwrap();
  assert_eq!(
    json["per_symbol"],
    serde_json::json!([
      {"symbol": "decide", "total": 1, "shown": 1},
      {"symbol": "new", "total": 3, "shown": 2},
    ])
  );
}

/// With more names than slots, each name still shows once: each was asked
/// for by name.
#[test]
fn more_names_than_slots_still_show_each_once() {
  let r = project();
  let out = ok(r.run(&["show", "src", "decide", "new", "--limit", "1"]));
  assert!(out.contains("decide (function)"), "{out}");
  assert_eq!(out.matches("new (method)").count(), 1, "{out}");
}

/// Overlapping names (`new` and `C.new`) can name the same match; each name
/// is counted for every match it names, and keeps one on display.
#[test]
fn an_overlapping_name_keeps_its_match_and_its_count() {
  let r = project();
  let out = ok(r.run(&["show", "src", "new", "C.new", "--limit", "1"]));
  assert!(out.contains("C.new (method)"), "{out}");
  let json: serde_json::Value = serde_json::from_str(&ok(
    r.run(&["show", "src", "new", "C.new", "--limit", "1", "--json"]),
  ))
  .unwrap();
  let counts = &json["per_symbol"];
  assert_eq!(
    counts[1],
    serde_json::json!({"symbol": "C.new", "total": 1, "shown": 1}),
    "{counts}"
  );
  assert_eq!(counts[0]["total"], 3, "{counts}");
}

/// One query can find the same match twice: overloads on one line share its
/// range and name. A name still counts that match once.
#[test]
fn a_match_found_twice_by_one_name_counts_once() {
  let r = Repo::new();
  r.write("ov.hpp", "struct C { void f(int); void f(double); };\n");
  r.write("other.hpp", "void g();\n");
  let json: serde_json::Value =
    serde_json::from_str(&ok(r.run(&["show", ".", "f", "--json"]))).unwrap();
  let shown: usize = json["files"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| f["matches"].as_array().unwrap().len())
    .sum();
  let count = &json["per_symbol"][0];
  assert_eq!(count["total"], shown, "{json}");
  assert_eq!(count["shown"], shown, "{json}");
}
