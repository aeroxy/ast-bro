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

pub fn run_callers_text(
  target: &str,
  root: &Path,
  depth: usize,
  limit: usize,
  include_ambiguous: bool,
  json: bool,
) -> Result<String, String> {
  use crate::calls::{render, traverse};

  let promoted = load_calls_graph(root)?;
  let calls = promoted
    .calls
    .as_ref()
    .ok_or_else(|| "call graph unavailable".to_string())?;
  let qns = crate::calls::cli_helpers::resolve_target_qns(calls, target);
  let marks = crate::test_marks::TestMarks::new(calls);
  // One section per matched definition, as on the CLI (#192).
  let mut groups = Vec::new();
  let mut frontier_truncated = false;
  for qn in &qns {
    // Walk unbounded so the header carries the true total; `--limit`
    // trims the display (issue #32). Filter inside the traversal so
    // dropped ambiguous edges don't consume the limit.
    let info = traverse::callers_info(calls, qn, depth.max(1), crate::UNLIMITED, |e| {
      include_ambiguous || !matches!(e.confidence, crate::calls::graph::Confidence::Ambiguous)
    });
    frontier_truncated |= info.frontier_truncated;
    let mut rows = info.hits;
    traverse::production_first(&mut rows, &marks);
    groups.push(render::DefinitionRows {
      qn: qn.clone(),
      of_type: crate::calls::cli_helpers::stands_for_type(calls, qn),
      total: rows.len(),
      rows,
    });
  }
  let total = groups.iter().map(|g| g.total).sum();
  let sections: Vec<(usize, usize)> = groups
    .iter()
    .map(|g| traverse::production_split(&g.rows, &marks))
    .collect();
  for (g, kept) in groups
    .iter_mut()
    .zip(traverse::share_budget(&sections, limit))
  {
    g.rows.truncate(kept);
  }
  // Same unattributed-edge policy as the CLI path (issue #31), through
  // the one shared constructor so the two surfaces cannot drift. MCP has
  // no stderr channel, so when `include_ambiguous` is off the hidden
  // count is prepended to the response text instead of printed as a note
  // — silently dropping it would make "0 callers" read as authoritative.
  let facts = render::UnattributedFacts::collect(calls, &qns, include_ambiguous, limit, &|_| true);
  let hidden_note = facts
    .hidden_note(target, "include_ambiguous: false")
    .map(|n| format!("{n}\n"))
    .unwrap_or_default();
  let unattributed = facts.view();
  let trunc = render::Truncation {
    total,
    frontier_truncated,
  };
  if json {
    Ok(render::render_callers_json(
      target,
      depth.max(1),
      &groups,
      &[],
      &unattributed,
      &trunc,
      true,
    ))
  } else {
    // Same note as the CLI's stderr line, through the same helper so the
    // two can't drift. MCP's one channel is the response text.
    let frontier_note = render::frontier_note(depth, frontier_truncated)
      .map(|n| format!("{n}\n"))
      .unwrap_or_default();
    Ok(format!(
      "{}{}{}",
      frontier_note,
      hidden_note,
      render::render_callers_text(target, &groups, &[], &unattributed, &trunc)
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
    crate::calls::trace::TraceOutcome::Unresolved(missing) => Err(format!(
      "no callable symbol matches '{}' (try a more specific suffix like 'Type.method')",
      missing
    )),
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
  use crate::calls::graph::Qn;
  use crate::calls::{render, traverse};

  let promoted = load_calls_graph(root)?;
  let calls = promoted
    .calls
    .as_ref()
    .ok_or_else(|| "call graph unavailable".to_string())?;
  let qns = crate::calls::cli_helpers::resolve_target_qns(calls, target);
  // One section per matched definition through the CLI's own helper, so the
  // frontier accounting and the `hide_external` filter can't drift
  // (`ast-bro.callees.v1` promises the flag at any depth, here too).
  let mut groups = Vec::new();
  let mut frontier_truncated = false;
  for qn in &qns {
    let (rows, frontier) = traverse::callee_rows(calls, qn, depth, external);
    frontier_truncated |= frontier;
    groups.push(render::DefinitionRows {
      qn: qn.clone(),
      of_type: crate::calls::cli_helpers::stands_for_type(calls, qn),
      total: rows.len(),
      rows,
    });
  }
  let first = qns
    .first()
    .cloned()
    .unwrap_or_else(|| Qn::new(target.to_string()));
  // `limit` bounds the payload, not the walk: the total stays exact so a
  // consumer can tell a capped answer from a complete one (issue #32).
  let sections: Vec<(usize, usize)> = groups.iter().map(|g| (g.rows.len(), 0)).collect();
  let total = sections.iter().map(|(n, _)| n).sum();
  for (g, kept) in groups
    .iter_mut()
    .zip(traverse::share_budget(&sections, limit))
  {
    g.rows.truncate(kept);
  }
  if json {
    // Same renderer as the CLI, with no type groups: a consumer reading
    // `ast-bro.callees.v1` can't tell a missing key from a complete
    // answer, so `total` / `truncated` / `frontier_truncated` are always
    // present here too.
    Ok(render::render_callees_json(
      &first,
      depth.max(1),
      &groups,
      &[],
      total,
      frontier_truncated,
      true,
    ))
  } else {
    Ok(render::render_callees_text(
      target,
      &groups,
      &[],
      total,
      external,
    ))
  }
}
