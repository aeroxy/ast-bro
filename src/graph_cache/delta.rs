//! Per-file invalidation for the unified graph cache.
//!
//! Replaces the prior "any-delta = full rebuild" behaviour: when files are
//! added / modified / removed, we drop just the affected entries from the
//! in-memory graph, re-extract the changed files, and merge the result
//! back. The deps half always patches; the calls half patches when present.
//!
//! The deps half parses only the changed files but resolves every file
//! again, from the imports the cache keeps per file: a change to one file
//! can move where an unchanged file's import resolves (#93).
//!
//! Stale-edge handling (calls half): edges originating from *unchanged*
//! files that point to a qn defined in a *changed* file are validated after
//! the re-extract (step 8) and demoted when their target no longer exists,
//! then re-resolved by name (step 9).
//!
//! The invariant step 9 has to hold is **parity**: a partial update and a
//! cold build of the same content must produce the same graph, or an
//! unrelated edit silently changes answers elsewhere in the project. That
//! means reusing the cold build's own rules — `resolve::disambiguate` for
//! pass C — rather than approximating them here.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use crate::graph_cache::cache::{existence_record, mtime_nanos, rel_posix, tracks_contents};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::calls::build::extract_file;
use crate::calls::candidates::{Lists, Reach, Symbols};
use crate::calls::cli_helpers::is_function;
use crate::calls::construct::{self, Built, Lookup, Reexports};
use crate::calls::graph::{
  add_callable, type_key, type_key_of, CallEdge, CallGraph, CallKindCompat, CallTarget, Candidates,
  Qn,
};
use crate::calls::own_file::{only_one, OwnCall};
use crate::calls::pass::{file_rel, FilePass};
use crate::calls::receiver::{self, Narrowed};
use crate::calls::resolve;
use crate::core::{ImportBinding, ReceiverScope};
use crate::deps::extract::{extract, RawImport};
use crate::deps::manifest::{
  alias_sources, detect_aliases, ProjectAliases, JSCONFIG_JSON, PACKAGE_JSON, TSCONFIG_JSON,
};
use crate::deps::resolver::build::is_deps_input;
use crate::deps::resolver::{build_suffix_index, Lang, SuffixIndex};
use crate::deps::{resolve_all, DepEdge, DepError, DepGraph};
use crate::file_filter::is_left_out;
use crate::search::cache::{hash_file, Delta, FileRecord};

/// Parse the added and modified files again, keep the cached imports of
/// every other file, and resolve every file against a fresh suffix index.
///
/// Every file resolves again, not only the changed ones: an added,
/// removed, or edited file can change where an unchanged file's import
/// lands — a deleted target, a new file that satisfies an external import
/// or is nearer than the old target, an Elixir module that moved between
/// two files (#93). Resolving is lookups against the index; parsing is
/// the cost, and only changed files pay it.
pub fn apply_delta_to_deps(
  deps: &mut DepGraph,
  root: &Path,
  delta: &Delta,
) -> Result<ImportResolver, DepError> {
  let changed: HashSet<PathBuf> = changed_abs_paths(root, delta).into_iter().collect();
  let idx = build_suffix_index(root);
  let aliases = detect_aliases(root, &idx.ts_configs, &idx.package_jsons);

  // The index decides which files the graph holds, as in a cold build, so
  // a removed file drops out here.
  let mut cached = std::mem::take(&mut deps.imports);
  let mut imports = HashMap::with_capacity(idx.by_file.len());
  let mut to_extract = Vec::new();
  for (file, info) in &idx.by_file {
    match cached.remove(file) {
      Some(kept) if !changed.contains(file) => {
        imports.insert(file.clone(), kept);
      }
      _ => to_extract.push((file, info.language)),
    }
  }
  let fresh: Vec<(PathBuf, Vec<RawImport>)> = to_extract
    .par_iter()
    .map(|(file, lang)| ((*file).clone(), extract(file, *lang)))
    .collect();
  imports.extend(fresh);
  deps.imports = imports;

  // `build_ms` keeps the cold build's time.
  let before = std::mem::take(&mut deps.forward);
  resolve_all(deps, &idx, &aliases);
  let rerouted = before
    .keys()
    .chain(deps.forward.keys())
    .filter(|f| !same_targets(before.get(*f), deps.forward.get(*f)))
    .cloned()
    .collect();
  Ok(ImportResolver {
    aliases,
    idx,
    rerouted,
  })
}

/// Whether a file's imports resolve to the same files in both edge lists, and run as
/// late.
fn same_targets(before: Option<&Vec<DepEdge>>, after: Option<&Vec<DepEdge>>) -> bool {
  fn targets(edges: Option<&Vec<DepEdge>>) -> impl Iterator<Item = (&Path, bool)> {
    let edges = edges.into_iter().flatten();
    edges.map(|e| (e.target.as_path(), e.scope.is_late()))
  }
  // The same imports resolve in the same order, so most files stop here.
  targets(before).eq(targets(after))
    || targets(before).collect::<HashSet<_>>() == targets(after).collect::<HashSet<_>>()
}

/// What an import resolves against after an update: the project's
/// aliases and the fresh suffix index `apply_delta_to_deps` built, which
/// `apply_delta_to_calls` reuses rather than walking the tree again.
pub struct ImportResolver {
  aliases: ProjectAliases,
  idx: SuffixIndex,
  /// The files whose imports resolve to other files after the update than
  /// before it. A closure that holds one may have gained or lost files.
  rerouted: HashSet<PathBuf>,
}

/// Patch the call graph for the same delta: drop everything anchored to
/// changed files, re-extract added/modified files, splice the new qns +
/// edges back in. `deps` is the *already-patched* deps graph so pass C's
/// dep-closure filter sees post-update state.
pub fn apply_delta_to_calls(
  calls: &mut CallGraph,
  deps: &DepGraph,
  imports: &ImportResolver,
  root: &Path,
  delta: &Delta,
) {
  // The modules `#[path]` places, as the dep graph read them.
  let path_mods = crate::deps::rust_path_mods(deps, &imports.idx);
  // Build the set of relative POSIX paths whose qn-bearing entries we
  // need to invalidate. `Qn::file()` returns this same form, so the
  // membership check is a single string lookup.
  let mut changed: HashSet<String> = HashSet::new();
  for rel in &delta.removed {
    changed.insert(rel.clone());
  }
  for path in delta.added.iter().chain(delta.modified.iter()) {
    changed.insert(file_rel(root, path));
  }
  if changed.is_empty() {
    return;
  }

  // 1. Drop forward edges originating from changed files. Edges from
  //    *other* files that point INTO changed files are left alone for
  //    now — they're either still valid (the qn survived the edit) or
  //    will be detected as stale after step 6 once we know which qns
  //    actually exist post-update. Demoting eagerly would cost the
  //    `Exact` confidence tag for edges whose target wasn't renamed.
  calls.forward.retain(|qn, _| !changed.contains(qn.file()));

  // The definitions of each name the changed files held before the update,
  // for step 8's homonym check. Only one another file can call: a C++
  // function with internal linkage is a candidate for no other file's call,
  // so it counts once it loses its `static` (#172). And only a definition: a
  // field whose initializer calls something is in `callable_meta` as a
  // member (#181), and a method that takes its qn (Java allows both) is a
  // new candidate all the same.
  let names_before = names_of(
    calls
      .callable_meta
      .iter()
      .filter(|(qn, meta)| {
        changed.contains(qn.file())
          && (!meta.file_local || resolve::is_held(meta))
          && !crate::calls::cli_helpers::is_member(calls, qn)
      })
      .map(|(qn, meta)| (qn, meta.file_local)),
  );

  // The C++ members among them, which no C file can call: one that becomes a
  // free function of the same qn is a new candidate for a C call.
  let members_before: HashSet<Qn> = calls
    .callable_meta
    .iter()
    .filter(|(qn, meta)| {
      (meta.cpp_member || meta.c_unreachable_external) && changed.contains(qn.file())
    })
    .map(|(qn, _)| qn.clone())
    .collect();

  // What the changed files declared as a function, and what as a type alone,
  // for step 8: one that becomes the other keeps its qn.
  let declared_before = functions_and_types(calls, &changed);

  // 3. Drop changed-file qns from per-callable + per-type metadata.
  calls
    .callable_meta
    .retain(|qn, _| !changed.contains(qn.file()));
  calls.types.retain(|qn, _| !changed.contains(qn.file()));
  calls.namespaces.retain(|qn| !changed.contains(qn.file()));
  calls.type_aliases.retain(|qn| !changed.contains(qn.file()));
  calls.values.retain(|(qn, ..)| !changed.contains(qn.file()));
  calls
    .local_classes
    .retain(|qn, _| !changed.contains(qn.file()));
  calls
    .package_names
    .retain(|qn| !changed.contains(qn.file()));
  calls.tests.retain(|qn| !changed.contains(qn.file()));
  calls
    .external_modules
    .retain(|qn| !changed.contains(qn.file()));

  // 4. Drop changed-file entries from the inverted indices and prune
  //    empty buckets so subsequent callers don't see ghost keys.
  for v in calls.symbol_table.values_mut() {
    v.retain(|qn| !changed.contains(qn.file()));
  }
  calls.symbol_table.retain(|_, v| !v.is_empty());

  for v in calls.type_by_name.values_mut() {
    v.retain(|qn| !changed.contains(qn.file()));
  }
  calls.type_by_name.retain(|_, v| !v.is_empty());

  for v in calls.implementors.values_mut() {
    v.retain(|qn| !changed.contains(qn.file()));
  }
  calls.implementors.retain(|_, v| !v.is_empty());

  // 5. Re-extract added + modified files. We only re-parse the changed
  //    set (not the unchanged ones) — that's the whole point. Only a file
  //    the deps graph holds is parsed, as in a cold build: a delta also
  //    carries files whose existence alone counts (`data.json`, a README).
  let to_process: Vec<PathBuf> = changed_abs_paths(root, delta)
    .into_iter()
    .filter(|p| deps.forward.contains_key(p))
    .collect();
  let new_passes: Vec<FilePass> = to_process
    .par_iter()
    .filter_map(|file| extract_file(root, file, deps))
    .collect();

  // The names the changed files define a new function of, for step 8: a
  // call elsewhere that pass B bound to the one function of such a name may
  // have just gained a homonym. An edit that leaves a file's definitions as
  // they were gains none.
  let names_after = names_of(new_passes.iter().flat_map(|fp| {
    fp.defined
      .iter()
      .zip(&fp.callable_locations)
      .filter(|(_, meta)| !meta.file_local || resolve::is_held(meta))
      .map(|(qn, meta)| (qn, meta.file_local))
  }));
  // And the names they no longer define a function of: a call that pass C
  // settled between two can have only one left.
  let lost = gained_names(&names_after, &names_before);
  let mut gained = gained_names(&names_before, &names_after);
  for fp in &new_passes {
    for (qn, meta) in fp.defined.iter().zip(&fp.callable_locations) {
      if !meta.cpp_member
        && !meta.c_unreachable_external
        && !meta.file_local
        && members_before.contains(qn)
      {
        gained.insert(qn.name().to_string());
      }
    }
  }

  // 6. Splice new qns into the live indices before resolving — so when
  //    pass A/B looks up the global symbol_table for a new edge, the
  //    targets newly defined in this same delta are visible.
  for fp in &new_passes {
    calls.namespaces.extend(fp.namespaces.iter().cloned());
    calls.type_aliases.extend(fp.type_aliases.iter().cloned());
    calls.values.extend(fp.values.iter().cloned());
    if !fp.local_classes.is_empty() {
      calls
        .local_classes
        .insert(Qn::new(file_rel(root, &fp.file)), fp.local_classes.clone());
    }
    calls.package_names.extend(fp.package_names.iter().cloned());
    calls.tests.extend(fp.tests.iter().cloned());
    calls
      .external_modules
      .extend(fp.external_modules.iter().cloned());
    for (qn, meta) in fp.defined.iter().zip(fp.callable_locations.iter()) {
      add_callable(&mut calls.callable_meta, qn, meta);
      calls
        .symbol_table
        .entry(qn.name().to_string())
        .or_default()
        .push(qn.clone());
    }
    crate::calls::build::add_members(&mut calls.callable_meta, &fp.members);
    for (qn, meta) in &fp.types {
      crate::calls::build::add_type(&mut calls.types, qn, meta);
      let lang = resolve::qn_lang(qn);
      calls
        .type_by_name
        .entry(type_key_of(qn, &meta.kind))
        .or_default()
        .push(qn.clone());
      for base in &meta.bases {
        calls
          .implementors
          .entry(type_key(lang, base))
          .or_default()
          .push(qn.clone());
      }
    }
  }
  sort_dedup(calls);

  // 7. Resolve edges for the new passes only, against the updated global
  //    symbol_table. Edges in unchanged files that already have a valid
  //    target (still in callable_meta after step 3) keep their original
  //    confidence — that's the whole point of skipping step 2's eager
  //    demote.
  // The callables a cold build reads scopes from: its passes' definitions,
  // without the initializer members (#181).
  let scopes = resolve::scope_paths(
    root,
    calls
      .callable_meta
      .keys()
      .filter(|qn| !crate::calls::cli_helpers::is_member(calls, qn)),
    calls
      .types
      .keys()
      .chain(&calls.namespaces)
      .chain(&calls.type_aliases),
    calls.types.iter(),
  );
  // Test marks as this update leaves them, for steps 8 and 9 too: a module a
  // parent now loads under `#[cfg(test)]` makes its functions test code
  // without any edit to them.
  let marks = crate::test_marks::TestMarks::of(
    root,
    &calls.tests,
    &calls.namespaces,
    &calls.external_modules,
  );
  // The project's types for the receiver rule, which step 9 reads too.
  let receiver_tables = crate::calls::receiver::TypeTables::new(
    &calls.types,
    &calls.type_by_name,
    &calls.type_aliases,
    &calls.values,
    &calls.namespaces,
    &calls.local_classes,
    &calls.implementors,
    deps,
  );
  let reexports = Reexports {
    root,
    deps,
    scopes: &scopes,
    types: &receiver_tables,
    callable_meta: &calls.callable_meta,
    rust: crate::calls::receiver::RustFollowCtx {
      idx: &imports.idx,
      aliases: &imports.aliases,
      types: &receiver_tables,
      callable_meta: &calls.callable_meta,
      path_mods: &path_mods,
    },
  };
  let reach = Reach::new(root, deps);
  let symbols = Symbols::new(&calls.symbol_table, &calls.callable_meta, &marks, &reach);
  let lists = Lists::default();
  let resolved = resolve::run_with_table(
    root,
    deps,
    new_passes,
    &calls.symbol_table,
    &symbols,
    &reach,
    &lists,
    &scopes,
    &calls.type_by_name,
    &calls.callable_meta,
    &calls.package_names,
    &marks,
    &receiver_tables,
  );
  for (qn, edges) in resolved {
    calls.forward.entry(qn).or_default().extend(edges);
  }

  // 8. Validate Resolved edges against the post-update qn population.
  //    Any whose target qn no longer exists (deleted or renamed) gets
  //    demoted to Bare with the original callee name preserved. The
  //    next pass tries to re-resolve those bare names. A construction
  //    targets its type's qn, so types count as well as callables: with
  //    callables alone, every construction of a Rust struct or a TS class
  //    looked like a deleted target after any change (#128).
  let known_targets: HashSet<Qn> = calls
    .callable_meta
    .keys()
    .chain(calls.types.keys())
    .cloned()
    .collect();
  // The qns that were a function and are only a type now, or the reverse.
  let declared_now = functions_and_types(calls, &changed);
  let turned: HashSet<Qn> = declared_before
    .into_iter()
    .filter(|(qn, function)| declared_now.get(qn).is_some_and(|now| now != function))
    .map(|(qn, _)| qn)
    .collect();
  // The initializer members (#181), which no call binds to; a type that
  // shares the qn of one stays a construction's target.
  let members: HashSet<Qn> = calls
    .callable_meta
    .keys()
    .filter(|qn| crate::calls::cli_helpers::is_member(calls, qn))
    .cloned()
    .collect();
  let member_only = |qn: &Qn| members.contains(qn) && !calls.types.contains_key(qn);
  let is_function = |qn: &Qn| calls.callable_meta.contains_key(qn) && !members.contains(qn);
  let in_inline_module = |source: &Qn| {
    crate::calls::receiver::in_inline_module(source, |q| {
      calls.namespaces.contains(q) && !calls.external_modules.contains(q)
    })
  };
  // The test files among the targets', which every call below asks about.
  let mut test_files: HashSet<&str> = known_targets.iter().map(Qn::file).collect();
  test_files.retain(|file| marks.is_test_file(Path::new(file)));
  // What pass A answers to a call of `name` without a receiver or on `self`, from the
  // caller's own file (#380).
  let own_target = |e: &crate::calls::graph::CallEdge, name: &str| {
    let is_defined = |want: &str| is_function(&Qn::new(want));
    let only = |callable| {
      let named = calls.symbol_table.get(name).into_iter().flatten();
      let here = named.filter(|q| q.file() == e.source.file());
      only_one(here, callable, &calls.callable_meta)
    };
    let call = OwnCall::of(e, name);
    let found = call.target(&receiver_tables, &calls.callable_meta, is_defined, only)?;
    let named = symbols.named(name);
    let receiver = e.receiver.as_deref();
    let on_self =
      receiver.is_some() && !resolve::is_on_base(Lang::from_path(&e.file), receiver, &e.source);
    let is_test = || marks.is_marked(&e.source) || test_files.contains(e.source.file());
    let is_sure = || !receiver::is_overridden(&e.source, &found, named, is_test, &receiver_tables);
    (!on_self || is_sure()).then_some(found)
  };
  // A class below can override what is called on `cls` too, which has no type.
  let is_typed = |e: &crate::calls::graph::CallEdge| {
    let is_python = || Lang::from_path(&e.file) == Some(Lang::Python);
    e.receiver_type.is_some() || e.receiver.as_deref() == Some("cls") && is_python()
  };
  // Whether an `Exact` match in the caller's own file is pass A's, which no
  // other file changes but by a class below the caller's, and not pass B's by
  // the name or the type of `self` or `super` (#380, #168).
  let is_own_match = |e: &crate::calls::graph::CallEdge, qn: &Qn| {
    let receiver = e.receiver.as_deref();
    let on_base = resolve::is_on_base(Lang::from_path(&e.file), receiver, &e.source);
    let by_scope =
      resolve::receiver_is_self_like(receiver) && !resolve::receiver_is_scope_shifting(receiver);
    // Most stand beside the caller.
    let scope = || resolve::scope_of(&e.source, &receiver_tables, &calls.callable_meta);
    let is_beside = || {
      let around = qn.as_str().rsplit_once("::").map(|(around, _)| around);
      e.receiver_scope != ReceiverScope::Header && around == Some(scope())
    };
    if !is_function(qn) || !on_base && (!by_scope || is_beside()) {
      return true;
    }
    own_target(e, qn.name()).as_ref() == Some(qn)
  };
  //    An edge pass A looked up through an import resolves that import
  //    again, stale or not, as a cold build does: the module may since
  //    declare the name, no longer declare it, be gone, or be back. While
  //    it is gone the call is to the name the file wrote (`alias`), not
  //    to another file's `real`. Its target can outlive the module, so the
  //    target alone cannot say when.
  let mut files = by_file(&mut calls.forward);
  files.par_iter_mut().for_each(|(file, edges)| {
    let closure = OnceCell::new();
    // Whether the file's closure holds a file in `imports.rerouted`.
    let reaches_rerouted = OnceCell::new();
    let file_is_test = OnceCell::new();
    let mut imported: HashMap<(ImportBinding, bool, CallKindCompat), resolve::Imported> =
      HashMap::new();
    for e in edges {
      // Step 9 re-resolves every Elixir edge from its whole target,
      // which a struct literal's module needs.
      if crate::deps::resolver::Lang::from_path(&e.file)
        == Some(crate::deps::resolver::Lang::Elixir)
      {
        continue;
      }
      if let Some(binding) = &e.import {
        let from_file = root.join(&e.file);
        let bare = !e.receiver_local && (e.receiver.is_none() || e.through_path);
        let key = ((**binding).clone(), bare, e.kind);
        let resolved = imported.entry(key).or_insert_with(|| {
          resolve::resolve_via_imports(
            binding,
            &from_file,
            crate::deps::resolver::Lang::from_path(&from_file),
            &imports.aliases,
            &imports.idx,
            root,
            &calls.symbol_table,
            &calls.type_by_name,
            &calls.callable_meta,
            &calls.external_modules,
            bare.then_some(&reexports),
            e.kind,
          )
        });
        e.candidates.clear();
        // It was a variable of the module (`Imported::Value`).
        if e.receiver_scope == ReceiverScope::Own {
          e.receiver_scope = ReceiverScope::None;
        }
        (e.target, e.confidence) = match resolved.clone() {
          resolve::Imported::Declared(target) => (
            CallTarget::Resolved(target),
            crate::calls::graph::Confidence::Exact,
          ),
          resolve::Imported::Undeclared(name) => (
            CallTarget::Bare(name),
            crate::calls::graph::Confidence::Ambiguous,
          ),
          // What a cold build records: the local name, which step 9
          // resolves by the cold rules. The binding stays, so the update
          // that adds the module resolves the import again.
          resolve::Imported::Outside => (
            CallTarget::Bare(binding.local.clone()),
            crate::calls::graph::Confidence::Ambiguous,
          ),
          resolve::Imported::Value => {
            e.receiver_scope = ReceiverScope::Own;
            (
              CallTarget::Bare(binding.local.clone()),
              crate::calls::graph::Confidence::Ambiguous,
            )
          }
        };
        continue;
      }
      let demote = match &e.target {
        CallTarget::Resolved(qn) => {
          !known_targets.contains(qn)
            // A call finds a function and a type by other rules, so it is
            // decided again when its target turned from one into the other
            // (#91). Step 5 has just decided a changed file's own calls.
            || (turned.contains(qn) && !changed.contains(e.source.file()))
            // A target that is now only an initializer member (#181): a
            // method turned into a field of its qn, which no call binds to.
            || member_only(qn)
            // A call pass C answered from the files the caller's imports
            // reach, when one of those files now imports others: the
            // closure can have gained a candidate or lost the one it had
            // with no edit to the caller or the target, and a Go call its
            // package answered can find one through the imports (#183).
            // Step 9 resolves it again by the cold rules. Only when some
            // import lands elsewhere, so an edit to a body stays cheap. A
            // target in the caller's own file counts: pass A's are Exact.
            || (e.confidence == crate::calls::graph::Confidence::Inferred
              && !imports.rerouted.is_empty()
              && *reaches_rerouted.get_or_init(|| {
                let closure = closure.get_or_init(|| reach.closure(&root.join(&*file)));
                reach.holds_any(closure, &imports.rerouted)
              }))
            // A homonym of the target that this update adds: pass B bound
            // the call to the one function of its name, and a cold build
            // sees two candidates now (#239). Step 9 resolves it again by
            // the cold rules. Only a name the changed files define more
            // often than before, and one with another candidate, so an edit
            // to a file many call stays cheap; an Exact match in the caller's
            // own file is mostly pass A's, and an import was handled above.
            || (gained.contains(qn.name())
              && (Path::new(qn.file()) != e.file
                || e.confidence == crate::calls::graph::Confidence::Inferred
                || !is_own_match(e, qn))
              && calls
                .symbol_table
                .get(qn.name())
                .is_some_and(|cands| cands.iter().any(|c| c != qn)))
            // The other way round: a homonym that this update takes away.
            // With one function of the name left, a cold build says Exact
            // where pass C was only Inferred (#91).
            || (e.confidence == crate::calls::graph::Confidence::Inferred
              && lost.contains(qn.name()))
            // A call from another file to what only its own file can now
            // call (#172): a C++ function made `static`, or moved into an
            // unnamed namespace, with no edit to the caller. Step 9
            // resolves it by the cold rules.
            || !resolve::admits_by_linkage(&resolve::Linked::of(e), calls.callable_meta.get(qn))
            // A call to what the method rule now drops: a C++ free function
            // a C file calls, made a class member of the same qn with no
            // edit to the caller. Step 9 resolves it by the cold rules.
            || (!e.receiver_scope.is_path()
              && !resolve::admits_by_method_rule(
                crate::deps::resolver::Lang::from_path(&e.file),
                e.receiver.as_deref(),
                calls.callable_meta.get(qn),
              ))
            // A production call matched by name to what is now test code
            // (#177): its module may have become test-only with no edit to
            // either file. Step 9 resolves it by the cold rules. An import
            // was handled above, and a same-file match is pass A's.
            || (Path::new(qn.file()) != e.file
              && !(marks.is_marked(&e.source)
                || *file_is_test.get_or_init(|| marks.is_test_file(&e.file)))
              && (marks.is_marked(qn) || test_files.contains(qn.file())))
            // A call whose receiver has a type: the type, its bases and its
            // methods can come and go with no edit to the caller, which
            // changes what a cold build sees (#277). Step 9 resolves it
            // again by the cold rules. Pass A's match on `self` in the
            // caller's own file stays: step 9 does not repeat pass A.
            || (is_typed(e)
              && !e.receiver_scope.is_path()
              && !(e.confidence == crate::calls::graph::Confidence::Exact
                && Path::new(qn.file()) == e.file
                && resolve::receiver_is_self_like(e.receiver.as_deref())
                && is_own_match(e, qn)))
            // So is one on `super`, whose bases are other files' (#168).
            || (resolve::is_on_base(Lang::from_path(&e.file), e.receiver.as_deref(), &e.source)
              && !(e.confidence == crate::calls::graph::Confidence::Exact
                && Path::new(qn.file()) == e.file
                && is_own_match(e, qn)))
            // A call whose receiver names an import binding: whether the
            // binding's module is external can change with this update
            // (`vendor.py` added or removed), and so can the candidates a
            // cold build sees. Step 9 resolves it again by the cold rules.
            // An Exact edge is pass A's match in the caller's own file
            // (`class Client(Client)`), which no import changes, and
            // step 9 does not repeat pass A, so it stays.
            || (e.receiver_import.is_some()
              && !e.receiver_scope.is_path()
              && e.confidence != crate::calls::graph::Confidence::Exact)
            // A call on an object whose target the object-receiver rule
            // now drops: the import that kept the free function no longer
            // resolves (`pkg.sub.helper()` after `pkg/sub.py` is deleted,
            // where `helper` is a re-export of another file's). A cold
            // build would not reach it, so step 9 resolves it again.
            || ((resolve::is_on_self(e.receiver.as_deref(), e.through_path)
              || resolve::on_object(
                e.object_receiver,
                e.receiver_import.as_deref(),
                deps,
                &root.join(&e.file),
              ))
              && !e.receiver_scope.is_path()
              && !resolve::admits_on_object(
                crate::deps::resolver::Lang::from_path(&e.file),
                e.receiver.as_deref(),
                |n| resolve::names_a_resolved_alias(deps, &root.join(&e.file), n),
              )(qn, calls.callable_meta.get(qn)))
        }
        _ => false,
      };
      if demote {
        let bare = e.target.name_or_raw();
        e.target = CallTarget::Bare(bare);
        e.confidence = crate::calls::graph::Confidence::Ambiguous;
        e.candidates.clear();
      }
    }
  });

  // 9. Bare-name re-resolution: the same rules the cold build applies, so
  //    a partial update and a cold build of the same content agree.
  //    Pass B's rule — a single global match promotes, receiver-bearing
  //    calls don't (without a type for `obj`, single-name matches are too
  //    noisy) — then pass C's rule for everything else: candidates are the
  //    ones the caller's file can actually *reach*, via
  //    `resolve::disambiguate`. Assigning the unfiltered symbol-table
  //    entry here instead (what this used to do) handed every bare edge in
  //    the project candidates the dep filter had ruled out, so one
  //    unrelated file edit changed answers everywhere.
  files.par_iter_mut().for_each(|(file, edges)| {
    let closure = OnceCell::new();
    let closure = || closure.get_or_init(|| reach.closure(&root.join(&*file)));
    let file_is_test = OnceCell::new();
    let star_import = OnceCell::new();
    let has_star_import =
      || *star_import.get_or_init(|| resolve::has_star_import(deps, &root.join(&*file)));
    let lookup = Lookup::new(&reexports, &marks, root.join(&*file));
    for e in edges {
      if e.receiver_scope == ReceiverScope::Own {
        continue;
      }
      // A scope receiver resolves by the cold build's scope rule, on
      // every edge: a delta can define its scope, or a nearer one.
      if e.receiver_scope.is_path() {
        let receiver = e.receiver.clone().unwrap_or_default();
        let name = match &e.target {
          CallTarget::Resolved(qn) => qn.name().to_string(),
          CallTarget::Bare(name) => name.clone(),
          // `resolve_scoped` writes `External("{receiver}.{name}")`.
          CallTarget::External(raw) => raw
            .strip_prefix(receiver.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .unwrap_or(raw)
            .to_string(),
        };
        let src_file = root.join(&e.file);
        (e.target, e.confidence, e.candidates) = match resolve::resolve_scoped(
          &e.source,
          &receiver,
          e.receiver_scope,
          &name,
          e.arity,
          &e.nesting,
          &symbols,
          &scopes,
        ) {
          resolve::Scoped::Done(target, confidence) => (target, confidence, Candidates::default()),
          resolve::Scoped::Ambiguous(cands) => resolve::disambiguate(
            deps,
            &src_file,
            &e.source,
            e.receiver.as_deref(),
            &name,
            cands,
            false,
            closure(),
            &lists,
          ),
        };
        continue;
      }
      // A Rust path decides by the cold build's rule, on every edge: a
      // delta can add or remove the name it starts at (#145). One that
      // starts in the project again takes passes B and C, as on a cold
      // build; pass A reads only the caller's own file, which has not
      // changed.
      if e.path_root.is_some() {
        let receiver = e.receiver.clone().unwrap_or_default();
        let name = match &e.target {
          CallTarget::Resolved(qn) => qn.name().to_string(),
          CallTarget::Bare(name) => name.clone(),
          // `outside_target` writes `External("{receiver}::{name}")`.
          CallTarget::External(raw) => raw
            .strip_prefix(receiver.as_str())
            .and_then(|rest| rest.strip_prefix("::"))
            .unwrap_or(raw)
            .to_string(),
        };
        if resolve::path_outside(e.path_root.as_deref(), &scopes) {
          let src_file = root.join(&e.file);
          (e.target, e.confidence, e.candidates) = match resolve::resolve_outside(
            e.receiver.as_deref(),
            e.receiver_import.as_deref(),
            &name,
            &scopes,
            &symbols,
          ) {
            resolve::Scoped::Done(target, confidence) => {
              (target, confidence, Candidates::default())
            }
            resolve::Scoped::Ambiguous(cands) => resolve::disambiguate(
              deps,
              &src_file,
              &e.source,
              e.receiver.as_deref(),
              &name,
              cands,
              false,
              closure(),
              &lists,
            ),
          };
          continue;
        }
        // Back in the project: passes B and C decide, as on a cold build,
        // also where `resolve_outside` bound the project's `impl` for the
        // type the path names.
        if matches!(e.target, CallTarget::External(_))
          || resolve::outside_impl_target(
            &e.target,
            e.confidence,
            e.receiver.as_deref(),
            e.receiver_import.as_deref(),
          )
        {
          e.target = CallTarget::Bare(name);
          e.confidence = crate::calls::graph::Confidence::Ambiguous;
          e.candidates.clear();
        }
      }
      // The module the receiver names: pass A's lookup again, on every
      // edge that has one, as the module can gain or lose the name, or move
      // to another file (#203, #228). A miss goes to passes B and C below,
      // as on a cold build.
      if let Some(module) = &e.module_ref {
        // The path block above has turned an `External` target back into
        // the bare name.
        let name = e.target.name_or_raw();
        match resolve::module_call(
          module,
          &name,
          e.kind,
          &root.join(&e.file),
          &imports.aliases,
          &imports.idx,
          root,
          &calls.type_by_name,
          &calls.callable_meta,
          &calls.package_names,
          &calls.namespaces,
          &calls.external_modules,
          &lookup,
        ) {
          Some(qn) => {
            e.target = CallTarget::Resolved(qn);
            e.confidence = crate::calls::graph::Confidence::Exact;
            e.candidates.clear();
            continue;
          }
          None => {
            e.target = CallTarget::Bare(name);
            e.confidence = crate::calls::graph::Confidence::Ambiguous;
            e.candidates.clear();
          }
        }
      }
      // Elixir's other edges re-resolve by module; see `calls::elixir`.
      let tables = (
        &calls.symbol_table,
        &calls.type_by_name,
        &calls.callable_meta,
      );
      if crate::calls::elixir::reresolve(e, tables) {
        continue;
      }
      // A Go literal re-resolves by package from its type's name, as a
      // delta can add, move or remove the type; see `calls::go`.
      let lang = crate::deps::resolver::Lang::from_path(&e.file);
      if crate::calls::go::is_literal(lang, e.kind) {
        let name = e.target.name_or_raw();
        let (target, confidence, candidates) = crate::calls::go::resolve_literal(
          root,
          deps,
          &root.join(&e.file),
          &e.source,
          e.receiver.as_deref(),
          &name,
          &calls.type_by_name,
          &calls.callable_meta,
        );
        (e.target, e.confidence, e.candidates) = (target, confidence, candidates.into());
        continue;
      }
      // A Go call without a receiver re-resolves by package, as a delta
      // can add, move or remove a function of the package; see
      // `calls::go`.
      if crate::calls::go::is_bare_call(lang, e.receiver.as_deref(), e.kind) {
        let name = e.target.name_or_raw();
        let (target, confidence, candidates) = crate::calls::go::resolve_bare(
          root,
          deps,
          &root.join(&e.file),
          &e.source,
          &name,
          &symbols,
          &marks,
        );
        (e.target, e.confidence, e.candidates) = (target, confidence, candidates.into());
        continue;
      }
      // The type a plain call builds, where no binding names it: a Kotlin or
      // Scala class in scope, a Python or Rust type a star import brings in.
      // A delta can add, move or remove the type, an import on the way to it,
      // or something else that has the name, so each such call looks again. A
      // match in the caller's own file comes first and has not changed, except
      // that another file can hide the file's own class: a base that now
      // declares one in Kotlin and Scala, a star import below it in Python.
      let hides = || {
        let python = lang == Some(Lang::Python);
        construct::has_qualified_names(lang) || python && has_star_import()
      };
      // `cls()` builds the class around it, whatever else has that name.
      let own = lang == Some(Lang::Python) && e.kind == CallKindCompat::Construct;
      let settled = || {
        matches!(&e.target, CallTarget::Resolved(qn)
          if e.confidence == crate::calls::graph::Confidence::Exact
            && Path::new(qn.file()) == e.file
            && (own || is_function(qn) && is_own_match(e, qn) || !hides()))
      };
      let receiver = construct::scope_written(e.receiver.as_deref(), e.through_path);
      if construct::may_be_unbound(lang, receiver)
        && e.import.is_none()
        && e.module_ref.is_none()
        && !settled()
      {
        let name = e.target.name_or_raw();
        let b = Built {
          lang,
          source: &e.source,
          receiver,
          name: &name,
          kind: e.kind,
          line: e.line,
          implicit: e.receiver_scope == ReceiverScope::Implicit,
          in_header: e.receiver_scope == ReceiverScope::Header,
        };
        let in_scope = if e.receiver_local {
          None
        } else {
          let functions = symbols.named(&name);
          lookup.unbound(&b, functions, || in_inline_module(&e.source))
        };
        if let Some(found) = in_scope {
          (e.target, e.confidence, e.candidates) = found;
          continue;
        }
        if matches!(&e.target, CallTarget::Resolved(qn) if calls.types.contains_key(qn)) {
          e.target = CallTarget::Bare(name);
          e.confidence = crate::calls::graph::Confidence::Ambiguous;
        }
      }
      let CallTarget::Bare(name) = &e.target else {
        continue;
      };
      if construct::is_literal(lang, e.kind, e.receiver.as_deref()) {
        e.candidates.clear();
        continue;
      }
      // Decided again below, as the cold build decides it.
      e.ruled_out_by_type = false;
      // Pass B's language rule: only a function the caller's language
      // can call is a candidate (issue #96).
      let lang = crate::deps::resolver::Lang::from_path(&e.file);
      let cands = crate::calls::resolve::reachable_from(lang, symbols.named(name));
      // A Go name in lower case is its own package's alone.
      let cands = crate::calls::go::drop_unexported(
        lang,
        root,
        deps,
        &root.join(&e.file),
        &e.source,
        name,
        cands,
      );
      // Pass B's method rule for a call without a receiver.
      let cands = crate::calls::resolve::drop_methods(lang, e.receiver.as_deref(), cands);
      // Pass B's linkage rule for a C++ function only its file can call.
      let cands = crate::calls::resolve::drop_file_local(&resolve::Linked::of(e), cands);
      // Pass B's builtin rule for a Python call.
      let src_abs = root.join(&e.file);
      let cands = crate::calls::resolve::drop_builtin_namesakes(
        lang,
        e.receiver.as_deref(),
        e.import.is_some(),
        name,
        &file_rel(root, &src_abs),
        has_star_import,
        cands,
      );
      // Pass B's object-receiver rule, from the flag the cold build set.
      let held_import = crate::calls::resolve::through_held_import(
        e.import.as_deref(),
        e.receiver_import.as_deref(),
      );
      let cands = if crate::calls::resolve::on_object(
        e.object_receiver,
        e.receiver_import.as_deref(),
        deps,
        &root.join(&e.file),
      ) || resolve::is_on_self(e.receiver.as_deref(), e.through_path) && !held_import
      {
        crate::calls::resolve::drop_free_functions(
          lang,
          crate::calls::resolve::module_receiver(e.receiver.as_deref(), held_import),
          cands,
          |n| crate::calls::resolve::names_a_resolved_alias(deps, &root.join(&e.file), n),
        )
      } else {
        cands
      };
      let cands = crate::calls::resolve::drop_test_only(cands, || {
        marks.is_marked(&e.source) || *file_is_test.get_or_init(|| marks.is_test_file(&e.file))
      });
      // The cold build's receiver rule; see `calls::receiver`.
      let recv = e.receiver.as_deref();
      let on_self = recv.is_some()
        && crate::calls::resolve::receiver_is_self_like(recv)
        && !crate::calls::resolve::receiver_is_scope_shifting(recv);
      // Pass A has the method of a base again where no class below the caller's
      // has one of the name any more.
      let is_here = |c: &crate::calls::candidates::Cand| c.qn.file() == e.source.file();
      let is_method = resolve::is_on_self(recv, e.through_path) && e.import.is_none();
      if is_method && !held_import && symbols.named(name).iter().any(is_here) {
        if let Some(qn) = own_target(e, name) {
          e.target = CallTarget::Resolved(qn);
          e.confidence = crate::calls::graph::Confidence::Exact;
          e.candidates.clear();
          continue;
        }
      }
      let caller_file = crate::calls::pass::file_rel(root, &root.join(&e.file));
      let call = crate::calls::receiver::Call {
        lang,
        source: &e.source,
        name,
        receiver: recv,
        receiver_type: e.receiver_type.as_deref(),
        on_value: e.object_receiver && e.receiver_import.is_none() && !held_import,
        on_self,
        path: e.path_root.is_some() || e.through_path,
        type_origin: crate::calls::receiver::type_origin(
          lang,
          e.receiver_type.as_deref(),
          e.receiver_type_import.as_deref(),
          deps,
          &root.join(&e.file),
          &scopes,
          (!in_inline_module(&e.source)).then_some(&reexports.rust),
        ),
        file: &caller_file,
      };
      let on_base = resolve::is_on_base(lang, recv, &e.source);
      let on_base = on_base.then(|| receiver_tables.class_around(&e.source));
      let narrowed = match on_base.flatten() {
        Some(class) => receiver::on_base(lang, &class, cands, &receiver_tables),
        None => receiver::narrow(&call, cands, &receiver_tables),
      };
      let (cands, hold, all) = match narrowed {
        Narrowed::Typed { cands, .. } if cands.is_empty() => {
          // What a cold build leaves: bare, with no candidates, ruled out.
          e.confidence = crate::calls::graph::Confidence::Ambiguous;
          e.candidates.clear();
          e.ruled_out_by_type = true;
          continue;
        }
        Narrowed::Typed { cands, exact: true } => {
          e.target = CallTarget::Resolved(cands[0].qn.clone());
          e.confidence = crate::calls::graph::Confidence::Exact;
          e.candidates.clear();
          continue;
        }
        Narrowed::Typed { cands, .. } | Narrowed::Unchanged(cands) => (cands, false, Vec::new()),
        Narrowed::Likely { cands, all } => (cands, false, all),
        Narrowed::Hold(cands) => (cands, true, Vec::new()),
      };
      if cands.is_empty() {
        // What a cold build leaves: bare, with no candidates. Leaving
        // the edge as it was would keep candidates that may since
        // have been deleted.
        e.confidence = crate::calls::graph::Confidence::Ambiguous;
        e.candidates.clear();
        continue;
      }
      // Same gate as pass B on a cold build: scope-shifting keyword
      // receivers (`crate`/`super`) withhold single-match promotion —
      // the one match may sit in a scope the keyword rules out.
      let recv = e.receiver.as_deref();
      let has_receiver = !crate::calls::resolve::receiver_is_self_like_for(lang, recv)
        || crate::calls::resolve::receiver_is_scope_shifting(recv)
        || held_import;
      if cands.len() == 1 && !has_receiver && !hold {
        // Same tag pass B gives this case on a cold build
        // (`resolve.rs`, single global match, no receiver) — parity
        // is the whole point of this step, and confidence is part of
        // the answer `callers --json` reports.
        e.target = CallTarget::Resolved(cands[0].qn.clone());
        e.confidence = crate::calls::graph::Confidence::Exact;
        e.candidates.clear();
        continue;
      }
      let src_file = root.join(&e.file);
      let pick = |cands, hold| {
        crate::calls::resolve::disambiguate(
          deps,
          &src_file,
          &e.source,
          e.receiver.as_deref(),
          name,
          cands,
          hold,
          closure(),
          &lists,
        )
      };
      let mut picked = pick(cands, hold);
      if !all.is_empty() && !matches!(picked.0, CallTarget::Resolved(_)) {
        picked = pick(all, true);
      }
      (e.target, e.confidence, e.candidates) = picked;
    }
  });

  // 10. The reverse index and the stats are derived: drop the one, which the
  //     next lookup builds, and count the other again.
  calls.forward_changed();
  recompute_call_stats(calls);
}

/// The edges by the file that makes the calls, each file's apart, so files
/// can be decided in parallel and share what depends on the file alone.
fn by_file(forward: &mut HashMap<Qn, Vec<CallEdge>>) -> Vec<(PathBuf, Vec<&mut CallEdge>)> {
  let mut files: HashMap<PathBuf, Vec<&mut CallEdge>> = HashMap::new();
  for e in forward.values_mut().flatten() {
    match files.get_mut(&e.file) {
      Some(edges) => edges.push(e),
      None => {
        files.insert(e.file.clone(), vec![e]);
      }
    }
  }
  files.into_iter().collect()
}

/// The functions and the types the files `changed` declare, each with whether
/// it is a function. A qn that is both is a function: a call finds that first.
fn functions_and_types(calls: &CallGraph, changed: &HashSet<String>) -> HashMap<Qn, bool> {
  let types = calls.types.keys().map(|qn| (qn, false));
  let functions = calls
    .callable_meta
    .keys()
    .filter(|qn| is_function(calls, qn))
    .map(|qn| (qn, true));
  types
    .chain(functions)
    .filter(|(qn, _)| changed.contains(qn.file()))
    .map(|(qn, function)| (qn.clone(), function))
    .collect()
}

/// A definition that calls of other files can reach, and whether only those on an object can
/// (`resolve::is_held`). One that turns from that into the other is another one for them.
type Seen = (Qn, bool);

/// The definitions in `qns` by name.
fn names_of<'a>(qns: impl IntoIterator<Item = (&'a Qn, bool)>) -> HashMap<String, HashSet<Seen>> {
  let mut out: HashMap<String, HashSet<Seen>> = HashMap::new();
  for (qn, held) in qns {
    out
      .entry(qn.name().to_string())
      .or_default()
      .insert((qn.clone(), held));
  }
  out
}

/// The names `after` holds a definition of that `before` did not: the ones
/// an update added a function of, rather than every name an edited file
/// defines. Definitions, not counts: removing one `shared` while adding
/// another in the same update leaves the count as it was, and the new one
/// is still a new candidate.
fn gained_names(
  before: &HashMap<String, HashSet<Seen>>,
  after: &HashMap<String, HashSet<Seen>>,
) -> HashSet<String> {
  after
    .iter()
    .filter(|(name, qns)| {
      let old = before.get(*name);
      qns
        .iter()
        .any(|seen| old.is_none_or(|old| !old.contains(seen)))
    })
    .map(|(name, _)| name.clone())
    .collect()
}

/// Update the on-disk fingerprint table to reflect the new state of disk
/// after a partial update. Entries for removed files are dropped; added
/// and modified entries are re-stat-and-hashed; mtime-only entries keep
/// their hash and take the mtime and size the delta hashed them under
/// (`MtimeOnly`), as they are not parsed again; unchanged entries pass
/// through.
pub fn refresh_records(prev: Vec<FileRecord>, root: &Path, delta: &Delta) -> Vec<FileRecord> {
  let removed: HashSet<&str> = delta.removed.iter().map(|s| s.as_str()).collect();
  let touched: HashSet<String> = delta
    .added
    .iter()
    .chain(delta.modified.iter())
    .map(|p| rel_posix(root, p))
    .collect();
  let seen: HashMap<String, (i128, u64)> = delta
    .mtime_only
    .iter()
    .map(|t| (rel_posix(root, &t.path), (t.mtime_ns, t.size)))
    .collect();

  let mut out: Vec<FileRecord> = prev
    .into_iter()
    .filter(|r| !removed.contains(r.path.as_str()) && !touched.contains(&r.path))
    .map(|mut r| {
      if let Some(&(mtime_ns, size)) = seen.get(&r.path) {
        r.mtime_ns = mtime_ns;
        r.size = size;
      }
      r
    })
    .collect();

  let needs_sources = delta
    .added
    .iter()
    .chain(delta.modified.iter())
    .any(|p| !is_deps_input(p) && p.file_name().is_none_or(|n| n != "Cargo.toml"));
  let sources: Vec<PathBuf> = if needs_sources {
    let mut walked_tsconfigs = Vec::new();
    let mut walked_pkg_jsons = Vec::new();
    for r in &out {
      let name = r.path.rsplit('/').next().unwrap_or(r.path.as_str());
      match name {
        TSCONFIG_JSON | JSCONFIG_JSON => {
          let abs = join_rel_posix(root, &r.path);
          if !is_left_out(&abs, root) {
            walked_tsconfigs.push(abs);
          }
        }
        PACKAGE_JSON => {
          let abs = join_rel_posix(root, &r.path);
          if !is_left_out(&abs, root) {
            walked_pkg_jsons.push(abs);
          }
        }
        _ => {}
      }
    }
    for path in delta.added.iter().chain(delta.modified.iter()) {
      if is_left_out(path, root) {
        continue;
      }
      match path.file_name().and_then(|n| n.to_str()) {
        Some(TSCONFIG_JSON | JSCONFIG_JSON) => walked_tsconfigs.push(path.clone()),
        Some(PACKAGE_JSON) => walked_pkg_jsons.push(path.clone()),
        _ => {}
      }
    }
    alias_sources(root, &walked_tsconfigs, &walked_pkg_jsons)
  } else {
    Vec::new()
  };

  for path in delta.added.iter().chain(delta.modified.iter()) {
    let rel = rel_posix(root, path);
    // A file whose existence alone counts is not hashed; its contents are
    // never compared.
    if !tracks_contents(path, &sources) {
      out.push(existence_record(rel));
      continue;
    }
    let Ok(meta) = std::fs::metadata(path) else {
      continue;
    };
    let mtime_ns = mtime_nanos(&meta);
    let hash = hash_file(path).unwrap_or(0);
    out.push(FileRecord {
      path: rel,
      mtime_ns,
      size: meta.len(),
      content_hash: hash,
      chunk_start: 0,
      chunk_end: 0,
    });
  }

  out.sort_by(|a, b| a.path.cmp(&b.path));
  out
}

fn join_rel_posix(root: &Path, rel: &str) -> PathBuf {
  let mut out = root.to_path_buf();
  for seg in rel.split('/').filter(|s| !s.is_empty()) {
    out.push(seg);
  }
  out
}

fn changed_abs_paths(_root: &Path, delta: &Delta) -> Vec<PathBuf> {
  delta
    .added
    .iter()
    .chain(delta.modified.iter())
    .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
    .collect()
}

fn sort_dedup(calls: &mut CallGraph) {
  for v in calls.symbol_table.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
  for v in calls.type_by_name.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
  for v in calls.implementors.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
}

fn recompute_call_stats(calls: &mut CallGraph) {
  use crate::calls::graph::{CallTarget, GraphStats};
  let mut stats = GraphStats {
    function_count: calls.forward.len(),
    type_count: calls.types.len(),
    // Preserve the original build_ms — incremental updates don't reset it.
    build_ms: calls.stats.build_ms,
    ..Default::default()
  };
  for edges in calls.forward.values() {
    for e in edges {
      stats.edge_count += 1;
      match &e.target {
        CallTarget::Resolved(_) => stats.resolved_edge_count += 1,
        CallTarget::External(_) => stats.external_edge_count += 1,
        CallTarget::Bare(_) => stats.ambiguous_edge_count += 1,
      }
    }
  }
  calls.stats = stats;
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::calls::graph::Qn;

  fn names(qns: &[&str]) -> HashMap<String, HashSet<Seen>> {
    let qns: Vec<Qn> = qns.iter().map(|q| Qn::new(q.to_string())).collect();
    names_of(qns.iter().map(|qn| (qn, false)))
  }

  #[test]
  fn only_a_name_with_a_new_definition_is_gained() {
    let before = names(&[
      "src/a.rs::shared",
      "src/a.rs::helper",
      "src/a.rs::Foo::shared",
    ]);
    // A comment-only edit leaves every definition as it was: nothing gained.
    let same = names(&[
      "src/a.rs::shared",
      "src/a.rs::helper",
      "src/a.rs::Foo::shared",
    ]);
    assert!(gained_names(&before, &same).is_empty());
    // A second `helper` is gained; a removed `shared` is not.
    let more = names(&[
      "src/a.rs::shared",
      "src/a.rs::helper",
      "src/a.rs::helper2::helper",
    ]);
    assert_eq!(
      gained_names(&before, &more),
      HashSet::from(["helper".to_string()])
    );
    // One `shared` goes and another arrives: the count is unchanged, and the
    // new one is still a new candidate.
    let swapped = names(&[
      "src/c.rs::shared",
      "src/a.rs::helper",
      "src/a.rs::Foo::shared",
    ]);
    assert_eq!(
      gained_names(&before, &swapped),
      HashSet::from(["shared".to_string()])
    );
    // A new file's names are all gained, since it defined none before.
    let fresh = names(&["src/c.rs::shared"]);
    assert_eq!(
      gained_names(&HashMap::new(), &fresh),
      HashSet::from(["shared".to_string()])
    );
  }
}
