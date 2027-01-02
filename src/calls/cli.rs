//! CLI handlers for `ast-bro callers` and `ast-bro callees`.
//!
//! Two resolution paths under one command surface:
//!   1. Callable targets → walk the call-edge graph (today's behaviour).
//!   2. Type targets (`trait`/`class`/`struct`/`interface`/`enum`/`record`)
//!      → return implementations + constructions (`new T()`, `T::new()`).
//!      `callees` on a type is meaningless and errors with a hint pointing
//!      at the `Type.method` form.
//!
//! When the same name resolves both ways (rare — would need a callable and
//! a type sharing a name and file), both halves are returned.

use std::path::{Path, PathBuf};

use crate::calls::cli_helpers::{
  is_function, is_member, never_called, resolve_call_targets, resolve_target_full, stands_for_type,
  ResolvedTarget, SymbolKind,
};
use crate::calls::graph::{
  same_type_space, type_key, type_key_of, CallEdge, CallGraph, CallKindCompat, CallTarget,
  Confidence, Qn,
};
use crate::calls::resolve::qn_lang;
use crate::calls::{render, traverse};
use crate::deps::DepGraph;
use crate::graph_cache;
use crate::UNLIMITED;

#[allow(clippy::too_many_arguments)]
pub fn run_callers(
  target: &str,
  path: &Path,
  depth: usize,
  limit: usize,
  include_ambiguous: bool,
  tests: bool,
  exclude_tests: bool,
  rebuild: bool,
  json: bool,
  pretty: bool,
) -> i32 {
  let (_, graph) = match graph_cache::load_for_symbol_query("callers", path, rebuild, json) {
    Ok(pair) => pair,
    Err(code) => return code,
  };
  let calls = graph.calls();

  let candidates = resolve_call_targets(calls, target);
  if candidates.is_empty() {
    let reason = never_called(calls, target);
    let near = match reason {
      Some(_) => Default::default(),
      None => crate::calls::cli_helpers::near_misses(calls, target, false, |_| true),
    };
    return crate::cli_error::no_call_target("callers", target, path, reason, &near, json);
  }
  let answer = collect_callers(
    calls,
    graph.deps(),
    &candidates,
    &CallersQuery {
      depth,
      limit,
      include_ambiguous,
      tests,
      exclude_tests,
    },
  );
  if let Some(note) = render::frontier_note(depth, answer.trunc.frontier_truncated) {
    eprintln!("{}", note);
  }
  if let Some(note) = answer.unattributed.hidden_note(target, "--hide-ambiguous") {
    eprintln!("{note}");
  }
  let unattributed = answer.unattributed.view();
  if json {
    println!(
      "{}",
      render::render_callers_json(
        target,
        depth.max(1),
        &answer.groups,
        &answer.type_groups,
        &unattributed,
        &answer.trunc,
        pretty,
      )
    );
  } else {
    print!(
      "{}",
      render::render_callers_text(
        target,
        &answer.groups,
        &answer.type_groups,
        &unattributed,
        &answer.trunc
      )
    );
  }
  0
}

/// What `callers` asks beyond the target, on either surface.
pub(crate) struct CallersQuery {
  pub depth: usize,
  pub limit: usize,
  pub include_ambiguous: bool,
  /// `--tests` / `--exclude-tests`, which only the CLI takes so far (#58).
  pub tests: bool,
  pub exclude_tests: bool,
}

/// `callers` answered, before rendering: a section per matched callable
/// definition, a group per matched type, the unresolved call sites naming
/// the target, and the truncation facts. One collection for the CLI and MCP,
/// so a type target cannot answer differently on the two (#97); each surface
/// only decides how to deliver the notes.
pub(crate) struct CallersAnswer {
  pub groups: Vec<render::DefinitionRows<traverse::CallHit>>,
  pub type_groups: Vec<TypeCallersGroup>,
  pub unattributed: render::UnattributedFacts,
  pub trunc: render::Truncation,
}

pub(crate) fn collect_callers(
  calls: &CallGraph,
  deps: &DepGraph,
  candidates: &[ResolvedTarget],
  q: &CallersQuery,
) -> CallersAnswer {
  // Test code is decided per caller, not per file: a Rust test module sits
  // in the file it tests (#186).
  let marks = crate::test_marks::TestMarks::new(calls);
  let wanted = |is_test: bool| is_test != q.exclude_tests;

  // One section per matched callable definition, so a name two functions
  // share never files a caller under the wrong one (#192).
  let mut groups: Vec<render::DefinitionRows<traverse::CallHit>> = Vec::new();
  let mut frontier_truncated = false;
  let mut type_groups: Vec<TypeCallersGroup> = Vec::new();
  for c in candidates {
    match c.kind {
      SymbolKind::Callable => {
        // Walk unbounded so the header can report the true total;
        // `--limit` trims the *display* below (issue #32).
        let info = traverse::callers_info(calls, &c.qn, q.depth.max(1), UNLIMITED, |edge| {
          if !q.include_ambiguous && matches!(edge.confidence, Confidence::Ambiguous) {
            return false;
          }
          !(q.tests || q.exclude_tests) || wanted(marks.is_test(&edge.file, &edge.source))
        });
        frontier_truncated |= info.frontier_truncated;
        let mut rows = info.hits;
        traverse::production_first(&mut rows, &marks);
        groups.push(render::DefinitionRows {
          qn: c.qn.clone(),
          of_type: stands_for_type(calls, &c.qn),
          total: rows.len(),
          rows,
        });
      }
      SymbolKind::Type => {
        let mut group = collect_type_callers(calls, &c.qn);
        // `--hide-ambiguous` drops an ambiguous construction as it drops
        // an ambiguous call above: both are call edges.
        if !q.include_ambiguous {
          group
            .constructions
            .retain(|e| !matches!(e.confidence, Confidence::Ambiguous));
        }
        // Same --tests / --exclude-tests semantics as the callable
        // hits above — implementations and constructions both
        // carry repo-relative file paths.
        if q.tests || q.exclude_tests {
          group
            .implementations
            .retain(|i| wanted(marks.is_test(&i.file, &i.qn)));
          group
            .constructions
            .retain(|e| wanted(marks.is_test(&e.file, &e.source)));
        }
        // The filters narrow the query itself; totals report the
        // post-filter truth (display truncation below leaves them
        // untouched).
        group.implementations_total = group.implementations.len();
        group.constructions_total = group.constructions.len();
        type_groups.push(group);
      }
    }
  }

  // A type constructed where it is called reaches the answer twice: through
  // its function side, which the construction targets, and among its
  // constructions, which hold every edge that resolves to it. The function
  // side keeps the deeper rows, the callers of the constructing functions
  // (#252).
  for g in groups.iter_mut().filter(|g| g.of_type) {
    g.rows.retain(|h| h.depth != 1);
    g.total = g.rows.len();
  }

  // The constructions below, before `--limit` cuts them: an unresolved one
  // (`new Foo()` in Java) is a row there, not one more possible caller.
  let listed: std::collections::HashSet<(PathBuf, u32, Qn)> = type_groups
    .iter()
    .flat_map(|g| &g.constructions)
    .map(|e| (e.file.clone(), e.line, e.source.clone()))
    .collect();

  // Combined true total across every section — callable hits plus type
  // groups — so `callers <Type> --limit N` cannot report a small total
  // while printing unbounded implementation/construction lists.
  let group_total: usize = type_groups
    .iter()
    .map(|g| g.implementations.len() + g.constructions.len())
    .sum();
  let total = groups.iter().map(|g| g.total).sum::<usize>() + group_total;
  // Every section shares the --limit display budget — each callable
  // definition's hits, then each type's implementations and constructions;
  // their true totals stay on the section. The budget goes to production
  // rows first, across all the sections in their order, and to test rows
  // only with what is left, so a test implementation cannot take the slot of
  // a production construction listed after it (#191). A type's function side
  // comes last: it holds the callers of the constructing functions, which
  // must not take the slots of the constructions themselves.
  for g in &mut type_groups {
    g.implementations
      .sort_by_cached_key(|h| marks.is_test(&h.file, &h.qn));
    g.constructions
      .sort_by_cached_key(|e| marks.is_test(&e.file, &e.source));
  }
  // Each list is sorted production first, so (production, test) counts
  // describe it whole, and keeping `p + t` of it keeps exactly those rows.
  let sections: Vec<(usize, usize)> = groups
    .iter()
    .map(|g| traverse::production_split(&g.rows, &marks))
    .chain(type_groups.iter().flat_map(|g| {
      let implementations = g
        .implementations
        .iter()
        .take_while(|h| !marks.is_test(&h.file, &h.qn))
        .count();
      let constructions = g
        .constructions
        .iter()
        .take_while(|e| !marks.is_test(&e.file, &e.source))
        .count();
      [
        (implementations, g.implementations.len() - implementations),
        (constructions, g.constructions.len() - constructions),
      ]
    }))
    .collect();
  let mut order: Vec<usize> = (0..sections.len()).collect();
  order.sort_by_key(|&i| groups.get(i).is_some_and(|g| g.of_type));
  let ranked: Vec<(usize, usize)> = order.iter().map(|&i| sections[i]).collect();
  let mut keep = vec![0; sections.len()];
  for (i, kept) in order
    .into_iter()
    .zip(traverse::share_budget(&ranked, q.limit))
  {
    keep[i] = kept;
  }
  let (callable_keep, type_keep) = keep.split_at(groups.len());
  for (g, kept) in groups.iter_mut().zip(callable_keep) {
    g.rows.truncate(*kept);
  }
  for (g, kept) in type_groups.iter_mut().zip(type_keep.chunks(2)) {
    g.implementations.truncate(kept[0]);
    g.constructions.truncate(kept[1]);
  }
  // Bare edges naming the target never enter the reverse index, so the
  // BFS above cannot count them. Surface them (or say they were hidden)
  // so the caller count is never silently low — issue #31. A type that a
  // plain call builds has them too: an unresolved `Tax(2)` may build it.
  let mut named_qns: Vec<Qn> = candidates
    .iter()
    .filter(|c| {
      let function = c.kind == SymbolKind::Callable && !stands_for_type(calls, &c.qn);
      function || calls.types.get(&c.qn).is_some_and(|m| m.by_call)
    })
    .map(|c| c.qn.clone())
    .collect();
  named_qns.dedup();
  let unattributed = render::UnattributedFacts::collect(
    calls,
    deps,
    &named_qns,
    q.include_ambiguous,
    q.limit,
    &|e| {
      let wanted = !(q.tests || q.exclude_tests) || wanted(marks.is_test(&e.file, &e.source));
      wanted && !listed.contains(&(e.file.clone(), e.line, e.source.clone()))
    },
  );

  CallersAnswer {
    groups,
    type_groups,
    unattributed,
    trunc: render::Truncation {
      total,
      frontier_truncated,
    },
  }
}

/// Display cap for the unresolved-call-site section. Small on purpose: the
/// section is a triage sample ordered by evidence strength, not a list to
/// page through — its header always carries the true total.
pub const UNATTRIBUTED_SAMPLE: usize = 25;

#[allow(clippy::too_many_arguments)]
pub fn run_callees(
  target: &str,
  path: &Path,
  depth: usize,
  limit: usize,
  external: bool,
  rebuild: bool,
  json: bool,
  pretty: bool,
) -> i32 {
  let (_root, graph) = match graph_cache::load_for_symbol_query("callees", path, rebuild, json) {
    Ok(pair) => pair,
    Err(code) => return code,
  };
  let calls = graph.calls();

  let candidates = resolve_target_full(calls, target);
  if candidates.is_empty() {
    let near = crate::calls::cli_helpers::near_misses(calls, target, true, |_| true);
    return crate::cli_error::symbol_not_found("callees", target, path, &near, json);
  }

  let CalleesAnswer {
    groups,
    type_groups,
    total,
    shown,
    frontier_truncated,
  } = collect_callees(calls, &candidates, depth, limit, external);
  if let Some(note) = render::frontier_note(depth, frontier_truncated) {
    eprintln!("{}", note);
  }
  if total > shown {
    eprintln!(
      "# note: {} callee(s) total; showing {} (raise --limit to see the rest)",
      total, shown
    );
  }

  let first = candidates
    .first()
    .map(|c| c.qn.clone())
    .unwrap_or_else(|| Qn::new(target.to_string()));
  if json {
    println!(
      "{}",
      render::render_callees_json(
        &first,
        depth.max(1),
        &groups,
        &type_groups,
        total,
        frontier_truncated,
        pretty,
      )
    );
  } else {
    print!(
      "{}",
      render::render_callees_text(target, &groups, &type_groups, total, external)
    );
  }
  0
}

/// `callees` answered, before rendering: a section per matched callable
/// definition, a group per matched type, and the counts. Shared by the CLI
/// and MCP (#97).
pub(crate) struct CalleesAnswer {
  pub groups: Vec<render::DefinitionRows<CallEdge>>,
  pub type_groups: Vec<TypeCalleesGroup>,
  pub total: usize,
  pub shown: usize,
  pub frontier_truncated: bool,
}

pub(crate) fn collect_callees(
  calls: &CallGraph,
  candidates: &[ResolvedTarget],
  depth: usize,
  limit: usize,
  external: bool,
) -> CalleesAnswer {
  // Split the candidates: callables go through normal call-edge traversal,
  // one section per definition so a callee is never filed under a function
  // that does not call it (#192); types expand into their ancestors.
  let mut groups: Vec<render::DefinitionRows<CallEdge>> = Vec::new();
  let mut frontier_truncated = false;
  let mut type_groups: Vec<TypeCalleesGroup> = Vec::new();
  for c in candidates {
    match c.kind {
      SymbolKind::Callable => {
        let (rows, frontier) = traverse::callee_rows(calls, &c.qn, depth, external);
        frontier_truncated |= frontier;
        groups.push(render::DefinitionRows {
          qn: c.qn.clone(),
          // `const Box = make()` beside `interface Box` is a variable that calls `make`.
          of_type: stands_for_type(calls, &c.qn) && !is_member(calls, &c.qn),
          total: rows.len(),
          rows,
        });
      }
      SymbolKind::Type => {
        let mut group = collect_type_callees(calls, &c.qn, depth);
        frontier_truncated |= group.frontier_truncated;
        // `--hide-external` narrows the query, so a base outside the
        // project goes in JSON as it already did in text.
        if !external {
          group.unresolved_bases.clear();
        }
        type_groups.push(group);
      }
    }
  }
  // Ancestor groups are part of the answer, so they count toward the total
  // and share the display budget — the same rule `callers <Type>` follows,
  // otherwise `truncated` in `ast-bro.callees.v1` describes only `matches`.
  // The budget fills the sections in order: each definition's callees, then
  // each type's ancestors.
  let sections: Vec<(usize, usize)> = groups
    .iter()
    .map(|g| (g.rows.len(), 0))
    .chain(type_groups.iter().map(|g| (g.ancestors.len(), 0)))
    .collect();
  let total: usize = sections.iter().map(|(n, _)| n).sum();
  let keep = traverse::share_budget(&sections, limit);
  let (callable_keep, type_keep) = keep.split_at(groups.len());
  for (g, kept) in groups.iter_mut().zip(callable_keep) {
    g.rows.truncate(*kept);
  }
  for (g, kept) in type_groups.iter_mut().zip(type_keep) {
    g.ancestors.truncate(*kept);
  }
  let shown: usize = keep.iter().sum();
  CalleesAnswer {
    groups,
    type_groups,
    total,
    shown,
    frontier_truncated,
  }
}

/// Aggregate "callers" of a type: implementations + constructions. Designed
/// to feed both the text and JSON renderers without duplicate work.
#[derive(Debug, Clone)]
pub struct TypeCallersGroup {
  pub target_qn: Qn,
  pub kind: String,
  pub implementations: Vec<ImplHit>,
  pub constructions: Vec<CallEdge>,
  /// True counts before `--limit` trimmed the display; set alongside any
  /// truncation so a capped section is never mistaken for a complete one.
  pub implementations_total: usize,
  pub constructions_total: usize,
}

/// Inverse of `TypeCallersGroup` on the *type relationship* graph: walks
/// the inheritance chain upward from the target type, returning each
/// ancestor (parent trait/class/etc.) along with the methods it declares.
/// Mirrors the CLI semantic that "callers = downstream uses, callees =
/// upstream dependencies".
#[derive(Debug, Clone)]
pub struct TypeCalleesGroup {
  pub target_qn: Qn,
  pub kind: String,
  pub ancestors: Vec<Ancestor>,
  /// `--depth` stopped the ancestor walk while a type at its edge still had
  /// a project ancestor not visited, so `frontier_truncated` covers type
  /// targets too.
  pub frontier_truncated: bool,
  /// True ancestor count before `--limit` trimmed the display — so a group
  /// capped to zero still says "3 ancestor(s)" rather than claiming the
  /// type has none.
  pub ancestors_total: usize,
  /// Bases written on the type that we couldn't resolve to a project
  /// type (stdlib traits, third-party crates). Surfaced when `--external`.
  pub unresolved_bases: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Ancestor {
  /// 1 = direct parent, 2 = grandparent, etc. Lets the renderer indent
  /// or annotate; also lets the JSON consumer reconstruct the chain.
  pub depth: usize,
  pub qn: Qn,
  pub kind: String,
  pub file: PathBuf,
  pub line: u32,
  pub methods: Vec<MethodInfo>,
}

#[derive(Debug, Clone)]
pub struct MethodInfo {
  pub qn: Qn,
  pub file: PathBuf,
  pub line: u32,
}

#[derive(Debug, Clone)]
pub struct ImplHit {
  pub qn: Qn,
  pub kind: String,
  pub file: PathBuf,
  pub line: u32,
}

pub(crate) fn collect_type_callers(calls: &CallGraph, type_qn: &Qn) -> TypeCallersGroup {
  let kind = calls
    .types
    .get(type_qn)
    .map(|m| m.kind.clone())
    .unwrap_or_else(|| "type".to_string());
  // Keyed like the bases implementors are keyed by.
  let bare = type_key_of(type_qn, &kind);

  // Implementations — qns whose `bases` contained this type's normalized
  // name. Stable order: file path, line, then qn.
  let mut implementations: Vec<ImplHit> = calls
    .implementors_of(type_qn)
    .into_iter()
    .flatten()
    .filter_map(|qn| {
      let meta = calls.types.get(qn)?;
      Some(ImplHit {
        qn: qn.clone(),
        kind: meta.kind.clone(),
        file: meta.file.clone(),
        line: meta.line,
      })
    })
    .collect();
  implementations.sort_by(|a, b| (&a.file, a.line, &a.qn).cmp(&(&b.file, b.line, &b.qn)));

  // Constructions — call edges with kind == Construct that resolve to the
  // type, or, unresolved, name it, and any call resolved to the type: a
  // language without `new` builds it with a plain one (`Tax(2)`, #324).
  // Caller-side metadata (source qn, file, line) already lives on the edge.
  let mut constructions: Vec<CallEdge> = Vec::new();
  // Built on the first call through a path that needs it.
  let scopes = std::cell::OnceCell::new();
  let outside = |e: &CallEdge| outside_the_project(calls, &scopes, e);
  // A call from another language does not name an Elixir module, nor
  // an Elixir struct another language's type (`same_type_space`).
  for edges in calls.forward.values() {
    for e in edges {
      if !matches!(e.kind, CallKindCompat::Construct) {
        // One that may build this type or another of its name is a possible
        // caller, and listed as one.
        let builds = matches!(&e.target, CallTarget::Resolved(qn) if qn == type_qn);
        if builds && !is_function(calls, type_qn) {
          constructions.push(e.clone());
        }
        continue;
      }
      // `new Tax()` of a parameter `Tax` names no type.
      let is_value = e.receiver_scope == crate::core::ReceiverScope::Own;
      if is_value || !same_type_space(&e.source, type_qn) {
        continue;
      }
      // An unresolved Go literal was already looked up in its package: it
      // names one of its candidate types, or none in the project.
      let lang = crate::deps::resolver::Lang::from_path(&e.file);
      if crate::calls::go::is_literal(lang, e.kind) && !matches!(e.target, CallTarget::Resolved(_))
      {
        if e.candidates.contains(type_qn) {
          constructions.push(e.clone());
        }
        continue;
      }
      let target_name = match &e.target {
        // A construction resolved to a type constructs that type and no
        // other of its name: a struct literal bound through an import or a
        // Go package, a TS `new`, an Elixir struct literal's module. A qn
        // that is a function too (PHP `function Foo` beside `class Foo`)
        // may have named the function, so it falls back to the name.
        CallTarget::Resolved(qn) if calls.types.contains_key(qn) && !is_function(calls, qn) => {
          if qn == type_qn {
            constructions.push(e.clone());
          }
          continue;
        }
        // A constructor (Java, C#) is named after its type.
        CallTarget::Resolved(qn) => qn.name().to_string(),
        CallTarget::External(s) | CallTarget::Bare(s) => trailing_segment(s),
      };
      if target_name == bare && !outside(e) {
        constructions.push(e.clone());
      }
    }
  }
  // Also catch any call whose *receiver* is exactly this type name.
  // Covers:
  //   - `Foo::new()` / `Foo::default()` (Rust associated-fn calls)
  //   - `Foo.parse()` (unit-struct value used as a receiver)
  //   - `Foo.staticMethod()` (static method calls in TS/Java)
  // The receiver is preserved on the edge, so this is a single string
  // comparison per edge — no additional parsing.
  for edges in calls.forward.values() {
    for e in edges {
      if matches!(e.kind, CallKindCompat::Construct) {
        continue; // already counted above
      }
      // `Promise.all()` in a file that binds no `Promise` is the runtime's.
      if e.receiver_scope == crate::core::ReceiverScope::Runtime {
        continue;
      }
      if !same_type_space(&e.source, type_qn) {
        continue;
      }
      let recv_matches = e
        .receiver
        .as_deref()
        .map(|r| trailing_segment(r) == bare)
        .unwrap_or(false);
      if recv_matches && !outside(e) {
        constructions.push(e.clone());
      }
    }
  }

  // The rows arrive in `HashMap` order. Sorting by the whole dedup key makes
  // equal rows adjacent, and the strongest confidence is the one kept.
  constructions.sort_by(|a, b| {
    (&a.file, a.line, &a.source, a.confidence).cmp(&(&b.file, b.line, &b.source, b.confidence))
  });
  constructions.dedup_by(|a, b| a.file == b.file && a.line == b.line && a.source == b.source);

  let implementations_total = implementations.len();
  let constructions_total = constructions.len();
  TypeCallersGroup {
    target_qn: type_qn.clone(),
    kind,
    implementations,
    constructions,
    implementations_total,
    constructions_total,
  }
}

/// Whether a call goes through a Rust path that starts outside the project
/// (`resolve::path_outside`): `std::io::Error::other()` neither constructs
/// nor names a project `Error`, whatever its last segment says (#145). Nor
/// does `std::default::Default::default()`, which `resolve_outside` leaves
/// unresolved beside a project `impl Default`, name a project
/// `struct Default`. `scopes` holds the names a path into the project
/// starts with, built as the cold build builds them, once, and only for a
/// `Bare` edge.
fn outside_the_project(
  calls: &CallGraph,
  scopes: &std::cell::OnceCell<crate::calls::resolve::Scopes>,
  e: &CallEdge,
) -> bool {
  if e.path_root.is_none() {
    return false;
  }
  match e.target {
    CallTarget::External(_) => return true,
    // A call bound to a project callable counts by its target, as before.
    CallTarget::Resolved(_) => return false,
    CallTarget::Bare(_) => {}
  }
  let scopes = scopes.get_or_init(|| {
    crate::calls::resolve::scope_paths(
      &calls.root,
      calls.callable_meta.keys(),
      calls
        .types
        .keys()
        .chain(&calls.namespaces)
        .chain(&calls.type_aliases),
      calls.types.iter(),
    )
  });
  crate::calls::resolve::path_outside(e.path_root.as_deref(), scopes)
}

fn trailing_segment(s: &str) -> String {
  s.rsplit("::").next().unwrap_or(s).to_string()
}

/// Walk the inheritance chain upward from `type_qn`, returning each
/// resolved ancestor with the methods it declares. Direct parents have
/// `depth = 1`, grandparents `depth = 2`, etc. Cycles (diamond inheritance
/// in C++/Scala/Python) are broken by a `visited` set keyed on qn.
///
/// Bases that don't resolve to a project-internal type are returned in
/// `unresolved_bases` so callers can surface them under `--external`.
fn collect_type_callees(calls: &CallGraph, type_qn: &Qn, max_depth: usize) -> TypeCalleesGroup {
  let kind = calls
    .types
    .get(type_qn)
    .map(|m| m.kind.clone())
    .unwrap_or_else(|| "type".to_string());

  let mut ancestors: Vec<Ancestor> = Vec::new();
  let mut unresolved_bases: Vec<String> = Vec::new();
  let mut visited: std::collections::HashSet<Qn> = std::collections::HashSet::new();
  visited.insert(type_qn.clone());

  let mut frontier: Vec<Qn> = vec![type_qn.clone()];
  let depth_cap = max_depth.max(1);
  let mut frontier_truncated = false;
  // A type's bases, each as the project types it names (`None` when it
  // names none).
  let bases_of = |cur_qn: &Qn| -> Vec<(String, Option<Vec<&Qn>>)> {
    let Some(cur_meta) = calls.types.get(cur_qn) else {
      return Vec::new();
    };
    cur_meta
      .bases
      .iter()
      .map(|base| {
        let normalised = type_key(qn_lang(cur_qn), base);
        let resolved = calls
          .type_by_name
          .get(&normalised)
          .map(|qns| {
            qns
              .iter()
              .filter(|p| same_type_space(p, cur_qn))
              .collect::<Vec<_>>()
          })
          .filter(|qns| !qns.is_empty());
        (normalised, resolved)
      })
      .collect()
  };

  for d in 1..=depth_cap {
    let mut next_frontier: Vec<Qn> = Vec::new();
    for cur_qn in &frontier {
      for (normalised, resolved) in bases_of(cur_qn) {
        match resolved {
          Some(qns) => {
            for parent_qn in qns {
              if !visited.insert(parent_qn.clone()) {
                continue; // diamond — already visited
              }
              if let Some(parent_meta) = calls.types.get(parent_qn) {
                ancestors.push(Ancestor {
                  depth: d,
                  qn: parent_qn.clone(),
                  kind: parent_meta.kind.clone(),
                  file: parent_meta.file.clone(),
                  line: parent_meta.line,
                  methods: methods_of_type(calls, parent_qn),
                });
                next_frontier.push(parent_qn.clone());
              }
            }
          }
          None => {
            // Only collect at depth 1 — propagating "unresolved
            // grandparents" is meaningless since we can't walk
            // them anyway.
            if d == 1 && !unresolved_bases.contains(&normalised) {
              unresolved_bases.push(normalised);
            }
          }
        }
      }
    }
    if next_frontier.is_empty() {
      break;
    }
    frontier = next_frontier;
    if d == depth_cap {
      // The walk stops here: it was cut short only if a type at its edge
      // has a project ancestor not visited yet.
      frontier_truncated = frontier.iter().any(|q| {
        bases_of(q)
          .into_iter()
          .flat_map(|(_, resolved)| resolved.unwrap_or_default())
          .any(|p| !visited.contains(p))
      });
    }
  }

  ancestors.sort_by(|a, b| a.depth.cmp(&b.depth).then(a.qn.0.cmp(&b.qn.0)));
  unresolved_bases.sort();

  TypeCalleesGroup {
    target_qn: type_qn.clone(),
    kind,
    ancestors_total: ancestors.len(),
    ancestors,
    frontier_truncated,
    unresolved_bases,
  }
}

/// Find every callable qn that lives one `::`-segment under `type_qn`.
/// Returns `MethodInfo` (file/line for each method) from the graph's
/// per-callable metadata so the renderer can jump straight to source.
fn methods_of_type(calls: &CallGraph, type_qn: &Qn) -> Vec<MethodInfo> {
  let mut out: Vec<MethodInfo> = crate::calls::cli_helpers::methods_of(calls, type_qn, false)
    .into_iter()
    .filter(|qn| calls.forward.contains_key(qn))
    .map(|m_qn| {
      let (file, line) = calls
        .callable_meta
        .get(&m_qn)
        .map(|m| (m.file.clone(), m.line))
        .unwrap_or_else(|| {
          // Last-resort fallback for stale caches without metadata.
          calls
            .types
            .get(type_qn)
            .map(|m| (m.file.clone(), m.line))
            .unwrap_or((PathBuf::new(), 0))
        });
      MethodInfo {
        qn: m_qn,
        file,
        line,
      }
    })
    .collect();
  out.sort_by(|a, b| a.qn.0.cmp(&b.qn.0));
  out
}

/// `ast-bro trace <FROM> <TO>` — shortest static call path between two
/// symbols, with each hop's body inlined. Reuses the same root resolution +
/// lazy call-graph build as `callers`/`callees`.
pub fn run_trace(
  from: &str,
  to: &str,
  path: &Path,
  depth: usize,
  rebuild: bool,
  json: bool,
  pretty: bool,
) -> i32 {
  use crate::calls::trace::{render_trace, TraceOutcome};
  let (root, graph) = match graph_cache::load_for_symbol_query("trace", path, rebuild, json) {
    Ok(pair) => pair,
    Err(code) => return code,
  };
  let calls = graph.calls();
  let (out, outcome) = render_trace(calls, &root, from, to, depth, json, pretty);
  match outcome {
    // Found a path, or both symbols resolved but no static path exists
    // (the graceful response is the answer) → success.
    TraceOutcome::Found | TraceOutcome::NoPath => {
      print!("{}", out);
      if !out.ends_with('\n') {
        println!();
      }
      0
    }
    // `<from>` or `<to>` matched no symbol → rejected call (#36:
    // nothing on stdout).
    TraceOutcome::Unresolved(missing) => {
      let near = crate::calls::cli_helpers::near_misses(calls, &missing, true, |t| {
        t.kind == crate::calls::cli_helpers::SymbolKind::Callable
      });
      crate::cli_error::symbol_not_found("trace", &missing, path, &near, json)
    }
  }
}
