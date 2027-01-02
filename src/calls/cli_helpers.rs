//! Shared helpers used by both `cli.rs` (one-shot CLI) and `mcp.rs`
//! (long-lived MCP server). Pulled out so the two callers can stay thin
//! while the symbol-resolution logic has one home.

use crate::calls::go::in_package_of;
use crate::calls::graph::{CallGraph, Qn};
use crate::calls::resolve::qn_lang;
use crate::deps::resolver::Lang;
use std::collections::BTreeSet;

/// What a resolved target qn refers to. Lets the caller dispatch to either
/// the call-edge path (`Callable`) or the type-aware path (`Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
  /// qn is a function/method/constructor — present in `forward`/`reverse`.
  Callable,
  /// qn is a class/struct/trait/interface/enum/record — present in
  /// `types` / `type_by_name`, and in the call edges only as the target of
  /// a construction or call resolved to it.
  Type,
}

#[derive(Debug, Clone)]
pub struct ResolvedTarget {
  pub qn: Qn,
  pub kind: SymbolKind,
}

/// Does a callable match stand for a type? A TS `new Foo()` and a Python or
/// Kotlin `Foo()` target the type's qn, so `Foo` also matches on the function
/// side; when no function of that qn is declared, that match is the type
/// itself, not a second definition. A PHP `function Foo` beside `class Foo`
/// declares one, and stays apart.
pub fn stands_for_type(calls: &CallGraph, qn: &Qn) -> bool {
  calls.types.contains_key(qn) && !is_function(calls, qn)
}

/// `candidates` without a callable match that stands for a type matched too.
/// `impact` and `context` report such a type once, by its own match: that one
/// covers the constructions, which are all the function side would add (#100).
pub fn without_function_sides(
  calls: &CallGraph,
  candidates: Vec<ResolvedTarget>,
) -> Vec<ResolvedTarget> {
  let types: std::collections::HashSet<Qn> = candidates
    .iter()
    .filter(|c| c.kind == SymbolKind::Type)
    .map(|c| c.qn.clone())
    .collect();
  let side = |c: &ResolvedTarget| {
    c.kind == SymbolKind::Callable && types.contains(&c.qn) && stands_for_type(calls, &c.qn)
  };
  candidates.into_iter().filter(|c| !side(c)).collect()
}

/// Suffix-match `target` against every qn in the graph, mirroring the
/// `show`/`implements` mental model. Accepts:
/// - bare name: `TakeDamage` → matches `*::TakeDamage`.
/// - dotted path: `Player.TakeDamage` → matches `*::Player::TakeDamage`.
/// - explicit qn: `src/Player.cs::Player::TakeDamage` → exact.
/// - file-scoped: `src/Player.cs:TakeDamage` (single `:`) → restricts the
///   match to qns whose file equals or ends with that path. Useful when the
///   same name lives in multiple files. The symbol part still supports the
///   dotted form (`src/Player.cs:Player.TakeDamage`).
///
/// Returns *only* callable qns. For the kind-aware variant that also
/// surfaces types, use [`resolve_target_full`].
pub fn resolve_target_qns(calls: &CallGraph, target: &str) -> Vec<Qn> {
  resolve_target_full(calls, target)
    .into_iter()
    .filter(|r| r.kind == SymbolKind::Callable)
    .map(|r| r.qn)
    .collect()
}

/// Kind-aware resolution: returns every matching qn paired with whether
/// it's a callable or a type. Both halves are searched and deduped together.
/// A field, property or constant whose initializer calls something is a
/// match too, as the source of those calls; see [`is_member`].
pub fn resolve_target_full(calls: &CallGraph, target: &str) -> Vec<ResolvedTarget> {
  resolve_with(calls, target, true)
}

/// [`resolve_target_full`] without the fields, properties and constants
/// that are only the source of their initializers' calls: no call reaches
/// one, so as a target of `callers` or `impact` it is a definition with
/// nothing to report.
pub fn resolve_call_targets(calls: &CallGraph, target: &str) -> Vec<ResolvedTarget> {
  resolve_with(calls, target, false)
}

/// Why `callers` and `impact` refuse `target`, when it names a field,
/// property or constant the graph knows as a caller alone: `callers` lists
/// `App.SEED`, so "no symbol matches" would be false of it. `None` when
/// nothing matches at all.
pub fn never_called(calls: &CallGraph, target: &str) -> Option<String> {
  let member = resolve_target_full(calls, target).into_iter().next()?;
  let kind = calls.callable_meta.get(&member.qn)?.kind.replace('_', " ");
  let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
    "an"
  } else {
    "a"
  };
  Some(format!(
    "no call can reach '{target}', {article} {kind} ({})",
    member.qn
  ))
}

/// The methods a type declares: the callables one `::` segment under
/// `type_qn`, or at any depth under it with `any_depth` (a nested type's
/// too), without the fields and properties that are only the source of
/// their initializers' calls (see [`is_member`]).
pub fn methods_of(calls: &CallGraph, type_qn: &Qn, any_depth: bool) -> Vec<Qn> {
  let prefix = format!("{}::", type_qn.as_str());
  // A Go type's methods can be declared in any file of its package:
  // `server_ops.go::srv::Server::listen` is `server.go`'s `Server`'s (#183).
  // A type's name is the package's alone.
  let go_package = (qn_lang(type_qn) == Some(Lang::Go)).then(|| in_package_of(type_qn));
  let scoped = prefix.split_once("::").map_or("", |(_, scoped)| scoped);
  let under_type = |q: &Qn| {
    if let Some(rest) = q.as_str().strip_prefix(&prefix) {
      return Some(rest.to_string());
    }
    if qn_lang(q) != Some(Lang::Go) || !go_package.as_ref()?(q) {
      return None;
    }
    let (_, name) = q.as_str().split_once("::")?;
    name.strip_prefix(scoped).map(str::to_string)
  };
  let mut out: Vec<Qn> = calls
    .forward
    .keys()
    .chain(calls.callable_meta.keys())
    .filter(|q| {
      let under = under_type(q).is_some_and(|rest| any_depth || !rest.contains("::"));
      under && !is_member(calls, q) && !stands_for_type(calls, q)
    })
    .cloned()
    .collect();
  out.sort_by(|a, b| a.0.cmp(&b.0));
  out.dedup();
  out
}

/// Whether `qn` is a member whose initializer or accessors call something
/// (#181): the graph locates it like a callable, but no call can bind to
/// it, so it never joins the symbol table the way every callable does.
///
/// A Python `@property` is a callable of kind `property`, so the kind alone
/// does not tell; it spares every function the scan of its name's list,
/// which generated code can make thousands long.
pub fn is_member(calls: &CallGraph, qn: &Qn) -> bool {
  calls.callable_meta.get(qn).is_some_and(|meta| {
    !matches!(
      meta.kind.as_str(),
      "function" | "method" | "ctor" | "dtor" | "operator"
    )
  }) && !calls
    .symbol_table
    .get(qn.name())
    .is_some_and(|defs| defs.contains(qn))
}

/// Whether a function is declared under `qn`, which a call finds before a
/// type of the same qn. A member is no function.
pub fn is_function(calls: &CallGraph, qn: &Qn) -> bool {
  calls.callable_meta.contains_key(qn) && !is_member(calls, qn)
}

fn resolve_with(calls: &CallGraph, target: &str, members: bool) -> Vec<ResolvedTarget> {
  let (file_filter, symbol) = split_file_filter(target);
  let out = resolve_in(calls, file_filter, symbol, members);
  // A free-text name holds a `:` of its own (ExUnit's `test returns :ok`),
  // so a split that finds nothing is tried again whole.
  if out.is_empty() && file_filter.is_some() {
    return resolve_in(calls, None, target, members);
  }
  out
}

fn resolve_in(
  calls: &CallGraph,
  file_filter: Option<&str>,
  symbol: &str,
  members: bool,
) -> Vec<ResolvedTarget> {
  // Keep free-text names that hold spaces (such as ExUnit `test parses a\b
  // paths`) intact when splitting on `\`, matching `qn_segments`.
  let parts: Vec<&str> = if symbol.contains(' ') {
    symbol.split('.').collect()
  } else {
    let trimmed = symbol.strip_prefix('\\').unwrap_or(symbol);
    trimmed.split(['.', '\\']).collect()
  };

  // Each match with whether it starts at a declaration's name rather than
  // inside a dotted one: `Shop.Money` names `Shop.Money` in full, and only
  // ends `Inspect.Shop.Money`.
  let mut matches: Vec<(ResolvedTarget, bool)> = Vec::new();
  // Most qns end in another name, which is cheaper to see than their parts.
  let undotted = |s: &str| s.trim_end_matches('.').len();
  let last = parts.last().map_or("", |p| &p[..undotted(p)]);
  let ends = |q: &Qn| q.as_str()[..undotted(q.as_str())].ends_with(last);
  for target in candidates(calls, members, ends) {
    if let Some(filter) = file_filter {
      if !file_matches(&target.qn, filter) {
        continue;
      }
    }
    if let Some(whole) = qn_matches(&target.qn, symbol, &parts) {
      matches.push((target, whole));
    }
  }
  let any_whole = matches.iter().any(|(_, whole)| *whole);
  let mut out: Vec<ResolvedTarget> = matches
    .into_iter()
    .filter(|(_, whole)| *whole || !any_whole)
    .map(|(target, _)| target)
    .collect();
  out.sort_by(|a, b| a.qn.0.cmp(&b.qn.0));
  out.dedup_by(|a, b| a.qn == b.qn && a.kind == b.kind);
  out
}

/// Every qn a target can resolve to: the callables, members only when
/// `members` says so, then the types. The lookup and its near misses (#297)
/// share it, so a suggested name always resolves.
///
/// A Go or Elixir struct literal's edge targets its type, which stays a
/// type: the type's constructions list the literal. (A Rust literal, a TS
/// `new` and a Python `Foo()` also target their type, and `trace` and
/// `--depth` still reach those through the function side.) A function and a
/// type may share a qn (PHP `function Foo` beside `class Foo`), and then
/// both are listed.
/// `keep` turns away the others before anything else is asked of them.
fn candidates<'a>(
  calls: &'a CallGraph,
  members: bool,
  keep: impl Fn(&Qn) -> bool + Copy + 'a,
) -> impl Iterator<Item = ResolvedTarget> + 'a {
  let callables = collect_callable_qns(calls, keep)
    .into_iter()
    .filter(move |q| {
      !(calls.types.contains_key(q)
        && !calls.callable_meta.contains_key(q)
        && matches!(qn_lang(q), Some(Lang::Elixir | Lang::Go)))
        && (members || !is_member(calls, q))
    })
    .map(|qn| ResolvedTarget {
      qn,
      kind: SymbolKind::Callable,
    });
  let types = calls
    .types
    .keys()
    .filter(move |q| keep(q))
    .map(|qn| ResolvedTarget {
      qn: qn.clone(),
      kind: SymbolKind::Type,
    });
  callables.chain(types)
}

/// The names `target` could have meant when it resolves to nothing (#297):
/// near misses among the same qns the lookup searched, with its `file:`
/// filter. `members` is the lookup's; `keep` is what the command goes on to
/// accept (callables only for `trace`, the requested kind for `context`), so
/// a suggestion is never a name the command would turn down on retry.
pub fn near_misses(
  calls: &CallGraph,
  target: &str,
  members: bool,
  keep: impl Fn(&ResolvedTarget) -> bool,
) -> crate::near_miss::Suggestions {
  let pool: Vec<ResolvedTarget> = candidates(calls, members, |_| true)
    .filter(|t| keep(t))
    .collect();
  let (file_filter, symbol) = split_file_filter(target);
  let Some(filter) = file_filter else {
    return near_in(pool.iter(), target);
  };
  let scoped: Vec<&ResolvedTarget> = pool
    .iter()
    .filter(|t| file_matches(&t.qn, filter))
    .collect();
  // A "file" part that names no file, holds a space and reads as no path is
  // the front of a free-text name holding a `:` (ExUnit's `test returns
  // :ok`), which the lookup retries whole too. Any other miss stays in the
  // scope it named, `src/my dir/gone.rs:` included.
  if scoped.is_empty() && filter.contains(' ') && !filter.contains(['/', '.']) {
    return near_in(pool.iter(), target);
  }
  // The lookup takes a qualified name only whole, file and all, so under a
  // `file:` one is compared with what follows each qn's file and the whole
  // qn is the suggestion, an exact match included: `player.rs:Player::hit`
  // and `src/player.rs:Player::hit` both mean `src/player.rs::Player::hit`.
  if symbol.contains("::") {
    let last = symbol.rsplit("::").next().unwrap_or(symbol);
    let pairs: Vec<(&str, &str)> = scoped
      .iter()
      .filter(|t| crate::near_miss::is_near(last, t.qn.name()))
      .filter_map(|t| {
        let (_, rest) = t.qn.0.split_once("::")?;
        Some((rest, t.qn.as_str()))
      })
      .collect();
    return crate::near_miss::rank_whole(symbol, pairs);
  }
  let mut near = near_in(scoped.iter().copied(), symbol);
  for name in &mut near.names {
    *name = format!("{filter}:{name}");
  }
  near
}

fn near_in<'a>(
  pool: impl Iterator<Item = &'a ResolvedTarget>,
  symbol: &str,
) -> crate::near_miss::Suggestions {
  // An explicit qualified name is compared whole, as the lookup reads it,
  // but its own name must be near on its own terms: the whole string's
  // budget would let `src/a.rs::new` reach `src/a.rs::now`.
  if symbol.contains("::") {
    let last = symbol.rsplit("::").next().unwrap_or(symbol);
    let whole: Vec<[&str; 1]> = pool
      .filter(|t| crate::near_miss::is_near(last, t.qn.name()))
      .map(|t| [t.qn.as_str()])
      .collect();
    return crate::near_miss::suggest_parts(&[symbol], whole);
  }
  // A segment kept whole although it holds a dot (ExUnit's `test reads
  // map.field`, Elixir's `..`) is one no dotted query can reach, since the
  // query is split at every dot: suggesting it would send the caller back
  // to the same rejection.
  let trails: Vec<Vec<&str>> = pool
    .map(|t| {
      qn_segments(&t.qn)
        .into_iter()
        .skip(1)
        .map(|(s, _)| s)
        .collect::<Vec<_>>()
    })
    .filter(|segments| !segments.iter().any(|s| s.contains('.')))
    .collect();
  crate::near_miss::suggest(symbol, trails)
}

/// `src/foo.rs:bar` → `(Some("src/foo.rs"), "bar")`. Plain symbol → `(None, target)`.
/// `::`-only inputs (already-qualified qns) stay intact.
fn split_file_filter(target: &str) -> (Option<&str>, &str) {
  let mut i = 0;
  let bytes = target.as_bytes();
  while i < bytes.len() {
    if bytes[i] == b':' {
      // Skip over `::` (already-qualified-name segment separator).
      if bytes.get(i + 1) == Some(&b':') {
        i += 2;
        continue;
      }
      let (file, rest) = (&target[..i], &target[i + 1..]);
      if file.is_empty() || rest.is_empty() {
        return (None, target);
      }
      return (Some(file), rest);
    }
    i += 1;
  }
  (None, target)
}

fn file_matches(qn: &Qn, filter: &str) -> bool {
  let f = qn.file();
  if f == filter {
    return true;
  }
  // Trailing-path match — `Player.cs` matches `src/game/Player.cs`.
  f.ends_with(filter)
    && f
      .as_bytes()
      .get(f.len().saturating_sub(filter.len()).saturating_sub(1))
      == Some(&b'/')
}

fn collect_callable_qns(calls: &CallGraph, keep: impl Fn(&Qn) -> bool) -> Vec<Qn> {
  let qns = calls.forward.keys().chain(calls.called());
  let kept: BTreeSet<&Qn> = qns.filter(|q| keep(q)).collect();
  kept.into_iter().cloned().collect()
}

/// `None` when `qn` does not end with the query, else whether the query
/// starts at the start of a qn segment.
fn qn_matches(qn: &Qn, raw: &str, parts: &[&str]) -> Option<bool> {
  if qn.as_str() == raw {
    return Some(true);
  }
  let segments = qn_segments(qn);
  if parts.len() > segments.len() {
    return None;
  }
  let start = segments.len() - parts.len();
  parts
    .iter()
    .enumerate()
    .all(|(i, p)| segments[start + i].0 == *p)
    .then_some(segments[start].1)
}

/// The segments a query's dotted parts are matched against: the file, then
/// one segment per name, each with whether it starts a qn segment. A dotted
/// or PHP-namespaced name (`namespace Shop.Billing`, `namespace App\Billing`)
/// is one qn segment but one query part per separator, as `show` reads it.
/// The file stays whole, and so do a name that is nothing but separators and
/// a free-text label with a space (ExUnit's `test reads map.field`).
fn qn_segments(qn: &Qn) -> Vec<(&str, bool)> {
  let mut split = qn.0.split("::");
  let file = split.next();
  file
    .into_iter()
    .map(|f| (f, true))
    .chain(split.flat_map(|s| {
      let pieces: Vec<&str> = s.split(['.', '\\']).filter(|p| !p.is_empty()).collect();
      if pieces.is_empty() || s.contains(' ') {
        vec![(s, true)]
      } else {
        pieces
          .into_iter()
          .enumerate()
          .map(|(i, p)| (p, i == 0))
          .collect()
      }
    }))
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn split_file_filter_plain_symbol() {
    assert_eq!(split_file_filter("greet"), (None, "greet"));
  }

  #[test]
  fn split_file_filter_with_file() {
    assert_eq!(
      split_file_filter("src/main.rs:parse_file"),
      (Some("src/main.rs"), "parse_file")
    );
  }

  #[test]
  fn split_file_filter_double_colon_stays_intact() {
    assert_eq!(
      split_file_filter("src/main.rs::parse_file"),
      (None, "src/main.rs::parse_file")
    );
  }

  #[test]
  fn split_file_filter_with_dotted_symbol() {
    assert_eq!(
      split_file_filter("src/foo.rs:Foo.bar"),
      (Some("src/foo.rs"), "Foo.bar")
    );
  }

  #[test]
  fn spaced_name_with_backslash_matches_whole_and_php_namespace_splits() {
    let exunit = Qn::new("test/p_test.exs::PT::test parses a\\b paths");
    assert_eq!(
      qn_matches(
        &exunit,
        "test parses a\\b paths",
        &["test parses a\\b paths"]
      ),
      Some(true)
    );
    let php = Qn::new("repo.php::App\\Base::Repo::save");
    assert_eq!(
      qn_matches(&php, "App.Base.Repo.save", &["App", "Base", "Repo", "save"]),
      Some(true)
    );
  }
}
