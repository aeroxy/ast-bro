//! `implements` — the transitive subtype closure of a type.
//!
//! The hard part is not the walk but the edges: a supertype reference is
//! written as a name, and a name can be declared in more than one package.
//! Matching those by simple name merges the declarations, and every subtype
//! of one is then reported as a subtype of the other. The resolver pins a
//! reference to a single declaration where the source says which one is
//! meant, and reports the reference instead of guessing where it does not.
//!
//! Shared by the CLI and the MCP tool so the two cannot drift.

use crate::core::{Declaration, DeclarationKind, ParseResult, JSON_SCHEMA_IMPLEMENTS};
mod java_resolution;
mod rust_modules;

use crate::deps::extract::HierarchyImports;
use crate::deps::graph::ImportKind;
use crate::deps::resolver::Lang;

use crate::type_reference::{normalize_type_name, TypeReference};
use colored::Colorize;
use rust_modules::{Anchor, Module, ModuleScope, RustIndex};
use serde::Serialize;
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Whether any *type* declaration in `results` matches `target`. Only
/// type-shaped kinds count as proof: a function named `helper` must not
/// validate `implements helper`. Enums and C# delegates do count, so a
/// 0-match answer on one of those is legitimate rather than a rejection.
///
/// The fallback half of [`target_exists`], which is the gate callers want.
fn _declares_type(results: &[ParseResult], target: &str) -> bool {
  results.iter().any(|r| {
    if r.language == "php" {
      fn has_php_type(decls: &[Declaration], target: &str) -> bool {
        decls.iter().any(|d| {
          (matches!(
            d.kind,
            DeclarationKind::Class
              | DeclarationKind::Struct
              | DeclarationKind::Interface
              | DeclarationKind::Record
              | DeclarationKind::Enum
              | DeclarationKind::Delegate
          ) && d.name.eq_ignore_ascii_case(target))
            || has_php_type(&d.children, target)
        })
      }
      if has_php_type(&r.declarations, target) {
        return true;
      }
    }
    crate::core::find_symbols(r, target).iter().any(|m| {
      matches!(
        m.kind.as_str(),
        "class" | "struct" | "interface" | "record" | "enum" | "delegate"
      )
    })
  })
}

#[derive(Clone, Serialize)]
pub struct ImplMatch {
  pub path: String,
  pub start_line: usize,
  pub kind: String,
  pub name: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub via: Vec<String>,
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub ambiguous: bool,
}

/// Format one `ImplMatch` row consistently across CLI text and MCP text.
pub(crate) fn render_implements_match(m: &ImplMatch, surface: NoteSurface) -> String {
  let via = if m.via.is_empty() {
    String::new()
  } else {
    format!(" [via {}]", m.via.last().unwrap())
  };
  let tag = if m.ambiguous {
    match surface {
      NoteSurface::Cli => format!("  {}", "(Ambiguous)".red().dimmed()),
      NoteSurface::Mcp => "  (Ambiguous)".to_string(),
    }
  } else {
    String::new()
  };
  format!(
    "{}:{}  {} {}{}{}",
    m.path, m.start_line, m.kind, m.name, via, tag
  )
}

/// A supertype reference whose competing meanings could change this answer.
/// The candidates may include types outside the walk.
#[derive(Clone, Serialize)]
pub struct AmbiguousBase {
  /// File holding the subtype whose supertype reference could not be
  /// pinned, with `/` between components on every platform.
  pub path: String,
  pub start_line: usize,
  /// The subtype that would have joined the answer had the edge resolved.
  pub name: String,
  /// The supertype reference as written in the source.
  pub base: String,
  /// The possible declarations found in the searched paths, sorted by location.
  /// Two candidates can share the same qualified name.
  pub candidates: Vec<BaseCandidate>,
  /// Whether any possible base is outside the searched paths.
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub outside_walk: bool,
}

/// One declaration a supertype reference could have meant.
#[derive(Clone, Serialize)]
pub struct BaseCandidate {
  pub qname: String,
  /// File holding the declaration, with `/` between components on every
  /// platform.
  pub path: String,
  pub start_line: usize,
}

fn _candidate(types: &[TypeEntry<'_>], candidate: usize) -> BaseCandidate {
  let t = &types[candidate];
  BaseCandidate {
    qname: t.qname.clone(),
    path: crate::project_root::posix_display(t.path),
    start_line: t.decl.start_line,
  }
}

impl std::fmt::Display for BaseCandidate {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "{} ({}:{})",
      note_field(&self.qname),
      note_field(&self.path),
      self.start_line,
    )
  }
}

/// The `implements` answer: the closure plus the edges left out of it.
pub struct ImplementsReport {
  pub matches: Vec<ImplMatch>,
  /// Dropped edges, in source order. Empty on a repository where no
  /// supertype name collides — the ordinary case.
  pub ambiguous: Vec<AmbiguousBase>,
  /// Declarations the target name itself matched, when more than one; the
  /// answer then covers all of them. Empty otherwise.
  pub target_candidates: Vec<BaseCandidate>,
  /// Whether a declaration or an ambiguous external reference identifies the target.
  pub target_found: bool,
  /// Distinct qualified spellings a bare out-of-walk target covered, when
  /// the walk holds more than one. Empty otherwise.
  pub external_spellings: Vec<String>,
}

/// Every type under `results` that reaches `type_name` through its
/// supertype references, plus the qualifications the answer carries.
///
/// `type_name` may be bare (`TextCodec`) or qualified
/// (`org.postgresql.jdbc.codec.TextCodec`); a bare name that several
/// packages declare answers for all of them and reports that it did. With
/// `transitive` off the walk stops at direct subtypes.
pub fn find_implementations(
  results: &[ParseResult],
  type_name: &str,
  transitive: bool,
) -> ImplementsReport {
  let imports = ImportIndex::new(results);
  let types = _collect_types(results, &imports.rust_index.file_modules);
  let index = _name_index(&types);
  let member_ancestors = RefCell::new(HashMap::new());

  // The target is a type reference like any other, so it goes through the
  // same narrowing: `implements TextCodec` names both `TextCodec`s and
  // answers for both, `implements jdbc.codec.TextCodec` names one.
  let mut target_reference = TypeReference::parse(type_name);
  let scala_rooted_target = target_reference
    .segments
    .first()
    .is_some_and(|s| s == "_root_")
    && target_reference.segments.len() > 1;
  if scala_rooted_target {
    target_reference.segments.remove(0);
    target_reference.arities.remove(0);
  }
  let target_segments = &target_reference.segments;
  let target_simple = target_segments.last().cloned().unwrap_or_default();
  let declared = index.get_target(&target_simple);
  let has_declared = !declared.is_empty();
  let (mut roots, rust_exact_roots) =
    _resolve_target(&types, &imports, &index, &declared, &target_reference);
  let absolute_target = type_name.trim_start().starts_with('\\');
  let native_global_target = type_name.trim_start().starts_with("::");
  if scala_rooted_target {
    let qname = target_segments.join(".");
    roots.retain(|&c| types[c].lang == "scala" && types[c].qname == qname);
  }
  if native_global_target {
    let qname = target_segments.join(".");
    roots.retain(|&c| matches!(types[c].lang, "cpp" | "ruby") && types[c].qname == qname);
  }
  if absolute_target {
    let qname = target_segments.join(".");
    roots.retain(|&c| types[c].lang == "php" && _eq_ident("php", &types[c].qname, &qname));
  }
  _prefer_python_impl(&types, &mut roots);
  roots.sort_unstable();
  roots.dedup();
  // A Scala/Kotlin companion `object` shares a qualified name with its class
  // or trait and cannot be extended; when the class/trait is already a root,
  // drop the companion object so `target_candidates` does not flag a single
  // type as declared in two places.
  if roots.len() > 1 {
    let supertype_qnames: HashSet<(&str, &str)> = roots
      .iter()
      .filter(|&&r| _can_be_supertype(&types[r]))
      .map(|&r| (_lang_family(types[r].lang), types[r].qname.as_str()))
      .collect();
    roots.retain(|&r| {
      !_is_singleton_object(&types[r])
        || !supertype_qnames.contains(&(_lang_family(types[r].lang), types[r].qname.as_str()))
    });
  }

  // Resolve every supertype reference once, up front: which declaration it
  // means does not depend on which parent we happen to be expanding.
  let mut edges: Vec<Vec<usize>> = vec![Vec::new(); types.len()];
  let mut same_type_edges: Vec<(usize, &str, Vec<usize>)> = Vec::new();
  let mut unpinned = Vec::new();
  let mut external = Vec::new();
  for (i, t) in types.iter().enumerate() {
    if _uses_legacy_bare_matching(t.lang) {
      for b in &t.decl.bases {
        let simple = normalize_type_name(b);
        let candidates = _candidates_for(&types, &index, i, &simple);
        if candidates.is_empty() {
          external.push((
            i,
            Spelling {
              reference: TypeReference::parse(b),
              lang: t.lang,
              module: None,
            },
          ));
        } else {
          for target in candidates {
            edges[types[target].identity].push(i);
          }
        }
      }
      continue;
    }
    for b in &t.decl.bases {
      let lookup = Lookup {
        imports: &imports,
        types: &types,
        index: &index,
        member_ancestors: &member_ancestors,
        from: i,
      };
      match lookup.resolve(b) {
        BaseRef::One(target) => edges[types[target].identity].push(i),
        BaseRef::SameType(candidates) => same_type_edges.push((i, b.as_str(), candidates)),
        BaseRef::Several {
          candidates,
          outside,
        } => unpinned.push((i, b.as_str(), candidates, outside)),
        BaseRef::None => {}
        BaseRef::External(path) => external.push((i, path)),
      }
    }
  }
  for list in &mut edges {
    list.sort_unstable();
    list.dedup();
  }

  let exact_spelling = |path: &Spelling| {
    (!absolute_target || path.lang == "php")
      && (!native_global_target || matches!(path.lang, "cpp" | "ruby"))
      && (!scala_rooted_target || path.lang == "scala")
      && target_reference.segments.len() == path.reference.segments.len()
      && target_reference
        .segments
        .iter()
        .zip(&path.reference.segments)
        .all(|(a, b)| _eq_ident(path.lang, a, b))
  };
  let exact_declaration = |index: usize| {
    if rust_exact_roots.contains(&index) {
      return true;
    }
    let ty = &types[index];
    ty.qname.split('.').count() == target_reference.segments.len()
      && ty
        .qname
        .split('.')
        .zip(target_reference.segments.iter().map(String::as_str))
        .all(|(a, b)| _eq_ident(ty.lang, a, b))
  };
  let qualified =
    target_segments.len() > 1 || native_global_target || absolute_target || scala_rooted_target;
  let external_exact = qualified
    && external
      .iter()
      .map(|(_, path)| path)
      .chain(unpinned.iter().flat_map(|(_, _, _, outside)| outside))
      .any(exact_spelling);
  // While deferred languages (TypeScript, C++, Ruby, C#) keep legacy bare-name
  // matching, a qualified target may point through a re-export or namespace
  // alias that `_qualifiers_agree` cannot follow yet. Fall back to matching
  // declarations of that simple name in that deferred language when no direct
  // path match or exact external spelling matched.
  if qualified
    && roots.is_empty()
    && !external_exact
    && !absolute_target
    && !native_global_target
    && !scala_rooted_target
  {
    let has_colons = type_name.contains("::");
    roots = declared
      .iter()
      .copied()
      .filter(|&c| {
        let lang = types[c].lang;
        _uses_legacy_bare_matching(lang) && (!matches!(lang, "cpp" | "ruby") || has_colons)
      })
      .collect();
    roots.sort_unstable();
    roots.dedup();
  }
  let prefer_exact = qualified && (external_exact || roots.iter().copied().any(exact_declaration));
  if prefer_exact {
    roots.retain(|&root| exact_declaration(root));
  }
  let applies = |path: &Spelling| {
    if native_global_target || scala_rooted_target {
      return exact_spelling(path);
    }
    if prefer_exact && path.reference.segments.len() > 1 {
      return exact_spelling(path);
    }
    path.matches(&target_reference, absolute_target, has_declared)
  };

  let mut root_ids_vec: Vec<usize> = roots.iter().map(|&r| types[r].identity).collect();
  root_ids_vec.sort_unstable();
  root_ids_vec.dedup();
  let root_ids: HashSet<usize> = root_ids_vec.iter().copied().collect();
  let applies_external = |path: &Spelling| {
    (root_ids.is_empty() && applies(path))
      || (_uses_legacy_bare_matching(path.lang)
        && !qualified
        && path.reference.segments.last() == target_segments.last())
  };

  // When every competing meaning of a reference is outside the walk (e.g.
  // `import java.io.*; import java.util.*; class C implements Serializable`)
  // and every single one satisfies the query, there is nothing to choose
  // between — promote it to a definite external match.
  let mut promoted_external = Vec::new();
  let mut remaining_unpinned = Vec::new();
  for entry in unpinned {
    let (part, _, ref cands, ref outside) = entry;
    if cands.is_empty() && !outside.is_empty() && outside.iter().all(&applies_external) {
      promoted_external.push(part);
    } else {
      remaining_unpinned.push(entry);
    }
  }
  let unpinned = remaining_unpinned;

  let mut spellings = Vec::new();
  let mut direct = Vec::new();
  for &root in &root_ids_vec {
    direct.extend(edges[root].iter().map(|&subtype| (subtype, Some(root))));
  }
  for (subtype, path) in external {
    if applies_external(&path) {
      direct.push((subtype, None));
      if path.reference.segments.len() > 1 && !qualified {
        spellings.push(path.reference.segments.join("."));
      }
    }
  }
  for subtype in promoted_external {
    direct.push((subtype, None));
  }

  let external_spellings = _external_spellings(spellings);

  // Reachability state per node for O(V + E) closure: each node transitions at
  // most twice (Unvisited -> One(origin) -> Many), preserving exact per-root
  // cycle avoidance without re-walking the same subtree once per root.
  #[derive(Clone, Copy, PartialEq, Eq)]
  enum ReachState {
    One(usize),
    Many,
  }

  let mut definite_state: HashMap<usize, ReachState> = HashMap::new();
  let mut definite_via: HashMap<usize, Vec<String>> = HashMap::new();
  let mut definite_order: Vec<usize> = Vec::new();
  let mut frontier: Vec<(usize, Option<usize>, Vec<String>)> = Vec::new();

  let enqueue_definite =
    |part: usize,
     origin: Option<usize>,
     via: Vec<String>,
     state: &mut HashMap<usize, ReachState>,
     via_map: &mut HashMap<usize, Vec<String>>,
     order: &mut Vec<usize>,
     queue: &mut Vec<(usize, Option<usize>, Vec<String>)>| {
      let subtype = types[part].identity;
      if Some(subtype) == origin {
        return;
      }
      match state.entry(subtype) {
        std::collections::hash_map::Entry::Vacant(slot) => {
          slot.insert(origin.map_or(ReachState::Many, ReachState::One));
          order.push(part);
          via_map.insert(subtype, via.clone());
          queue.push((part, origin, via));
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
          if *slot.get() == ReachState::Many {
            return;
          }
          if origin.is_none_or(|o| *slot.get() != ReachState::One(o)) {
            slot.insert(ReachState::Many);
            queue.push((part, None, via));
          }
        }
      }
    };

  for (subtype, origin) in direct {
    enqueue_definite(
      subtype,
      origin,
      Vec::new(),
      &mut definite_state,
      &mut definite_via,
      &mut definite_order,
      &mut frontier,
    );
  }

  // Reverse index for SameType edges so fixed-point propagation stays O(V + E).
  let mut same_type_by_cand: HashMap<usize, Vec<usize>> = HashMap::new();
  for (edge_idx, (_, _, cands)) in same_type_edges.iter().enumerate() {
    for &c in cands {
      same_type_by_cand
        .entry(types[c].identity)
        .or_default()
        .push(edge_idx);
    }
  }
  let mut same_type_resolved = vec![false; same_type_edges.len()];
  let mut dirty_same_types: Vec<usize> = Vec::new();
  for &root in &root_ids_vec {
    if let Some(list) = same_type_by_cand.get(&root) {
      dirty_same_types.extend(list.iter().copied());
    }
  }

  loop {
    while !frontier.is_empty() {
      let mut next = Vec::new();
      for (part, origin, via) in frontier {
        let subtype = types[part].identity;
        if transitive {
          if let Some(list) = same_type_by_cand.get(&subtype) {
            dirty_same_types.extend(list.iter().copied());
          }
          for &child in &edges[subtype] {
            let child_id = types[child].identity;
            if Some(child_id) == origin {
              continue;
            }
            let would_transition = match definite_state.get(&child_id) {
              None => true,
              Some(ReachState::Many) => false,
              Some(&ReachState::One(existing)) => origin.is_none_or(|o| o != existing),
            };
            if !would_transition {
              continue;
            }
            let mut chain = via.clone();
            chain.push(types[part].decl.name.clone());
            enqueue_definite(
              child,
              origin,
              chain,
              &mut definite_state,
              &mut definite_via,
              &mut definite_order,
              &mut next,
            );
          }
        }
      }
      frontier = next;
    }

    if dirty_same_types.is_empty() {
      break;
    }
    dirty_same_types.sort_unstable();
    dirty_same_types.dedup();
    let candidates_to_check = std::mem::take(&mut dirty_same_types);
    for edge_idx in candidates_to_check {
      if same_type_resolved[edge_idx] {
        continue;
      }
      let (part, _, ref cands) = same_type_edges[edge_idx];
      let subtype = types[part].identity;
      let all_definite = !cands.is_empty()
        && cands.iter().all(|&c| {
          let cid = types[c].identity;
          cid != subtype
            && (root_ids.contains(&cid)
              || (transitive
                && definite_state
                  .get(&cid)
                  .is_some_and(|&s| s != ReachState::One(subtype))))
        });
      if all_definite {
        same_type_resolved[edge_idx] = true;
        let via = if cands.iter().any(|&c| root_ids.contains(&types[c].identity)) {
          Vec::new()
        } else {
          let first = cands[0];
          let mut chain = definite_via
            .get(&types[first].identity)
            .cloned()
            .unwrap_or_default();
          chain.push(types[first].decl.name.clone());
          chain
        };
        enqueue_definite(
          part,
          None,
          via,
          &mut definite_state,
          &mut definite_via,
          &mut definite_order,
          &mut frontier,
        );
      }
    }
    if frontier.is_empty() {
      break;
    }
  }

  // Remaining unresolved SameType edges (where only a proper subset of copies
  // reached the target, e.g. desktop/p/Root extends Desktop while mobile/p/Root
  // extends Mobile) join `unpinned` so they appear as Ambiguous matches and notes.
  let mut all_unpinned = unpinned;
  for (edge_idx, (part, base, cands)) in same_type_edges.into_iter().enumerate() {
    if !same_type_resolved[edge_idx] {
      all_unpinned.push((part, base, cands, Vec::new()));
    }
  }

  // Ambiguous closure: list undecided/unfollowable edges as Ambiguous matches
  // and propagate them transitively unless a subtype is already definite.
  let mut ambig_state: HashMap<usize, ReachState> = HashMap::new();
  let mut ambig_order: Vec<(usize, Vec<String>)> = Vec::new();
  let mut ambig_frontier: Vec<(usize, Option<usize>, Vec<String>)> = Vec::new();
  let mut ambig_records: Vec<AmbiguousBase> = Vec::new();
  let mut unpinned_triggered = vec![false; all_unpinned.len()];

  let mut unpinned_by_cand: HashMap<usize, Vec<usize>> = HashMap::new();
  for (idx, (_, _, cands, _)) in all_unpinned.iter().enumerate() {
    for &c in cands {
      unpinned_by_cand
        .entry(types[c].identity)
        .or_default()
        .push(idx);
    }
  }

  let enqueue_ambig = |part: usize,
                       origin: Option<usize>,
                       via: Vec<String>,
                       definite: &HashMap<usize, ReachState>,
                       state: &mut HashMap<usize, ReachState>,
                       order: &mut Vec<(usize, Vec<String>)>,
                       queue: &mut Vec<(usize, Option<usize>, Vec<String>)>| {
    let subtype = types[part].identity;
    if definite.contains_key(&subtype) || Some(subtype) == origin {
      return;
    }
    match state.entry(subtype) {
      std::collections::hash_map::Entry::Vacant(slot) => {
        slot.insert(origin.map_or(ReachState::Many, ReachState::One));
        order.push((part, via.clone()));
        queue.push((part, origin, via));
      }
      std::collections::hash_map::Entry::Occupied(mut slot) => {
        if *slot.get() == ReachState::Many {
          return;
        }
        if origin.is_none_or(|o| *slot.get() != ReachState::One(o)) {
          slot.insert(ReachState::Many);
          queue.push((part, None, via));
        }
      }
    }
  };

  let make_ambig_record = |subtype: usize, base: &str, cands: &[usize], outside: &[Spelling]| {
    let t = &types[subtype];
    let mut candidates: Vec<BaseCandidate> = cands.iter().map(|&c| _candidate(&types, c)).collect();
    candidates.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
    AmbiguousBase {
      path: crate::project_root::posix_display(t.path),
      start_line: t.decl.start_line,
      name: t.decl.name.clone(),
      base: base.to_string(),
      candidates,
      outside_walk: !outside.is_empty(),
    }
  };

  for (idx, (part, base, cands, outside)) in all_unpinned.iter().enumerate() {
    let subtype = types[*part].identity;
    if definite_state.contains_key(&subtype) {
      continue;
    }
    let direct_cand = cands
      .iter()
      .copied()
      .find(|&c| types[c].identity != subtype && root_ids.contains(&types[c].identity));
    let direct_outside = outside.iter().any(&applies_external);
    let trans_cand = if transitive {
      cands.iter().copied().find(|&c| {
        let cid = types[c].identity;
        definite_state
          .get(&cid)
          .is_some_and(|&s| s != ReachState::One(subtype))
      })
    } else {
      None
    };
    if direct_cand.is_some() || direct_outside || trans_cand.is_some() {
      unpinned_triggered[idx] = true;
      ambig_records.push(make_ambig_record(*part, base, cands, outside));
      let (origin, via) = if let Some(c) = direct_cand {
        (Some(types[c].identity), Vec::new())
      } else if direct_outside {
        (None, Vec::new())
      } else {
        let c = trans_cand.unwrap();
        let cid = types[c].identity;
        let orig = match definite_state.get(&cid) {
          Some(&ReachState::One(o)) => Some(o),
          _ => None,
        };
        let mut chain = definite_via.get(&cid).cloned().unwrap_or_default();
        chain.push(types[c].decl.name.clone());
        (orig, chain)
      };
      enqueue_ambig(
        *part,
        origin,
        via,
        &definite_state,
        &mut ambig_state,
        &mut ambig_order,
        &mut ambig_frontier,
      );
    }
  }

  while transitive && !ambig_frontier.is_empty() {
    let mut next = Vec::new();
    for (part, origin, via) in ambig_frontier {
      let subtype = types[part].identity;
      for &child in &edges[subtype] {
        let child_id = types[child].identity;
        if definite_state.contains_key(&child_id) || Some(child_id) == origin {
          continue;
        }
        let would_transition = match ambig_state.get(&child_id) {
          None => true,
          Some(ReachState::Many) => false,
          Some(&ReachState::One(existing)) => origin.is_none_or(|o| o != existing),
        };
        if !would_transition {
          continue;
        }
        let mut chain = via.clone();
        chain.push(types[part].decl.name.clone());
        enqueue_ambig(
          child,
          origin,
          chain,
          &definite_state,
          &mut ambig_state,
          &mut ambig_order,
          &mut next,
        );
      }
      if let Some(indices) = unpinned_by_cand.get(&subtype) {
        for &idx in indices {
          if unpinned_triggered[idx] {
            continue;
          }
          let (child, base, ref cands, ref outside) = all_unpinned[idx];
          let child_id = types[child].identity;
          if definite_state.contains_key(&child_id) || Some(child_id) == origin {
            continue;
          }
          unpinned_triggered[idx] = true;
          ambig_records.push(make_ambig_record(child, base, cands, outside));
          let mut chain = via.clone();
          chain.push(types[part].decl.name.clone());
          enqueue_ambig(
            child,
            origin,
            chain,
            &definite_state,
            &mut ambig_state,
            &mut ambig_order,
            &mut next,
          );
        }
      }
    }
    ambig_frontier = next;
  }

  let mut matches: Vec<ImplMatch> = definite_order
    .into_iter()
    .map(|i| {
      let via = definite_via.remove(&types[i].identity).unwrap_or_default();
      _impl_match(types[i].path, types[i].decl, via, false)
    })
    .collect();
  matches.extend(
    ambig_order
      .into_iter()
      .map(|(i, via)| _impl_match(types[i].path, types[i].decl, via, true)),
  );

  ambig_records.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
  let ambiguous = ambig_records;

  let target_candidates = if roots.len() > 1 {
    roots.iter().map(|&r| _candidate(&types, r)).collect()
  } else {
    Vec::new()
  };

  let target_found = !roots.is_empty() || !ambiguous.is_empty() || !matches.is_empty();
  ImplementsReport {
    matches,
    target_found,
    ambiguous,
    target_candidates,
    external_spellings,
  }
}

/// Did the query name a type this walk can see? A 0-match answer is only
/// honest for a type that exists (issue #36), and the two answers have to
/// be told apart by the caller's exit code.
///
/// For a qualified target the resolution `find_implementations` already did
/// is the authoritative answer — `implements a.b.Missing` must not pass the
/// gate just because some other package declares `Missing`. An unqualified
/// one falls back to the wider declaration scan, which also counts enums
/// and C# delegates: kinds that can be an `implements` target without ever
/// appearing in a closure.
pub fn target_exists(results: &[ParseResult], report: &ImplementsReport, target: &str) -> bool {
  report.target_found
    || (!target.trim_start().starts_with('\\')
      && !target.trim_start().starts_with("::")
      && _type_ref_segments(target).len() < 2
      && _declares_type(results, target))
}

fn note_field(text: &str) -> Cow<'_, str> {
  if !text.chars().any(char::is_control) {
    return Cow::Borrowed(text);
  }
  let mut escaped = String::new();
  for c in text.chars() {
    if c.is_control() {
      escaped.extend(c.escape_default());
    } else {
      escaped.push(c);
    }
  }
  Cow::Owned(escaped)
}

#[derive(Clone, Copy)]
pub(crate) enum NoteSurface {
  Cli,
  Mcp,
}

fn _format_capped_list(items: &[String], surface: NoteSurface) -> String {
  let shown = items.len().min(crate::defaults::AMBIGUOUS_SHOWN);
  let mut out = items[..shown].join(", ");
  if items.len() > shown {
    let remaining = items.len() - shown;
    let hint = match surface {
      NoteSurface::Cli => "the full list is in --json",
      NoteSurface::Mcp => "set json: true for the full list",
    };
    out.push_str(&format!(", … and {remaining} more; {hint}"));
  }
  out
}

/// Render the qualifications that apply to the requested hierarchy.
pub(crate) fn implements_notes(
  report: &ImplementsReport,
  target: &str,
  surface: NoteSurface,
) -> Vec<String> {
  let target = note_field(target);
  let mut out = Vec::new();
  if !report.external_spellings.is_empty() {
    let items: Vec<String> = report
      .external_spellings
      .iter()
      .map(|name| note_field(name).into_owned())
      .collect();
    out.push(format!(
      "# note: '{}' is not declared in the given path(s) and is written {} \
             different ways there ({}); the answer covers all of them. Qualify the target \
             to pick one.",
      target,
      report.external_spellings.len(),
      _format_capped_list(&items, surface),
    ));
  }
  if !report.target_candidates.is_empty() {
    let distinct: HashSet<_> = report.target_candidates.iter().map(|c| &c.qname).collect();
    let paths: HashSet<_> = report.target_candidates.iter().map(|c| &c.path).collect();
    let hint = if distinct.len() == report.target_candidates.len() {
      "Qualify the target to pick one."
    } else if paths.len() > 1 {
      "Narrow the search paths to select a source root."
    } else {
      "The declarations share the same search path."
    };
    let items: Vec<String> = report
      .target_candidates
      .iter()
      .map(|c| c.to_string())
      .collect();
    out.push(format!(
      "# note: '{}' is declared in {} places ({}); the answer covers all of them. {hint}",
      target,
      report.target_candidates.len(),
      _format_capped_list(&items, surface),
    ));
  }
  if !report.ambiguous.is_empty() {
    let shown = report.ambiguous.len().min(crate::defaults::AMBIGUOUS_SHOWN);
    out.push(format!(
      "# note: {} supertype reference(s) marked (Ambiguous) — the name can mean \
             more than one type and the referring file does not pick one:",
      report.ambiguous.len()
    ));
    for a in &report.ambiguous[..shown] {
      out.push(format!(
        "#   {}:{} {} -> '{}' could be {}",
        note_field(&a.path),
        a.start_line,
        note_field(&a.name),
        note_field(&a.base),
        a.candidates
          .iter()
          .map(|c| c.to_string())
          .chain(
            a.outside_walk
              .then(|| "a type outside the given path(s)".to_string())
          )
          .collect::<Vec<_>>()
          .join(" or ")
      ));
    }
    if report.ambiguous.len() > shown {
      let remaining = report.ambiguous.len() - shown;
      let hint = match surface {
        NoteSurface::Cli => "(the full list is in --json)",
        NoteSurface::Mcp => "(set json: true for the full list)",
      };
      out.push(format!("#   … and {remaining} more {hint}"));
    }
  }
  out
}

/// One declared type, with the two names that decide what a bare reference
/// to it can mean: the package it sits in and its fully qualified name.
///
/// Enums and C# delegates can be queried even when they have no subtypes.
/// Java and Kotlin enums can also contribute interface edges.
struct TypeEntry<'a> {
  /// Index of the owning `ParseResult`, so a reference can consult the
  /// imports of the file it was written in.
  file: usize,
  /// The adapter's language name. A supertype reference never crosses a
  /// language, so this bounds the candidates before any rule runs.
  lang: &'static str,
  path: &'a Path,
  decl: &'a Declaration,
  rust_modules: Vec<Rc<Module>>,
  /// Enclosing `Namespace` chain, dot-joined. Empty for languages whose
  /// module is a file rather than a declaration (Python, TypeScript) —
  /// the same-package rule then simply does not apply, which is correct:
  /// two Python modules in one directory do not see each other's names.
  package: String,
  /// Index of the enclosing type, shared by every part of a C# partial type.
  owner: Option<usize>,
  /// Index of the declaration representing this type in the walk.
  identity: usize,
  /// `package`, the enclosing type names, and this type's own name.
  qname: String,
}

fn _collect_types<'a>(
  results: &'a [ParseResult],
  rust_modules: &[Vec<Rc<Module>>],
) -> Vec<TypeEntry<'a>> {
  let mut out = Vec::new();
  for (file, r) in results.iter().enumerate() {
    _collect_types_in(&r.declarations, r, file, "", None, &[], &mut out);
  }
  for entry in &mut out {
    entry.rust_modules = rust_modules[entry.file].clone();
  }
  out
}

fn _collect_types_in<'a>(
  decls: &'a [Declaration],
  result: &'a ParseResult,
  file: usize,
  package: &str,
  owner: Option<usize>,
  elixir_parents: &[String],
  out: &mut Vec<TypeEntry<'a>>,
) {
  use DeclarationKind::*;
  for d in decls {
    match d.kind {
      Namespace => {
        let package = _join_dot(package, &d.name);
        _collect_types_in(
          &d.children,
          result,
          file,
          &package,
          None,
          elixir_parents,
          out,
        );
      }
      Class | Struct | Interface | Record | Enum | Delegate => {
        if result.language == "elixir" {
          let qname = if let Some(path) = crate::adapters::elixir::qualified_path(elixir_parents, d)
          {
            path.join(".")
          } else {
            let prefix = elixir_parents.join(".");
            _join_dot(&prefix, &d.name)
          };
          let index = out.len();
          out.push(TypeEntry {
            file,
            lang: result.language,
            path: &result.path,
            decl: d,
            rust_modules: Vec::new(),
            owner: None,
            identity: index,
            package: String::new(),
            qname: qname.clone(),
          });
          let next_parents = if qname.is_empty() {
            elixir_parents.to_vec()
          } else {
            vec![qname]
          };
          _collect_types_in(&d.children, result, file, "", None, &next_parents, out);
          continue;
        }
        let is_pkg_obj = _is_scala_package_object(result.language, d);
        let prefix = owner.map_or(package, |i| out[i].qname.as_str());
        let qname = _join_dot(prefix, &d.name);
        let index = out.len();
        out.push(TypeEntry {
          file,
          lang: result.language,
          path: &result.path,
          decl: d,
          rust_modules: Vec::new(),
          owner,
          identity: index,
          package: package.to_string(),
          qname: qname.clone(),
        });
        if is_pkg_obj {
          // Members of a Scala `package object foo` live in package `foo`
          // rather than nested inside a type named `foo`.
          _collect_types_in(&d.children, result, file, &qname, None, elixir_parents, out);
        } else {
          _collect_types_in(
            &d.children,
            result,
            file,
            package,
            Some(index),
            elixir_parents,
            out,
          );
        }
      }
      _ => _collect_types_in(
        &d.children,
        result,
        file,
        package,
        owner,
        elixir_parents,
        out,
      ),
    }
  }
}

struct NameIndex {
  exact: HashMap<String, Vec<usize>>,
  php_lower: HashMap<String, Vec<usize>>,
}

impl NameIndex {
  fn get(&self, lang: &str, name: &str) -> &[usize] {
    if lang == "php" {
      self
        .php_lower
        .get(&name.to_ascii_lowercase())
        .map(Vec::as_slice)
        .unwrap_or_default()
    } else {
      self.exact.get(name).map(Vec::as_slice).unwrap_or_default()
    }
  }

  fn get_exact(&self, name: &str) -> &[usize] {
    self.exact.get(name).map(Vec::as_slice).unwrap_or_default()
  }

  fn get_target(&self, name: &str) -> Vec<usize> {
    let mut out = self.exact.get(name).cloned().unwrap_or_default();
    if let Some(php) = self.php_lower.get(&name.to_ascii_lowercase()) {
      for &i in php {
        if !out.contains(&i) {
          out.push(i);
        }
      }
    }
    out
  }
}

fn _name_index<'a>(types: &[TypeEntry<'a>]) -> NameIndex {
  let mut exact: HashMap<String, Vec<usize>> = HashMap::new();
  let mut php_lower: HashMap<String, Vec<usize>> = HashMap::new();
  for (i, t) in types.iter().enumerate() {
    // Rust foreign-type `impl` placeholders (`impl_ext::Value`) are subtypes,
    // not type declarations, and must not collide with a trait named `Value`.
    if t.lang == "rust" && t.decl.name.starts_with("impl_") {
      continue;
    }
    let key = normalize_type_name(&t.decl.name);
    if t.lang == "php" {
      php_lower
        .entry(key.to_ascii_lowercase())
        .or_default()
        .push(i);
    }
    exact.entry(key).or_default().push(i);
  }
  NameIndex { exact, php_lower }
}

/// Compare two identifiers (or dotted qualified names) using the language's
/// case sensitivity rules: PHP type and namespace names are ASCII case-insensitive.
fn _eq_ident(lang: &str, a: &str, b: &str) -> bool {
  if lang == "php" {
    a.eq_ignore_ascii_case(b)
  } else {
    a == b
  }
}

/// What an import makes visible.
#[derive(Clone, PartialEq)]
enum Bind {
  /// Exactly this simple name: `import a.b.TextCodec`, `use a::b::Client`.
  Name(String),
  /// Imports a module without identifying which names it contributes.
  Module,
  /// A namespace import binds a module for qualified references.
  ModuleName(String),
  /// A wildcard: `import a.b.*`, `from a.b import *`, `import a.b._`.
  OnDemand,
  /// An enclosing split package clause in Scala (`package cats` above `package data`).
  Package,
  /// A Scala hiding selector (`import a.{B => _}`), suppressing `B` from `import a._`.
  Hide(String),
}

#[derive(Clone)]
enum ImportScope {
  Php(std::ops::Range<usize>),
  Line(u32),
  Rust(String),
}

#[derive(Clone)]
struct RelativeModule {
  root: PathBuf,
  prefix_len: usize,
}

/// One import statement, reduced to what a supertype reference needs from
/// it: the name it binds and the path it names.
#[derive(Clone)]
struct FileImport {
  rust_anchor: Option<Anchor>,
  rust_reexport: bool,
  rust_leading_colon: bool,
  scope: ImportScope,
  line: u32,
  binds: Bind,
  /// Segments of the imported path: `["org", "postgresql", "api",
  /// "codec", "TextCodec"]`, or `["helpers"]` for `from './helpers'`.
  segments: Vec<String>,
  java_static: bool,
  scala_rooted: bool,
  /// The file-relative module path and how many leading import segments it replaces.
  resolved: Option<RelativeModule>,
  /// Narrower scopes shadow wider ones. All bindings in a scope have the same span.
  scope_span: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PythonExported {
  Yes,
  No,
  Unknown,
}

/// Precomputed lookup tables for Python module paths, built once per walk.
struct PythonModuleIndex {
  by_canonical_module: HashMap<PathBuf, Vec<usize>>,
  by_last_segment: HashMap<String, Vec<(usize, Vec<String>)>>,
}

/// Bindings from the syntax trees that supplied the walked declarations.
struct ImportIndex<'a> {
  rust_index: RustIndex,
  results: &'a [ParseResult],
  source_identities: Vec<OnceCell<PathBuf>>,
  python_modules: OnceCell<PythonModuleIndex>,
  cache: RefCell<HashMap<usize, std::rc::Rc<Vec<FileImport>>>>,
}

impl<'a> ImportIndex<'a> {
  fn new(results: &'a [ParseResult]) -> Self {
    Self {
      rust_index: rust_modules::index(results),
      results,
      source_identities: (0..results.len()).map(|_| OnceCell::new()).collect(),
      python_modules: OnceCell::new(),
      cache: RefCell::new(HashMap::new()),
    }
  }

  fn rust_has_macro_scope(&self, file: usize, inline: &str) -> bool {
    match &self.results[file].hierarchy_imports {
      HierarchyImports::Rust { macro_scopes, .. } => macro_scopes.iter().any(|s| s == inline),
      _ => false,
    }
  }

  fn source_identity(&self, file: usize) -> &Path {
    self.source_identities[file]
      .get_or_init(|| crate::file_filter::file_identity(&self.results[file].path))
  }

  fn python_exports(&self, file: usize, name: &str) -> PythonExported {
    let HierarchyImports::Plain {
      lang: Lang::Python,
      bindings,
    } = &self.results[file].hierarchy_imports
    else {
      return if name.starts_with('_') {
        PythonExported::No
      } else {
        PythonExported::Yes
      };
    };
    let Some(all) = bindings.iter().find(|i| i.kind == ImportKind::Exports) else {
      return if name.starts_with('_') {
        PythonExported::No
      } else {
        PythonExported::Yes
      };
    };
    if all.exports.iter().any(|n| n == name) {
      return PythonExported::Yes;
    }
    if all.exports.iter().any(|n| n == "?" || n == "*") {
      return PythonExported::Unknown;
    }
    PythonExported::No
  }

  fn python_modules(&self) -> &PythonModuleIndex {
    self.python_modules.get_or_init(|| {
      let mut by_canonical_module: HashMap<PathBuf, Vec<usize>> = HashMap::new();
      let mut by_last_segment: HashMap<String, Vec<(usize, Vec<String>)>> = HashMap::new();
      for (file_idx, result) in self.results.iter().enumerate() {
        if result.language != "python" {
          continue;
        }
        let canon = self.source_identity(file_idx);
        let is_init = canon.file_stem().and_then(|s| s.to_str()) == Some("__init__");
        let module_path = if is_init {
          canon.parent().unwrap_or(canon).to_path_buf()
        } else {
          canon.with_extension("")
        };
        by_canonical_module
          .entry(module_path)
          .or_default()
          .push(file_idx);
        let mut segs = _path_segments(canon);
        if is_init {
          segs.pop();
        }
        if let Some(last) = segs.last() {
          by_last_segment
            .entry(last.clone())
            .or_default()
            .push((file_idx, segs));
        }
      }
      PythonModuleIndex {
        by_canonical_module,
        by_last_segment,
      }
    })
  }

  /// The imports of `file` that the declaration can see, innermost
  /// scope first.
  ///
  /// The innermost scope that binds a name shadows enclosing scopes.
  /// Every binding of the name at that scope participates in lookup.
  fn visible_from<'imports>(
    &self,
    imports: &'imports [FileImport],
    file: usize,
    decl: &Declaration,
    package: &str,
  ) -> Cow<'imports, [FileImport]> {
    let lang = self.results[file].language;
    if lang == "java" {
      return Cow::Borrowed(imports);
    }
    let mut out: Vec<FileImport> = imports
      .iter()
      .filter_map(|i| {
        let span = match &i.scope {
          ImportScope::Php(bytes) => bytes.contains(&decl.start_byte).then_some(0),
          ImportScope::Rust(scope) => (scope == package).then_some(0),
          ImportScope::Line(line) => {
            let scope = if lang == "scala" {
              _innermost_scala_scope(&self.results[file].declarations, *line as usize)
            } else {
              _innermost_namespace(&self.results[file].declarations, *line as usize)
            };
            match scope {
              Some((start, end)) => (start..=end)
                .contains(&decl.start_line)
                .then_some(end - start),
              None => Some(usize::MAX),
            }
          }
        }?;
        Some(FileImport {
          scope_span: span,
          ..i.clone()
        })
      })
      .collect();
    out.sort_by_key(|i| i.scope_span);
    Cow::Owned(out)
  }

  fn all(&self, file: usize) -> std::rc::Rc<Vec<FileImport>> {
    if let Some(hit) = self.cache.borrow().get(&file) {
      return hit.clone();
    }
    let result = &self.results[file];
    let path = &result.path;
    let entries: Vec<FileImport> = if self.results[file].language == "java" {
      self.results[file]
        .java_imports
        .iter()
        .filter_map(|import| {
          let binds = if import.on_demand {
            Bind::OnDemand
          } else {
            Bind::Name(import.segments.last()?.clone())
          };
          Some(FileImport {
            rust_anchor: None,
            rust_reexport: false,
            rust_leading_colon: false,
            scope: ImportScope::Line(0),
            line: 0,
            binds,
            segments: import.segments.clone(),
            java_static: import.is_static,
            scala_rooted: false,
            resolved: None,
            scope_span: usize::MAX,
          })
        })
        .collect()
    } else {
      match &result.hierarchy_imports {
        HierarchyImports::Php(bindings) => bindings
          .iter()
          .filter_map(|(bytes, raw)| {
            let mut binding = FileImport::from_raw(raw, path, Some(Lang::Php))?;
            binding.scope = ImportScope::Php(bytes.clone());
            Some(binding)
          })
          .collect(),
        HierarchyImports::Rust { imports, .. } => imports
          .iter()
          .filter_map(|item| {
            let raw = &item.raw;
            if raw.kind == ImportKind::Use && raw.local_name.as_deref() == Some("_") {
              return None;
            }
            let (scope, _) = _namespace_at_byte(&result.declarations, item.start_byte);
            let mut binding = FileImport::from_raw(raw, path, Some(Lang::Rust))?;
            if raw.kind == ImportKind::Use
              && binding.segments.len() > 1
              && binding.segments.last().is_some_and(|s| s == "self")
            {
              binding.segments.pop();
              if raw.local_name.is_none() {
                if let Some(last) = binding.segments.last().cloned() {
                  binding.binds = Bind::Name(last);
                }
              }
            }
            if raw.kind == ImportKind::Mod {
              binding.binds = Bind::ModuleName(binding.segments.join("."));
              binding.segments.insert(0, "self".to_string());
            }
            binding.rust_anchor =
              self
                .rust_index
                .anchor_path(file, &scope, &mut binding.segments, item.leading_colon);
            binding.rust_reexport = item.is_reexport;
            binding.rust_leading_colon = item.leading_colon;
            binding.scope = ImportScope::Rust(scope);
            Some(binding)
          })
          .collect(),
        HierarchyImports::Plain { lang, bindings } => bindings
          .iter()
          .filter_map(|raw| FileImport::from_raw(raw, path, Some(*lang)))
          .collect(),
        HierarchyImports::Adapter | HierarchyImports::Java { .. } => Vec::new(),
      }
    };
    let parsed: std::rc::Rc<Vec<FileImport>> = std::rc::Rc::new(entries);
    self.cache.borrow_mut().insert(file, parsed.clone());
    parsed
  }
}

impl FileImport {
  fn from_raw(
    raw: &crate::deps::extract::RawImport,
    from: &Path,
    lang: Option<crate::deps::resolver::build::Lang>,
  ) -> Option<Self> {
    use crate::deps::graph::ImportKind::{Assigned, Bare, Exports, Glob, Package, StarFrom};
    if matches!(raw.kind, Assigned | Exports) {
      return None;
    }
    let path = raw.raw_path.as_deref().unwrap_or(&raw.spec);
    if lang == Some(Lang::Go) {
      // Go import paths are slash-separated and may contain dots in hostnames
      // (`github.com/prometheus/prometheus/discovery`).
      let segments: Vec<String> = path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
      if segments.is_empty() {
        return None;
      }
      let binds = match raw.local_name.as_deref() {
        Some("_") => return None,
        Some(".") => Bind::OnDemand,
        Some(alias) => Bind::ModuleName(alias.to_string()),
        None => Bind::Module,
      };
      return Some(Self {
        rust_anchor: None,
        rust_reexport: false,
        rust_leading_colon: false,
        scope: ImportScope::Line(raw.line),
        line: raw.line,
        binds,
        java_static: false,
        scala_rooted: false,
        resolved: None,
        scope_span: usize::MAX,
        segments,
      });
    }
    let mut segments = _module_segments(path);
    let mut scala_rooted = false;
    if lang == Some(Lang::Scala) && segments.first().is_some_and(|s| s == "_root_") {
      segments.remove(0);
      scala_rooted = true;
    }
    if lang == Some(Lang::Scala) && raw.kind == Package {
      return Some(Self {
        rust_anchor: None,
        rust_reexport: false,
        rust_leading_colon: false,
        scope: ImportScope::Line(raw.line),
        line: raw.line,
        binds: Bind::Package,
        java_static: false,
        scala_rooted,
        resolved: None,
        scope_span: usize::MAX,
        segments,
      });
    }
    if lang == Some(Lang::Scala) && raw.local_name.as_deref() == Some("_") {
      // `import a.{B => _}` hides `B` from a sibling wildcard rather than binding `_`.
      let hidden = segments.pop()?;
      return Some(Self {
        rust_anchor: None,
        rust_reexport: false,
        rust_leading_colon: false,
        scope: ImportScope::Line(raw.line),
        line: raw.line,
        binds: Bind::Hide(hidden),
        java_static: false,
        scala_rooted,
        resolved: None,
        scope_span: usize::MAX,
        segments,
      });
    }
    let binds = if lang == Some(Lang::Python) && raw.kind == Bare {
      // `import a.b` binds a; `import a.b as c` binds c to a.b.
      let local = raw.local_name.clone().or_else(|| {
        segments.truncate(1);
        segments.first().cloned()
      });
      local.map_or(Bind::Module, Bind::ModuleName)
    } else if matches!(raw.kind, Glob | StarFrom) {
      Bind::OnDemand
    } else if let Some(alias) = raw.local_name.clone() {
      Bind::Name(alias)
    } else if lang.is_some_and(_specifier_ends_at_the_item) {
      segments.last().cloned().map_or(Bind::Module, Bind::Name)
    } else {
      Bind::Module
    };
    // A specifier that ends at the item names a module one segment
    // shorter: Python's `from .base import TextCodec` reaches the file
    // `base`, not a `TextCodec` inside it.
    let module_spec = match &binds {
      // Drop the specifier's own last segment, which is the item and
      // not a directory: `from .base import TextCodec` reaches the
      // file `base`. Keyed on the specifier's shape rather than on
      // the bound name, so a rename (`… import Codec as C`) still
      // drops `Codec`.
      Bind::Name(_) => raw
        .spec
        .rsplit_once('/')
        .map(|(head, _)| head)
        .unwrap_or(&raw.spec),
      _ => &raw.spec,
    };
    Some(Self {
      rust_anchor: None,
      rust_reexport: false,
      rust_leading_colon: false,
      scope: ImportScope::Line(raw.line),
      line: raw.line,
      binds,
      java_static: false,
      scala_rooted,
      resolved: _relative_module(module_spec, from),
      // Compilation-unit scope. `visible_from` narrows this for scoped imports.
      scope_span: usize::MAX,
      segments,
    })
  }
}

/// Languages whose deep hierarchy resolvers land in dedicated follow-up PRs
/// keep legacy bare-name matching in Core so no existing edge is dropped
/// before its resolver lands.
fn _uses_legacy_bare_matching(lang: &str) -> bool {
  matches!(lang, "typescript" | "cpp" | "ruby" | "csharp")
}

/// Does this extension name a source file rather than part of a module's
/// own name? A specifier's extension is dropped only for these, so a module
/// directory called `v1.2` keeps its name.
fn _is_a_source_extension(ext: &str) -> bool {
  matches!(ext, "py" | "pyi")
}

/// Is a module in this language a file rather than a declaration?
///
/// A qualified reference in these languages can identify a source file as well as a declaration.
fn _module_is_a_file(lang: &str) -> bool {
  matches!(lang, "python" | "typescript" | "rust")
}

/// Does this language's import specifier spell out the item it imports, so
/// that its last segment is a type name rather than a module name?
fn _specifier_ends_at_the_item(lang: crate::deps::resolver::build::Lang) -> bool {
  use crate::deps::resolver::build::Lang::*;
  matches!(lang, Java | Kotlin | Scala | Python | Php | Rust)
}

/// Where `spec` points when it is relative to the file that wrote it.
fn _relative_module(spec: &str, from: &Path) -> Option<RelativeModule> {
  if !spec.starts_with('.') {
    return None;
  }
  let mut dir = crate::file_filter::file_identity(from)
    .parent()?
    .to_path_buf();
  // Segment by segment, so a bare `..` (Python's `from .. import Base`)
  // climbs like `../` does instead of staying in the path as a literal
  // component no declaration's path ever has.
  for seg in spec.split('/') {
    match seg {
      "" | "." => {}
      ".." => {
        dir.pop();
      }
      _ => dir.push(seg),
    }
  }
  if dir
    .extension()
    .and_then(|e| e.to_str())
    .is_some_and(_is_a_source_extension)
  {
    dir.set_extension("");
  }
  Some(RelativeModule {
    root: dir,
    prefix_len: _module_segments(spec).len(),
  })
}

/// The innermost namespace block containing the byte, or the compilation unit.
fn _namespace_at_byte(mut decls: &[Declaration], byte: usize) -> (String, std::ops::Range<usize>) {
  let mut name = String::new();
  let mut bytes = 0..usize::MAX;
  while let Some(d) = decls
    .iter()
    .find(|d| d.kind == DeclarationKind::Namespace && d.start_byte < byte && byte < d.end_byte)
  {
    name = _join_dot(&name, &d.name);
    bytes = d.start_byte..d.end_byte;
    decls = &d.children;
  }
  (name, bytes)
}

/// The line range of the innermost namespace containing `line`, if any.
fn _innermost_namespace(decls: &[Declaration], line: usize) -> Option<(usize, usize)> {
  for d in decls {
    if d.kind != DeclarationKind::Namespace || line < d.start_line || line > d.end_line {
      continue;
    }
    return _innermost_namespace(&d.children, line).or(Some((d.start_line, d.end_line)));
  }
  None
}

/// The line range of the innermost Scala namespace or type body containing `line`.
fn _innermost_scala_scope(decls: &[Declaration], line: usize) -> Option<(usize, usize)> {
  use DeclarationKind::*;
  for d in decls {
    if !matches!(d.kind, Namespace | Class | Interface | Record | Enum)
      || line < d.start_line
      || line > d.end_line
    {
      continue;
    }
    return _innermost_scala_scope(&d.children, line).or(Some((d.start_line, d.end_line)));
  }
  None
}

/// The declarations a reference written on `from` may even consider.
///
/// A supertype reference never crosses a language family: a Java `extends`
/// clause may name a Kotlin or Scala type on the JVM, never a TypeScript one.
fn _lang_family(lang: &str) -> &str {
  match lang {
    "kotlin" | "scala" => "java",
    "javascript" => "typescript",
    "c" => "cpp",
    other => other,
  }
}

fn _is_scala_package_object(lang: &str, d: &Declaration) -> bool {
  lang == "scala"
    && d
      .signature
      .split_whitespace()
      .take(2)
      .eq(["package", "object"])
}

fn _is_singleton_object(t: &TypeEntry<'_>) -> bool {
  match t.lang {
    "scala" => {
      matches!(
        t.decl.native_kind.as_deref(),
        Some("object" | "case object")
      ) || _is_scala_package_object(t.lang, t.decl)
    }
    "kotlin" => matches!(
      t.decl.native_kind.as_deref(),
      Some("object" | "companion object")
    ),
    _ => false,
  }
}

fn _can_be_supertype(t: &TypeEntry<'_>) -> bool {
  // Nothing extends an enum, a Rust struct, or a Scala/Kotlin singleton object.
  !matches!(t.decl.kind, DeclarationKind::Enum)
    && !(t.lang == "rust" && matches!(t.decl.kind, DeclarationKind::Struct))
    && !_is_singleton_object(t)
}

fn _same_qualified_type(types: &[TypeEntry<'_>], candidates: &[usize]) -> bool {
  let Some(&first) = candidates.first() else {
    return false;
  };
  let t0 = &types[first];
  if t0.lang == "rust" {
    if t0.qname.is_empty() {
      return false;
    }
    if !candidates.iter().all(|&c| types[c].qname == t0.qname) {
      return false;
    }
    if t0.rust_modules.is_empty() {
      return candidates
        .iter()
        .all(|&c| types[c].rust_modules.is_empty() && types[c].file == t0.file);
    }
    return t0.rust_modules.iter().any(|m0| {
      candidates.iter().all(|&c| {
        types[c]
          .rust_modules
          .iter()
          .any(|mc| mc.root == m0.root && mc.path == m0.path)
      })
    });
  }
  if _module_is_a_file(t0.lang) || t0.qname.is_empty() {
    return false;
  }
  candidates
    .iter()
    .all(|&c| _eq_ident(t0.lang, &types[c].qname, &t0.qname))
}

fn _type_candidates_for(
  types: &[TypeEntry<'_>],
  index: &NameIndex,
  from: usize,
  name: &str,
) -> Vec<usize> {
  let lang = types[from].lang;
  let family = _lang_family(lang);
  index
    .get(lang, name)
    .iter()
    .copied()
    .filter(|&c| {
      c != from
        && _lang_family(types[c].lang) == family
        && !_is_scala_package_object(types[c].lang, types[c].decl)
    })
    .collect()
}

fn _candidates_for(
  types: &[TypeEntry<'_>],
  index: &NameIndex,
  from: usize,
  name: &str,
) -> Vec<usize> {
  let family = _lang_family(types[from].lang);
  _type_candidates_for(types, index, from, name)
    .into_iter()
    .filter(|&c| {
      _can_be_supertype(&types[c])
        && (family != "rust" || types[c].decl.kind == DeclarationKind::Interface)
    })
    .collect()
}

/// What a supertype reference resolves to.
enum BaseRef {
  /// Exactly one declaration in the walk — an edge.
  One(usize),
  /// Multiple declarations in a namespace-scoped language sharing the same
  /// non-empty qualified name after nearest-source-root narrowing.
  SameType(Vec<usize>),
  Several {
    candidates: Vec<usize>,
    outside: Vec<Spelling>,
  },
  External(Spelling),
  /// The reference supplied no type or external spelling.
  None,
}

/// The effective type name after lexical bindings and namespace anchors are applied.
#[derive(Clone, PartialEq, Eq)]
struct Spelling {
  reference: TypeReference,
  lang: &'static str,
  module: Option<PathBuf>,
}

impl Spelling {
  fn matches(&self, target: &TypeReference, absolute: bool, need_qualifier: bool) -> bool {
    let target = &target.segments;
    let segments = &self.reference.segments;
    if segments.is_empty()
      || target.is_empty()
      || !_eq_ident(self.lang, segments.last().unwrap(), target.last().unwrap())
    {
      return false;
    }
    let eq_all = |a: &[String], b: &[String]| {
      a.len() == b.len() && a.iter().zip(b).all(|(x, y)| _eq_ident(self.lang, x, y))
    };
    let ends_with =
      |a: &[String], b: &[String]| a.len() >= b.len() && eq_all(&a[a.len() - b.len()..], b);
    if absolute {
      return self.lang == "php" && eq_all(segments, target);
    }
    if self.lang == "rust" && target.first().is_some_and(|s| s == "crate") {
      return eq_all(segments, target);
    }
    if self.lang == "php" {
      return ends_with(segments, target);
    }
    if segments.len() == 1 {
      return !need_qualifier;
    }
    ends_with(segments, target)
  }
}

#[derive(Clone, Copy)]
struct Lookup<'q, 'r> {
  imports: &'q ImportIndex<'r>,
  types: &'q [TypeEntry<'r>],
  index: &'q NameIndex,
  member_ancestors: &'q RefCell<HashMap<usize, Option<Vec<usize>>>>,
  from: usize,
}

/// Keep the nearest copies of a qualified type declared in several source trees.
fn _nearest_source_root(lookup: &Lookup<'_, '_>, spelling: &[String], candidates: &mut Vec<usize>) {
  let [first, _, ..] = candidates.as_slice() else {
    return;
  };
  let types = lookup.types;
  let from = lookup.from;
  let first = &types[*first];
  if !candidates
    .iter()
    .all(|&i| _eq_ident(first.lang, &types[i].qname, &first.qname))
  {
    return;
  }
  if _module_is_a_file(first.lang) {
    // The declaration name omits its module. Only a reference that identifies
    // the same module path for every candidate can select between source roots.
    if spelling.len() <= first.qname.split('.').count()
      || !candidates
        .iter()
        .all(|&i| _qualifiers_agree(&types[i], lookup.imports, spelling))
    {
      return;
    }
  }
  let directory = |i: usize| {
    lookup
      .imports
      .source_identity(types[i].file)
      .parent()
      .unwrap_or(Path::new(""))
  };
  let from_dir = directory(from);
  let shared = |i: &usize| {
    from_dir
      .components()
      .zip(directory(*i).components())
      .take_while(|(a, b)| a == b)
      .count()
  };
  if let Some(best) = candidates.iter().map(shared).max() {
    candidates.retain(|i| shared(i) == best);
  }
}

impl Lookup<'_, '_> {
  fn candidates(&self, path: &TypeReference) -> Vec<usize> {
    path.segments.last().map_or_else(Vec::new, |name| {
      _candidates_for(self.types, self.index, self.from, name)
    })
  }

  /// Convert a spelling and its surviving declarations to an edge, an external name, or a tie.
  fn finish(&self, mut live: Vec<usize>, spelling: Spelling) -> BaseRef {
    live.retain(|&c| _can_be_supertype(&self.types[c]));
    self.finish_raw(live, spelling)
  }

  fn resolve(&self, base: &str) -> BaseRef {
    let from = self.from;
    let types = self.types;
    let file = types[from].file;
    let lang = types[from].lang;
    let base = if lang == "java" {
      crate::type_reference::without_block_comments(base)
    } else {
      Cow::Borrowed(base)
    };
    let reference = TypeReference::parse(&base);
    if reference.segments.is_empty() {
      return BaseRef::None;
    }
    let file_imports = self.imports.all(file);
    let visible =
      self
        .imports
        .visible_from(&file_imports, file, types[from].decl, &types[from].package);
    let spelling = Spelling {
      reference,
      lang,
      module: None,
    };
    match lang {
      "java" => self.resolve_java(&visible, spelling),
      "kotlin" => self.resolve_kotlin(&visible, spelling),
      "scala" => self.resolve_scala(&visible, spelling),
      "python" => self.resolve_python(&visible, spelling),
      "go" => self.resolve_go(&visible, spelling),
      "php" => {
        let php_global = base.trim_start().starts_with('\\');
        let php_relative = spelling
          .reference
          .segments
          .first()
          .is_some_and(|s| s.eq_ignore_ascii_case("namespace"));
        self.resolve_php(&visible, spelling, php_global, php_relative)
      }
      "elixir" => self.resolve_elixir(spelling),
      "rust" => self.resolve_rust(&visible, spelling, base.trim_start().starts_with("::")),
      _ => BaseRef::External(spelling),
    }
  }

  fn resolve_rust(
    &self,
    visible: &[FileImport],
    mut spelling: Spelling,
    leading_colon: bool,
  ) -> BaseRef {
    let from = self.from;
    let file = self.types[from].file;
    let inline_scope = &self.types[from].package;
    let segments = &spelling.reference.segments;
    if segments.is_empty() {
      return BaseRef::None;
    }

    // 1. Direct `crate::`, `self::`, `super::` path in the base itself.
    if !leading_colon && matches!(segments[0].as_str(), "crate" | "self" | "super") {
      if segments.len() == 2 && segments[0] == "self" {
        let name = &segments[1];
        let local = self.rust_local_traits(name);
        if !local.is_empty() {
          return self.finish(local, spelling);
        }
      }
      let mut path_segs = segments.clone();
      let is_self_path = segments[0] == "self";
      if let Some(anchor) =
        self
          .imports
          .rust_index
          .anchor_path(file, inline_scope, &mut path_segs, false)
      {
        spelling.reference = TypeReference {
          arities: vec![0; path_segs.len()],
          segments: path_segs,
        };
        let allow_private = is_self_path.then_some((file, inline_scope.as_str()));
        return self.resolve_rust_anchor(&anchor, &[], spelling, allow_private);
      }
    }

    // 2. Leading `::crate_name::...` absolute crate path.
    if leading_colon {
      if let Some(anchor) = self
        .imports
        .rust_index
        .anchor_lib_crate(&segments[0], &segments[1..])
      {
        return self.resolve_rust_anchor(&anchor, &[], spelling, None);
      }
      return BaseRef::External(spelling);
    }

    let head = &segments[0];
    let rest = &segments[1..];

    // 3. Bare trait name (`impl AsyncRead for Foo {}`).
    if rest.is_empty() {
      // Local trait in the same module outranks imports: in Rust a module
      // cannot declare a trait and import another trait under the same name,
      // so `pub use derive::Base` beside `pub trait Base` is a derive macro.
      let local = self.rust_local_traits(head);
      if !local.is_empty() {
        return self.finish(local, spelling);
      }

      // Explicit `use` bindings for `head`.
      let explicit: Vec<&FileImport> = visible
        .iter()
        .filter(|i| matches!(&i.binds, Bind::Name(n) if n == head))
        .collect();
      if !explicit.is_empty() {
        return self.resolve_rust_bindings(visible, &explicit, &[], &spelling);
      }

      // Glob imports (`use super::*;`, `use crate::prelude::*;`, `use my_crate::prelude::*;`).
      if let Some(from_glob) = self.resolve_rust_globs(visible, segments, &spelling) {
        return from_glob;
      }

      // Rust prelude traits (`Clone`, `From`, `Iterator`, `Future`, ...) are
      // always in scope externally when not declared or imported locally.
      if _is_rust_prelude_trait(head) {
        return BaseRef::External(spelling);
      }

      // Bare unimported non-prelude trait name: could come from a macro
      // (`cfg_if! { use ...; }`), `include!()`, or standalone fixture files.
      return self.rust_unfollowable_fallback(&spelling, None);
    }

    // 4. Qualified multi-segment path (`api::Base`, `my_crate::io::AsyncRead`, `std::ops::Index`).
    // 4a. Explicit `use` binding for the head segment (`use crate::one as Api; impl Api::Base`).
    let explicit: Vec<&FileImport> = visible
      .iter()
      .filter(|i| matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if n == head))
      .collect();
    if !explicit.is_empty() {
      return self.resolve_rust_bindings(visible, &explicit, rest, &spelling);
    }

    // 4b. Local child module (inline `mod private { ... }` or external `mod base;`).
    if let Some(anchor) =
      self
        .imports
        .rust_index
        .anchor_path(file, inline_scope, &mut segments.clone(), false)
    {
      return self.resolve_rust_anchor(&anchor, &[], spelling, None);
    }
    // Inline child module inside an unreached file (`file_modules` empty).
    if self.types[from].rust_modules.is_empty() {
      let mut child_pkg = inline_scope.clone();
      for seg in &segments[..segments.len() - 1] {
        child_pkg = _join_dot(&child_pkg, seg);
      }
      let local_child: Vec<usize> = self
        .candidates(&spelling.reference)
        .into_iter()
        .filter(|&c| {
          self.types[c].file == file
            && self.types[c].package == child_pkg
            && self.types[c].owner.is_none()
        })
        .collect();
      if !local_child.is_empty() {
        return self.finish(local_child, spelling);
      }
    }

    // 4c. Rust sysroot / stdlib crates never match local project traits.
    if _is_rust_stdlib_crate(head) {
      return BaseRef::External(spelling);
    }

    // 4d. Glob imports that bring a submodule into scope (`use crate::foo::*; impl bar::Trait`).
    if let Some(from_glob) = self.resolve_rust_globs(visible, segments, &spelling) {
      return from_glob;
    }

    // 4e. Standalone Rust files without a Cargo package (e.g. fixture directories).
    let mut live = self.candidates(&spelling.reference);
    live.retain(|&c| _qualifiers_agree(&self.types[c], self.imports, segments));
    if !live.is_empty() {
      return self.finish(live, spelling);
    }

    // If the current scope contains a macro invocation, a macro could have
    // declared a child module `head` hiding a same-package trait.
    if self.imports.rust_has_macro_scope(file, inline_scope)
      && self.imports.rust_index.file_package[file].is_some()
    {
      let pkg = self.imports.rust_index.file_package[file].as_ref();
      let matching_unreached: Vec<usize> = self
        .candidates(&spelling.reference)
        .into_iter()
        .filter(|&c| {
          self.types[c].rust_modules.is_empty()
            && self.imports.rust_index.file_package[self.types[c].file].as_ref() == pkg
        })
        .collect();
      if !matching_unreached.is_empty() {
        return BaseRef::Several {
          candidates: matching_unreached,
          outside: vec![spelling],
        };
      }
    }

    BaseRef::External(spelling)
  }

  fn rust_local_traits(&self, name: &str) -> Vec<usize> {
    let file = self.types[self.from].file;
    let package = &self.types[self.from].package;
    _candidates_for(self.types, self.index, self.from, name)
      .into_iter()
      .filter(|&c| {
        self.types[c].file == file
          && self.types[c].package == *package
          && self.types[c].owner.is_none()
      })
      .collect()
  }

  fn resolve_rust_bindings(
    &self,
    visible: &[FileImport],
    bindings: &[&FileImport],
    rest: &[String],
    original: &Spelling,
  ) -> BaseRef {
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    let mut unpinned = false;
    let mut visited_aliases = HashSet::new();
    for binding in bindings {
      let mut expanded_segs = binding.segments.clone();
      expanded_segs.extend_from_slice(rest);
      let expanded = Spelling {
        reference: TypeReference {
          arities: vec![0; expanded_segs.len()],
          segments: expanded_segs,
        },
        lang: "rust",
        module: None,
      };
      let resolved =
        self.resolve_one_rust_binding(visible, binding, rest, expanded, &mut visited_aliases);
      match resolved {
        BaseRef::One(one) => candidates.push(one),
        BaseRef::SameType(copies) => candidates.extend(copies),
        BaseRef::Several {
          candidates: more,
          outside: ext,
        } => {
          unpinned = true;
          candidates.extend(more);
          for s in ext {
            if !outside.contains(&s) {
              outside.push(s);
            }
          }
        }
        BaseRef::External(s) => {
          if !outside.contains(&s) {
            outside.push(s);
          }
        }
        BaseRef::None => {}
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    if unpinned {
      return BaseRef::Several {
        candidates,
        outside,
      };
    }
    match (candidates.as_slice(), outside.len()) {
      ([], 0) => BaseRef::None,
      ([], 1) => BaseRef::External(outside.pop().unwrap()),
      ([], _) => BaseRef::Several {
        candidates,
        outside,
      },
      (_, 0) => self.finish(candidates, original.clone()),
      _ => BaseRef::Several {
        candidates,
        outside,
      },
    }
  }

  fn resolve_one_rust_binding(
    &self,
    visible: &[FileImport],
    binding: &FileImport,
    rest: &[String],
    expanded: Spelling,
    visited_aliases: &mut HashSet<String>,
  ) -> BaseRef {
    if let Some(anchor) = &binding.rust_anchor {
      return self.resolve_rust_anchor(anchor, rest, expanded, None);
    }
    // Unanchored binding: check stdlib first, then same-scope alias chaining,
    // then standalone file path matching (for fixture directories without lib.rs).
    let Some(first) = binding.segments.first() else {
      return BaseRef::None;
    };
    if binding.rust_leading_colon || _is_rust_stdlib_crate(first) {
      return BaseRef::External(expanded);
    }
    if binding.segments.len() > 1 && visited_aliases.insert(first.clone()) {
      let mut chain_rest = binding.segments[1..].to_vec();
      chain_rest.extend_from_slice(rest);
      let chained: Vec<&FileImport> = visible
        .iter()
        .filter(|i| {
          !std::ptr::eq(*i, binding)
            && matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if n == first)
        })
        .collect();
      if !chained.is_empty() {
        let mut cands = Vec::new();
        let mut ext = Vec::new();
        let mut unpinned = false;
        for next in chained {
          let mut next_segs = next.segments.clone();
          next_segs.extend_from_slice(&chain_rest);
          let next_sp = Spelling {
            reference: TypeReference {
              arities: vec![0; next_segs.len()],
              segments: next_segs,
            },
            lang: "rust",
            module: None,
          };
          match self.resolve_one_rust_binding(visible, next, &chain_rest, next_sp, visited_aliases)
          {
            BaseRef::One(one) => cands.push(one),
            BaseRef::SameType(copies) => cands.extend(copies),
            BaseRef::Several {
              candidates: more,
              outside: o,
            } => {
              unpinned = true;
              cands.extend(more);
              ext.extend(o);
            }
            BaseRef::External(s) if !ext.contains(&s) => ext.push(s),
            _ => {}
          }
        }
        visited_aliases.remove(first);
        cands.sort_unstable();
        cands.dedup();
        if unpinned {
          return BaseRef::Several {
            candidates: cands,
            outside: ext,
          };
        }
        return match (cands.as_slice(), ext.len()) {
          ([], 0) => BaseRef::None,
          ([], 1) => BaseRef::External(ext.pop().unwrap()),
          ([], _) => BaseRef::Several {
            candidates: cands,
            outside: ext,
          },
          (_, 0) => self.finish(cands, expanded),
          _ => BaseRef::Several {
            candidates: cands,
            outside: ext,
          },
        };
      }
      visited_aliases.remove(first);
    }
    let mut live = self.candidates(&expanded.reference);
    live.retain(|&c| {
      _matches_import_path(
        &self.types[c],
        self.imports,
        binding,
        &expanded.reference.segments,
      )
    });
    self.finish(live, expanded)
  }

  fn resolve_rust_globs(
    &self,
    visible: &[FileImport],
    segments: &[String],
    spelling: &Spelling,
  ) -> Option<BaseRef> {
    let globs: Vec<&FileImport> = visible
      .iter()
      .filter(|i| i.binds == Bind::OnDemand)
      .collect();
    if globs.is_empty() {
      return None;
    }
    let mut found = Vec::new();
    let mut outside = Vec::new();
    let mut any_unfollowable = false;
    let mut unfollowable_root: Option<Rc<Path>> = None;
    for imp in globs {
      match &imp.rust_anchor {
        Some(Anchor::Crates(targets)) => {
          for (root, base_path) in targets {
            let mut rem = base_path[1..].to_vec();
            rem.extend_from_slice(segments);
            let mut visited = HashSet::new();
            let mut outcome = RustPathOutcome::default();
            _walk_rust_path(
              self.types,
              self.imports,
              self.index,
              Some(self.from),
              root,
              &[],
              &rem,
              None,
              &mut visited,
              0,
              &mut outcome,
            );
            found.extend(outcome.candidates);
            for s in outcome.external {
              if !outside.contains(&s) {
                outside.push(s);
              }
            }
            if outcome.unfollowable {
              any_unfollowable = true;
              if unfollowable_root.is_none() && targets.len() == 1 {
                unfollowable_root = Some(root.clone());
              }
            }
          }
        }
        Some(Anchor::Unreached) => {
          any_unfollowable = true;
        }
        Some(Anchor::AboveRoot) => {}
        None => {
          // External glob import (`use std::io::prelude::*;`, `use futures::prelude::*;`).
          let mut segs = imp.segments.clone();
          segs.extend_from_slice(segments);
          let ext = Spelling {
            reference: TypeReference {
              arities: vec![0; segs.len()],
              segments: segs,
            },
            lang: "rust",
            module: None,
          };
          if !outside.contains(&ext) {
            outside.push(ext);
          }
        }
      }
    }
    found.sort_unstable();
    found.dedup();
    if !found.is_empty() {
      return Some(self.finish(found, spelling.clone()));
    }
    if any_unfollowable {
      return Some(self.rust_unfollowable_fallback(spelling, unfollowable_root.as_ref()));
    }
    if !outside.is_empty() {
      if outside.len() == 1 {
        return Some(BaseRef::External(outside.pop().unwrap()));
      }
      return Some(BaseRef::Several {
        candidates: Vec::new(),
        outside,
      });
    }
    None
  }

  fn resolve_rust_anchor(
    &self,
    anchor: &Anchor,
    extra_tail: &[String],
    spelling: Spelling,
    allow_private: Option<(usize, &str)>,
  ) -> BaseRef {
    match anchor {
      Anchor::AboveRoot => return BaseRef::None,
      Anchor::Unreached => return self.rust_unfollowable_fallback(&spelling, None),
      Anchor::Crates(_) => {}
    }
    let Some(targets) = anchor.targets() else {
      return BaseRef::None;
    };
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    let mut any_unfollowable = false;
    let mut unfollowable_roots: Vec<Rc<Path>> = Vec::new();
    for (root, base_path) in targets {
      let mut remaining = base_path[1..].to_vec();
      remaining.extend(extra_tail.iter().cloned());
      if remaining.is_empty() {
        continue;
      }
      let mut visited = HashSet::new();
      let mut outcome = RustPathOutcome::default();
      _walk_rust_path(
        self.types,
        self.imports,
        self.index,
        Some(self.from),
        root,
        &[],
        &remaining,
        allow_private,
        &mut visited,
        0,
        &mut outcome,
      );
      if !outcome.candidates.is_empty() {
        candidates.extend(outcome.candidates);
      } else if outcome.unfollowable {
        any_unfollowable = true;
        if !unfollowable_roots.contains(root) {
          unfollowable_roots.push(root.clone());
        }
      } else if !outcome.external.is_empty() {
        for s in outcome.external {
          if !outside.contains(&s) {
            outside.push(s);
          }
        }
      } else {
        let mut full = base_path.clone();
        full.extend(extra_tail.iter().cloned());
        let sp = Spelling {
          reference: TypeReference {
            arities: vec![0; full.len()],
            segments: full,
          },
          lang: "rust",
          module: Some(root.to_path_buf()),
        };
        if !outside.contains(&sp) {
          outside.push(sp);
        }
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    if !candidates.is_empty() {
      if outside.is_empty() && !any_unfollowable {
        return self.finish(
          candidates,
          Spelling {
            module: anchor.root().map(Path::to_owned),
            ..spelling
          },
        );
      }
      if outside.is_empty() {
        outside.push(spelling);
      }
      return BaseRef::Several {
        candidates,
        outside,
      };
    }
    if any_unfollowable {
      let mut fallback_cands = Vec::new();
      for root in &unfollowable_roots {
        fallback_cands.extend(self.rust_unfollowable_candidates(&spelling, Some(root)));
      }
      fallback_cands.sort_unstable();
      fallback_cands.dedup();
      if !fallback_cands.is_empty() {
        if outside.is_empty() {
          outside.push(spelling);
        }
        return BaseRef::Several {
          candidates: fallback_cands,
          outside,
        };
      }
      return BaseRef::External(spelling);
    }
    if outside.is_empty() {
      return BaseRef::External(spelling);
    }
    let same_path = outside
      .windows(2)
      .all(|w| w[0].reference.segments == w[1].reference.segments);
    if same_path {
      BaseRef::External(outside.pop().unwrap())
    } else {
      BaseRef::Several {
        candidates,
        outside,
      }
    }
  }

  fn rust_unfollowable_candidates(
    &self,
    spelling: &Spelling,
    target_root: Option<&Rc<Path>>,
  ) -> Vec<usize> {
    let Some(name) = spelling.reference.segments.last() else {
      return Vec::new();
    };
    let all = _candidates_for(self.types, self.index, self.from, name);
    if all.is_empty() {
      return all;
    }
    let rust = &self.imports.rust_index;
    if let Some(root) = target_root {
      let target_pkg = rust.root_package.get(root);
      return all
        .into_iter()
        .filter(|&c| {
          let t = &self.types[c];
          if t.rust_modules.iter().any(|m| m.root == *root) {
            return true;
          }
          if !t.rust_modules.is_empty() {
            return false;
          }
          match target_pkg {
            Some(pkg) => rust.file_package[t.file].as_ref() == Some(pkg),
            None => {
              rust.file_package[t.file].is_none()
                && root
                  .parent()
                  .is_none_or(|dir| self.imports.source_identity(t.file).starts_with(dir))
            }
          }
        })
        .collect();
    }
    let from_pkg = &rust.file_package[self.types[self.from].file];
    all
      .into_iter()
      .filter(|&c| match from_pkg {
        Some(pkg) => rust.file_package[self.types[c].file].as_ref() == Some(pkg),
        None => rust.file_package[self.types[c].file].is_none(),
      })
      .collect()
  }

  fn rust_unfollowable_fallback(
    &self,
    spelling: &Spelling,
    target_root: Option<&Rc<Path>>,
  ) -> BaseRef {
    let candidates = self.rust_unfollowable_candidates(spelling, target_root);
    if candidates.is_empty() {
      BaseRef::External(spelling.clone())
    } else {
      BaseRef::Several {
        candidates,
        outside: vec![spelling.clone()],
      }
    }
  }

  fn resolve_elixir(&self, spelling: Spelling) -> BaseRef {
    // ElixirAdapter already expands aliases and `__MODULE__` inside each
    // module's lexical scope, so bases carry exact qualified module names.
    let qname = spelling.reference.segments.join(".");
    let mut live = self.candidates(&spelling.reference);
    live.retain(|&c| self.types[c].qname == qname);
    self.finish(live, spelling)
  }

  fn resolve_php(
    &self,
    visible: &[FileImport],
    spelling: Spelling,
    php_global: bool,
    php_relative: bool,
  ) -> BaseRef {
    let reference = &spelling.reference;
    if !php_global && !php_relative {
      if let Some(bound) = self.bound(visible.iter(), reference) {
        return bound;
      }
    }
    let mut path = Vec::new();
    if !php_global {
      path.extend(_type_ref_segments(&self.types[self.from].package));
    }
    path.extend_from_slice(&reference.segments[usize::from(php_relative)..]);
    let qname = path.join(".");
    let mut live = self.candidates(reference);
    live.retain(|&c| _eq_ident("php", &self.types[c].qname, &qname));
    self.finish(
      live,
      Spelling {
        reference: TypeReference::parse(&qname),
        ..spelling
      },
    )
  }

  fn resolve_kotlin(&self, visible: &[FileImport], spelling: Spelling) -> BaseRef {
    use java_resolution::{append_java_path, java_path, Heads};
    let segments = &spelling.reference.segments;
    let head = &segments[0];
    if let Some(members) = self.inherited_lexical_member(head) {
      return self.nested_type(members, spelling);
    }
    if let Some(bound) = self.jvm_explicit_bound(visible, &spelling, false) {
      return bound;
    }
    let candidates = if segments.len() > 1 {
      _type_candidates_for(self.types, self.index, self.from, head)
    } else {
      _candidates_for(self.types, self.index, self.from, head)
    };
    let local: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| {
        self.types[c].owner.is_none() && self.types[c].package == self.types[self.from].package
      })
      .collect();
    if !local.is_empty() {
      return self.nested_type(local, spelling);
    }
    let mut known = Heads::default();
    let mut possible = Heads::default();
    let platform_local: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| {
        self.types[c].owner.is_none()
          && matches!(self.types[c].package.as_str(), "java.lang" | "kotlin")
      })
      .collect();
    known.local.extend(platform_local);
    if known.local.is_empty() && _is_kotlin_platform_type(head) {
      let pkg = if java_resolution::platform_type(head) {
        ["java", "lang", head.as_str()]
      } else {
        ["kotlin", "", head.as_str()]
      };
      let segs = pkg.into_iter().filter(|s| !s.is_empty());
      known.outside.push(java_path(&spelling, segs));
    }
    for directive in visible.iter().filter(|i| i.binds == Bind::OnDemand) {
      let imported_from = java_path(&spelling, directive.segments.iter().map(String::as_str));
      let mut res = Heads::default();
      match self.absolute_owner(imported_from) {
        BaseRef::One(owner) => res.local.extend(self.jvm_direct_members(owner, head)),
        BaseRef::SameType(owners) => {
          for owner in owners {
            res.local.extend(self.jvm_direct_members(owner, head));
          }
        }
        BaseRef::Several {
          candidates: owners,
          outside,
        } => {
          for owner in owners {
            res.local.extend(self.jvm_direct_members(owner, head));
          }
          res.outside.extend(
            outside
              .into_iter()
              .map(|p| append_java_path(p, [head.as_str()])),
          );
        }
        BaseRef::External(owner) => {
          let pkg = directive.segments.join(".");
          res.local.extend(
            candidates
              .iter()
              .copied()
              .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == pkg),
          );
          if res.local.is_empty() {
            res.outside.push(append_java_path(owner, [head.as_str()]));
          }
        }
        BaseRef::None => {}
      }
      let base_ref = res.into_base(self, spelling.clone());
      match &base_ref {
        BaseRef::External(_) => possible.push(base_ref),
        BaseRef::Several { candidates, .. } if candidates.is_empty() => possible.push(base_ref),
        _ => known.push(base_ref),
      }
    }
    if !known.is_empty() {
      return known.follow(self, spelling);
    }
    if segments.len() > 1 {
      let absolute = self.absolute_type(spelling.clone());
      if possible.is_empty() || !matches!(absolute, BaseRef::External(_)) {
        return absolute;
      }
      let mut alternatives = Heads::default();
      alternatives.push(possible.follow(self, spelling.clone()));
      alternatives.push(absolute);
      return alternatives.into_base(self, spelling);
    }
    if !possible.is_empty() {
      return possible.follow(self, spelling);
    }
    let tops: Vec<_> = candidates
      .into_iter()
      .filter(|&c| self.types[c].owner.is_none())
      .collect();
    if tops.len() > 1 {
      return self.finish(tops, spelling);
    }
    BaseRef::External(spelling)
  }

  fn resolve_scala(&self, visible: &[FileImport], mut spelling: Spelling) -> BaseRef {
    use java_resolution::{append_java_path, java_path, Heads};
    if spelling
      .reference
      .segments
      .first()
      .is_some_and(|s| s == "_root_")
      && spelling.reference.segments.len() > 1
    {
      spelling.reference.segments.remove(0);
      spelling.reference.arities.remove(0);
      return self.absolute_type(spelling);
    }
    let segments = &spelling.reference.segments;
    let head = &segments[0];
    if let Some(members) = self.inherited_lexical_member(head) {
      return self.nested_type(members, spelling);
    }
    if let Some(bound) = self.jvm_explicit_bound(visible, &spelling, true) {
      return bound;
    }
    let file = self.types[self.from].file;
    let package = &self.types[self.from].package;
    let candidates = if segments.len() > 1 {
      _type_candidates_for(self.types, self.index, self.from, head)
    } else {
      _candidates_for(self.types, self.index, self.from, head)
    };
    // In Scala, definitions in the same compilation unit outrank wildcard
    // imports, while wildcard imports (`import q._`) outrank other files in
    // the same package and outer split `package` clauses.
    let same_file: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| {
        self.types[c].file == file
          && self.types[c].owner.is_none()
          && self.types[c].package == *package
      })
      .collect();
    if !same_file.is_empty() {
      return self.nested_type(same_file, spelling);
    }

    let hidden: HashSet<(Vec<String>, &str)> = visible
      .iter()
      .filter_map(|i| match &i.binds {
        Bind::Hide(name) => Some((i.segments.clone(), name.as_str())),
        _ => None,
      })
      .collect();

    let mut wildcard_known = Heads::default();
    let mut wildcard_possible = Heads::default();
    for directive in visible.iter().filter(|i| i.binds == Bind::OnDemand) {
      if hidden.contains(&(directive.segments.clone(), head.as_str())) {
        continue;
      }
      let res = self.scala_resolve_wildcard(directive, visible, head, &candidates, &spelling);
      match &res {
        BaseRef::External(_) => wildcard_possible.push(res),
        BaseRef::Several { candidates, .. } if candidates.is_empty() => wildcard_possible.push(res),
        _ => wildcard_known.push(res),
      }
    }
    if !wildcard_known.is_empty() {
      return wildcard_known.follow(self, spelling);
    }

    // Other files in the same package, then outer split packages innermost-first.
    let same_pkg: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == *package)
      .collect();
    if !same_pkg.is_empty() {
      return self.nested_type(same_pkg, spelling);
    }
    let mut outer_pkgs: Vec<String> = visible
      .iter()
      .filter(|i| i.binds == Bind::Package)
      .map(|i| i.segments.join("."))
      .collect();
    outer_pkgs.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    outer_pkgs.dedup();
    for outer in &outer_pkgs {
      let outer_hits: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == *outer)
        .collect();
      if !outer_hits.is_empty() {
        return self.nested_type(outer_hits, spelling);
      }
    }

    // Implicit JVM / Scala platform types (`java.lang._`, `scala._`).
    let platform_local: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| {
        self.types[c].owner.is_none()
          && matches!(self.types[c].package.as_str(), "java.lang" | "scala")
      })
      .collect();
    if !platform_local.is_empty() {
      return self.nested_type(platform_local, spelling);
    }
    if _is_scala_platform_type(head) {
      let pkg = if java_resolution::platform_type(head) {
        ["java", "lang", head.as_str()]
      } else {
        ["scala", "", head.as_str()]
      };
      let base = java_path(&spelling, pkg.into_iter().filter(|s| !s.is_empty()));
      let tail = &segments[1..];
      return BaseRef::External(append_java_path(base, tail.iter().map(String::as_str)));
    }

    if segments.len() > 1 {
      // Relative qualified reference inside current package or outer split packages,
      // then absolute root path.
      for prefix in std::iter::once(package.as_str())
        .chain(outer_pkgs.iter().map(String::as_str))
        .filter(|p| !p.is_empty())
      {
        let mut rel_segs: Vec<String> = prefix.split('.').map(str::to_owned).collect();
        rel_segs.extend_from_slice(segments);
        let rel_spelling = Spelling {
          reference: TypeReference {
            arities: vec![0; rel_segs.len()],
            segments: rel_segs,
          },
          ..spelling.clone()
        };
        let rel = self.absolute_type(rel_spelling);
        if !matches!(rel, BaseRef::External(_)) {
          return rel;
        }
      }
      let absolute = self.absolute_type(spelling.clone());
      if wildcard_possible.is_empty() || !matches!(absolute, BaseRef::External(_)) {
        return absolute;
      }
      let mut alternatives = Heads::default();
      alternatives.push(wildcard_possible.follow(self, spelling.clone()));
      alternatives.push(absolute);
      return alternatives.into_base(self, spelling);
    }
    if !wildcard_possible.is_empty() {
      return wildcard_possible.follow(self, spelling);
    }
    let tops: Vec<_> = candidates
      .into_iter()
      .filter(|&c| self.types[c].owner.is_none())
      .collect();
    if tops.len() > 1 {
      return self.finish(tops, spelling);
    }
    BaseRef::External(spelling)
  }

  fn scala_prefix_candidates(
    &self,
    directive: &FileImport,
    visible: &[FileImport],
  ) -> Vec<Vec<String>> {
    if directive.scala_rooted {
      return vec![directive.segments.clone()];
    }
    let mut out = vec![directive.segments.clone()];
    let package = &self.types[self.from].package;
    if !package.is_empty() {
      let mut rel: Vec<String> = package.split('.').map(str::to_owned).collect();
      rel.extend(directive.segments.iter().cloned());
      out.push(rel);
    }
    for outer in visible.iter().filter(|i| i.binds == Bind::Package) {
      let mut rel = outer.segments.clone();
      rel.extend(directive.segments.iter().cloned());
      out.push(rel);
    }
    out
  }

  fn scala_resolve_wildcard(
    &self,
    directive: &FileImport,
    visible: &[FileImport],
    head: &str,
    candidates: &[usize],
    spelling: &Spelling,
  ) -> BaseRef {
    use java_resolution::{append_java_path, java_path, Heads};
    let mut res = Heads::default();
    let mut fallback_outside = None;
    for prefix in self.scala_prefix_candidates(directive, visible) {
      let imported_from = java_path(spelling, prefix.iter().map(String::as_str));
      match self.absolute_owner(imported_from) {
        BaseRef::One(owner) => {
          let members = self.jvm_direct_members(owner, head);
          if !members.is_empty() {
            res.local.extend(members);
            break;
          }
        }
        BaseRef::SameType(owners) => {
          let mut found = Vec::new();
          for owner in owners {
            found.extend(self.jvm_direct_members(owner, head));
          }
          if !found.is_empty() {
            res.local.extend(found);
            break;
          }
        }
        BaseRef::Several {
          candidates: owners,
          outside,
        } => {
          for owner in owners {
            res.local.extend(self.jvm_direct_members(owner, head));
          }
          res
            .outside
            .extend(outside.into_iter().map(|p| append_java_path(p, [head])));
          if !res.is_empty() {
            break;
          }
        }
        BaseRef::External(owner) => {
          let pkg = prefix.join(".");
          let hits: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == pkg)
            .collect();
          if !hits.is_empty() {
            res.local.extend(hits);
            break;
          }
          if fallback_outside.is_none() {
            fallback_outside = Some(append_java_path(owner, [head]));
          }
        }
        BaseRef::None => {}
      }
    }
    if res.is_empty() {
      if let Some(out) = fallback_outside {
        res.outside.push(out);
      }
    }
    res.into_base(self, spelling.clone())
  }

  /// Explicit import lookup shared by Kotlin and Scala, supporting both direct
  /// qualified matches and inherited nested members (`Outer.InheritedNested`).
  fn jvm_explicit_bound(
    &self,
    visible: &[FileImport],
    spelling: &Spelling,
    scala_relative: bool,
  ) -> Option<BaseRef> {
    use java_resolution::{append_java_path, java_path, Heads};
    let head = spelling.reference.segments.first()?;
    let mut bindings = visible
      .iter()
      .filter(|i| matches!(&i.binds, Bind::Name(n) if n == head))
      .peekable();
    let scope = bindings.peek()?.scope_span;
    let mut bound = Heads::default();
    let tail = &spelling.reference.segments[1..];
    for directive in bindings.take_while(|i| i.scope_span == scope) {
      let prefixes = if scala_relative {
        self.scala_prefix_candidates(directive, visible)
      } else {
        vec![directive.segments.clone()]
      };
      let mut resolved_one = None;
      let mut fallback = None;
      for segs in prefixes {
        let imported = java_path(spelling, segs.iter().map(String::as_str));
        let full = append_java_path(imported.clone(), tail.iter().map(String::as_str));
        let r = self.absolute_type(full.clone());
        if !matches!(r, BaseRef::External(_)) {
          resolved_one = Some(r);
          break;
        }
        if fallback.is_none() {
          fallback = Some(r);
        }
      }
      if let Some(r) = resolved_one.or(fallback) {
        bound.push(r);
      }
    }
    Some(bound.into_base(self, spelling.clone()))
  }

  fn jvm_direct_members(&self, owner: usize, head: &str) -> Vec<usize> {
    let owner = self.types[owner].identity;
    _candidates_for(self.types, self.index, self.from, head)
      .into_iter()
      .filter(|&member| {
        let t = &self.types[member];
        t.owner == Some(owner) && t.decl.visibility != "private"
      })
      .collect()
  }

  fn resolve_python(&self, visible: &[FileImport], spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    let segments = &reference.segments;
    let head = &segments[0];
    let file = self.types[self.from].file;
    let from_byte = self.types[self.from].decl.start_byte;
    let from_line = self.types[self.from].decl.start_line;

    // In Python, a nested class body sees names bound earlier in its *immediate*
    // enclosing class body, never two classes up.
    if segments.len() == 1 {
      if let Some(scope) = self.types[self.from].owner {
        let members: Vec<usize> = _candidates_for(self.types, self.index, self.from, head)
          .into_iter()
          .filter(|&c| {
            self.types[c].owner == Some(scope) && self.types[c].decl.start_byte < from_byte
          })
          .collect();
        if !members.is_empty() {
          return self.finish(members, spelling);
        }
      }
    }

    // Module-level classes defined earlier in this file vs explicit imports:
    // top-to-bottom evaluation means `class Base(Base)` below `from dep import Base`
    // sees `dep.Base`, while `class Sub(Base)` below `class Base(Base)` sees local `Base`.
    let same_file_heads: Vec<usize> = _candidates_for(self.types, self.index, self.from, head)
      .into_iter()
      .filter(|&c| {
        self.types[c].file == file
          && self.types[c].owner.is_none()
          && self.types[c].decl.start_byte < from_byte
      })
      .collect();
    let matching_imports: Vec<&FileImport> = visible
      .iter()
      .filter(|i| matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if n == head))
      .collect();

    if !same_file_heads.is_empty() {
      let latest_class_line = same_file_heads
        .iter()
        .map(|&c| self.types[c].decl.start_line)
        .max()
        .unwrap_or(0);
      let latest_import_line = matching_imports
        .iter()
        .filter(|i| (i.line as usize) < from_line)
        .map(|i| i.line as usize)
        .max();
      if latest_import_line.is_none_or(|il| latest_class_line > il) {
        let latest: Vec<usize> = same_file_heads
          .into_iter()
          .filter(|&c| self.types[c].decl.start_line == latest_class_line)
          .collect();
        return self.nested_type(latest, spelling);
      }
    }

    if !matching_imports.is_empty() {
      if let Some(bound) = self.bound(visible.iter(), reference) {
        return bound;
      }
    }

    // Star imports: `from pkg import *`
    let star_imports: Vec<&FileImport> = visible
      .iter()
      .filter(|i| i.binds == Bind::OnDemand)
      .collect();
    if !star_imports.is_empty() {
      let mut star_candidates = Vec::new();
      let mut outside_star = Vec::new();
      let mut star_uncertain = false;
      let mut star_unfollowable = false;
      for imp in star_imports {
        let mut full = imp.segments.clone();
        full.extend_from_slice(segments);
        let mod_files = self.python_module_files(imp, &imp.segments);
        if mod_files.is_empty() {
          outside_star.push(Spelling {
            reference: TypeReference {
              arities: vec![0; full.len()],
              segments: full,
            },
            lang: "python",
            module: imp.resolved.as_ref().map(|m| m.root.clone()),
          });
          continue;
        }
        let mut found_here = Vec::new();
        let mut unknown_export = false;
        let mut unexplained = false;
        for mod_file in mod_files {
          match self.imports.python_exports(mod_file, head) {
            PythonExported::No => continue,
            PythonExported::Unknown => unknown_export = true,
            PythonExported::Yes => {}
          }
          // Direct match in `mod_file` (top-level or nested `Outer.Inner`).
          let target_qname = segments.join(".");
          if let Some(last_name) = segments.last() {
            for c in _candidates_for(self.types, self.index, self.from, last_name) {
              if self.types[c].file == mod_file && self.types[c].qname == target_qname {
                found_here.push(c);
              }
            }
          }
          if found_here.is_empty() {
            let mut visited = HashSet::new();
            self.follow_python_reexports_in_file(
              mod_file,
              segments,
              &mut visited,
              &mut found_here,
              &mut unexplained,
            );
          }
        }
        if !found_here.is_empty() {
          star_candidates.extend(found_here);
          if unknown_export {
            star_uncertain = true;
          }
        } else if unknown_export || unexplained {
          star_unfollowable = true;
        }
      }
      star_candidates.sort_unstable();
      star_candidates.dedup();
      _prefer_python_impl(self.types, &mut star_candidates);
      if !star_candidates.is_empty() && !star_uncertain && outside_star.is_empty() {
        return self.finish(star_candidates, spelling);
      }
      if !star_candidates.is_empty() {
        return BaseRef::Several {
          candidates: star_candidates,
          outside: outside_star,
        };
      }
      if star_unfollowable {
        let mut walked = self.candidates(reference);
        _prefer_python_impl(self.types, &mut walked);
        if !walked.is_empty() {
          return BaseRef::Several {
            candidates: walked,
            outside: vec![spelling],
          };
        }
        return BaseRef::External(spelling);
      }
      if !outside_star.is_empty() {
        outside_star.sort_unstable_by(|a, b| a.reference.segments.cmp(&b.reference.segments));
        outside_star.dedup();
        if outside_star.len() == 1 {
          return BaseRef::External(outside_star.pop().unwrap());
        }
        return BaseRef::Several {
          candidates: Vec::new(),
          outside: outside_star,
        };
      }
    }

    // Never silently bind an unimported Python name (such as `Exception`) to a
    // class declared in another module.
    BaseRef::External(spelling)
  }

  fn resolve_go(&self, visible: &[FileImport], spelling: Spelling) -> BaseRef {
    let segments = &spelling.reference.segments;
    let package = &self.types[self.from].package;
    let from_dir = self
      .imports
      .source_identity(self.types[self.from].file)
      .parent();
    if segments.len() == 1 {
      let candidates = self.candidates(&spelling.reference);
      let same_pkg: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&c| {
          self.types[c].package == *package
            && self.imports.source_identity(self.types[c].file).parent() == from_dir
        })
        .collect();
      if !same_pkg.is_empty() {
        return self.finish(same_pkg, spelling);
      }
      // Dot imports (`import . "a/b/c"`).
      let mut best_score = 0usize;
      let mut best = Vec::new();
      for imp in visible.iter().filter(|i| i.binds == Bind::OnDemand) {
        for &c in &candidates {
          if let Some(score) = self.go_import_score(&self.types[c], &imp.segments) {
            if score > best_score {
              best_score = score;
              best.clear();
              best.push(c);
            } else if score == best_score {
              best.push(c);
            }
          }
        }
      }
      if !best.is_empty() {
        return self.finish(best, spelling);
      }
      return BaseRef::External(spelling);
    }

    // Qualified Go embedded type: `pkg.Type`
    let head = &segments[0];
    let type_name = segments.last().unwrap();
    let candidates = _candidates_for(self.types, self.index, self.from, type_name);

    let aliased: Vec<&FileImport> = visible
      .iter()
      .filter(|i| matches!(&i.binds, Bind::ModuleName(a) if a == head))
      .collect();
    if !aliased.is_empty() {
      let mut best_score = 0usize;
      let mut best = Vec::new();
      for imp in &aliased {
        for &c in &candidates {
          if let Some(score) = self.go_import_score(&self.types[c], &imp.segments) {
            if score > best_score {
              best_score = score;
              best.clear();
              best.push(c);
            } else if score == best_score {
              best.push(c);
            }
          }
        }
      }
      if !best.is_empty() {
        return self.finish(best, spelling);
      }
      return BaseRef::External(spelling);
    }

    // Unaliased imports: match directory suffix and package name.
    let mut best_score = 0usize;
    let mut best = Vec::new();
    for imp in visible.iter().filter(|i| i.binds == Bind::Module) {
      let last_matches = imp.segments.last().is_some_and(|s| s == head);
      for &c in &candidates {
        let t = &self.types[c];
        if !last_matches && t.package != *head {
          continue;
        }
        if t.package != *head && !last_matches {
          continue;
        }
        if t.package != *head {
          continue;
        }
        if let Some(score) = self.go_import_score(t, &imp.segments) {
          if score > best_score {
            best_score = score;
            best.clear();
            best.push(c);
          } else if score == best_score {
            best.push(c);
          }
        }
      }
    }
    if !best.is_empty() {
      return self.finish(best, spelling);
    }
    BaseRef::External(spelling)
  }

  fn go_import_score(&self, t: &TypeEntry<'_>, imp_segs: &[String]) -> Option<usize> {
    let dir = self.imports.source_identity(t.file).parent()?;
    let dir_segs: Vec<String> = dir
      .components()
      .map(|c| c.as_os_str().to_string_lossy().into_owned())
      .collect();
    let score_for = |segs: &[String]| -> usize {
      dir_segs
        .iter()
        .rev()
        .zip(segs.iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
    };
    let s = score_for(imp_segs);
    if s > 0 {
      return Some(s);
    }
    // Go v2+ import paths (`example.com/mod/pkg/v2`) may live in `pkg/`.
    if imp_segs.len() >= 2
      && imp_segs.last().is_some_and(|last| {
        last
          .strip_prefix('v')
          .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
      })
    {
      let s = score_for(&imp_segs[..imp_segs.len() - 1]);
      if s > 0 {
        return Some(s);
      }
    }
    None
  }

  fn absolute_type(&self, mut spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    let last_idx = reference.segments.len().saturating_sub(1);
    for (offset, segment) in reference.segments.iter().enumerate() {
      let qname = reference.segments[..=offset].join(".");
      let raw = if offset < last_idx {
        _type_candidates_for(self.types, self.index, self.from, segment)
      } else {
        _candidates_for(self.types, self.index, self.from, segment)
      };
      let heads: Vec<_> = raw
        .into_iter()
        .filter(|&c| {
          let t = &self.types[c];
          t.owner.is_none() && _eq_ident(t.lang, &t.qname, &qname)
        })
        .collect();
      if !heads.is_empty() {
        spelling.reference.segments.drain(..offset);
        spelling.reference.arities.drain(..offset);
        return self.nested_type(heads, spelling);
      }
    }
    BaseRef::External(spelling)
  }

  /// Resolve a qualified type name that may name a non-supertype container
  /// (such as a Java `enum` or Scala `object` whose members are being imported).
  fn absolute_owner(&self, mut spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    for (offset, segment) in reference.segments.iter().enumerate() {
      let qname = reference.segments[..=offset].join(".");
      let heads: Vec<_> = _type_candidates_for(self.types, self.index, self.from, segment)
        .into_iter()
        .filter(|&c| {
          let t = &self.types[c];
          t.owner.is_none() && _eq_ident(t.lang, &t.qname, &qname)
        })
        .collect();
      if !heads.is_empty() {
        spelling.reference.segments.drain(..offset);
        spelling.reference.arities.drain(..offset);
        return self.nested_owner(heads, spelling);
      }
    }
    BaseRef::External(spelling)
  }

  fn nested_owner(&self, mut heads: Vec<usize>, spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    if heads.is_empty() || reference.segments.len() == 1 {
      return self.finish_raw(heads, spelling);
    }
    _nearest_source_root(self, &reference.segments[..1], &mut heads);
    for h in &mut heads {
      *h = self.types[*h].identity;
    }
    heads.sort_unstable();
    heads.dedup();
    let tied = heads.len() > 1 && !_same_qualified_type(self.types, &heads);
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    for head in heads {
      let mut parents = vec![head];
      for name in reference.segments.iter().skip(1) {
        parents = parents
          .into_iter()
          .flat_map(|owner| self.member_types(owner, name))
          .collect();
        parents.sort_unstable();
        parents.dedup();
      }
      if parents.is_empty() {
        let mut path = TypeReference::parse(&self.types[head].qname);
        path.segments.extend_from_slice(&reference.segments[1..]);
        path.arities.extend_from_slice(&reference.arities[1..]);
        outside.push(Spelling {
          reference: path,
          ..spelling.clone()
        });
      } else {
        candidates.extend(parents.into_iter().filter(|&i| i != self.from));
      }
    }
    if tied || (!candidates.is_empty() && !outside.is_empty()) {
      BaseRef::Several {
        candidates,
        outside,
      }
    } else {
      self.finish_raw(candidates, outside.pop().unwrap_or(spelling))
    }
  }

  fn finish_raw(&self, mut live: Vec<usize>, spelling: Spelling) -> BaseRef {
    _prefer_python_impl(self.types, &mut live);
    live.sort_unstable();
    live.dedup();
    if live.len() > 1 {
      _nearest_source_root(self, &spelling.reference.segments, &mut live);
    }
    match live.as_slice() {
      [] => BaseRef::External(spelling),
      [one] => BaseRef::One(*one),
      _ if _same_qualified_type(self.types, &live) => BaseRef::SameType(live),
      _ => BaseRef::Several {
        candidates: live,
        outside: Vec::new(),
      },
    }
  }

  fn inherited_lexical_member(&self, name: &str) -> Option<Vec<usize>> {
    std::iter::successors(self.types[self.from].owner, |&owner| {
      self.types[owner].owner
    })
    .find_map(|owner| {
      let mut members = self.member_types(owner, name);
      members.retain(|&member| member != self.types[self.from].identity);
      (!members.is_empty()).then_some(members)
    })
  }

  fn member_types(&self, start: usize, name: &str) -> Vec<usize> {
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![(start, true)];
    let package = &self.types[start].package;
    while let Some((owner, same_package)) = pending.pop() {
      if !seen.insert((owner, same_package)) {
        continue;
      }
      let direct = self.index.get_exact(name).iter().filter_map(|&i| {
        let t = &self.types[i];
        let accessible = owner == start
          || match t.lang {
            "java" => match t.decl.visibility.as_str() {
              "private" => false,
              "internal" => same_package,
              _ => true,
            },
            "kotlin" | "scala" => t.decl.visibility != "private",
            _ => true,
          };
        (t.owner == Some(owner) && accessible).then_some(t.identity)
      });
      let before = members.len();
      members.extend(direct);
      if members.len() == before {
        pending.extend(self.member_parents(owner).into_iter().map(|parent| {
          (
            parent,
            same_package && self.types[parent].package == *package,
          )
        }));
      }
    }
    members.sort_unstable();
    members.dedup();
    members
  }

  fn member_parents(&self, owner: usize) -> Vec<usize> {
    if let Some(entry) = self.member_ancestors.borrow().get(&owner) {
      return entry.clone().unwrap_or_default();
    }
    self.member_ancestors.borrow_mut().insert(owner, None);
    let name = normalize_type_name(&self.types[owner].decl.name);
    let mut parents = Vec::new();
    for &part in self.index.get_exact(&name) {
      if self.types[part].identity != owner {
        continue;
      }
      let lookup = Lookup {
        from: part,
        ..*self
      };
      for base in &self.types[part].decl.bases {
        match lookup.resolve(base) {
          BaseRef::One(parent) => parents.push(self.types[parent].identity),
          BaseRef::SameType(copies) => {
            parents.extend(copies.into_iter().map(|p| self.types[p].identity));
          }
          _ => {}
        }
      }
    }
    self
      .member_ancestors
      .borrow_mut()
      .insert(owner, Some(parents.clone()));
    parents
  }

  /// Follow the remaining names as members of the type selected for the head.
  fn nested_type(&self, mut heads: Vec<usize>, spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    if heads.is_empty() || reference.segments.len() == 1 {
      return self.finish(heads, spelling);
    }
    _nearest_source_root(self, &reference.segments[..1], &mut heads);
    for h in &mut heads {
      *h = self.types[*h].identity;
    }
    heads.sort_unstable();
    heads.dedup();
    let tied = heads.len() > 1 && !_same_qualified_type(self.types, &heads);
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    for head in heads {
      let mut parents = vec![head];
      for name in reference.segments.iter().skip(1) {
        parents = parents
          .into_iter()
          .flat_map(|owner| self.member_types(owner, name))
          .collect();
        parents.sort_unstable();
        parents.dedup();
      }
      if parents.is_empty() {
        let mut path = TypeReference::parse(&self.types[head].qname);
        path.segments.extend_from_slice(&reference.segments[1..]);
        path.arities.extend_from_slice(&reference.arities[1..]);
        outside.push(Spelling {
          reference: path,
          ..spelling.clone()
        });
      } else {
        candidates.extend(parents.into_iter().filter(|&i| i != self.from));
      }
    }
    let members: Vec<_> = candidates
      .into_iter()
      .filter(|&i| i != self.from && _can_be_supertype(&self.types[i]))
      .collect();
    if tied || (!members.is_empty() && !outside.is_empty()) {
      BaseRef::Several {
        candidates: members,
        outside,
      }
    } else {
      self.finish(members, outside.pop().unwrap_or(spelling))
    }
  }

  /// Expand the innermost bindings of the head, keeping every meaning at that scope.
  fn bound<'a>(
    &self,
    visible: impl Iterator<Item = &'a FileImport>,
    reference: &TypeReference,
  ) -> Option<BaseRef> {
    let head = reference.segments.first()?;
    let lang = self.types[self.from].lang;
    let mut bindings = visible
      .filter(
        |i| matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if _eq_ident(lang, n, head)),
      )
      .peekable();
    let scope = bindings.peek()?.scope_span;
    let mut candidates = Vec::new();
    let mut external = Vec::new();
    let mut unpinned = false;
    for binding in bindings.take_while(|i| i.scope_span == scope) {
      let rest = &reference.segments[1..];
      if rest.is_empty() && matches!(binding.binds, Bind::ModuleName(_)) {
        unpinned = true;
        continue;
      }
      let path = reference.through(binding);
      let spelling = Spelling {
        reference: path,
        lang,
        module: binding.resolved.as_ref().map(|m| m.root.clone()),
      };
      let mut live = self.candidates(&spelling.reference);
      live.retain(|&c| {
        _matches_import_path(
          &self.types[c],
          self.imports,
          binding,
          &spelling.reference.segments,
        )
      });
      let mut python_unexplained = false;
      if live.is_empty() && lang == "python" {
        let mut visited = HashSet::new();
        self.follow_python_reexports(
          binding,
          &spelling.reference.segments,
          &mut visited,
          &mut live,
          &mut python_unexplained,
        );
        live.sort_unstable();
        live.dedup();
      }
      let resolved = if live.is_empty() && python_unexplained {
        let mut walked = self.candidates(&spelling.reference);
        _prefer_python_impl(self.types, &mut walked);
        if walked.is_empty() {
          self.finish(live, spelling)
        } else {
          BaseRef::Several {
            candidates: walked,
            outside: vec![spelling],
          }
        }
      } else {
        self.finish(live, spelling)
      };
      match resolved {
        BaseRef::One(one) => candidates.push(one),
        BaseRef::SameType(copies) => candidates.extend(copies),
        BaseRef::Several {
          candidates: more,
          outside,
        } => {
          unpinned = true;
          candidates.extend(more);
          external.extend(outside);
        }
        BaseRef::External(path) if !external.contains(&path) => external.push(path),
        _ => {}
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    Some(match (candidates.as_slice(), external.len(), unpinned) {
      ([one], 0, false) => BaseRef::One(*one),
      (_, 0, false) if _same_qualified_type(self.types, &candidates) => {
        BaseRef::SameType(candidates)
      }
      ([], 1, false) => BaseRef::External(external.pop().unwrap()),
      ([], 0, _) => BaseRef::None,
      _ => BaseRef::Several {
        candidates,
        outside: external,
      },
    })
  }

  fn follow_python_reexports(
    &self,
    binding: &FileImport,
    full: &[String],
    visited: &mut HashSet<(usize, Vec<String>)>,
    out: &mut Vec<usize>,
    unexplained: &mut bool,
  ) {
    // Try every split `full = mod_tail + [item] + nested_tail` from longest
    // module prefix down to shortest so `pkg.Outer.Inner` where `pkg/__init__.py`
    // re-exports `Outer` finds `pkg/__init__.py` and preserves `.Inner`.
    for split in (1..=full.len()).rev() {
      let mod_tail = &full[..split - 1];
      let tail = &full[split - 1..];
      let matching_files = self.python_module_files(binding, mod_tail);
      if matching_files.is_empty() {
        continue;
      }
      for mod_file in matching_files {
        self.follow_python_reexports_in_file(mod_file, tail, visited, out, unexplained);
      }
      return;
    }
  }

  fn follow_python_reexports_in_file(
    &self,
    mod_file: usize,
    tail: &[String],
    visited: &mut HashSet<(usize, Vec<String>)>,
    out: &mut Vec<usize>,
    unexplained: &mut bool,
  ) {
    let Some((item, nested_tail)) = tail.split_first() else {
      return;
    };
    if !visited.insert((mod_file, tail.to_vec())) {
      return;
    }
    // Check if `item` (or `item.nested_tail`) is declared directly in `mod_file`.
    if let Some(last_name) = tail.last() {
      let target_qname = tail.join(".");
      let mut direct_found = false;
      for c in _candidates_for(self.types, self.index, self.from, last_name) {
        if self.types[c].file == mod_file && self.types[c].qname == target_qname {
          out.push(c);
          direct_found = true;
        }
      }
      if direct_found {
        return;
      }
    }
    // Check inherited nested member on a direct declaration in `mod_file`.
    if !nested_tail.is_empty() {
      let heads: Vec<usize> = _candidates_for(self.types, self.index, self.from, item)
        .into_iter()
        .filter(|&c| self.types[c].file == mod_file && self.types[c].owner.is_none())
        .collect();
      if !heads.is_empty() {
        let mut parents = heads;
        for seg in nested_tail {
          parents = parents
            .into_iter()
            .flat_map(|o| self.member_types(o, seg))
            .collect();
          parents.sort_unstable();
          parents.dedup();
        }
        if !parents.is_empty() {
          out.extend(parents.into_iter().filter(|&c| c != self.from));
          return;
        }
      }
    }
    let mod_imports = self.imports.all(mod_file);
    let mut matched_explicit = false;
    for next in mod_imports.iter() {
      let mut next_full = match &next.binds {
        Bind::Name(n) | Bind::ModuleName(n) if n == item => {
          matched_explicit = true;
          next.segments.clone()
        }
        Bind::OnDemand => {
          let mut segs = next.segments.clone();
          segs.push(item.clone());
          segs
        }
        _ => continue,
      };
      next_full.extend_from_slice(nested_tail);
      let Some(next_name) = next_full.last() else {
        continue;
      };
      let mut found: Vec<usize> = _candidates_for(self.types, self.index, self.from, next_name)
        .into_iter()
        .filter(|&c| _matches_import_path(&self.types[c], self.imports, next, &next_full))
        .collect();
      if !found.is_empty() {
        out.append(&mut found);
      } else {
        self.follow_python_reexports(next, &next_full, visited, out, unexplained);
      }
    }
    if !matched_explicit {
      *unexplained = true;
    }
  }

  fn python_module_files(&self, binding: &FileImport, mod_tail: &[String]) -> Vec<usize> {
    let py = self.imports.python_modules();
    if let Some(RelativeModule { root, prefix_len }) = &binding.resolved {
      let expected = mod_tail
        .get(*prefix_len..)
        .unwrap_or(&[])
        .iter()
        .fold(root.clone(), |p, seg| p.join(seg));
      return py
        .by_canonical_module
        .get(&expected)
        .cloned()
        .unwrap_or_default();
    }
    let Some(last) = mod_tail.last() else {
      return Vec::new();
    };
    let Some(entries) = py.by_last_segment.get(last) else {
      return Vec::new();
    };
    entries
      .iter()
      .filter_map(|(file_idx, segs)| {
        (segs.len() >= mod_tail.len() && segs[segs.len() - mod_tail.len()..] == *mod_tail)
          .then_some(*file_idx)
      })
      .collect()
  }
}

fn _is_kotlin_platform_type(name: &str) -> bool {
  java_resolution::platform_type(name)
    || matches!(
      name,
      "Any"
        | "Nothing"
        | "Unit"
        | "Annotation"
        | "Collection"
        | "MutableCollection"
        | "List"
        | "MutableList"
        | "Set"
        | "MutableSet"
        | "Map"
        | "MutableMap"
        | "Iterator"
        | "MutableIterator"
        | "Iterable"
        | "MutableIterable"
        | "Sequence"
        | "Function"
        | "Comparator"
        | "NoSuchElementException"
        | "ConcurrentModificationException"
        | "NotImplementedError"
        | "KotlinNullPointerException"
        | "TypeCastException"
    )
}

fn _is_scala_platform_type(name: &str) -> bool {
  java_resolution::platform_type(name)
    || matches!(
      name,
      "Any"
        | "AnyRef"
        | "AnyVal"
        | "Nothing"
        | "Null"
        | "Product"
        | "Serializable"
        | "App"
        | "DelayedInit"
        | "Dynamic"
        | "Equals"
        | "Matchable"
        | "NotNull"
        | "Ordered"
        | "Ordering"
        | "PartialFunction"
        | "Seq"
        | "IndexedSeq"
        | "LinearSeq"
        | "Iterable"
        | "Iterator"
        | "List"
        | "Vector"
        | "Set"
        | "Map"
        | "Option"
        | "Either"
        | "Enumeration"
        | "Numeric"
        | "Integral"
        | "Fractional"
        | "Equiv"
        | "Proxy"
        | "Specializable"
        | "MatchError"
        | "NotImplementedError"
        | "UninitializedError"
        | "UninitializedFieldError"
        | "Function0"
        | "Function1"
        | "Function2"
        | "Function3"
        | "Function4"
        | "Function5"
        | "Function6"
        | "Function7"
        | "Function8"
        | "Function9"
        | "Function10"
        | "Function11"
        | "Function12"
        | "Function13"
        | "Function14"
        | "Function15"
        | "Function16"
        | "Function17"
        | "Function18"
        | "Function19"
        | "Function20"
        | "Function21"
        | "Function22"
        | "Tuple1"
        | "Tuple2"
        | "Tuple3"
        | "Tuple4"
        | "Tuple5"
        | "Tuple6"
        | "Tuple7"
        | "Tuple8"
        | "Tuple9"
        | "Tuple10"
        | "Tuple11"
        | "Tuple12"
        | "Tuple13"
        | "Tuple14"
        | "Tuple15"
        | "Tuple16"
        | "Tuple17"
        | "Tuple18"
        | "Tuple19"
        | "Tuple20"
        | "Tuple21"
        | "Tuple22"
    )
}

/// When a Python module has both a `.py` implementation and a `.pyi` stub in
/// the same directory declaring the same class, prefer the `.py` file so the
/// pair does not tie with itself.
fn _prefer_python_impl(types: &[TypeEntry<'_>], live: &mut Vec<usize>) {
  if live.len() <= 1 || types[live[0]].lang != "python" {
    return;
  }
  let impls: HashSet<_> = live
    .iter()
    .filter_map(|&c| {
      let p = types[c].path;
      (p.extension().and_then(|e| e.to_str()) == Some("py"))
        .then(|| (p.with_extension(""), types[c].qname.as_str()))
    })
    .collect();
  if !impls.is_empty() {
    live.retain(|&c| {
      let p = types[c].path;
      p.extension().and_then(|e| e.to_str()) != Some("pyi")
        || !impls.contains(&(p.with_extension(""), types[c].qname.as_str()))
    });
  }
}

#[derive(Default)]
struct RustPathOutcome {
  candidates: Vec<usize>,
  external: Vec<Spelling>,
  unfollowable: bool,
}

/// Walk a Rust module path `(root, cur_mod)` + `remaining` through declared
/// modules, inline modules, and `pub use` / glob re-exports with cycle
/// protection. Shared by both supertype resolution (`exclude = Some(from)`)
/// and qualified `implements` target resolution (`exclude = None`).
#[allow(clippy::too_many_arguments)]
fn _walk_rust_path(
  types: &[TypeEntry<'_>],
  imports: &ImportIndex<'_>,
  index: &NameIndex,
  exclude: Option<usize>,
  root: &Rc<Path>,
  cur_mod: &[String],
  remaining: &[String],
  allow_private_in: Option<(usize, &str)>,
  visited: &mut HashSet<(Rc<Path>, Vec<String>, Vec<String>)>,
  depth: usize,
  out: &mut RustPathOutcome,
) {
  if remaining.is_empty() || depth >= 32 {
    return;
  }
  let visit_key = (root.clone(), cur_mod.to_vec(), remaining.to_vec());
  if !visited.insert(visit_key) {
    return;
  }
  let scopes = imports
    .rust_index
    .module_scopes
    .get(&(root.clone(), cur_mod.to_vec()));

  if remaining.len() == 1 {
    let item = &remaining[0];
    let Some(scopes) = scopes else {
      out.unfollowable = true;
      return;
    };
    let mut found_here = false;
    let mut any_macro = false;
    for ModuleScope { file, inline } in scopes {
      let direct: Vec<usize> = index
        .get_exact(item)
        .iter()
        .copied()
        .filter(|&c| {
          Some(c) != exclude
            && types[c].lang == "rust"
            && types[c].decl.kind == DeclarationKind::Interface
            && types[c].file == *file
            && types[c].package == *inline
            && types[c].owner.is_none()
        })
        .collect();
      if !direct.is_empty() {
        out.candidates.extend(direct);
        found_here = true;
        continue;
      }
      if imports.rust_has_macro_scope(*file, inline) {
        any_macro = true;
      }
      let file_imports = imports.all(*file);
      let allow_private = allow_private_in.is_some_and(|(f, s)| f == *file && s == inline.as_str());
      let scope_imports: Vec<&FileImport> = file_imports
        .iter()
        .filter(|i| {
          matches!(&i.scope, ImportScope::Rust(s) if s == inline)
            && (i.rust_reexport || allow_private)
        })
        .collect();

      let mut matched_explicit = false;
      for imp in &scope_imports {
        if !matches!(&imp.binds, Bind::Name(n) if n == item) {
          continue;
        }
        matched_explicit = true;
        _follow_rust_reexport_binding(
          types,
          imports,
          index,
          exclude,
          *file,
          inline,
          &file_imports,
          imp,
          &[],
          visited,
          depth + 1,
          out,
        );
      }
      if matched_explicit && !out.candidates.is_empty() {
        found_here = true;
      }
      if !matched_explicit {
        for imp in &scope_imports {
          if imp.binds != Bind::OnDemand {
            continue;
          }
          let mut glob_out = RustPathOutcome::default();
          _follow_rust_reexport_binding(
            types,
            imports,
            index,
            exclude,
            *file,
            inline,
            &file_imports,
            imp,
            std::slice::from_ref(item),
            visited,
            depth + 1,
            &mut glob_out,
          );
          if !glob_out.candidates.is_empty() {
            found_here = true;
          }
          out.candidates.extend(glob_out.candidates);
          for s in glob_out.external {
            if !out.external.contains(&s) {
              out.external.push(s);
            }
          }
          if glob_out.unfollowable {
            out.unfollowable = true;
          }
        }
      }
    }
    if !found_here && out.candidates.is_empty() && any_macro {
      out.unfollowable = true;
    }
    return;
  }

  let head = &remaining[0];
  let rest = &remaining[1..];
  let mut stepped = false;

  // 1. Direct child module (file or inline).
  let mut next_mod = cur_mod.to_vec();
  next_mod.push(head.clone());
  if imports
    .rust_index
    .module_scopes
    .contains_key(&(root.clone(), next_mod.clone()))
  {
    stepped = true;
    _walk_rust_path(
      types,
      imports,
      index,
      exclude,
      root,
      &next_mod,
      rest,
      None,
      visited,
      depth + 1,
      out,
    );
  }

  // 2. Re-exported module (`pub use internal::io as pub_io;` or `pub use internal::*;`).
  let mut any_macro = false;
  if let Some(scopes) = scopes {
    for ModuleScope { file, inline } in scopes {
      if imports.rust_has_macro_scope(*file, inline) {
        any_macro = true;
      }
      let file_imports = imports.all(*file);
      let allow_private = allow_private_in.is_some_and(|(f, s)| f == *file && s == inline.as_str());
      let scope_imports: Vec<&FileImport> = file_imports
        .iter()
        .filter(|i| {
          matches!(&i.scope, ImportScope::Rust(s) if s == inline)
            && (i.rust_reexport || allow_private)
        })
        .collect();
      for imp in &scope_imports {
        match &imp.binds {
          Bind::Name(n) | Bind::ModuleName(n) if n == head => {
            stepped = true;
            _follow_rust_reexport_binding(
              types,
              imports,
              index,
              exclude,
              *file,
              inline,
              &file_imports,
              imp,
              rest,
              visited,
              depth + 1,
              out,
            );
          }
          Bind::OnDemand => {
            let mut glob_out = RustPathOutcome::default();
            _follow_rust_reexport_binding(
              types,
              imports,
              index,
              exclude,
              *file,
              inline,
              &file_imports,
              imp,
              remaining,
              visited,
              depth + 1,
              &mut glob_out,
            );
            if !glob_out.candidates.is_empty() || !glob_out.external.is_empty() {
              stepped = true;
            }
            out.candidates.extend(glob_out.candidates);
            for s in glob_out.external {
              if !out.external.contains(&s) {
                out.external.push(s);
              }
            }
            if glob_out.unfollowable {
              out.unfollowable = true;
            }
          }
          _ => {}
        }
      }
    }
  }

  if !stepped && (scopes.is_none() || any_macro || imports.rust_index.has_unreached_for_root(root))
  {
    out.unfollowable = true;
  }
}

#[allow(clippy::too_many_arguments)]
fn _follow_rust_reexport_binding(
  types: &[TypeEntry<'_>],
  imports: &ImportIndex<'_>,
  index: &NameIndex,
  exclude: Option<usize>,
  _file: usize,
  inline: &str,
  file_imports: &[FileImport],
  imp: &FileImport,
  tail: &[String],
  visited: &mut HashSet<(Rc<Path>, Vec<String>, Vec<String>)>,
  depth: usize,
  out: &mut RustPathOutcome,
) {
  match &imp.rust_anchor {
    Some(Anchor::Crates(targets)) => {
      for (t_root, t_path) in targets {
        let mut next = t_path[1..].to_vec();
        next.extend_from_slice(tail);
        _walk_rust_path(
          types,
          imports,
          index,
          exclude,
          t_root,
          &[],
          &next,
          None,
          visited,
          depth,
          out,
        );
      }
    }
    Some(Anchor::Unreached) => {
      out.unfollowable = true;
    }
    Some(Anchor::AboveRoot) => {}
    None => {
      // Check same-scope alias chaining (e.g. `use crate::a as alias; pub use alias::Base;`).
      if let Some(first) = imp.segments.first() {
        if !imp.rust_leading_colon && !_is_rust_stdlib_crate(first) && imp.segments.len() > 1 {
          let chained: Vec<&FileImport> = file_imports
            .iter()
            .filter(|other| {
              !std::ptr::eq(*other, imp)
                && matches!(&other.scope, ImportScope::Rust(s) if s == inline)
                && matches!(&other.binds, Bind::Name(n) | Bind::ModuleName(n) if n == first)
            })
            .collect();
          if !chained.is_empty() && depth < 32 {
            let mut next_tail = imp.segments[1..].to_vec();
            next_tail.extend_from_slice(tail);
            for other in chained {
              _follow_rust_reexport_binding(
                types,
                imports,
                index,
                exclude,
                _file,
                inline,
                file_imports,
                other,
                &next_tail,
                visited,
                depth + 1,
                out,
              );
            }
            return;
          }
        }
      }
      let mut segs = imp.segments.clone();
      segs.extend_from_slice(tail);
      let sp = Spelling {
        reference: TypeReference {
          arities: vec![0; segs.len()],
          segments: segs,
        },
        lang: "rust",
        module: None,
      };
      if !out.external.contains(&sp) {
        out.external.push(sp);
      }
    }
  }
}

fn _is_rust_stdlib_crate(name: &str) -> bool {
  matches!(name, "std" | "core" | "alloc" | "proc_macro" | "test")
}

fn _is_rust_prelude_trait(name: &str) -> bool {
  matches!(
    name,
    "Copy"
      | "Clone"
      | "Send"
      | "Sync"
      | "Sized"
      | "Unpin"
      | "Drop"
      | "Fn"
      | "FnMut"
      | "FnOnce"
      | "Default"
      | "PartialEq"
      | "Eq"
      | "PartialOrd"
      | "Ord"
      | "AsRef"
      | "AsMut"
      | "Into"
      | "From"
      | "TryFrom"
      | "TryInto"
      | "FromIterator"
      | "IntoIterator"
      | "Iterator"
      | "Extend"
      | "ToOwned"
      | "ToString"
      | "Future"
      | "IntoFuture"
  )
}

/// The declarations a target names. An unqualified target names every
/// declaration of that simple name — the answer then covers all of them and
/// says so. A qualified one names only what the qualifier fits, and fitting
/// nothing is a rejected query rather than an answer for everything:
/// `implements nosuch.pkg.Widget` must not quietly answer for `a.b.Widget`.
fn _resolve_target(
  types: &[TypeEntry<'_>],
  imports: &ImportIndex<'_>,
  index: &NameIndex,
  candidates: &[usize],
  target: &TypeReference,
) -> (Vec<usize>, HashSet<usize>) {
  let mut roots: Vec<usize> = candidates
    .iter()
    .copied()
    .filter(|&c| {
      target.segments.len() < 2 || _qualifiers_agree(&types[c], imports, &target.segments)
    })
    .collect();
  let mut rust_exact = HashSet::new();
  if target.segments.len() >= 2 {
    let (rust_roots, exact) = _resolve_rust_target(types, imports, index, &target.segments);
    if exact {
      rust_exact.extend(rust_roots.iter().copied());
    }
    roots.extend(rust_roots);
  }
  (roots, rust_exact)
}

/// Resolve a qualified Rust target through module trees and `pub use`
/// re-exports (`crate::io::AsyncRead`, `my_crate::io::AsyncRead`, or
/// module-suffixed `io::AsyncRead`).
fn _resolve_rust_target(
  types: &[TypeEntry<'_>],
  imports: &ImportIndex<'_>,
  index: &NameIndex,
  segments: &[String],
) -> (Vec<usize>, bool) {
  let rust = &imports.rust_index;
  if rust.all_roots.is_empty() || segments.len() < 2 {
    return (Vec::new(), false);
  }
  let mut out = Vec::new();
  let mut exact = false;
  if segments[0] == "crate" {
    exact = true;
    for root in &rust.all_roots {
      let mut visited = HashSet::new();
      let mut outcome = RustPathOutcome::default();
      _walk_rust_path(
        types,
        imports,
        index,
        None,
        root,
        &[],
        &segments[1..],
        None,
        &mut visited,
        0,
        &mut outcome,
      );
      out.extend(outcome.candidates);
    }
  } else if let Some(lib_roots) = rust.lib_crates.get(&segments[0]) {
    exact = true;
    for root in lib_roots {
      let mut visited = HashSet::new();
      let mut outcome = RustPathOutcome::default();
      _walk_rust_path(
        types,
        imports,
        index,
        None,
        root,
        &[],
        &segments[1..],
        None,
        &mut visited,
        0,
        &mut outcome,
      );
      out.extend(outcome.candidates);
    }
  } else {
    // Suffix module path (e.g. `io::AsyncRead` or `adapters.Adapter`) that may
    // point at a `pub use` re-export in a module whose path ends with the prefix.
    let mod_suffix = &segments[..segments.len() - 1];
    let item = &segments[segments.len() - 1..];
    for (root, mod_path) in rust.module_scopes.keys() {
      if mod_path.len() >= mod_suffix.len()
        && mod_path[mod_path.len() - mod_suffix.len()..] == *mod_suffix
      {
        let mut visited = HashSet::new();
        let mut outcome = RustPathOutcome::default();
        _walk_rust_path(
          types,
          imports,
          index,
          None,
          root,
          mod_path,
          item,
          None,
          &mut visited,
          0,
          &mut outcome,
        );
        out.extend(outcome.candidates);
      }
    }
  }
  out.sort_unstable();
  out.dedup();
  (out, exact)
}

/// The distinct qualified spellings a bare external target answered for.
fn _external_spellings(mut out: Vec<String>) -> Vec<String> {
  out.sort();
  out.dedup();
  if out.len() <= 1 {
    out.clear();
  }
  out
}

/// Can `segments` — a qualified target, or a qualified supertype reference —
/// be naming this declaration?
///
/// Either name can be the longer one. A Java/Kotlin/Scala/PHP/Elixir qname is
/// absolute, so `jdbc.codec.TextCodec` is checked as a suffix of it. A Rust or
/// Python declaration knows no package, so `crate::net::Client` is longer than
/// the qname `Client`, and the segments the qname does not account for have to
/// show up in the path of the file that declares it.
fn _qualifiers_agree(t: &TypeEntry<'_>, imports: &ImportIndex<'_>, segments: &[String]) -> bool {
  if t.lang == "rust" && segments.first().is_some_and(|s| s == "crate") {
    return t
      .rust_modules
      .iter()
      .any(|m| m.declares(segments, &t.qname));
  }
  let have: Vec<&str> = t.qname.split('.').collect();
  if have.len() >= segments.len() {
    return have[have.len() - segments.len()..]
      .iter()
      .zip(segments)
      .all(|(a, b)| _eq_ident(t.lang, a, b));
  }
  if matches!(t.lang, "java" | "kotlin" | "scala" | "php" | "elixir") {
    return false;
  }
  let (extra, tail) = segments.split_at(segments.len() - have.len());
  if !tail.iter().zip(&have).all(|(a, b)| _eq_ident(t.lang, a, b)) {
    return false;
  }
  let extra = if t.lang == "csharp" && extra.first().is_some_and(|s| s == "global") {
    &extra[1..]
  } else {
    extra
  };
  let file_path = if matches!(t.lang, "python" | "go") {
    imports.source_identity(t.file)
  } else {
    t.path
  };
  let mut path = _path_segments(file_path);
  if _directory_module(t) || t.lang == "go" {
    path.pop();
  }
  path
    .iter()
    .rev()
    .zip(extra.iter().rev())
    .all(|(a, b)| a == b)
    && path.len() >= extra.len()
}

fn _directory_module(t: &TypeEntry<'_>) -> bool {
  matches!(
    (t.lang, t.path.file_stem().and_then(|s| s.to_str())),
    ("typescript", Some("index")) | ("python", Some("__init__")) | ("rust", Some("mod"))
  )
}

/// Append `name` to the qualified name it sits under, in the one spelling
/// every rule here compares against: dot-separated segments.
fn _join_dot(prefix: &str, name: &str) -> String {
  let name = _type_ref_segments(name).join(".");
  match (prefix.is_empty(), name.is_empty()) {
    (true, _) => name,
    (_, true) => prefix.to_string(),
    _ => format!("{}.{}", prefix, name),
  }
}

fn _matches_import_path(
  t: &TypeEntry<'_>,
  imports: &ImportIndex<'_>,
  imp: &FileImport,
  full: &[String],
) -> bool {
  if let Some(RelativeModule { root, prefix_len }) = &imp.resolved {
    // The relative module pins a file. The rest names the exported type
    // or, for Python's `from . import submodule`, the submodule and type.
    let expected = full[*prefix_len..]
      .iter()
      .fold(root.clone(), |p, segment| p.join(segment));
    let path = imports.source_identity(t.file);
    let module = if _directory_module(t) {
      path.parent().unwrap_or(path).to_owned()
    } else {
      path.with_extension("")
    };
    return t
      .qname
      .split('.')
      .fold(module, |p, segment| p.join(segment))
      == expected;
  }
  if matches!(t.lang, "java" | "kotlin" | "scala" | "php") {
    return _eq_ident(t.lang, &t.qname, &full.join("."));
  }
  _qualifiers_agree(t, imports, full)
}

/// A file's path as module segments: directory names plus the file stem.
fn _path_segments(path: &Path) -> Vec<String> {
  let mut out: Vec<String> = path
    .parent()
    .into_iter()
    .flat_map(|p| p.components())
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect();
  if let Some(stem) = path.file_stem() {
    out.push(stem.to_string_lossy().into_owned());
  }
  out
}

/// Split an import specifier into segments. Unlike a type reference a
/// specifier can be a path (`./helpers`, `com/foo/Bar`), so slashes
/// separate too.
fn _module_segments(spec: &str) -> Vec<String> {
  spec
    .replace("::", ".")
    .split(['.', '/', '\\'])
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .collect()
}

impl TypeReference {
  /// Expand the first segment to its import, retaining type arguments on
  /// the remaining nested types.
  fn through(&self, binding: &FileImport) -> Self {
    let mut segments = binding.segments.clone();
    segments.extend(self.segments.iter().skip(1).cloned());
    let mut arities = vec![0; binding.segments.len()];
    arities.extend(self.arities.iter().skip(1).copied());
    Self { segments, arities }
  }
}

fn _type_ref_segments(name: &str) -> Vec<String> {
  TypeReference::parse(name).segments
}

fn _impl_match(path: &Path, d: &Declaration, via: Vec<String>, ambiguous: bool) -> ImplMatch {
  ImplMatch {
    path: path.to_string_lossy().to_string(),
    start_line: d.start_line,
    kind: d.kind.to_string(),
    name: d.name.clone(),
    via,
    ambiguous,
  }
}

#[derive(Serialize)]
struct JsonImplementsDoc<'a> {
  schema: &'static str,
  target: &'a str,
  transitive: bool,
  matches: &'a [ImplMatch],
  /// Unresolved supertype references that could add a match to this answer.
  #[serde(skip_serializing_if = "<[_]>::is_empty")]
  ambiguous: &'a [AmbiguousBase],
  /// Present only when the target name itself matched several
  /// declarations; `matches` then covers all of them.
  #[serde(skip_serializing_if = "<[_]>::is_empty")]
  target_candidates: &'a [BaseCandidate],
  /// Present only when a bare out-of-walk target covered more than one
  /// qualified spelling.
  #[serde(skip_serializing_if = "<[_]>::is_empty")]
  external_spellings: &'a [String],
}

/// Render `implements --json`.
pub fn render_json_implements(
  target: &str,
  report: &ImplementsReport,
  transitive: bool,
  pretty: bool,
) -> String {
  let doc = JsonImplementsDoc {
    schema: JSON_SCHEMA_IMPLEMENTS,
    target,
    transitive,
    matches: &report.matches,
    ambiguous: &report.ambiguous,
    target_candidates: &report.target_candidates,
    external_spellings: &report.external_spellings,
  };
  crate::core::_to_json(&doc, pretty)
}
