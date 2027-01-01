//! Claude Code hook protocol shim, for both events that can carry a map.
//!
//! Claude Code's tool-call event JSON shape:
//!   { "hook_event_name": "PostToolUse",
//!     "tool_name": "Read",
//!     "tool_input": { "file_path": "...", "offset": ..., "limit": ... } }
//!
//! `hook_event_name` picks the response channel, so one command serves an
//! entry registered under either event and `ast-bro install` can move the
//! entry without changing the command string. Response shapes live in
//! `super::io`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::decide::DecideOpts;
use super::event::{from_cwd, Channel, ToolCallEvent};
use super::io::{dispatch, emit_pass_through, read_stdin};

#[derive(Debug, Deserialize)]
struct InputEvent {
  tool_name: String,
  /// The event that fired, absent on a host too old to send it. Only
  /// `PostToolUse` can replace a delivered result and only
  /// `PostToolUseFailure` reaches a read the host rejected, so everything
  /// else — including a missing value — falls back to refusing the call.
  #[serde(default)]
  hook_event_name: Option<String>,
  /// Where Claude works now: the session's folder, one below it, or a
  /// worktree it entered.
  #[serde(default)]
  cwd: Option<PathBuf>,
  /// Pi's extension, which sends the same event, has none.
  #[serde(default)]
  session_id: Option<String>,
  #[serde(default)]
  tool_input: ToolInput,
}

#[derive(Debug, Default, Deserialize)]
struct ToolInput {
  #[serde(default)]
  file_path: Option<PathBuf>,
  #[serde(default)]
  offset: Option<u64>,
  #[serde(default)]
  limit: Option<u64>,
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
  let channel = match event.hook_event_name.as_deref() {
    Some("PostToolUse") => Channel::Replace,
    Some("PostToolUseFailure") => Channel::Augment,
    _ => Channel::Deny,
  };
  let started_in = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|d| !d.is_empty());
  let started_in = started_in.map(PathBuf::from);
  let path = event.tool_input.file_path;
  dispatch(
    ToolCallEvent {
      tool_name: event.tool_name,
      file_path: path.map(|p| from_cwd(event.cwd.as_deref(), p)),
      has_offset_or_limit: event.tool_input.offset.is_some() || event.tool_input.limit.is_some(),
      // Pi asks before no read.
      workspace: event
        .session_id
        .and(event.cwd)
        .map(|cwd| workspace(cwd, started_in)),
    },
    &opts,
    channel,
  )
}

/// The folder whose files Claude reads without asking. It is the one the
/// session started in as long as `cwd`, which follows every `cd`, is in there.
/// Claude can also move to another folder or into a worktree, mostly one below
/// that folder, and then asks before it reads the files it left. (A user's
/// `/cd` to a folder below looks like a `cd`, and counts as one.)
fn workspace(cwd: PathBuf, started_in: Option<PathBuf>) -> PathBuf {
  // A folder that is gone is in no other.
  let Ok(cwd) = cwd.canonicalize() else {
    return cwd;
  };
  let started_in = started_in.and_then(|d| d.canonicalize().ok());
  let inside = started_in.filter(|d| cwd.starts_with(d));
  let top = inside.and_then(|d| {
    let mut up = cwd.ancestors();
    up.find(|a| *a == d || is_worktree(a))
  });
  top.unwrap_or(&cwd).to_path_buf()
}

/// Whether `dir` is a linked worktree of git, and not a clone or a submodule.
fn is_worktree(dir: &Path) -> bool {
  let link = crate::file_filter::read_regular_to_string(dir.join(".git"));
  // `gitdir: /project/.git/worktrees/fix`. A submodule in there has its own
  // under `worktrees/fix/modules`.
  let parent = |l: String| Some(Path::new(l.trim_end()).parent()?.ends_with("worktrees"));
  link.ok().and_then(parent).unwrap_or_default()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn input_event_parses_minimal_shape() {
    let json = r#"{"tool_name":"Read","tool_input":{"file_path":"a.rs"}}"#;
    let e: InputEvent = serde_json::from_str(json).unwrap();
    assert_eq!(e.tool_name, "Read");
    assert_eq!(e.tool_input.file_path, Some(PathBuf::from("a.rs")));
    assert_eq!(e.hook_event_name, None);
  }

  #[test]
  fn the_workspace_is_where_claude_works_now() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (project, other) = (root.join("project"), root.join("other"));
    let worktree = project.join(".claude/worktrees/fix");
    let (clone, module) = (project.join("clone"), project.join("module"));
    let inner = worktree.join("module");
    for d in [&project.join("src"), &inner, &other, &module] {
      std::fs::create_dir_all(d).unwrap();
    }
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    let link = |dir: &Path, to: &str| {
      std::fs::write(dir.join(".git"), format!("gitdir: {to}\n")).unwrap();
    };
    link(&worktree, "/project/.git/worktrees/fix");
    link(&module, "../.git/modules/module");
    link(&inner, "/project/.git/worktrees/fix/modules/module");
    let of = |cwd: PathBuf| workspace(cwd, Some(project.clone()));
    assert_eq!(of(project.clone()), project);
    assert_eq!(of(project.join("src")), project);
    assert_eq!(of(inner), worktree);
    assert_eq!(of(clone), project);
    assert_eq!(of(module), project);
    assert_eq!(of(other.clone()), other);
    for gone in ["gone", "../gone", ".claude/worktrees/gone"] {
      assert_eq!(of(project.join(gone)), project.join(gone));
    }
    assert_eq!(workspace(project.join("src"), None), project.join("src"));
  }

  #[test]
  fn input_event_parses_hook_event_name() {
    let json = r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{}}"#;
    let e: InputEvent = serde_json::from_str(json).unwrap();
    assert_eq!(e.hook_event_name.as_deref(), Some("PostToolUse"));
  }
}
