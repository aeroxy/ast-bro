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
