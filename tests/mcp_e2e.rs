//! End-to-end tests for the MCP server over stdio, focused on the error
//! contract: MCP has no stderr channel and no exit codes, so a rejected
//! call must come back as `isError: true` — never as a valid-looking
//! empty result (#33 on the MCP surface).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> PathBuf {
  PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

/// Drive `ast-bro mcp` with initialize + one tools/call; return the last
/// response line parsed as JSON. The server exits on stdin EOF; a bounded
/// wait keeps a hung server from wedging the test run, and stderr rides
/// along in every panic message so failures stay debuggable.
fn call_tool(dir: &std::path::Path, name: &str, arguments: serde_json::Value) -> serde_json::Value {
  let mut child = Command::new(bin())
    .arg("mcp")
    .current_dir(dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn mcp server");
  let request = serde_json::json!({
      "jsonrpc": "2.0", "id": 2, "method": "tools/call",
      "params": {"name": name, "arguments": arguments},
  });
  {
    let stdin = child.stdin.as_mut().expect("stdin");
    writeln!(
      stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    )
    .unwrap();
    writeln!(stdin, "{}", request).unwrap();
  }
  let (tx, rx) = std::sync::mpsc::channel();
  std::thread::spawn(move || {
    let _ = tx.send(child.wait_with_output());
  });
  let out = rx
    .recv_timeout(Duration::from_secs(30))
    .expect("mcp server did not exit within 30s (hung on EOF?)")
    .expect("mcp output");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  let stderr = String::from_utf8_lossy(&out.stderr);
  // Select the tools/call response by its id, not by line position — a
  // stray notification or reordered write must fail loudly here rather
  // than let every downstream assertion check the initialize response.
  stdout
    .lines()
    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .find(|v| v["id"] == 2)
    .unwrap_or_else(|| panic!("no response with id 2; stdout:\n{stdout}\nstderr:\n{stderr}"))
}

fn result_of(resp: &serde_json::Value) -> (&serde_json::Value, bool, &str) {
  let result = &resp["result"];
  let is_error = result["isError"].as_bool().unwrap_or(false);
  let text = result["content"][0]["text"].as_str().unwrap_or("");
  (result, is_error, text)
}

#[test]
fn mcp_map_all_missing_paths_is_an_error() {
  let tmp = tempfile::tempdir().unwrap();
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["/nope/missing-xyz.rs"]}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(
    is_error,
    "missing input must not read as an empty answer: {resp}"
  );
  assert!(
    text.contains("resolved 0 of 1"),
    "message should say nothing was inspected: {text}"
  );
}

#[test]
fn mcp_map_all_missing_paths_json_is_an_error_not_empty_payload() {
  let tmp = tempfile::tempdir().unwrap();
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["/nope/missing-xyz.rs"], "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(
    is_error,
    "json mode must not return a valid-looking empty files list: {resp}"
  );
  assert!(
    !text.contains("\"files\""),
    "no ast-bro.map.v1 payload for a rejected call: {text}"
  );
}

#[test]
fn mcp_map_existing_dir_with_no_parseable_files_stays_success() {
  // The distinction the fix must preserve: paths that exist but contain
  // nothing parseable are a legitimate empty answer.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(tmp.path().join("notes.txt"), "not source code\n").unwrap();
  let resp = call_tool(tmp.path(), "map", serde_json::json!({"paths": ["."]}));
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "an empty answer is still an answer: {resp}");
  assert!(text.contains("0 parseable file(s)"), "{text}");
}

#[test]
fn mcp_map_partial_miss_succeeds_with_note() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(tmp.path().join("lib.rs"), "pub fn f() {}\n").unwrap();
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["lib.rs", "/nope/gone.rs"]}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "one resolved path must still render: {resp}");
  assert!(
    text.contains("# note: path not found: /nope/gone.rs"),
    "partial miss must be noted in the response text: {text}"
  );
  assert!(text.contains("fn f"), "{text}");
}

#[test]
fn mcp_digest_all_missing_paths_is_an_error() {
  let tmp = tempfile::tempdir().unwrap();
  let resp = call_tool(
    tmp.path(),
    "digest",
    serde_json::json!({"paths": ["/nope/missing-dir"]}),
  );
  let (_, is_error, _) = result_of(&resp);
  assert!(is_error, "{resp}");
}

#[test]
fn mcp_trace_unresolved_target_is_an_error() {
  // An endpoint that matches no symbol is a rejected call (#36) — it must
  // ride the error channel, not come back as a valid-looking trace doc.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("lib.rs"),
    "pub fn a() { b(); }\npub fn b() {}\n",
  )
  .unwrap();
  for json in [false, true] {
    let resp = call_tool(
      tmp.path(),
      "trace",
      serde_json::json!({"from": "a", "to": "no_such_symbol_xyz", "json": json}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(
      is_error,
      "unresolved trace target must be isError (json={json}): {resp}"
    );
    assert!(
      text.contains("no_such_symbol_xyz"),
      "diagnostic must name the missing symbol: {text}"
    );
  }
}

#[test]
fn mcp_callers_and_impact_refuse_a_field_by_name() {
  // As the CLI does (#181): the graph knows `Conf.port` as a caller alone,
  // so "no symbol matches" would be false of it.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("Conf.java"),
    "class Conf {\n    static int read() { return 1; }\n    static int port = read();\n}\n",
  )
  .unwrap();
  for tool in ["callers", "impact"] {
    let resp = call_tool(tmp.path(), tool, serde_json::json!({"target": "Conf.port"}));
    let (_, is_error, text) = result_of(&resp);
    assert!(is_error, "{tool}: {resp}");
    assert!(
      text.contains("no call can reach 'Conf.port', a field (Conf.java::Conf::port); `callees`"),
      "{tool}: {text}"
    );
  }
}

#[test]
fn mcp_implements_unknown_type_is_an_error() {
  // Same gate as the CLI (#36): 0 matches for a type that exists is an
  // answer; 0 matches because the type exists nowhere is a rejection.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("lib.rs"),
    "pub trait Base {}\npub struct Leaf;\nimpl Base for Leaf {}\n",
  )
  .unwrap();
  let resp = call_tool(
    tmp.path(),
    "implements",
    serde_json::json!({"target": "NoSuchType", "paths": ["."]}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(
    is_error,
    "unknown type must not read as an empty answer: {resp}"
  );
  assert!(text.contains("NoSuchType"), "{text}");

  // A real type with no implementors stays a legitimate 0-match success.
  let resp = call_tool(
    tmp.path(),
    "implements",
    serde_json::json!({"target": "Leaf", "paths": ["."]}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(
    !is_error,
    "an empty answer for an existing type is still an answer: {resp}"
  );
  assert!(text.contains("0 match(es)"), "{text}");
}

#[test]
fn mcp_find_related_unknown_location_is_an_error_in_json_mode_too() {
  // The JSON empty-envelope special case said "nothing is similar to this
  // chunk" for a location that was never indexed — a different and wrong
  // claim (#33). Both output modes must reject.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(tmp.path().join("lib.rs"), "pub fn f() {}\n").unwrap();
  // No index exists and the file was never indexed; use a path that does
  // not exist so the lookup misses without a model download.
  let resp = call_tool(
    tmp.path(),
    "find_related",
    serde_json::json!({"path": "nope/missing.rs", "line": 1, "root": ".", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(
    is_error,
    "json mode must not return a valid-looking empty results list: {resp}"
  );
  assert!(
    !text.contains("\"results\""),
    "no ast-bro.related.v1 payload for a rejected call: {text}"
  );
  // Nothing was built on the way to the rejection (no model download).
  assert!(
    !tmp.path().join(".ast-bro/index").exists(),
    "a rejected location must not trigger an index build"
  );
}

#[test]
fn mcp_callees_limit_truncates_display_but_keeps_the_true_total() {
  // `limit` bounds the payload, not the walk (issue #32): the JSON must
  // carry the exact pre-cap `total` and `truncated: true` so a consumer
  // can tell a capped answer from a complete one.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("lib.rs"),
    "pub fn f0() {}\npub fn f1() {}\npub fn f2() {}\npub fn hub() { f0(); f1(); f2(); }\n",
  )
  .unwrap();
  let resp = call_tool(
    tmp.path(),
    "callees",
    serde_json::json!({"target": "hub", "limit": 2, "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert_eq!(doc["total"], 3, "true pre-cap total: {text}");
  assert_eq!(doc["truncated"], true, "{text}");
  assert_eq!(
    doc["matches"].as_array().map(|m| m.len()),
    Some(2),
    "display capped at limit: {text}"
  );
}

#[test]
fn mcp_json_partial_miss_carries_missing_paths() {
  // JSON responses can't prepend a note; the unresolved originals ride
  // as a machine-readable `missing_paths` field instead, for map and
  // the digest alias alike.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(tmp.path().join("lib.rs"), "pub fn f() {}\n").unwrap();
  for tool in ["map", "digest"] {
    let resp = call_tool(
      tmp.path(),
      tool,
      serde_json::json!({"paths": ["lib.rs", "/nope/gone.rs"], "json": true}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "partial miss is a qualified success: {resp}");
    let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
    assert_eq!(
      doc["missing_paths"],
      serde_json::json!(["/nope/gone.rs"]),
      "{tool} payload must name the unresolved input: {text}"
    );
    assert_eq!(
      doc["files"].as_array().map(|f| f.len()),
      Some(1),
      "the resolved path still renders: {text}"
    );
  }

  // Fully-resolved requests keep the untouched payload — no field.
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["lib.rs"], "json": true}),
  );
  let (_, _, text) = result_of(&resp);
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert!(
    doc.get("missing_paths").is_none(),
    "no phantom field when everything resolved: {text}"
  );
}

#[test]
fn mcp_depth_cutoff_reports_the_frontier_on_every_walk() {
  // MCP has no stderr channel, so the note the CLI prints there rides in
  // the response text instead — and the JSON form carries the flag (#32).
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path();
  std::fs::write(
    root.join("Cargo.toml"),
    "[package]\nname=\"x\"\nversion=\"0.0.0\"\nedition=\"2021\"\n",
  )
  .unwrap();
  std::fs::create_dir_all(root.join("src")).unwrap();
  std::fs::write(
    root.join("src/lib.rs"),
    "pub mod a;\npub mod b;\npub mod c;\n",
  )
  .unwrap();
  std::fs::write(
    root.join("src/a.rs"),
    "use crate::b::B;\npub struct A(pub B);\n",
  )
  .unwrap();
  std::fs::write(
    root.join("src/b.rs"),
    "use crate::c::C;\npub struct B(pub C);\n",
  )
  .unwrap();
  std::fs::write(root.join("src/c.rs"), "pub struct C;\n").unwrap();

  for (tool, file) in [("deps", "src/a.rs"), ("reverse_deps", "src/c.rs")] {
    let resp = call_tool(
      root,
      tool,
      serde_json::json!({"file": file, "depth": 1, "json": true, "rebuild": true}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{resp}");
    let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
    assert_eq!(doc["frontier_truncated"], true, "{tool}: {text}");

    let resp = call_tool(root, tool, serde_json::json!({"file": file, "depth": 1}));
    let (_, _, text) = result_of(&resp);
    assert!(
      text.contains("raise --depth"),
      "{tool} text mode must carry the note: {text}"
    );
  }
}

#[test]
fn mcp_impact_depth_cutoff_reports_the_frontier() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("lib.rs"),
    "pub fn target() {}\npub fn c1() { target(); }\npub fn c2() { c1(); }\npub fn c3() { c2(); }\n",
  )
  .unwrap();

  let resp = call_tool(
    tmp.path(),
    "impact",
    serde_json::json!({"target": "target", "depth": 2, "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert_eq!(doc["impacts"][0]["frontier_truncated"], true, "{text}");

  let resp = call_tool(
    tmp.path(),
    "impact",
    serde_json::json!({"target": "target", "depth": 2}),
  );
  let (_, _, text) = result_of(&resp);
  assert!(text.contains("raise --depth"), "{text}");
}

/// Fills `dir` with enough declarations that a `map` of it clears the 25 KB
/// hint threshold several times over.
fn oversized_fixture(dir: &std::path::Path) {
  for f in 0..20 {
    let mut src = String::new();
    for i in 0..60 {
      src.push_str(&format!(
        "pub fn generated_function_{f}_{i}(argument: usize) -> usize {{ argument }}\n"
      ));
    }
    std::fs::write(dir.join(format!("file_{f}.rs")), src).unwrap();
  }
}

#[test]
fn mcp_map_oversized_directory_carries_the_digest_hint() {
  // #35 on the MCP surface: no stderr to put a note on, so the hint rides
  // the response, and it names a tool call rather than a shell command.
  let tmp = tempfile::tempdir().unwrap();
  oversized_fixture(tmp.path());
  let resp = call_tool(tmp.path(), "map", serde_json::json!({"paths": ["."]}));
  let (_, is_error, text) = result_of(&resp);
  assert!(
    !is_error,
    "a hint qualifies an answer, it does not reject it: {resp}"
  );
  assert!(
    text.starts_with("# hint:") && text.contains("`map` tool"),
    "expected a leading digest hint: {}",
    &text[..text.len().min(200)]
  );
}

#[test]
fn mcp_map_json_carries_the_hint_as_a_field() {
  // A prepended line would break the parser on the other end, so JSON
  // takes the hint the way it takes missing_paths.
  let tmp = tempfile::tempdir().unwrap();
  oversized_fixture(tmp.path());
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["."], "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value =
    serde_json::from_str(text).expect("payload must stay parseable JSON");
  assert_eq!(doc["schema"], "ast-bro.map.v1");
  assert!(
    doc["hint"]
      .as_str()
      .is_some_and(|h| h.contains("`map` tool")),
    "expected a hint field: {}",
    &text[..text.len().min(200)]
  );
}

#[test]
fn mcp_digest_tool_stays_quiet_but_an_inflated_call_does_not() {
  // The digest answer is the resolved axes, not the tool that was called.
  let tmp = tempfile::tempdir().unwrap();
  oversized_fixture(tmp.path());
  let quiet = call_tool(tmp.path(), "digest", serde_json::json!({"paths": ["."]}));
  let (_, _, quiet_text) = result_of(&quiet);
  assert!(
    !quiet_text.contains("# hint:"),
    "the digest answer must not point at itself: {}",
    &quiet_text[..quiet_text.len().min(200)]
  );
  let inflated = call_tool(
    tmp.path(),
    "digest",
    serde_json::json!({"paths": ["."], "include_private": true, "include_fields": true}),
  );
  let (_, _, inflated_text) = result_of(&inflated);
  assert!(
    inflated_text.starts_with("# hint:"),
    "an inflated digest call is not the digest answer: {}",
    &inflated_text[..inflated_text.len().min(200)]
  );
}

#[test]
fn mcp_map_of_a_single_file_stays_quiet_however_large() {
  // Size alone is not the trigger. This file clears the threshold on its
  // own, and one file is what `map` is for at any size.
  let tmp = tempfile::tempdir().unwrap();
  let mut src = String::new();
  for i in 0..800 {
    src.push_str(&format!(
      "pub fn generated_function_{i}(argument: usize) -> usize {{ argument }}\n"
    ));
  }
  std::fs::write(tmp.path().join("one_big_file.rs"), src).unwrap();
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["one_big_file.rs"]}),
  );
  let (_, _, text) = result_of(&resp);
  assert!(
    text.len() > 25_000,
    "fixture must exceed the threshold, got {} bytes",
    text.len()
  );
  assert!(
    !text.contains("# hint:"),
    "one file has nothing smaller to point at: {}",
    &text[..text.len().min(200)]
  );
}

#[test]
fn mcp_hint_carries_the_call_s_own_arguments() {
  // The suggestion replaces the call it qualifies, so naming only the tool
  // would answer a different question — the same defect the CLI hint had
  // when it dropped --glob.
  let tmp = tempfile::tempdir().unwrap();
  oversized_fixture(tmp.path());
  let resp = call_tool(
    tmp.path(),
    "map",
    serde_json::json!({"paths": ["."], "glob": "*.rs", "max_members": 3}),
  );
  let (_, _, text) = result_of(&resp);
  let hint = text.lines().next().unwrap_or("");
  assert!(hint.starts_with("# hint:"), "{text}");
  assert!(
    hint.contains("\"glob\":\"*.rs\""),
    "the caller's glob must survive into the suggestion: {hint}"
  );
  assert!(
    hint.contains("\"max_members\":3"),
    "a tighter cap must not be loosened to 8: {hint}"
  );
}

#[test]
fn mcp_directory_holding_one_file_stays_quiet() {
  // The case maintainer fix #2 changed: one file is one file however it
  // was reached, so "multi-file answer" must not be printed.
  let tmp = tempfile::tempdir().unwrap();
  let mut src = String::new();
  for i in 0..800 {
    src.push_str(&format!(
      "pub fn generated_function_{i}(argument: usize) -> usize {{ argument }}\n"
    ));
  }
  std::fs::write(tmp.path().join("only.rs"), src).unwrap();
  let resp = call_tool(tmp.path(), "map", serde_json::json!({"paths": ["."]}));
  let (_, _, text) = result_of(&resp);
  assert!(
    text.len() > 25_000,
    "fixture must exceed the threshold, got {} bytes",
    text.len()
  );
  assert!(
    !text.contains("# hint:"),
    "one file in a directory is still one file: {}",
    &text[..text.len().min(200)]
  );
}

#[test]
fn mcp_following_the_suggestion_lands_on_a_quiet_call() {
  // The suggestion's contract is that it is the digest answer, so sending
  // it back must not produce a second hint. The call names many paths on
  // purpose: an argument object that omits any of them is not a call the
  // tool accepts, and an object is what an agent copies whole.
  let tmp = tempfile::tempdir().unwrap();
  oversized_fixture(tmp.path());
  let named: Vec<String> = (0..20).map(|f| format!("file_{f}.rs")).collect();
  let resp = call_tool(tmp.path(), "map", serde_json::json!({"paths": named}));
  let (_, _, text) = result_of(&resp);
  let hint = text.lines().next().expect("hint line");
  let args: serde_json::Value = serde_json::from_str(
    &hint[hint.find('{').expect("argument object")..=hint.rfind('}').expect("argument object")],
  )
  .expect("the suggested arguments must parse");
  let again = call_tool(tmp.path(), "map", args);
  let (_, is_error, followed) = result_of(&again);
  assert!(!is_error, "the suggested call must be accepted: {again}");
  assert!(
    !followed.contains("# hint:"),
    "following the suggestion must settle: {}",
    &followed[..followed.len().min(200)]
  );
}

/// The `[group]` marker is documented in README.md and SKILL.md, neither
/// of which an MCP client receives. `tools/list` is the only place a
/// client learns what a marker in `map`'s output means, so the sentence
/// has to live there too — and say the same thing, or the two drift.
#[test]
fn mcp_map_description_explains_the_group_marker() {
  let tmp = tempfile::tempdir().unwrap();
  let tools = list_tools(tmp.path());
  let desc = tools["result"]["tools"]
    .as_array()
    .expect("tools array")
    .iter()
    .find(|t| t["name"] == "map")
    .expect("map tool")["description"]
    .as_str()
    .expect("description");

  // What must not drift is the operational half — which JSON field holds
  // a block's comment, and that a member's own stays in `docs`. Asserting
  // those facts rather than a byte-identical passage leaves each surface
  // free to spell `--json` and `json: true` its own way, does not care
  // where in the description the passage sits, and cannot be satisfied by
  // a truncation that keeps the opening clause.
  let skill = std::fs::read_to_string(
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/ast-bro/SKILL.md"),
  )
  .unwrap();
  for (surface, text) in [
    ("the MCP map description", desc),
    ("SKILL.md", skill.as_str()),
  ] {
    for needle in [
      "A `[group]` line is a comment on the enclosing block, not on the symbol below it",
      "not as that member's own",
      "the exception is a type in a `type ( … )` block",
      "`group`",
      "start_line",
      "end_line",
      "`docs`",
      "projected.docs: false",
    ] {
      assert!(
        text.contains(needle),
        "{surface} no longer states {needle:?}, so an agent reading it \
                 cannot tell a block's comment from a member's:\n{text}"
      );
    }
  }
}

/// Drive `ast-bro mcp` with initialize + `tools/list`, mirroring
/// `call_tool`'s bounded wait and id-based response selection.
fn list_tools(dir: &std::path::Path) -> serde_json::Value {
  let mut child = Command::new(bin())
    .arg("mcp")
    .current_dir(dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn mcp server");
  {
    let stdin = child.stdin.as_mut().expect("stdin");
    writeln!(
      stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    )
    .unwrap();
    writeln!(
      stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    )
    .unwrap();
  }
  let (tx, rx) = std::sync::mpsc::channel();
  std::thread::spawn(move || {
    let _ = tx.send(child.wait_with_output());
  });
  let out = rx
    .recv_timeout(Duration::from_secs(30))
    .expect("mcp server did not exit within 30s (hung on EOF?)")
    .expect("mcp output");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  let stderr = String::from_utf8_lossy(&out.stderr);
  stdout
    .lines()
    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .find(|v| v["id"] == 2)
    .unwrap_or_else(|| panic!("no tools/list response; stdout:\n{stdout}\nstderr:\n{stderr}"))
}

/// `no_fields` drops the same kinds over MCP as it does on the CLI.
///
/// The CLI-side regression test covers the text and JSON renderers; this is
/// the third route to the same predicate, and the one with its own option
/// plumbing in `mcp/tools.rs`. A `MapArgs` / `DigestArgs` field wired to the
/// wrong flag would leave both other renderers correct and this one silently
/// answering the old way.
#[test]
fn mcp_no_fields_drops_properties_and_events_too() {
  let tmp = tempfile::tempdir().unwrap();
  let f = tmp.path().join("W.cs");
  std::fs::write(
        &f,
        "public class W {\n    public int Count;\n    public string Name { get; set; }\n    public event EventHandler Changed;\n    public void Go() {}\n}\n",
    )
    .unwrap();
  let path = f.to_str().unwrap();

  for (tool, args) in [
    (
      "map",
      serde_json::json!({"paths": [path], "no_fields": true}),
    ),
    ("digest", serde_json::json!({"paths": [path]})),
  ] {
    let (_, is_error, text) = {
      let resp = call_tool(tmp.path(), tool, args);
      let r = result_of(&resp);
      (r.0.clone(), r.1, r.2.to_string())
    };
    assert!(!is_error, "{tool} rejected the call: {text}");
    for hidden in ["Count", "Name", "Changed"] {
      assert!(
        !text.contains(hidden),
        "{tool} over MCP still shows the field-like member `{hidden}`:\n{text}"
      );
    }
    assert!(
      text.contains("Go"),
      "{tool} dropped the method too:\n{text}"
    );
  }

  // And the opt-in restores them, so this is a projection rather than a
  // parse gap on the MCP path.
  let resp = call_tool(
    tmp.path(),
    "digest",
    serde_json::json!({"paths": [path], "include_fields": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "digest --include-fields rejected: {text}");
  for back in ["Count", "Name", "Changed"] {
    assert!(
      text.contains(back),
      "include_fields must restore `{back}` over MCP:\n{text}"
    );
  }
}

/// `rebuild` is not in the `callers` schema, and a client that still sends it
/// gets the answer it gets without the key.
#[test]
fn mcp_callers_ignores_a_rebuild_key() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("lib.rs"),
    "pub fn caller() { callee(); }\npub fn callee() {}\n",
  )
  .unwrap();
  let plain = call_tool(
    tmp.path(),
    "callers",
    serde_json::json!({"target": "callee"}),
  );
  let with_key = call_tool(
    tmp.path(),
    "callers",
    serde_json::json!({"target": "callee", "rebuild": true}),
  );
  let (_, is_error, text) = result_of(&with_key);
  assert!(!is_error, "callers rejected `rebuild: true`: {with_key}");
  assert!(text.contains("caller"), "callers lost its row: {text}");
  assert_eq!(
    text,
    result_of(&plain).2,
    "callers with and without `rebuild`"
  );
}

/// One `ast-bro mcp` kept open across calls, as an agent's session is.
struct Session {
  child: std::process::Child,
  stdin: std::process::ChildStdin,
  stdout: std::io::BufReader<std::process::ChildStdout>,
  next: u64,
}

impl Session {
  fn start(dir: &std::path::Path) -> Self {
    let mut child = Command::new(bin())
      .arg("mcp")
      .current_dir(dir)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .spawn()
      .expect("spawn mcp server");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = std::io::BufReader::new(child.stdout.take().expect("stdout"));
    let mut s = Session {
      child,
      stdin,
      stdout,
      next: 1,
    };
    s.request("initialize", serde_json::json!({}));
    s
  }

  fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
    use std::io::BufRead;
    let id = self.next;
    self.next += 1;
    writeln!(
      self.stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    )
    .unwrap();
    let mut line = String::new();
    loop {
      line.clear();
      assert!(
        self.stdout.read_line(&mut line).unwrap() > 0,
        "server exited"
      );
      let v: serde_json::Value = serde_json::from_str(&line).expect("JSON-RPC line");
      if v["id"] == id {
        return v;
      }
    }
  }

  fn callers(&mut self, target: &str) -> String {
    let v = self.request(
      "tools/call",
      serde_json::json!({"name": "callers", "arguments": {"target": target}}),
    );
    v["result"]["content"][0]["text"]
      .as_str()
      .unwrap_or_default()
      .to_string()
  }
}

impl Drop for Session {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

/// `caller.py` calls `pct`, `zeta.py` defines it, `unrelated.py` is there to
/// edit. An empty `.git` keeps the project root, and the cache, in `dir`.
fn pct_fixture() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("caller.py"),
    "def run():\n    return pct(1)\n",
  )
  .unwrap();
  std::fs::write(dir.path().join("zeta.py"), "def pct(n):\n    return n\n").unwrap();
  std::fs::write(
    dir.path().join("unrelated.py"),
    "def noop():\n    return 0\n",
  )
  .unwrap();
  dir
}

fn cli_callers(dir: &std::path::Path, extra: &[&str]) -> String {
  let out = Command::new(bin())
    .args(["callers", "pct", "."])
    .args(extra)
    .current_dir(dir)
    .output()
    .expect("run ast-bro");
  String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn mcp_session_picks_up_a_rebuild_instead_of_writing_over_it() {
  // A session saved its own updates over whatever another process had
  // written since it loaded: after a terminal `--rebuild`, the session's
  // next update put its old graph back (#164). The old graph here differs
  // from a cold build because an update keeps a stale `Exact` edge (#91).
  let dir = pct_fixture();
  let root = dir.path();
  let mut s = Session::start(root);
  assert!(s.callers("pct").contains("caller.py::run"));
  std::fs::write(root.join("alpha.py"), "def pct(n):\n    return n * 2\n").unwrap();
  s.callers("pct");
  let rebuilt = cli_callers(root, &["--rebuild"]);
  assert!(rebuilt.contains("(Ambiguous)"), "{rebuilt}");
  std::fs::write(root.join("unrelated.py"), "def noop():\n    return 1\n").unwrap();
  let session = s.callers("pct");
  assert_eq!(
    session.trim_end(),
    rebuilt.trim_end(),
    "the session kept its own graph over the rebuild"
  );
  assert_eq!(
    cli_callers(root, &[]),
    rebuilt,
    "the session wrote its graph over the rebuild"
  );
}

#[test]
fn mcp_session_builds_afresh_after_its_cache_is_deleted() {
  // `rm -rf .ast-bro` under a live session: its next update wrote the stale
  // graph it held back to disk (#164).
  let dir = pct_fixture();
  let root = dir.path();
  let mut s = Session::start(root);
  s.callers("pct");
  std::fs::write(root.join("alpha.py"), "def pct(n):\n    return n * 2\n").unwrap();
  s.callers("pct");
  std::fs::remove_dir_all(root.join(".ast-bro")).unwrap();
  std::fs::write(root.join("unrelated.py"), "def noop():\n    return 1\n").unwrap();
  let session = s.callers("pct");
  let cached = cli_callers(root, &[]);
  let cold = cli_callers(root, &["--rebuild"]);
  assert_eq!(
    session.trim_end(),
    cold.trim_end(),
    "the session kept its stale graph"
  );
  assert_eq!(cached, cold, "the session wrote its stale graph back");
}

#[test]
fn a_cache_written_by_a_newer_version_is_left_alone() {
  // A session started before an upgrade replaced the new binary's cache on
  // every update, and the new binary rebuilt it from scratch on every call
  // (#164). This binary must not replace a newer one's cache either.
  let dir = pct_fixture();
  let root = dir.path();
  let before = cli_callers(root, &[]);
  let path = root.join(".ast-bro/deps/graph.bin");
  let ours = env!("CARGO_PKG_VERSION");
  let newer: String = ours
    .chars()
    .map(|c| if c.is_ascii_digit() { '9' } else { c })
    .collect();
  assert_ne!(ours, newer, "this test needs a version below {newer}");
  let mut bytes = std::fs::read(&path).unwrap();
  let at = bytes
    .windows(ours.len())
    .position(|w| w == ours.as_bytes())
    .expect("version string in graph.bin");
  bytes[at..at + ours.len()].copy_from_slice(newer.as_bytes());
  std::fs::write(&path, &bytes).unwrap();
  assert_eq!(cli_callers(root, &[]), before);
  assert_eq!(
    std::fs::read(&path).unwrap(),
    bytes,
    "a newer version's graph.bin was replaced"
  );
}

#[test]
fn mcp_context_carries_the_ambiguity_note_in_the_response() {
  // MCP has no stderr a client reads (#192): when the target matches more
  // than one symbol, text mode leads with the note and JSON lists the
  // candidates, the reported one first.
  let tmp = tempfile::tempdir().unwrap();
  std::fs::create_dir(tmp.path().join(".git")).unwrap();
  std::fs::write(tmp.path().join("a.py"), "def run():\n    return 1\n").unwrap();
  std::fs::write(tmp.path().join("b.py"), "def run():\n    return 2\n").unwrap();

  let resp = call_tool(tmp.path(), "context", serde_json::json!({"target": "run"}));
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(
    text.starts_with("# note: 'run' matched 2 symbols; showing '"),
    "{text}"
  );

  let resp = call_tool(
    tmp.path(),
    "context",
    serde_json::json!({"target": "run", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  let candidates = doc["candidates"].as_array().expect("candidates listed");
  assert_eq!(candidates.len(), 2, "{text}");
  assert_eq!(
    candidates[0]["qualified_name"], doc["report"]["symbol"],
    "{text}"
  );
  assert_eq!(candidates[0]["kind"], "callable", "{text}");
  assert_eq!(doc["candidates_total"], 2, "{text}");
  assert_eq!(doc["candidates_truncated"], false, "{text}");
}

#[test]
fn mcp_context_caps_the_candidate_list_and_keeps_the_count() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::create_dir(tmp.path().join(".git")).unwrap();
  for i in 0..30 {
    std::fs::write(
      tmp.path().join(format!("m{i}.py")),
      "def run():\n    return 1\n",
    )
    .unwrap();
  }
  let resp = call_tool(
    tmp.path(),
    "context",
    serde_json::json!({"target": "run", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert_eq!(
    doc["candidates"].as_array().map(Vec::len),
    Some(25),
    "{text}"
  );
  assert_eq!(doc["candidates_total"], 30, "{text}");
  assert_eq!(doc["candidates_truncated"], true, "{text}");
}

#[test]
fn mcp_context_of_a_unique_target_has_no_note() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::create_dir(tmp.path().join(".git")).unwrap();
  std::fs::write(tmp.path().join("a.py"), "def run():\n    return 1\n").unwrap();
  let resp = call_tool(tmp.path(), "context", serde_json::json!({"target": "run"}));
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(text.contains("def run():"), "{text}");
  assert!(!text.starts_with("# note"), "{text}");
  let resp = call_tool(
    tmp.path(),
    "context",
    serde_json::json!({"target": "run", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert!(doc.get("candidates").is_none(), "{text}");
}

/// Two Rust functions named `parse`, each calling a helper of its own that
/// calls a leaf, and a loader calling each.
fn two_parsers_fixture() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::create_dir(dir.path().join("src")).unwrap();
  std::fs::write(
    dir.path().join("Cargo.toml"),
    "[package]\nname = \"p\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/lib.rs"),
    "pub mod json;\npub mod toml;\n\
     pub fn load_json() -> i32 { json::parse() }\n\
     pub fn load_toml() -> i32 { toml::parse() }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/json.rs"),
    "pub fn parse() -> i32 { j_helper() }\nfn j_helper() -> i32 { j_leaf() }\nfn j_leaf() -> i32 { 1 }\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("src/toml.rs"),
    "pub fn parse() -> i32 { t_helper() }\nfn t_helper() -> i32 { t_leaf() }\nfn t_leaf() -> i32 { 2 }\n",
  )
  .unwrap();
  dir
}

#[test]
fn mcp_callees_and_callers_answer_a_shared_name_per_definition() {
  // The MCP tools answer a name two functions share the way the CLI does
  // (#192): a section per definition in text, `definitions` in JSON.
  let dir = two_parsers_fixture();
  let resp = call_tool(
    dir.path(),
    "callees",
    serde_json::json!({"target": "parse"}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(
    text.starts_with("# 2 callee(s) for 'parse' across 2 definitions:\n"),
    "{text}"
  );
  let toml = &text[text
    .find("## 1 callee(s) of src/toml.rs::parse:")
    .expect("toml section")..];
  assert!(
    toml.contains("t_helper") && !toml.contains("j_helper"),
    "{text}"
  );

  let resp = call_tool(
    dir.path(),
    "callers",
    serde_json::json!({"target": "parse", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert_eq!(
    doc["definitions"],
    serde_json::json!([
      {"qn": "src/json.rs::parse", "kind": "callable", "total": 1},
      {"qn": "src/toml.rs::parse", "kind": "callable", "total": 1},
    ]),
    "{text}"
  );
  let rows = doc["matches"].as_array().unwrap();
  assert_eq!(rows.len(), 2, "{text}");
  for m in rows {
    assert_eq!(m["definition"], m["target"], "a depth-1 row: {text}");
  }

  // At depth 2 a callee row's `source` is the helper in between; its
  // `definition` still names the `parse` it leads from.
  let resp = call_tool(
    dir.path(),
    "callees",
    serde_json::json!({"target": "parse", "depth": 2, "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  let rows = doc["matches"].as_array().unwrap();
  assert_eq!(rows.len(), 4, "{text}");
  for (helper, parse) in [
    ("src/json.rs::j_helper", "src/json.rs::parse"),
    ("src/toml.rs::t_helper", "src/toml.rs::parse"),
  ] {
    let row = rows
      .iter()
      .find(|m| m["source"] == helper)
      .unwrap_or_else(|| panic!("no row from {helper}: {text}"));
    assert_eq!(row["definition"], parse, "{text}");
  }
}

#[test]
fn mcp_callees_names_each_class_a_shared_name_matched() {
  // Every definition the header counts is named, each class by its own
  // type section now that MCP renders those (#97), as the CLI does.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("a.ts"),
    "export class Foo {\n  run(): number { return 1; }\n}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("b.ts"),
    "export class Foo {\n  stop(): number { return 2; }\n}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("app.ts"),
    "import { Foo } from './a';\nimport { Foo as Bar } from './b';\n\
     export function make(): number { new Foo(); new Bar(); return 1; }\n",
  )
  .unwrap();
  let resp = call_tool(dir.path(), "callees", serde_json::json!({"target": "Foo"}));
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(text.contains("across 2 definitions"), "{text}");
  for class in [
    "## class a.ts::Foo has no ancestors in this project.",
    "## class b.ts::Foo has no ancestors in this project.",
  ] {
    assert!(text.contains(class), "{class}: {text}");
  }
  assert_eq!(text, cli_stdout(dir.path(), &["callees", "Foo", "."]));
}

/// The CLI's stdout for `args`, run in `dir`.
fn cli_stdout(dir: &std::path::Path, args: &[&str]) -> String {
  let out = Command::new(bin())
    .args(args)
    .current_dir(dir)
    .env("NO_COLOR", "1")
    .output()
    .expect("run cli");
  String::from_utf8(out.stdout).expect("utf8")
}

/// #97's fixture: an interface, a class implementing it, a construction.
fn shapes_fixture() -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::create_dir(dir.path().join("src")).unwrap();
  std::fs::write(
    dir.path().join("src/shapes.ts"),
    "interface Shape { area(): number; }
     export class Circle implements Shape {
  area() { return 1; }
}
     export function mk() { return new Circle(); }
",
  )
  .unwrap();
  dir
}

#[test]
fn mcp_callers_and_callees_answer_a_type_as_the_cli_does() {
  // MCP used to walk every match as a function, so a type answered
  // `# 0 caller(s)` (#97). It now goes through the CLI's own collection.
  let dir = shapes_fixture();
  for (tool, target, expect) in [
    (
      "callers",
      "Shape",
      "## 1 implementation(s) of interface Shape:",
    ),
    ("callers", "Circle", "## 1 construction(s) of class Circle:"),
    ("callees", "Circle", "ancestor(s) of class Circle"),
  ] {
    let resp = call_tool(dir.path(), tool, serde_json::json!({"target": target}));
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{tool} {target}: {resp}");
    assert!(text.contains(expect), "{tool} {target}: {text}");
    assert_eq!(
      text,
      cli_stdout(dir.path(), &[tool, target, "."]),
      "{tool} {target}"
    );
  }
  let resp = call_tool(
    dir.path(),
    "callers",
    serde_json::json!({"target": "Shape", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  assert_eq!(
    doc["types"][0]["implementations"][0]["qn"], "src/shapes.ts::Circle",
    "{text}"
  );
}

#[test]
fn mcp_callers_and_callees_reject_a_symbol_that_does_not_exist() {
  // "0 callers" for a name nothing declares reads as authoritative; it is a
  // rejected call, as on the CLI (exit 2) and MCP `impact` / `context`.
  let dir = shapes_fixture();
  for tool in ["callers", "callees"] {
    let resp = call_tool(dir.path(), tool, serde_json::json!({"target": "zzz_nope"}));
    let (_, is_error, text) = result_of(&resp);
    assert!(is_error, "{tool}: {resp}");
    assert!(
      text.contains("no symbol matches 'zzz_nope'"),
      "{tool}: {text}"
    );
  }
}

#[test]
fn mcp_type_answers_honour_hide_ambiguous_and_hide_external() {
  // The type groups MCP now returns take the same filters as the calls:
  // an ambiguous construction under `hide_ambiguous`, a base outside the
  // project under `hide_external`, on MCP and the CLI alike.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  for (file, body) in [
    (
      "circle.ts",
      "import { VendorBase } from 'vendor-lib';\nexport class Circle extends VendorBase {}\n",
    ),
    ("a.ts", "export class Cart { a = 1 }\n"),
    ("b.ts", "export class Cart { b = 2 }\n"),
    ("c.ts", "export function make() { return new Cart(); }\n"),
  ] {
    std::fs::write(dir.path().join(file), body).unwrap();
  }

  let resp = call_tool(
    dir.path(),
    "callers",
    serde_json::json!({"target": "Cart", "hide_ambiguous": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(!text.contains("c.ts::make"), "{text}");
  assert_eq!(
    text,
    cli_stdout(dir.path(), &["callers", "Cart", ".", "--hide-ambiguous"])
  );

  let bases = |args: serde_json::Value| {
    let resp = call_tool(dir.path(), "callees", args);
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{resp}");
    let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
    doc["types"][0]["unresolved_bases"].clone()
  };
  assert_eq!(
    bases(serde_json::json!({"target": "Circle", "json": true})),
    serde_json::json!(["VendorBase"])
  );
  assert_eq!(
    bases(serde_json::json!({"target": "Circle", "json": true, "hide_external": true})),
    serde_json::json!([])
  );
}

#[test]
fn mcp_text_carries_no_colour_whatever_the_environment() {
  // A host that launches the server with `CLICOLOR_FORCE=1` used to get
  // ANSI escapes in every text answer.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("a.py"),
    "def helper():\n    return 1\n\ndef caller():\n    return helper()\n",
  )
  .unwrap();
  let mut child = Command::new(bin())
    .arg("mcp")
    .current_dir(dir.path())
    .env_remove("NO_COLOR")
    .env("CLICOLOR_FORCE", "1")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .expect("spawn mcp server");
  {
    let stdin = child.stdin.as_mut().expect("stdin");
    writeln!(
      stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    )
    .unwrap();
    writeln!(
      stdin,
      "{}",
      serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "callers", "arguments": {"target": "helper"}}})
    )
    .unwrap();
  }
  let out = child.wait_with_output().expect("mcp output");
  let stdout = String::from_utf8(out.stdout).expect("utf8");
  let text = stdout
    .lines()
    .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    .find(|v| v["id"] == 2)
    .and_then(|v| {
      v["result"]["content"][0]["text"]
        .as_str()
        .map(str::to_string)
    })
    .unwrap_or_else(|| panic!("no callers answer: {stdout}"));
  assert!(text.contains("a.py::caller"), "{text}");
  assert!(!text.contains('\u{1b}'), "{text:?}");
}

#[test]
fn mcp_callees_text_says_when_depth_cut_the_walk() {
  // MCP `callers` prepended the `--depth` note; `callees` never did, so a
  // capped walk read as complete.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("a.py"),
    "def d():\n    return 1\n\ndef c():\n    return d()\n\ndef b():\n    return c()\n\ndef a():\n    return b()\n",
  )
  .unwrap();
  let resp = call_tool(
    dir.path(),
    "callees",
    serde_json::json!({"target": "a", "depth": 2}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(
    text.starts_with("# note: --depth 2 reached with unexplored edges beyond it"),
    "{text}"
  );
}

#[test]
fn a_capped_ancestor_walk_reports_its_frontier() {
  // A type's ancestor walk never set `frontier_truncated`, so `callees A`
  // at depth 1 read as complete with `C` still above `B`.
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("h.ts"),
    "export class C {}\nexport class B extends C {}\nexport class A extends B {}\n",
  )
  .unwrap();
  let flag = |depth: u64| {
    let resp = call_tool(
      dir.path(),
      "callees",
      serde_json::json!({"target": "A", "depth": depth, "json": true}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{resp}");
    let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
    doc["frontier_truncated"].clone()
  };
  assert_eq!(flag(1), true);
  assert_eq!(flag(2), false);
  let cli = Command::new(bin())
    .args(["callees", "A", ".", "--json"])
    .current_dir(dir.path())
    .output()
    .expect("run cli");
  let doc: serde_json::Value = serde_json::from_slice(&cli.stdout).expect("cli json");
  assert_eq!(doc["frontier_truncated"], true);
}

#[test]
fn mcp_context_kind_picks_either_half_of_a_shared_qualified_name() {
  // MCP spells `--kind` as the `kind` argument, and the note says so (#192).
  let dir = tempfile::tempdir().unwrap();
  std::fs::create_dir(dir.path().join(".git")).unwrap();
  std::fs::write(
    dir.path().join("Job.kt"),
    "package app\n\ninterface Job {\n    fun cancel()\n}\n\n\
     fun Job(): Job = object : Job {\n    override fun cancel() {}\n}\n",
  )
  .unwrap();
  std::fs::write(
    dir.path().join("Main.kt"),
    "package app\n\nfun start(): Job = Job()\n",
  )
  .unwrap();

  let resp = call_tool(dir.path(), "context", serde_json::json!({"target": "Job"}));
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  assert!(text.contains("pass kind: \"type\" to see it."), "{text}");

  let resp = call_tool(
    dir.path(),
    "context",
    serde_json::json!({"target": "Job", "kind": "type", "json": true}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(!is_error, "{resp}");
  let doc: serde_json::Value = serde_json::from_str(text).expect("payload parses");
  let target = doc["report"]["entries"]
    .as_array()
    .unwrap()
    .iter()
    .find(|e| e["label"] == "target")
    .expect("target entry");
  assert_eq!(target["kind"], "interface", "{text}");
  assert!(
    target["body"]
      .as_str()
      .is_some_and(|b| b.starts_with("interface Job")),
    "{text}"
  );

  let resp = call_tool(
    dir.path(),
    "context",
    serde_json::json!({"target": "Job", "kind": "banana"}),
  );
  let (_, is_error, text) = result_of(&resp);
  assert!(is_error, "{resp}");
  assert!(text.contains("callable"), "{text}");
}

#[test]
fn php_statement_namespaces_preserve_the_map_v1_outline() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("account.php"),
    r"<?php namespace App\Billing; class Account {}",
  )
  .unwrap();
  for tool in ["map", "digest"] {
    let resp = call_tool(
      tmp.path(),
      tool,
      serde_json::json!({"paths": ["account.php"], "json": true}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{resp}");
    let doc: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(doc["schema"], "ast-bro.map.v1");
    assert_eq!(
      doc["files"][0]["declarations"][0]["signature"],
      r"namespace App\Billing"
    );
    assert_eq!(doc["files"][0]["declarations"][0].get("children"), None);
    assert_eq!(
      doc["files"][0]["declarations"][1]["signature"],
      "class Account"
    );
  }
}

#[test]
fn mcp_show_accepts_native_namespace_spellings() {
  let tmp = tempfile::tempdir().unwrap();
  std::fs::write(
    tmp.path().join("types.cpp"),
    "namespace A::B { struct Root {}; } namespace Other::A::B { struct Root {}; }\n",
  )
  .unwrap();
  std::fs::write(
    tmp.path().join("types.php"),
    "<?php\nnamespace App\\Base;\nclass Root {}\n",
  )
  .unwrap();

  for (path, sym, want) in [
    ("types.cpp", "::A::B::Root", "A.B.Root"),
    ("types.php", r"\App\Base\Root", "App.Base.Root"),
  ] {
    let resp = call_tool(
      tmp.path(),
      "show",
      serde_json::json!({"path": path, "symbols": [sym], "json": true}),
    );
    let (_, is_error, text) = result_of(&resp);
    assert!(!is_error, "{sym}: {resp}");
    let doc: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(doc["total"], 1, "{sym}: {doc}");
    assert_eq!(
      doc["files"][0]["matches"][0]["qualified_name"], want,
      "{sym}: {doc}"
    );
  }
}
