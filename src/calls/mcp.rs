//! MCP-side wrappers reused by `src/mcp/tools.rs` for `callers` / `callees`
//! / `trace`.
//!
//! Each returns `Result<String, String>`: `Ok` is the response text, `Err`
//! the diagnostic the MCP layer surfaces as `isError: true` — MCP has no
//! stderr channel, and a failure encoded as a successful-looking `# error:`
//! text would read as an answer (#33 on the MCP surface).

use std::path::Path;

/// Shared prologue: the unified graph with the calls half present, or the
/// diagnostic to surface as `isError`.
fn load_calls_graph(
  root: &Path,
) -> Result<std::sync::Arc<crate::graph_cache::UnifiedGraph>, String> {
  use crate::calls::build::build_call_graph;
  use crate::graph_cache;
  let unified = graph_cache::get_or_init(root).map_err(|e| e.to_string())?;
  if unified.calls.is_some() {
    Ok(unified)
  } else {
    graph_cache::promote_calls(root, |g| build_call_graph(root, &g.deps)).map_err(|e| e.to_string())
  }
}

/// The tools that find a symbol when nothing has the name (#68).
const WHERE_TO_LOOK: &str = "`map` lists what a file declares, `search` finds code by what it does";

/// A target that matches nothing is a rejected call, not "0 callers": MCP's
/// one error channel is `isError`, worded alike by every tool that takes a
/// symbol (#97).
/// The near misses go on a line of their own (#297), as the CLI's hint
/// puts them.
pub fn no_symbol(target: &str, near: &crate::near_miss::Suggestions) -> String {
  let mut msg = format!("# note: no symbol matches '{target}' ({WHERE_TO_LOOK}).");
  if let Some(line) = near.line() {
    msg.push('\n');
    msg.push_str(&line);
  }
  msg
}

/// [`no_symbol`] for a target of `callers` or `impact`, which can be known
/// and still be nothing a call reaches.
pub fn no_call_target(calls: &crate::calls::graph::CallGraph, target: &str) -> String {
  match crate::calls::cli_helpers::never_called(calls, target) {
    Some(reason) => format!("# note: {reason}; `callees` lists the calls it makes."),
    None => no_symbol(
      target,
      &crate::calls::cli_helpers::near_misses(calls, target, false, |_| true),
    ),
  }
}

pub fn run_callers_text(
  target: &str,
  root: &Path,
  depth: usize,
  limit: usize,
  include_ambiguous: bool,
  json: bool,
) -> Result<String, String> {
  use crate::calls::render;

  let promoted = load_calls_graph(root)?;
  let calls = promoted
    .calls
    .as_ref()
    .ok_or_else(|| "call graph unavailable".to_string())?;
  let candidates = crate::calls::cli_helpers::resolve_call_targets(calls, target);
  if candidates.is_empty() {
    return Err(no_call_target(calls, target));
  }
  // The CLI's own collection, so a type target gets its implementation and
  // construction groups here too (#97). `tests` / `exclude_tests` are not
  // MCP arguments yet (#58).
  let answer = crate::calls::cli::collect_callers(
    calls,
    &promoted.deps,
    &candidates,
    &crate::calls::cli::CallersQuery {
      depth,
      limit,
      include_ambiguous,
      tests: false,
      exclude_tests: false,
    },
  );
  // Same unattributed-edge policy as the CLI path (issue #31), through
  // the one shared constructor so the two surfaces cannot drift. MCP has
  // no stderr channel, so when `include_ambiguous` is off the hidden
  // count is prepended to the response text instead of printed as a note
  // — silently dropping it would make "0 callers" read as authoritative.
  let hidden_note = answer
    .unattributed
    .hidden_note(target, "include_ambiguous: false")
    .map(|n| format!("{n}\n"))
    .unwrap_or_default();
  let unattributed = answer.unattributed.view();
  if json {
    Ok(render::render_callers_json(
      target,
      depth.max(1),
      &answer.groups,
      &answer.type_groups,
      &unattributed,
      &answer.trunc,
      true,
    ))
  } else {
    // Same note as the CLI's stderr line, through the same helper so the
    // two can't drift. MCP's one channel is the response text.
    let frontier_note = render::frontier_note(depth, answer.trunc.frontier_truncated)
      .map(|n| format!("{n}\n"))
      .unwrap_or_default();
    Ok(format!(
      "{}{}{}",
      frontier_note,
      hidden_note,
      render::render_callers_text(
        target,
        &answer.groups,
        &answer.type_groups,
        &unattributed,
        &answer.trunc
      )
    ))
  }
}

pub fn run_trace_text(
  from: &str,
  to: &str,
  root: &Path,
  depth: usize,
  json: bool,
) -> Result<String, String> {
  use crate::calls::trace::render_trace;

  let promoted = load_calls_graph(root)?;
  let calls = promoted
    .calls
    .as_ref()
    .ok_or_else(|| "call graph unavailable".to_string())?;
  let (out, outcome) = render_trace(calls, root, from, to, depth.max(1), json, false);
  match outcome {
    // An endpoint that matches no symbol is a rejected call, not an
    // answer — the CLI exits 2 (#36), and MCP's one error channel is
    // `isError`, same as `map`/`digest` missing-input handling.
    crate::calls::trace::TraceOutcome::Unresolved(missing) => {
      let mut msg = format!("no callable symbol matches '{missing}' ({WHERE_TO_LOOK})");
      let near = crate::calls::cli_helpers::near_misses(calls, &missing, true, |t| {
        t.kind == crate::calls::cli_helpers::SymbolKind::Callable
      });
      if let Some(line) = near.line() {
        msg.push('\n');
        msg.push_str(&line);
      }
      Err(msg)
    }
    _ => Ok(out),
  }
}

pub fn run_callees_text(
  target: &str,
  root: &Path,
  depth: usize,
  limit: usize,
  external: bool,
  json: bool,
) -> Result<String, String> {
  use crate::calls::render;

  let promoted = load_calls_graph(root)?;
  let calls = promoted
    .calls
    .as_ref()
    .ok_or_else(|| "call graph unavailable".to_string())?;
  let candidates = crate::calls::cli_helpers::resolve_target_full(calls, target);
  if candidates.is_empty() {
    let near = crate::calls::cli_helpers::near_misses(calls, target, true, |_| true);
    return Err(no_symbol(target, &near));
  }
  // The CLI's own collection, so a type target gets its ancestors here too
  // (#97), with the same frontier accounting and `hide_external` filter.
  // `limit` bounds the payload, not the walk: the total stays exact so a
  // consumer can tell a capped answer from a complete one (issue #32).
  let crate::calls::cli::CalleesAnswer {
    groups,
    type_groups,
    total,
    frontier_truncated,
    ..
  } = crate::calls::cli::collect_callees(calls, &candidates, depth, limit, external);
  let first = candidates[0].qn.clone();
  if json {
    // Same renderer as the CLI: a consumer reading `ast-bro.callees.v1`
    // can't tell a missing key from a complete answer, so `total` /
    // `truncated` / `frontier_truncated` are always present here too.
    Ok(render::render_callees_json(
      &first,
      depth.max(1),
      &groups,
      &type_groups,
      total,
      frontier_truncated,
      true,
    ))
  } else {
    // Same note as the CLI's stderr line; MCP's one channel is the text.
    let frontier_note = render::frontier_note(depth, frontier_truncated)
      .map(|n| format!("{n}\n"))
      .unwrap_or_default();
    Ok(format!(
      "{}{}",
      frontier_note,
      render::render_callees_text(target, &groups, &type_groups, total, external)
    ))
  }
}
