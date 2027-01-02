//! Shared stdin/stdout plumbing for hook protocols.
//!
//! Pass-through is one shape everywhere: `{"continue": true}`. A substitution
//! has one shape per [`Channel`]: a `{"decision": "block"}` refusal the host
//! reports as a failed call, a `hookSpecificOutput.updatedToolOutput`
//! replacement it reports as a successful one, and a
//! `hookSpecificOutput.additionalContext` payload for a result no hook may
//! replace.
//!
//! Only the input parsing differs per host (field names, tool-name
//! normalization), which lives in the protocol shims (`claude_code.rs`,
//! `gemini.rs`).
//!
//! Assembling the payload is also what makes this the module that owns the byte
//! ceilings — [`MAX_MAP_BYTES`] and [`MAX_CONTEXT_BYTES`], the notice they reserve
//! room for, and the [`Budget`] that leaves for a map on each channel. `decide`
//! sizes maps against the budget; it does not need to know what the framing
//! costs.

use std::io::{self, Read, Write};

use serde::Serialize;

use super::decide::{decide, DecideOpts};
use super::event::{Channel, Decision, ToolCallEvent};

/// Ceiling on what the hook delivers, in bytes, notice included.
///
/// The host refuses a read at roughly 25k tokens, so answering with a payload of
/// the same order defeats the point. 64 KB is about 16k tokens: under the limit
/// the refusal was about, and above every real map measured — Apache Calcite's
/// `SqlFunctions.java`, 7771 hand-written lines and the largest map in that
/// repository, fits once doc comments and attributes are shed. What does not fit
/// is a minified bundle, whose size is declaration count rather than detail, and
/// that is what `decide::cap_map` is for.
///
/// It lives here because this is where a payload is finally assembled, and it is
/// what [`MAP_BUDGET`] is derived from: `decide` sizes a map against the budget,
/// and the notice this module wraps it in is the difference between the two.
pub(super) const MAX_MAP_BYTES: usize = 64 * 1024;

/// Ceiling on a [`Channel::Augment`] payload, notice included.
///
/// Claude Code caps a hook's `additionalContext` at 10,000 characters. Past that
/// it saves the text to a file and hands the model the path with a preview of
/// the first 2,000 characters, and it does not ask the model to read the file
/// (#194). Measured on 2.1.331: a 65 KB map on `PostToolUseFailure` reached the
/// model that way, and the trim note, then on its last line, only after the model
/// read the saved file on its own. A refusal's reason has no such cap, and the same
/// map on `PreToolUse` arrived whole, so [`MAX_MAP_BYTES`] stays the ceiling
/// there. A string's UTF-8 bytes never number fewer than the characters the host
/// counts, so a byte ceiling under the cap keeps the payload whole.
pub(super) const MAX_CONTEXT_BYTES: usize = 9_000;

/// Notice leading a [`Channel::Deny`] payload. The host renders the refusal as
/// a failed tool call, so the first line says outright that nothing failed —
/// a reader who takes the wrapper at face value abandons the answer it holds.
const DENY_NOTICE: &str = "\
# ast-bro substituted this structure map for the full Read: nothing failed.
# The map is an index, not the contents: the text inside each line range was
# not delivered. Re-read a range with offset/limit (start_line/end_line in
# Gemini CLI), or run `ast-bro show <file> <symbol>` for one entry's body.";

/// Notice leading a [`Channel::Replace`] payload. The read succeeded here, so
/// this one has no failure to disclaim and spends its words on what arrived.
const REPLACE_NOTICE: &str = "\
# ast-bro replaced the file contents with this structure map. The map is an
# index, not the contents: the text inside each line range was not delivered.
# Re-read a range with offset/limit, or `ast-bro show <file> <symbol>` for one
# entry's body.";

/// Notice leading a [`Channel::Augment`] payload.
///
/// It states only what the hook knows. The event fires for every kind of tool
/// failure and the shim reads no error field, so naming a cause or predicting
/// that a retry fails again would be a guess — and a wrong one whenever the
/// read failed for a reason a retry would clear.
const AUGMENT_NOTICE: &str = "\
# ast-bro supplies this structure map because the Read did not return the file.
# The map is an index, not the contents: the text inside each line range was
# not delivered. Read a range with offset/limit, or run
# `ast-bro show <file> <symbol>` for one entry's body.";

/// What [`payload`] adds around the notice: the blank line it puts between the
/// notice and the map, and the newline it ends with.
const SEPARATOR_BYTES: usize = 3;

/// The most a notice plus its separators can add to a map in [`payload`].
///
/// Held back from [`MAX_MAP_BYTES`] so that ceiling bounds what is delivered
/// rather than only the map inside it. Private, because that subtraction is this
/// module's business: what `decide` needs is the [`MAP_BUDGET`] it leaves.
const MAX_NOTICE_BYTES: usize = widest(
  DENY_NOTICE.len(),
  REPLACE_NOTICE.len(),
  AUGMENT_NOTICE.len(),
) + SEPARATOR_BYTES;

const fn widest(a: usize, b: usize, c: usize) -> usize {
  let ab = if a > b { a } else { b };
  if ab > c {
    ab
  } else {
    c
  }
}

/// What a map may occupy once the channel notice is accounted for.
///
/// [`payload`] prepends a notice to every map, so a map sized against
/// [`MAX_MAP_BYTES`] alone would be delivered above it.
pub(super) const MAP_BUDGET: usize = MAX_MAP_BYTES - MAX_NOTICE_BYTES;

/// What a map may occupy on [`Channel::Augment`], under [`MAX_CONTEXT_BYTES`].
pub(super) const CONTEXT_BUDGET: usize = MAX_CONTEXT_BYTES - MAX_NOTICE_BYTES;

/// What a map on one channel is sized against: the ceiling on the whole payload,
/// which a shed note names, and the room a map gets under it once the notice is
/// accounted for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Budget {
  pub ceiling: usize,
  pub map: usize,
}

/// The [`Budget`] for `channel`.
pub(super) fn budget(channel: Channel) -> Budget {
  match channel {
    Channel::Augment => Budget {
      ceiling: MAX_CONTEXT_BYTES,
      map: CONTEXT_BUDGET,
    },
    Channel::Deny | Channel::Replace => Budget {
      ceiling: MAX_MAP_BYTES,
      map: MAP_BUDGET,
    },
  }
}

#[derive(Debug, Serialize)]
struct PassThroughResponse {
  #[serde(rename = "continue")]
  cont: bool,
}

#[derive(Debug, Serialize)]
struct DenyResponse {
  decision: &'static str,
  reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplaceResponse {
  hook_specific_output: PostToolUseOutput,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PostToolUseOutput {
  hook_event_name: &'static str,
  updated_tool_output: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AugmentResponse {
  hook_specific_output: AdditionalContextOutput,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AdditionalContextOutput {
  hook_event_name: &'static str,
  additional_context: String,
}

pub fn read_stdin() -> io::Result<String> {
  let mut buf = String::new();
  io::stdin().read_to_string(&mut buf)?;
  Ok(buf)
}

pub fn dispatch(event: ToolCallEvent, opts: &DecideOpts, channel: Channel) -> i32 {
  match decide(&event, opts, channel) {
    Decision::PassThrough => emit_pass_through(),
    Decision::Substitute { map } => emit_substitute(channel, map),
  }
}

pub fn emit_pass_through() -> i32 {
  emit(&PassThroughResponse { cont: true })
}

pub fn emit_substitute(channel: Channel, map: String) -> i32 {
  let ceiling = budget(channel).ceiling;
  match channel {
    Channel::Deny => emit(&DenyResponse {
      decision: "block",
      reason: payload(DENY_NOTICE, &map, ceiling),
    }),
    Channel::Replace => emit(&ReplaceResponse {
      hook_specific_output: PostToolUseOutput {
        hook_event_name: "PostToolUse",
        updated_tool_output: payload(REPLACE_NOTICE, &map, ceiling),
      },
    }),
    Channel::Augment => emit(&AugmentResponse {
      hook_specific_output: AdditionalContextOutput {
        hook_event_name: "PostToolUseFailure",
        additional_context: payload(AUGMENT_NOTICE, &map, ceiling),
      },
    }),
  }
}

/// Puts `notice` ahead of `map`, separated by a blank line. The notice leads
/// and appears once: a duplicate at the end is noise on the tool's
/// highest-frequency output path, and a reader who has scrolled that far has
/// already decided what to do with the payload.
///
/// This is where the channel's byte ceiling is finally either kept or broken,
/// since it is the last thing that adds to a map, so the claim is checked here
/// rather than inferred from the two sizings that lead to it.
fn payload(notice: &str, map: &str, ceiling: usize) -> String {
  let out = format!("{}\n\n{}\n", notice, map);
  debug_assert!(
    out.len() <= ceiling,
    "delivered {} bytes against a {} byte ceiling",
    out.len(),
    ceiling
  );
  out
}

fn emit<T: Serialize>(response: &T) -> i32 {
  match serde_json::to_string(response) {
    Ok(json) => match writeln!(io::stdout(), "{}", json) {
      Ok(_) => 0,
      Err(e) => {
        let _ = writeln!(io::stderr(), "hook: stdout write failed: {}", e);
        1
      }
    },
    Err(e) => {
      let _ = writeln!(io::stderr(), "hook: serialization failed: {}", e);
      1
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Every channel, so a new one cannot slip past the notice tests below.
  const ALL_CHANNELS: [Channel; 3] = [Channel::Deny, Channel::Replace, Channel::Augment];

  fn notice_of(channel: Channel) -> &'static str {
    match channel {
      Channel::Deny => DENY_NOTICE,
      Channel::Replace => REPLACE_NOTICE,
      Channel::Augment => AUGMENT_NOTICE,
    }
  }

  /// A map that spends the whole budget lands exactly on the ceiling, whichever
  /// notice leads it.
  ///
  /// [`MAX_NOTICE_BYTES`] is what [`MAP_BUDGET`] holds back for this function,
  /// so a separator it adds and the constant does not count is a byte over the
  /// ceiling on every full-budget payload. Equality pins it in both directions:
  /// short, and the ceiling breaks; wide, and the map is smaller than it needed
  /// to be.
  #[test]
  fn a_full_budget_map_lands_exactly_on_the_ceiling() {
    for channel in ALL_CHANNELS {
      let Budget { ceiling, map } = budget(channel);
      let map = "x".repeat(map);
      let notice = notice_of(channel);
      let framed = payload(notice, &map, ceiling).len();
      let slack = ceiling - framed;
      assert_eq!(
        slack,
        MAX_NOTICE_BYTES - (notice.len() + SEPARATOR_BYTES),
        "{channel:?}: {framed} bytes delivered, and only the notice's own \
                 width may be under the ceiling"
      );
    }
  }

  /// The failure channel stays under Claude Code's 10,000-character cap on
  /// `additionalContext`, while the channels the host delivers whole keep the
  /// wider ceiling (#194).
  #[test]
  fn only_the_failure_channel_is_held_under_the_hosts_context_cap() {
    assert!(budget(Channel::Augment).ceiling < 10_000);
    for channel in [Channel::Deny, Channel::Replace] {
      assert_eq!(budget(channel).ceiling, MAX_MAP_BYTES, "{channel:?}");
    }
  }

  #[test]
  fn pass_through_response_serializes_with_continue_true() {
    let r = PassThroughResponse { cont: true };
    let s = serde_json::to_string(&r).unwrap();
    assert!(s.contains("\"continue\":true"));
  }

  #[test]
  fn deny_response_serializes_with_decision_block() {
    let r = DenyResponse {
      decision: "block",
      reason: "x".into(),
    };
    let s = serde_json::to_string(&r).unwrap();
    assert!(s.contains("\"decision\":\"block\""));
    assert!(s.contains("\"reason\":\"x\""));
  }

  /// The replacement rides `hookSpecificOutput.updatedToolOutput` under the
  /// host's camelCase spelling. A field the host does not recognize is
  /// ignored in silence, which shows up as the full file reaching the model.
  #[test]
  fn replace_response_serializes_with_updated_tool_output() {
    let r = ReplaceResponse {
      hook_specific_output: PostToolUseOutput {
        hook_event_name: "PostToolUse",
        updated_tool_output: "x".into(),
      },
    };
    let s = serde_json::to_string(&r).unwrap();
    assert_eq!(
      s,
      r#"{"hookSpecificOutput":{"hookEventName":"PostToolUse","updatedToolOutput":"x"}}"#
    );
  }

  /// Every channel's notice leads the payload, appears once, and names both
  /// recovery routes — a substitution the reader cannot act on is a map they
  /// will look up a second way.
  #[test]
  fn every_notice_leads_once_and_names_both_recovery_routes() {
    for channel in ALL_CHANNELS {
      let notice = notice_of(channel);
      let p = payload(notice, "# map body\nfn f() L1-2", budget(channel).ceiling);
      assert!(p.starts_with("# ast-bro "), "{channel:?}: {p}");
      assert_eq!(
        p.matches("# ast-bro ").count(),
        1,
        "{channel:?}: notice must appear exactly once:\n{p}"
      );
      for phrase in ["structure map", "offset/limit", "ast-bro show"] {
        assert!(
          p.contains(phrase),
          "{channel:?}: notice must mention '{phrase}':\n{p}"
        );
      }
      assert!(p.contains("# map body"), "{channel:?}: {p}");
    }
  }

  /// Every notice keeps its recovery command on one line.
  ///
  /// The notices are comment-prefixed and hard-wrapped, so a wrap inside the
  /// backticks puts the next line's `#` between the command's arguments: the
  /// reader copies `ast-bro show <file>` and a comment, and `show` exits 2 for
  /// a missing symbol. Nothing else in the payload would look wrong.
  #[test]
  fn every_notice_keeps_its_command_on_one_line() {
    for channel in ALL_CHANNELS {
      let notice = notice_of(channel);
      let line = notice
        .lines()
        .find(|l| l.contains("ast-bro show"))
        .unwrap_or_else(|| panic!("{channel:?}: no line names `ast-bro show`"));
      assert!(
        line.contains("ast-bro show <file> <symbol>`"),
        "{channel:?}: the command is split across lines: {line}"
      );
    }
  }

  /// Only the refusal disclaims a failure. Saying "nothing failed" on a
  /// channel that reported success invents the very failure issue #34 is
  /// about.
  #[test]
  fn only_the_deny_notice_disclaims_a_failure() {
    assert!(DENY_NOTICE.contains("nothing failed"));
    assert!(!REPLACE_NOTICE.contains("failed"));
  }

  /// The augment notice claims no cause and predicts no retry. The event
  /// fires for every kind of failure and the shim reads no error field, so
  /// either claim would be invented — and wrong whenever a retry would work.
  #[test]
  fn the_augment_notice_asserts_no_cause_and_no_prediction() {
    // Assert the claim, not where it wraps: re-wrapping the notice is a
    // legitimate edit, and `every_notice_keeps_its_command_on_one_line` is
    // the guard that a wrap must not break.
    let flowed = AUGMENT_NOTICE.replace("\n# ", " ");
    assert!(
      flowed.contains("because the Read did not return the file"),
      "{flowed}"
    );
    for invented in [
      "nothing failed",
      "same way",
      "will fail",
      "too large",
      "exceeds",
    ] {
      assert!(
        !flowed.contains(invented),
        "notice must not claim '{invented}':\n{flowed}"
      );
    }
  }

  /// `additionalContext` is the only channel `PostToolUseFailure` offers, and
  /// it must carry the host's own camelCase spelling or the map is dropped.
  #[test]
  fn augment_response_serializes_with_additional_context() {
    let r = AugmentResponse {
      hook_specific_output: AdditionalContextOutput {
        hook_event_name: "PostToolUseFailure",
        additional_context: "x".into(),
      },
    };
    let s = serde_json::to_string(&r).unwrap();
    assert_eq!(
      s,
      r#"{"hookSpecificOutput":{"hookEventName":"PostToolUseFailure","additionalContext":"x"}}"#
    );
  }
}
