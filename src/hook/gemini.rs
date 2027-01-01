//! Gemini CLI hook protocol shim.
//!
//! Gemini's BeforeTool event JSON shape per the official docs:
//!   { "tool_name": "read_file",
//!     "tool_input": { "file_path": "...", "start_line": ..., "end_line": ... } }
//! Older versions sent `absolute_path`, `offset` and `limit` (#337).
//!
//! `BeforeTool` fires before the read, so a map can only reach the model
//! through a refusal — see [`Channel::Deny`] and `super::io`.

use std::path::PathBuf;

use serde::Deserialize;

use super::decide::DecideOpts;
use super::event::{from_cwd, Channel, ToolCallEvent};
use super::io::{dispatch, emit_pass_through, read_stdin};

#[derive(Debug, Deserialize)]
struct InputEvent {
  tool_name: String,
  #[serde(default)]
  cwd: Option<PathBuf>,
  #[serde(default)]
  tool_input: ToolInput,
}

#[derive(Debug, Default, Deserialize)]
struct ToolInput {
  #[serde(default, alias = "absolute_path")]
  file_path: Option<PathBuf>,
  #[serde(default, alias = "offset")]
  start_line: Option<u64>,
  #[serde(default, alias = "limit")]
  end_line: Option<u64>,
}

pub fn run(opts: DecideOpts) -> i32 {
  let buf = match read_stdin() {
    Ok(b) => b,
    Err(_) => return emit_pass_through(),
  };
  let event: InputEvent = match serde_json::from_str(&buf) {
    Ok(e) => e,
    Err(e) => {
      eprintln!("ast-bro hook: bad stdin json: {}", e);
      return emit_pass_through();
    }
  };
  // decide() keys on "Read"; Gemini sends "read_file".
  let tool_name = if event.tool_name == "read_file" {
    "Read".to_string()
  } else {
    event.tool_name
  };
  let path = event.tool_input.file_path;
  dispatch(
    ToolCallEvent {
      tool_name,
      file_path: path.map(|p| from_cwd(event.cwd.as_deref(), p)),
      has_offset_or_limit: event.tool_input.start_line.is_some()
        || event.tool_input.end_line.is_some(),
      workspace: event.cwd,
    },
    &opts,
    Channel::Deny,
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn input_event_parses_gemini_shape() {
    for (path, range) in [("file_path", "end_line"), ("absolute_path", "limit")] {
      let input = format!(r#"{{"{path}":"/x/a.rs","{range}":9}}"#);
      let json = format!(r#"{{"tool_name":"read_file","tool_input":{input}}}"#);
      let e: InputEvent = serde_json::from_str(&json).unwrap();
      assert_eq!(e.tool_name, "read_file");
      assert_eq!(e.tool_input.file_path, Some(PathBuf::from("/x/a.rs")));
      assert_eq!(e.tool_input.end_line, Some(9));
    }
  }
}
