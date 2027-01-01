use std::io::Write;
use std::process::{Command, Stdio};

use tempfile::TempDir;

fn binary() -> std::path::PathBuf {
  std::path::PathBuf::from(env!("CARGO_BIN_EXE_ast-bro"))
}

/// A file comfortably over the 200-line threshold every test here passes.
fn big_file(dir: &TempDir) -> std::path::PathBuf {
  let p = dir.path().join("big.rs");
  let mut src = String::new();
  for i in 0..300 {
    src.push_str(&format!("fn f{}() {{}}\n", i));
  }
  std::fs::write(&p, &src).unwrap();
  p
}

fn run_hook(protocol: &str, stdin: &str, args: &[&str]) -> (String, String, i32) {
  let mut cmd = Command::new(binary());
  cmd
    .arg("hook")
    .arg("--protocol")
    .arg(protocol)
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  let mut child = cmd.spawn().expect("spawn ast-bro");
  // A rejected call exits without reading its input, which can close the pipe
  // before this write (#321).
  let written = child.stdin.as_mut().unwrap().write_all(stdin.as_bytes());
  if let Err(e) = written {
    assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
  }
  let out = child.wait_with_output().unwrap();
  (
    String::from_utf8_lossy(&out.stdout).to_string(),
    String::from_utf8_lossy(&out.stderr).to_string(),
    out.status.code().unwrap_or(-1),
  )
}

#[test]
fn claude_code_pass_through_for_small_file() {
  let dir = TempDir::new().unwrap();
  let p = dir.path().join("small.rs");
  std::fs::write(&p, "fn main() {}\n").unwrap();
  let stdin = serde_json::json!({
      "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"continue\":true"), "stdout: {}", stdout);
}

#[test]
fn claude_code_substitutes_for_big_file() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"decision\":\"block\""));
  assert!(stdout.contains("ast-bro substituted"));
}

/// A `PostToolUse` event replaces the delivered result instead of refusing the
/// call, so the host reports a success and the payload has no failure to
/// disclaim (issue #34).
#[test]
fn claude_code_post_tool_use_replaces_the_result() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(
    stdout.contains(r#""hookEventName":"PostToolUse""#),
    "stdout: {}",
    stdout
  );
  assert!(
    stdout.contains(r#""updatedToolOutput""#),
    "stdout: {}",
    stdout
  );
  assert!(stdout.contains("ast-bro replaced the file contents"));
  assert!(!stdout.contains("\"decision\""), "stdout: {}", stdout);
  assert!(!stdout.contains("nothing failed"), "stdout: {}", stdout);
}

/// An entry still registered under `PreToolUse` keeps the refusal channel: the
/// read has not run there, so a map can only arrive inside a rejection.
#[test]
fn claude_code_pre_tool_use_still_denies() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(
    stdout.contains("\"decision\":\"block\""),
    "stdout: {}",
    stdout
  );
  assert!(stdout.contains("nothing failed"));
}

/// `PostToolUse` never fires for a read the host rejected, so the map has to
/// ride `PostToolUseFailure`. That event cannot replace a result, only add
/// context — which is all that is needed when the result carries no file.
#[test]
fn claude_code_post_tool_use_failure_augments_with_context() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "hook_event_name": "PostToolUseFailure", "tool_name": "Read", "tool_input": {"file_path": p},
      "error": "File content (30000 tokens) exceeds maximum allowed tokens (25000)."
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(
    stdout.contains(r#""hookEventName":"PostToolUseFailure""#),
    "stdout: {}",
    stdout
  );
  assert!(
    stdout.contains(r#""additionalContext""#),
    "stdout: {}",
    stdout
  );
  assert!(
    stdout.contains("because the Read did"),
    "stdout: {}",
    stdout
  );
  // The notice must not repeat the host's error back as a diagnosis: the shim
  // reads no error field, and the event fires for failures a retry would clear.
  assert!(!stdout.contains("exceeds maximum"), "stdout: {}", stdout);
  // No replacement field: PostToolUseFailure does not honor one, and sending
  // it anyway would claim a capability the event does not have.
  assert!(!stdout.contains("updatedToolOutput"), "stdout: {}", stdout);
  assert!(!stdout.contains("\"decision\""), "stdout: {}", stdout);
}

/// A Python file whose full map is about 94 KB, far over Claude Code's
/// 10,000-character cap on added context.
fn many_handlers(dir: &TempDir) -> std::path::PathBuf {
  let p = dir.path().join("big.py");
  let src: String = (0..2000)
    .map(|i| format!("def handler_{i}(request, context):\n    return request.value + {i}\n\n"))
    .collect();
  std::fs::write(&p, src).unwrap();
  p
}

/// Claude Code caps `additionalContext` at 10,000 characters and past that
/// hands the model a file path and a 2,000-character preview, without asking
/// it to read the file (#194). The map rode that field at up to 64 KB, so the
/// model got a few dozen declarations and never the note saying the rest
/// exists. The host counts UTF-16 code units, so that is what is counted here.
#[test]
fn claude_code_failure_context_fits_the_hosts_cap() {
  let dir = TempDir::new().unwrap();
  let p = many_handlers(&dir);
  let stdin = serde_json::json!({
      "hook_event_name": "PostToolUseFailure", "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  let v: serde_json::Value = serde_json::from_str(&stdout).expect("json");
  let context = v["hookSpecificOutput"]["additionalContext"]
    .as_str()
    .unwrap_or_else(|| panic!("no additionalContext: {stdout:.300}"));
  let chars = context.encode_utf16().count();
  assert!(chars < 10_000, "{chars} characters");
  assert!(context.contains("ast-bro map "), "{context:.300}");
  // And the note saying the map is trimmed sits inside the 2,000-character
  // preview a host would keep of a payload it cut, not at the end.
  let at = context
    .find("map trimmed to")
    .unwrap_or_else(|| panic!("no trim note: {context:.300}"));
  assert!(context[..at].encode_utf16().count() < 2_000, "note at {at}");
}

/// A refusal's reason has no such cap, and Claude Code 2.1.331 delivered a
/// 65 KB one whole, so `PreToolUse` keeps the wider budget.
#[test]
fn claude_code_pre_tool_use_keeps_the_wider_budget() {
  let dir = TempDir::new().unwrap();
  let p = many_handlers(&dir);
  let stdin = serde_json::json!({
      "hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  let v: serde_json::Value = serde_json::from_str(&stdout).expect("json");
  let reason = v["reason"].as_str().expect("a refusal carries the map");
  assert!(reason.len() > 20_000, "{} bytes", reason.len());
}

#[test]
fn claude_code_post_tool_use_passes_through_small_file() {
  let dir = TempDir::new().unwrap();
  let p = dir.path().join("small.rs");
  std::fs::write(&p, "fn main() {}\n").unwrap();
  let stdin = serde_json::json!({
      "hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"continue\":true"), "stdout: {}", stdout);
}

/// A UTF-16 script without an extension: both its shebang and its lines are
/// found (#301). One byte of `上` is that of a newline.
#[test]
fn a_utf16_script_is_answered_with_its_map() {
  let dir = TempDir::new().unwrap();
  let p = dir.path().join("deploy");
  for (code, is_long) in [("def f(): pass\n", true), ("# 上 ", false)] {
    let text = format!("\u{feff}#!/usr/bin/env python3\n{}", code.repeat(300));
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::fs::write(&p, bytes).unwrap();
    let event = serde_json::json!({"tool_name": "Read", "tool_input": {"file_path": p}});
    let (stdout, _, _) = run_hook("claude-code", &event.to_string(), &[]);
    assert_eq!(stdout.contains("def f()"), is_long, "{stdout}");
    assert_eq!(!stdout.contains("\"continue\":true"), is_long, "{stdout}");
  }
}

/// A video can have the extension of a source file. The host refuses to read a
/// large one, and its map would be junk.
#[test]
fn a_binary_file_gets_no_map() {
  let dir = TempDir::new().unwrap();
  let p = dir.path().join("clip.ts");
  std::fs::write(&p, b"G\0\xff\x10 if (a) { b(); }\n".repeat(300)).unwrap();
  for (event, args) in [
    ("PreToolUse", &[][..]),
    ("PreToolUse", &["--always"]),
    ("PostToolUseFailure", &[]),
  ] {
    let event = serde_json::json!({
      "hook_event_name": event, "tool_name": "Read", "tool_input": {"file_path": p}
    });
    let (stdout, _, _) = run_hook("claude-code", &event.to_string(), args);
    assert!(stdout.contains("\"continue\":true"), "{event}: {stdout}");
  }
}

#[test]
fn claude_code_pass_through_for_png() {
  let stdin = r#"{"tool_name":"Read","tool_input":{"file_path":"image.png"}}"#;
  let (stdout, _, code) = run_hook("claude-code", stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"continue\":true"));
}

#[test]
fn claude_code_pass_through_when_offset_set() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "tool_name": "Read", "tool_input": {"file_path": p, "offset": 10, "limit": 20}
  })
  .to_string();
  let (stdout, _, code) = run_hook("claude-code", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"continue\":true"));
}

#[test]
fn gemini_substitutes_for_big_file() {
  let dir = TempDir::new().unwrap();
  let p = big_file(&dir);
  let stdin = serde_json::json!({
      "tool_name": "read_file", "tool_input": {"absolute_path": p}
  })
  .to_string();
  let (stdout, _, code) = run_hook("gemini", &stdin, &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"decision\":\"block\""));
}

#[test]
fn bad_stdin_json_pass_through_with_warning() {
  let (stdout, stderr, code) = run_hook("claude-code", "not json", &["--min-lines", "200"]);
  assert_eq!(code, 0);
  assert!(stdout.contains("\"continue\":true"));
  assert!(stderr.contains("bad stdin json"));
}

#[test]
fn unknown_protocol_exits_nonzero() {
  let (_, stderr, code) = run_hook("zzz-not-real", "{}", &[]);
  assert_eq!(code, 2);
  assert!(stderr.contains("unknown --protocol"));
}
