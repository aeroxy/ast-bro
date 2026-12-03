//! `callees` lists a function's calls in source order (#90). The graph
//! stores a call that needed pass C after the others in a cold build, and in
//! place in an incremental update, so stored order put the rows out of line
//! order and let the two builds disagree.

mod common;

use common::{stderr, stdout, Repo};

/// The callee names `callees <target>` prints, in row order.
fn callee_order(r: &Repo, args: &[&str]) -> Vec<String> {
  let out = r.run(args);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
  doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| format!("{}:{}", m["line"], m["target"].as_str().unwrap()))
    .collect()
}

/// `dup_name` has two candidates, so its call needs pass C; `uniq_name` has
/// one. `go` calls them on two lines, `same_line` on one.
fn repo() -> Repo {
  let r = Repo::new();
  r.write("lib/a.rb", "def dup_name; end\n");
  r.write("lib/b.rb", "def dup_name; end\n");
  r.write("lib/c.rb", "def uniq_name; end\n");
  r.write(
    "lib/caller.rb",
    "def go\n  dup_name()\n  uniq_name()\nend\n\ndef same_line\n  uniq_name(dup_name())\nend\n",
  );
  r
}

#[test]
fn callees_come_in_source_order_when_a_call_has_several_candidates() {
  let r = repo();
  let cold = callee_order(&r, &["callees", "go", ".", "--json", "--rebuild"]);
  assert_eq!(cold.len(), 2, "{cold:?}");
  assert!(
    cold[0].starts_with("2:") && cold[1].starts_with("3:"),
    "{cold:?}"
  );
  // The deeper walk reads the same order.
  let deep = callee_order(&r, &["callees", "go", ".", "--json", "--depth", "2"]);
  assert_eq!(deep, cold);

  // An unrelated edit makes the next query an incremental update, which
  // re-resolves the ambiguous call in place; the order must not change.
  r.write("lib/d.rb", "def other; end\n");
  let incremental = callee_order(&r, &["callees", "go", ".", "--json"]);
  assert_eq!(incremental, cold);
}

#[test]
fn calls_on_one_line_keep_one_order_across_builds() {
  // No column is stored, so a tie on one line is broken by the name called:
  // `dup_name` before `uniq_name` whichever build stored them first.
  let r = repo();
  let cold = callee_order(&r, &["callees", "same_line", ".", "--json", "--rebuild"]);
  assert_eq!(cold.len(), 2, "{cold:?}");
  assert!(
    cold[0].contains("dup_name") && cold[1].contains("uniq_name"),
    "{cold:?}"
  );
  r.write("lib/d.rb", "def other; end\n");
  let incremental = callee_order(&r, &["callees", "same_line", ".", "--json"]);
  assert_eq!(incremental, cold);
}
