//! `callees` lists a function's calls in source order (#90). The graph
//! stores a call that needed pass C after the others in a cold build, and in
//! place in an incremental update, so stored order put the rows out of line
//! order and let the two builds disagree.

mod common;

use common::{stderr, stdout, Repo};

#[test]
fn callees_come_in_source_order_when_a_call_has_several_candidates() {
  let r = Repo::new();
  r.write("lib/a.rb", "def dup_name; end\n");
  r.write("lib/b.rb", "def dup_name; end\n");
  r.write("lib/c.rb", "def uniq_name; end\n");
  r.write(
    "lib/caller.rb",
    "def go\n  dup_name()\n  uniq_name()\nend\n",
  );

  let out = r.run(&["callees", "go", ".", "--rebuild"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let text = stdout(&out);
  let dup = text.find("dup_name").unwrap_or_else(|| panic!("{text}"));
  let uniq = text.find("uniq_name").unwrap_or_else(|| panic!("{text}"));
  assert!(dup < uniq, "line 2 before line 3:\n{text}");

  let out = r.run(&["callees", "go", ".", "--json"]);
  assert!(out.status.success(), "stderr: {}", stderr(&out));
  let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
  let lines: Vec<u64> = doc["matches"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["line"].as_u64().unwrap())
    .collect();
  assert_eq!(lines, [2, 3], "{doc}");
}
