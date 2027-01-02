//! BFS traversal of a `CallGraph` for `callers` and `callees`.
//!
//! Mirrors `src/deps/traverse.rs` shape so the rendering code stays
//! symmetric. Both directions traverse over `CallEdge`s.

use crate::calls::cli_helpers::is_function;
use crate::calls::graph::{CallEdge, CallGraph, CallTarget, Confidence, Qn};
use crate::deps::DepGraph;
use crate::UNLIMITED;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

#[derive(Debug, Clone)]
pub struct CallHit {
  pub depth: usize,
  /// The first of the calls that this row stands for.
  pub edge: CallEdge,
  /// The line of each of them, in order.
  pub lines: Vec<u32>,
}

impl CallHit {
  pub fn new(depth: usize, edge: CallEdge) -> Self {
    let lines = vec![edge.line];
    CallHit { depth, edge, lines }
  }

  /// Adds another call of the same target, by the same function and as sure.
  fn add_line(&mut self, line: u32) {
    if let Err(at) = self.lines.binary_search(&line) {
      self.lines.insert(at, line);
      self.edge.line = self.lines[0];
    }
  }

  /// Adds the calls that `other` stands for, by the same function. The row is as sure as the
  /// surest of them.
  pub fn merge(&mut self, mut other: CallHit) {
    if other.edge.confidence < self.edge.confidence {
      std::mem::swap(self, &mut other);
    }
    other.lines.iter().for_each(|line| self.add_line(*line));
  }
}

/// A traversal plus the fact an agent can't otherwise see: whether the
/// walk stopped because the graph ended, or because `--depth` cut it off
/// while reachable edges remained (issue #32).
#[derive(Debug, Clone)]
pub struct TraversalInfo {
  pub hits: Vec<CallHit>,
  /// True when at least one node at the depth cutoff still had
  /// unexplored outgoing edges.
  pub frontier_truncated: bool,
}

/// Puts the production callers ahead of the test ones, each group in the
/// order it came in. A display cut by `--limit` then keeps the production
/// callers rather than whichever files sort first: with `__tests__/` before
/// `src/`, a capped answer showed tests alone and read as if nothing else
/// called the symbol (#191). Totals are taken before the cut, so they are
/// unaffected.
pub fn production_first(hits: &mut [CallHit], marks: &crate::test_marks::TestMarks) {
  hits.sort_by_cached_key(|h| marks.is_test(&h.edge.file, &h.edge.source));
}

/// How many rows of a list sorted by `production_first` are production and
/// how many are test, the input `share_budget` takes.
pub fn production_split(hits: &[CallHit], marks: &crate::test_marks::TestMarks) -> (usize, usize) {
  let production = hits
    .iter()
    .take_while(|h| !marks.is_test(&h.edge.file, &h.edge.source))
    .count();
  (production, hits.len() - production)
}

/// Splits a `--limit` display budget across the sections of one answer, each
/// given as its (production, test) row counts. Production rows of every
/// section go first, in section order, then test rows with what is left, so
/// a test row in one section cannot take the slot of a production row in a
/// later one (#191). Returns how many rows each section keeps; a section
/// with no test rows, `(n, 0)`, simply fills in order.
pub fn share_budget(sections: &[(usize, usize)], limit: usize) -> Vec<usize> {
  let mut remaining = limit;
  let mut keep = vec![0usize; sections.len()];
  for pass in 0..2 {
    for (i, (production, test)) in sections.iter().enumerate() {
      let available = if pass == 0 { *production } else { *test };
      let take = available.min(remaining);
      keep[i] += take;
      remaining -= take;
    }
  }
  keep
}

/// One definition's rows for `callees`: its direct callees at `--depth 1`, a
/// walk deeper, and whether `--depth` stopped a walk that had edges left.
/// Shared by the CLI and MCP so the two can't drift.
pub fn callee_rows(
  graph: &CallGraph,
  start: &Qn,
  depth: usize,
  include_external: bool,
) -> (Vec<CallEdge>, bool) {
  let (mut edges, frontier_truncated) = if depth <= 1 {
    // The one-hop fast path must still report the frontier: a resolved
    // direct callee with outgoing calls of its own means --depth 1 stopped
    // a walk that had edges left. JSON consumers read this flag at any
    // depth, and under --hide-external only visible continuations count.
    let edges = callees_one_hop(graph, start);
    let frontier = one_hop_frontier(graph, &edges, include_external);
    (edges, frontier)
  } else {
    let info = callees_info(graph, start, depth, include_external);
    let edges = info.hits.into_iter().map(|h| h.edge).collect();
    (edges, info.frontier_truncated)
  };
  // `--hide-external` narrows the *query*, so it applies before any
  // counting: otherwise the text header, the stderr note and the JSON
  // `total` each describe a slightly different population (PR #38 review).
  if !include_external {
    edges.retain(|e| matches!(e.target, CallTarget::Resolved(_)));
  }
  (edges, frontier_truncated)
}

/// Forward — what does `start` call (transitively, deduped by target qn).
pub fn callees(graph: &CallGraph, start: &Qn, max_depth: usize) -> Vec<CallHit> {
  callees_info(graph, start, max_depth, true).hits
}

/// `callees` + frontier reporting. `include_external` is the query's own
/// `--hide-external` setting, applied *here* rather than by filtering the
/// hits afterwards: an external callee that the caller will not display is
/// not evidence of a truncated frontier either, and filtering after the walk
/// leaves the flag claiming there is more to see when raising `--depth` would
/// show nothing.
pub fn callees_info(
  graph: &CallGraph,
  start: &Qn,
  max_depth: usize,
  include_external: bool,
) -> TraversalInfo {
  let edges_at = |qn: &Qn| out_edges(graph, qn);
  bfs(
    start,
    max_depth,
    UNLIMITED,
    false,
    |qn| {
      edges_at(qn)
        .into_iter()
        .map(|e| {
          // External/bare edges are emitted but carry no node to
          // recurse into (`None`); resolved targets are both
          // emitted and expanded.
          let next = match &e.target {
            CallTarget::Resolved(t) => Some(t.clone()),
            _ => None,
          };
          (next, e)
        })
        .collect()
    },
    move |e| include_external || matches!(e.target, CallTarget::Resolved(_)),
  )
}

/// Does a one-hop callee list leave a frontier behind? `--depth 1` stopped a
/// walk that had somewhere to go only when a resolved direct callee has an
/// outgoing edge that would be *visible*: with `--hide-external`, external
/// and bare continuations are not "more to see", so claiming a frontier
/// would make the raise-`--depth` hint a lie. Shared by the CLI and MCP
/// one-hop fast paths so the two can't drift.
pub fn one_hop_frontier(graph: &CallGraph, edges: &[CallEdge], include_external: bool) -> bool {
  edges.iter().any(|e| match &e.target {
    CallTarget::Resolved(t) => graph.forward.get(t).is_some_and(|out| {
      out
        .iter()
        .any(|next| include_external || matches!(next.target, CallTarget::Resolved(_)))
    }),
    _ => false,
  })
}

/// Reverse — who calls `start` (transitively).
pub fn callers<F: Fn(&CallEdge) -> bool>(
  graph: &CallGraph,
  start: &Qn,
  max_depth: usize,
  limit: usize,
  predicate: F,
) -> Vec<CallHit> {
  callers_info(graph, start, max_depth, limit, predicate).hits
}

/// `callers` + frontier reporting. A function that calls `start` has a row with every line
/// on which it does, and another one for calls that are less sure.
pub fn callers_info<F: Fn(&CallEdge) -> bool>(
  graph: &CallGraph,
  start: &Qn,
  max_depth: usize,
  limit: usize,
  predicate: F,
) -> TraversalInfo {
  let mut info = bfs(
    start,
    max_depth,
    limit,
    true,
    |qn| {
      graph
        .callers_of(qn)
        .map(|e| (Some(e.source.clone()), e.clone()))
        .collect()
    },
    &predicate,
  );
  // A function that calls itself is one of its callers (#190). Where that is not
  // sure, it mostly hands the call on to another object: `self.sock.close()` in
  // `close` (#168).
  let own = graph.callers_of(start).filter(|e| e.source == *start);
  let own = own.filter(|e| e.confidence == Confidence::Exact && predicate(e));
  let recursion = own.fold(None, |row: Option<CallHit>, e| {
    let mut row = row.unwrap_or_else(|| CallHit::new(1, e.clone()));
    row.add_line(e.line);
    Some(row)
  });
  info.hits.splice(0..0, recursion);
  info
}

/// Multi-source reverse BFS: one pass over the graph for a batch of
/// `(seed, base_depth)` pairs, reporting each caller once at its minimum
/// total depth (`base_depth` + distance from that seed). Equivalent to
/// running `callers` from every seed and keeping the min-depth hit per
/// node — but without re-walking the shared upstream cone once per seed,
/// which made `impact` on widely-constructed types quadratic-ish. Seeds
/// themselves are never reported; `max_total_depth` caps the walk.
pub fn callers_multi<F: Fn(&CallEdge) -> bool>(
  graph: &CallGraph,
  seeds: &[(Qn, usize)],
  max_total_depth: usize,
  predicate: F,
) -> TraversalInfo {
  // Depth buckets, not one FIFO. A single queue is only depth-monotonic
  // when every entry in it is within one depth of the next, which sorted
  // seeds alone don't give: seeds at depth 2 and depth 5 make the queue
  // pop the 5 before the 3s discovered under the 2, so a node reachable
  // both ways gets `seen` (and reported) at 6 instead of 3 — the wrong
  // depth, and dropped entirely if that exceeds `max_total_depth`. A map
  // keyed by depth pops in nondecreasing order whatever the spread, which
  // is what makes "first visit = minimum total depth" true.
  let mut seen: HashSet<Qn> = HashSet::new();
  let mut reported: HashSet<Qn> = HashSet::new();
  let mut pending: BTreeMap<usize, Vec<Qn>> = BTreeMap::new();
  let mut sorted: Vec<&(Qn, usize)> = seeds.iter().collect();
  // Sorted so a qn seeded twice keeps its lower depth (`seen` admits the
  // first one it sees).
  sorted.sort_by_key(|(_, d)| *d);
  for (qn, depth) in sorted {
    if *depth < max_total_depth && seen.insert(qn.clone()) {
      pending.entry(*depth).or_default().push(qn.clone());
    }
    reported.insert(qn.clone());
  }
  let mut out = Vec::new();
  // Nodes the cap stopped us at, checked for leftover edges once `seen` is
  // final — checking mid-walk would make the answer depend on pop order.
  // Seeds already at (or past) the cap never entered `pending` above, so
  // they belong in the same bucket: their own callers are exactly the edges
  // the cap kept us from walking.
  let mut at_cutoff: Vec<Qn> = seeds
    .iter()
    .filter(|(_, d)| *d >= max_total_depth)
    .map(|(qn, _)| qn.clone())
    .collect();
  while let Some((depth, batch)) = pending.pop_first() {
    if depth >= max_total_depth {
      at_cutoff.extend(batch);
      continue;
    }
    for cur in batch {
      for e in graph.callers_of(&cur) {
        let next = e.source.clone();
        let first_visit = seen.insert(next.clone());
        // `reported` dedups output separately from traversal, so a
        // node first reached via a predicate-rejected edge can still
        // be reported when a later qualifying edge points at it.
        if predicate(e) && !reported.contains(&next) {
          reported.insert(next.clone());
          out.push(CallHit::new(depth + 1, e.clone()));
        }
        if first_visit {
          pending.entry(depth + 1).or_default().push(next);
        }
      }
    }
  }
  // Same rule as the single-source BFS: only an edge into a node the walk
  // never visited is "more to see" (#32). Predicate-rejected edges count,
  // since a filtered node can still lead to a qualifying one deeper. A
  // seed at the cap was never walked but is already in the answer.
  seen.extend(seeds.iter().map(|(qn, _)| qn.clone()));
  let frontier_truncated = at_cutoff
    .iter()
    .any(|qn| graph.callers_of(qn).any(|e| !seen.contains(&e.source)));
  TraversalInfo {
    hits: out,
    frontier_truncated,
  }
}

/// How many project symbols declare the terminal name of `targets` — the
/// breadth an unattributed edge naming that name is ambiguous across. One
/// means the name discriminates: an edge naming it can only have meant this
/// symbol (or something outside the project). Nine (`new` in this repo) or
/// thirty-nine (`close` in pgjdbc) means it names all of them equally, i.e.
/// none of them in particular. Only declarers in the target's language
/// family count, as only a call from that family is listed (issue #96). A
/// type that a plain call builds shares its name with the other such types.
pub fn name_declarers(graph: &CallGraph, targets: &[Qn]) -> usize {
  use crate::calls::resolve::{can_reach, qn_lang};
  let built = |q: &Qn| graph.types.get(q).is_some_and(|m| m.by_call);
  targets
    .iter()
    .map(|q| {
      let lang = qn_lang(q);
      let functions = graph.symbol_table.get(q.name()).into_iter().flatten();
      let types = graph.type_by_name.get(q.name()).into_iter().flatten();
      let types = types.filter(|d| built(q) && built(d) && d.name() == q.name());
      let all: HashSet<&Qn> = functions.chain(types).collect();
      all
        .into_iter()
        .filter(|d| can_reach(lang, d))
        .count()
        .max(1)
    })
    .max()
    .unwrap_or(0)
}

/// Terminal segment of a receiver as written at the call site, with the
/// language's separators normalized the way pass A normalizes them
/// (`Foo\Bar::m()`, `a.b.C.m()`, `a::b::C::m()` all yield `C`).
fn receiver_tail(recv: &str) -> &str {
  let recv = recv.trim();
  recv.rsplit(['\\', '.', ':']).next().unwrap_or(recv)
}

/// Enclosing-scope segment of a qn (`a/b.rs::Foo::method` → `Foo`), or
/// `None` for a free function whose only scope is the file.
fn enclosing_scope(qn: &Qn) -> Option<&str> {
  let s = qn.as_str();
  let name_start = s.rfind("::")?;
  let scope = &s[..name_start];
  match scope.rfind("::") {
    Some(i) => Some(&scope[i + 2..]),
    // Only the file segment is left — a free function has no type scope.
    None => None,
  }
}

/// Bare edges that *name* one of `targets` but were never attributed to a
/// node, so the reverse index (and therefore the `callers` BFS) can't see
/// them. An edge counts when a target qn survives in its candidate set,
/// or — for candidate-less bare edges — when the raw callee name matches a
/// target's terminal name. Dropping these silently makes `callers` report
/// a rename as cheaper than it is (issue #31).
///
/// The name test alone is far too generous: candidate sets are keyed on the
/// bare name, so every `Vec::new()` in the tree carries `CliError::new`
/// among its candidates. Two things narrow it without inventing type
/// inference:
///
///  1. **Receiver check** (here) — reuse pass A's rule: a receiver naming a
///     project type other than the target's own says the call site meant
///     that other type, so it is not evidence about the target.
///  2. **Discrimination gate** (`name_declarers`, applied by this
///     function's callers) — when many project symbols share the name, the
///     whole list is evidence about all of them and the display degrades to
///     a one-line count.
///
/// Results are ordered by evidence strength (narrowest candidate set first),
/// so a capped sample keeps the rows worth triaging.
///
/// A type that a plain call builds has possible callers of its name too, less
/// those whose import names something else (`deps`).
pub fn unattributed_callers(graph: &CallGraph, deps: &DepGraph, targets: &[Qn]) -> Vec<CallEdge> {
  use crate::calls::graph::CallTarget;
  let target_set: HashSet<&Qn> = targets.iter().collect();
  let names: HashSet<&str> = targets.iter().map(|q| q.name()).collect();
  let scopes: HashSet<&str> = targets.iter().filter_map(enclosing_scope).collect();
  let modules: HashSet<String> = targets
    .iter()
    .map(crate::calls::elixir::module_of)
    .collect();
  // Edges share their candidate lists, so each is searched once.
  let mut searched: HashMap<*const Qn, bool> = HashMap::new();
  let mut out: Vec<CallEdge> = Vec::new();
  for edges in graph.forward.values() {
    for e in edges {
      let CallTarget::Bare(name) = &e.target else {
        continue;
      };
      // A call of a value, whatever its name.
      if e.receiver_scope == crate::core::ReceiverScope::Own {
        continue;
      }
      let lang = crate::deps::resolver::Lang::from_path(&e.file);
      // A Go literal is no call of a function: unresolved, it names one of
      // its candidate types, whose constructions list it, or no project
      // type at all.
      if crate::calls::go::is_literal(lang, e.kind) {
        continue;
      }
      let hit = if e.candidates.is_empty() {
        // Not a call whose receiver's type ruled every method out (#277).
        // Only a target the call's language can reach (issue #96), no
        // method for a call that reaches none without a receiver (#167),
        // and no other file's function with internal linkage (#172).
        names.contains(name.as_str()) && !e.ruled_out_by_type && {
          targets.iter().any(|t| {
            t.name() == name
              && crate::calls::resolve::can_reach(lang, t)
              && crate::calls::resolve::admits_by_method_rule(
                lang,
                e.receiver.as_deref(),
                graph.callable_meta.get(t),
              )
              && crate::calls::resolve::admits_by_linkage(
                &crate::calls::resolve::Linked::of(e),
                graph.callable_meta.get(t),
              )
              && (is_function(graph, t)
                || e.kind != crate::calls::graph::CallKindCompat::Macro
                  && !crate::calls::construct::is_ruled_out(e, t, deps))
          })
        }
      } else {
        *searched
          .entry(e.candidates.as_ptr())
          .or_insert_with(|| e.candidates.iter().any(|c| target_set.contains(c)))
      };
      let is_meant = |t: &Qn| !crate::calls::resolve::is_below_super(e, t);
      if hit && targets.iter().any(is_meant) && receiver_admits(graph, e, &scopes, &modules) {
        out.push(e.clone());
      }
    }
  }
  // Cached key: `ambiguity_breadth` is a symbol-table lookup, and a plain
  // `sort_by` would pay it twice per comparison (O(n log n) lookups) on a
  // list that can run to four figures for a name like `new`.
  out.sort_by_cached_key(|e| {
    (
      ambiguity_breadth(graph, e),
      e.file.clone(),
      e.line,
      e.source.clone(),
    )
  });
  // One row per source location, independent of the breadth ordering:
  // same-location edges with different breadths are not adjacent after
  // the sort above (breadth groups first), so an adjacency dedup could
  // miss them. The seen-set retain keeps the first — lowest-breadth,
  // i.e. strongest — occurrence.
  let mut seen: HashSet<(std::path::PathBuf, u32, Qn)> = HashSet::new();
  out.retain(|e| seen.insert((e.file.clone(), e.line, e.source.clone())));
  out
}

/// Can this call site's receiver still be one of the targets' enclosing
/// types? `true` whenever the receiver leaves that open — self-like
/// receivers, absent receivers, and receivers whose type we cannot know (a
/// local, a parameter, an external type) all stay in. Only a receiver that
/// *names a project type* different from the target's scope is rejected,
/// which is pass A's rule applied one layer later. Rejecting on any
/// unmatched receiver name would drop the real `connection.close()` sites
/// along with the noise. An Elixir module receiver is compared whole, as
/// Elixir types are keyed by their full module name.
fn receiver_admits(
  graph: &CallGraph,
  e: &CallEdge,
  target_scopes: &HashSet<&str>,
  target_modules: &HashSet<String>,
) -> bool {
  use crate::calls::resolve::{qn_lang, receiver_is_self_like_for};
  let Some(recv) = e.receiver.as_deref() else {
    return true;
  };
  if receiver_is_self_like_for(qn_lang(&e.source), Some(recv)) {
    return true;
  }
  if e.receiver_scope == crate::core::ReceiverScope::Absolute
    && qn_lang(&e.source) == Some(crate::deps::resolver::Lang::Elixir)
  {
    return target_modules.contains(recv) || !graph.type_by_name.contains_key(recv);
  }
  let tail = receiver_tail(recv);
  target_scopes.contains(tail) || !graph.type_by_name.contains_key(tail)
}

/// How many project symbols an unattributed edge is spread across: its
/// candidate count when pass C left one, otherwise the number of project
/// symbols sharing the callee name in a language the call can reach. Lower
/// is stronger evidence.
fn ambiguity_breadth(graph: &CallGraph, e: &CallEdge) -> usize {
  if !e.candidates.is_empty() {
    return e.candidates.len();
  }
  let lang = crate::deps::resolver::Lang::from_path(&e.file);
  graph
    .symbol_table
    .get(e.target.name_or_raw().as_str())
    .map_or(1, |qns| {
      qns
        .iter()
        .filter(|d| crate::calls::resolve::can_reach(lang, d))
        .count()
        .max(1)
    })
}

/// All resolved + external + bare edges originating at `start`. Useful for
/// the `callees` text renderer where we want to surface unresolved targets
/// even when traversal can't recurse into them.
pub fn callees_one_hop(graph: &CallGraph, start: &Qn) -> Vec<CallEdge> {
  out_edges(graph, start)
}

/// A function's calls in source order. The graph stores them in resolution
/// order: a cold build writes a call that needed pass C after the others,
/// and an incremental update re-resolves it in place, so stored order put
/// `callees` rows out of line order and let the two builds disagree (#90).
/// The graph keeps no column, so calls on one line are ordered by the name
/// they call, then by target: the same order whichever build stored them.
fn out_edges(graph: &CallGraph, qn: &Qn) -> Vec<CallEdge> {
  let mut edges = graph.forward.get(qn).cloned().unwrap_or_default();
  edges.sort_by_cached_key(|e| (e.line, e.target.name_or_raw(), e.target.display()));
  edges
}

/// The nodes that `start` leads to, each once, at the first edge to it. With `every_line`
/// it has one row for all its calls that are as sure.
fn bfs<F, P>(
  start: &Qn,
  max_depth: usize,
  limit: usize,
  every_line: bool,
  edges_at: F,
  predicate: P,
) -> TraversalInfo
where
  F: Fn(&Qn) -> Vec<(Option<Qn>, CallEdge)>,
  P: Fn(&CallEdge) -> bool,
{
  let mut out = Vec::new();
  let mut frontier_truncated = false;
  if limit == 0 {
    return TraversalInfo {
      hits: out,
      frontier_truncated,
    };
  }
  // Two sets with different jobs: `seen` dedups *traversal* (every node is
  // expanded once, including ones whose edge the predicate rejects — a
  // test caller at depth 2 must still be reachable through a non-test
  // intermediate when filtering with --tests). `reported` dedups *output*,
  // so a node first reached via a rejected edge can still be reported
  // when a later qualifying edge points at it.
  let mut seen: HashSet<Qn> = HashSet::new();
  let mut reported: HashSet<Qn> = HashSet::new();
  // External/bare edges have no qn; dedup them by their raw callee text
  // so the same external symbol called from many nodes appears once.
  let mut reported_ext: HashSet<String> = HashSet::new();
  let mut q: VecDeque<(Qn, usize)> = VecDeque::new();
  q.push_back((start.clone(), 0));
  seen.insert(start.clone());
  reported.insert(start.clone());
  // The rows of each function found at one depth, one for all its calls that
  // are as sure (`every_line`).
  let (mut rows, mut rows_at): (HashMap<Qn, Vec<usize>>, usize) = (HashMap::new(), 0);
  while let Some((cur, depth)) = q.pop_front() {
    if depth >= max_depth {
      // The walk stopped here, not the graph: distinguish "ends at
      // the depth cap with edges left" from "the graph ends" (#32).
      // Only claim a truncated frontier when something genuinely
      // unexplored lies beyond the cap — edges pointing back at
      // already-visited nodes (or already-reported externals) are
      // not "more", and the raise---depth hint would be a lie.
      //
      // Expandable edges count whatever the predicate says: a rejected
      // edge can still lead to a qualifying node deeper (that's why
      // `callers --tests` walks through non-test intermediates). An
      // emit-only edge has no deeper side, so it only counts when it
      // would actually be emitted.
      if !frontier_truncated
        && edges_at(&cur).into_iter().any(|(next, edge)| match next {
          Some(n) => !seen.contains(&n),
          None => predicate(&edge) && !reported_ext.contains(&edge.target.name_or_raw()),
        })
      {
        frontier_truncated = true;
      }
      continue;
    }
    if rows_at != depth {
      rows.clear();
      rows_at = depth;
    }
    for (next, edge) in edges_at(&cur) {
      let Some(next) = next else {
        // Emit-only edge (external/bare callee) — nothing to expand.
        if predicate(&edge) && reported_ext.insert(edge.target.name_or_raw()) {
          out.push(CallHit::new(depth + 1, edge));
          if out.len() >= limit {
            return TraversalInfo {
              hits: out,
              frontier_truncated,
            };
          }
        }
        continue;
      };
      let first_visit = seen.insert(next.clone());
      let here = rows.entry(next.clone()).or_default();
      let as_sure = |row: &&usize| every_line && out[**row].edge.confidence == edge.confidence;
      if !predicate(&edge) {
        // It is walked, and not reported.
      } else if let Some(row) = here.iter().find(as_sure) {
        out[*row].add_line(edge.line);
      } else if reported.insert(next.clone()) || every_line && !here.is_empty() {
        here.push(out.len());
        out.push(CallHit::new(depth + 1, edge));
        if out.len() >= limit {
          return TraversalInfo {
            hits: out,
            frontier_truncated,
          };
        }
      }
      if first_visit {
        q.push_back((next, depth + 1));
      }
    }
  }
  TraversalInfo {
    hits: out,
    frontier_truncated,
  }
}
