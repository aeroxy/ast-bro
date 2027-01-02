//! Three-pass resolver: bare call names → qualified targets.
//!
//! Pass A — same-file: a call site `foo()` resolves if `foo` is defined in
//! the same file (a `Qn` we already collected) or if it appears in the
//! file's `ImportBinding`s, the import's module spec resolves to a project
//! file via the existing `src/deps/resolver` suffix index, and that file
//! declares the imported name. A name the file does not declare (a
//! re-export) goes on to pass B/C under its declared name. A call through
//! a module path or a module binding (`crate::engine::compute()`,
//! `utils.run()` after `import utils`) looks the name up in that module
//! (`module_ref_of`, `module_call`).
//!
//! A call on a scope receiver (`CallSite::receiver_scope`) skips the
//! name-based passes: only a candidate inside that scope can be its target,
//! and a scope that the caller's language does not declare makes it
//! `External` (see `resolve_scoped`).
//!
//! Pass B — global symbol-table: any remaining bare name with exactly one
//! global qn match promotes to `Resolved(qn)`. Multiple matches defer. Only
//! a qn in a language the caller's file can call counts as a match:
//! TypeScript, TSX and JavaScript are one family, Java, Kotlin and Scala
//! another, and every other language is on its own (see `can_reach`).
//!
//! Pass C — dep-graph disambiguation: ambiguous names filter to candidates
//! whose file appears in the source file's transitive forward-dep closure.
//! Single survivor → `Inferred`; otherwise → `Ambiguous` with all
//! candidates kept under `CallEdge::candidates`.

use crate::calls::candidates::{Cand, Closure, Lists, Reach, Symbols};
use crate::calls::construct::{self, Built, Lookup, Reexports};
use crate::calls::graph::{
  CallEdge, CallKindCompat, CallTarget, CallableMeta, Candidates, Confidence, ModuleRef, Qn,
};
use crate::calls::own_file::{only_one, Callable, OwnCall};
use crate::calls::pass::{file_rel, raw_to_edge, FilePass, RawEdge};
use crate::calls::receiver::{self, Narrowed, TypeTables};
use crate::core::{ImportBinding, ImportOnly, ReceiverScope};
use crate::deps::graph::ImportKind;
use crate::deps::manifest::detect_aliases;
use crate::deps::resolver::{
  build_suffix_index, resolve as resolve_spec, resolve_from_import, Lang, ResolveCtx,
};
use crate::deps::DepGraph;
use rayon::prelude::*;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct Resolved {
  pub forward: HashMap<Qn, Vec<CallEdge>>,
  pub symbol_table: HashMap<String, Vec<Qn>>,
}

/// Build the global `bare-name → Vec<Qn>` table from a slice of passes.
/// Lifted out of `run` so incremental updates can rebuild the table from
/// (cached + new) passes without going through the full resolver.
pub fn build_symbol_table(passes: &[FilePass]) -> HashMap<String, Vec<Qn>> {
  let mut symbol_table: HashMap<String, Vec<Qn>> = HashMap::new();
  for fp in passes {
    for qn in &fp.defined {
      symbol_table
        .entry(qn.name().to_string())
        .or_default()
        .push(qn.clone());
    }
  }
  for v in symbol_table.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
  symbol_table
}

#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub fn run(
  root: &Path,
  deps: &DepGraph,
  passes: Vec<FilePass>,
  type_by_name: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
  package_names: &HashSet<Qn>,
  marks: &crate::test_marks::TestMarks,
  types: &TypeTables,
) -> Resolved {
  let symbol_table = build_symbol_table(&passes);
  let scopes = scope_paths(
    root,
    passes.iter().flat_map(|fp| &fp.defined),
    passes.iter().flat_map(|fp| {
      fp.types
        .iter()
        .map(|(qn, _)| qn)
        .chain(&fp.namespaces)
        .chain(&fp.type_aliases)
    }),
    passes
      .iter()
      .flat_map(|fp| fp.types.iter().map(|(qn, meta)| (qn, meta))),
  );
  let reach = Reach::new(root, deps);
  let forward = run_with_table(
    root,
    deps,
    passes,
    &symbol_table,
    &Symbols::new(&symbol_table, callable_meta, marks, &reach),
    &reach,
    &Lists::default(),
    &scopes,
    type_by_name,
    callable_meta,
    package_names,
    marks,
    types,
  );
  Resolved {
    forward,
    symbol_table,
  }
}

/// Resolve `passes`'s raw edges against a *prebuilt* symbol_table (which
/// must include every qn the resolver should be allowed to see), each file
/// on its own: no call reads what another resolved to. The incremental path
/// passes the full project's symbol_table here while only handing in raw
/// edges from changed files — so new edges in changed files still resolve to
/// qns defined elsewhere in the project.
/// `type_by_name` and `callable_meta` are the project's, which an Elixir
/// struct literal and an Elixir call's arity are resolved against.
#[allow(clippy::too_many_arguments)]
pub fn run_with_table(
  root: &Path,
  deps: &DepGraph,
  passes: Vec<FilePass>,
  symbol_table: &HashMap<String, Vec<Qn>>,
  symbols: &Symbols,
  reach: &Reach,
  lists: &Lists,
  scopes: &Scopes,
  type_by_name: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
  package_names: &HashSet<Qn>,
  marks: &crate::test_marks::TestMarks,
  types: &TypeTables,
) -> HashMap<Qn, Vec<CallEdge>> {
  // ---------- Suffix index for import resolution (reused from deps). ----------
  let suffix_idx = build_suffix_index(root);
  let aliases = detect_aliases(root, &suffix_idx.ts_configs, &suffix_idx.package_jsons);
  let path_mods = crate::deps::rust_path_mods(deps, &suffix_idx);
  let reexports = Reexports {
    root,
    deps,
    scopes,
    types,
    callable_meta,
    rust: receiver::RustFollowCtx {
      idx: &suffix_idx,
      aliases: &aliases,
      types,
      callable_meta,
      path_mods: &path_mods,
    },
  };

  // ---------- Per file: pass A + B, then pass C with the dep graph. ----------
  let resolve_file = |fp: FilePass| {
    let mut forward: HashMap<Qn, Vec<CallEdge>> = HashMap::new();
    let mut ambiguous_buffer: Vec<(RawEdge, Vec<&Cand>, bool, Vec<&Cand>)> = Vec::new();
    let file_is_test = OnceCell::new();
    // What each import leads to, looked up on disk once rather than per call.
    // A name on `self` is a member, and one the caller binds itself a local:
    // no re-export brings either in.
    let mut imported: HashMap<(String, bool, CallKindCompat), Imported> = HashMap::new();
    let lookup = Lookup::new(&reexports, marks, fp.file.clone());
    // Pass A's lookups, built once per file rather than searched per call:
    // a scan of the file's definitions for every call made a large file's
    // graph quadratic (#197).
    let defined_qns: HashSet<&str> = fp.defined.iter().map(Qn::as_str).collect();
    let mut defined_by_name: HashMap<&str, Vec<&Qn>> = HashMap::new();
    for q in &fp.defined {
      defined_by_name.entry(q.name()).or_default().push(q);
    }
    // The file's one function and its one constructor of a name, for a call
    // in none of its scopes: one lookup per call (#197).
    let kinds = [Callable::Function, Callable::Constructor];
    let only_ones: HashMap<(Callable, &str), &Qn> = defined_by_name
      .iter()
      .flat_map(|named| kinds.map(|callable| (callable, named)))
      .filter_map(|(callable, (name, all))| {
        let only = only_one(all.iter().copied(), callable, callable_meta)?;
        Some(((callable, *name), only))
      })
      .collect();
    let local = |want: String| defined_qns.contains(want.as_str()).then(|| Qn::new(want));

    let lang = Lang::from_path(&fp.file);
    // Build a quick `local_name -> binding` lookup for pass A, and one for
    // the head of a receiver. Rust keeps a module and a function of one
    // name apart (`use a::resolve::{self};` beside `use b::resolve;`): a
    // call `resolve()` names the function, and the head of
    // `resolve::run()` the module. Elsewhere the last binding wins.
    let (import_lookup, rust_heads, split_heads) =
      binding_lookups(&fp.imports, &fp.inner_imports, lang);
    let head_lookup = rust_heads.as_ref().unwrap_or(&import_lookup);
    // For pass B's builtin rule (`drop_builtin_namesakes`); the star
    // imports are read only for a call the rule applies to.
    let caller_file = file_rel(root, &fp.file);
    let star_import = OnceCell::new();
    // The flag reads only the file's import bindings, which no other file
    // changes. An import name without a binding (Go's `import x "…/util"`,
    // `pkg` in Python's `import pkg.sub`) is checked against the dep graph
    // when the candidates are dropped, so an update sees an import whose
    // package it adds, and an external package never counts.
    let imports_name = |n: &str| head_lookup.contains_key(n);
    let resolved_alias = |n: &str| names_a_resolved_alias(deps, &fp.file, n);
    // `(object, property) -> name` for the file's module-level objects.
    let held_by: HashMap<(&str, &str), &str> = fp
      .object_properties
      .iter()
      .map(|p| ((p.object.as_str(), p.property.as_str()), p.value.as_str()))
      .collect();
    // The file's namespaces, for the inline modules around a caller.
    let namespaces: HashSet<&str> = fp.namespaces.iter().map(|q| q.as_str()).collect();
    let in_inline_module = |source: &Qn| {
      receiver::in_inline_module(source, |q| {
        fp.namespaces.contains(q) && !fp.external_modules.contains(q)
      })
    };

    for mut raw in fp.raw_edges {
      // `Self { .. }`, `Self(..)` and `cls(..)` build the type around the
      // method. In an `impl` of another file's type, `Self` stands for its
      // name, which the lookups below take like any other.
      if let Some(qn) = construct::own_type(&built(&raw, lang), types) {
        let edge = raw_to_edge(
          raw,
          CallTarget::Resolved(qn),
          Confidence::Exact,
          rel_path(root, &fp.file),
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }
      if lang == Some(Lang::Rust) && raw.receiver.is_none() && raw.bare_name == "Self" {
        if let Some(name) = construct::self_name(&raw.source) {
          raw.bare_name = name.to_string();
        }
      }
      // A call through a property of a module-level object that holds an
      // imported name is a call to that import (`api.get()` with
      // `const api = { get: fetchUser }`, #147): the import block below
      // resolves it as it resolves `fetchUser()`, so the edge carries the
      // binding and an update resolves the import again.
      let held = raw
        .receiver
        .as_deref()
        .and_then(|recv| held_by.get(&(recv, raw.bare_name.as_str())))
        .and_then(|name| import_lookup.get(*name))
        .cloned();
      if let Some(binding) = &held {
        raw.bare_name = binding.local.clone();
      }
      // In Python and TS/JS a parameter or a local of the caller's shadows
      // an import of the same name: `a.helper()` in `def f(a: Foo)` is on
      // the value, whatever `import a` binds. In Rust a value never names
      // a module, so a local shadows a binding of a whole module:
      // `config.load()` in `fn f(config: &Config)` beside
      // `use crate::config::{self, Config};`.
      let shadowed = raw.receiver_local
        && match lang {
          Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript) => true,
          Some(Lang::Rust) => raw
            .receiver
            .as_deref()
            .and_then(|r| head_lookup.get(r))
            .is_some_and(|b| b.whole_module),
          _ => false,
        };
      let imports_name = |n: &str| !shadowed && imports_name(n);
      raw.object_receiver =
        held.is_none() && receiver_is_object_for(lang, raw.receiver.as_deref(), imports_name);
      // A receiver that is an object but for an import binding: the binding
      // decides once its module is resolved (see `on_object`). A held import
      // decides the same way: from an external package (`get` from "axios"),
      // `api.get()` reaches no project function.
      raw.receiver_import = match raw.receiver.as_deref() {
        _ if held.is_some() => held.clone().map(Box::new),
        Some(recv)
          if !shadowed
            && !raw.object_receiver
            && receiver_is_object_for(lang, Some(recv), |_| false) =>
        {
          head_lookup.get(receiver_head(recv)).cloned().map(Box::new)
        }
        _ => None,
      };
      // The binding of the receiver type's first name: a type imported
      // from outside the project is no project type (#277).
      // A Rust `use` through another `use` alias of the file is followed to
      // where the chain starts (`use crate::config as cfg; use cfg::Config;`).
      raw.receiver_type_import = raw
        .receiver_type
        .as_deref()
        .and_then(|t| import_lookup.get(receiver::type_head(t)))
        .cloned()
        .map(|b| match lang {
          Some(Lang::Rust) => use_through(b, |n| import_lookup.get(n)),
          _ => b,
        })
        .map(Box::new);
      // -------- Scope receiver -------- //
      // The receiver says where the callee lives: the scope it names,
      // in this file or another, decides the target. The name-based
      // passes below would bind `File.join()` to a project `join`.
      if raw.receiver_scope.is_path() {
        let receiver = raw.receiver.as_deref().unwrap_or_default();
        match resolve_scoped(
          &raw.source,
          receiver,
          raw.receiver_scope,
          &raw.bare_name,
          raw.arity,
          &raw.nesting,
          symbols,
          scopes,
        ) {
          Scoped::Done(target, confidence) => {
            let edge = raw_to_edge(
              raw,
              target,
              confidence,
              rel_path(root, &fp.file),
              Candidates::default(),
            );
            forward.entry(edge.source.clone()).or_default().push(edge);
          }
          Scoped::Ambiguous(cands) => {
            ambiguous_buffer.push((raw, cands, false, Vec::new()));
          }
        }
        continue;
      }

      // The module the receiver names, for the module lookup below. A held
      // import is a call on an object, and a macro (`crate::foo!()`) is
      // none of the functions a module declares.
      let module_ref = if held.is_none() && !matches!(raw.kind, CallKindCompat::Macro) {
        module_ref_of(
          lang,
          raw.receiver.as_deref(),
          raw.path_root.is_some() || raw.path_in_project,
          raw.receiver_local,
          head_lookup,
          &split_heads,
          &inline_modules(&raw.source, &namespaces),
        )
      } else {
        None
      };

      // -------- Rust path outside the project -------- //
      // `std::fs::read()` and `Vec::new()` name where the callee lives, and
      // it is not the project: the name-based passes below would bind them
      // to a project `read` or `Config::new` (#145).
      raw.path_root = path_root_through(raw.path_root.take(), |n| head_lookup.get(n));
      if path_outside(raw.path_root.as_deref(), scopes) {
        // A later update can bring the path back into the project, and
        // then looks the name up in its module.
        raw.module_ref = module_ref.map(Box::new);
        match resolve_outside(
          raw.receiver.as_deref(),
          raw.receiver_import.as_deref(),
          &raw.bare_name,
          scopes,
          symbols,
        ) {
          Scoped::Done(target, confidence) => {
            let edge = raw_to_edge(
              raw,
              target,
              confidence,
              rel_path(root, &fp.file),
              Candidates::default(),
            );
            forward.entry(edge.source.clone()).or_default().push(edge);
          }
          Scoped::Ambiguous(cands) => {
            ambiguous_buffer.push((raw, cands, false, Vec::new()));
          }
        }
        continue;
      }

      // Elixir names its call targets statically; see `calls::elixir`.
      if lang == Some(Lang::Elixir) {
        let tables = (symbol_table, type_by_name, callable_meta);
        let (target, confidence, candidates) = crate::calls::elixir::resolve(&raw, tables);
        let edge = raw_to_edge(
          raw,
          target,
          confidence,
          rel_path(root, &fp.file),
          candidates.into(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // `cb()` in `function f(cb)` calls what `f` was given, and no function that is
      // called `cb` too (#166). The update leaves it alone.
      if raw.receiver_scope == ReceiverScope::Own {
        let target = CallTarget::Bare(raw.bare_name.clone());
        let file = rel_path(root, &fp.file);
        let edge = raw_to_edge(
          raw,
          target,
          Confidence::Ambiguous,
          file,
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // `JSON.parse()` is the runtime's, and no project method called `parse`
      // (#148). The caller's file alone says so, and the update looks no
      // external call up again but one through a path.
      if raw.receiver_scope == ReceiverScope::Runtime {
        let receiver = raw.receiver.as_deref().unwrap_or_default();
        let target = CallTarget::External(format!("{}.{}", receiver, raw.bare_name));
        let file = rel_path(root, &fp.file);
        let edge = raw_to_edge(raw, target, Confidence::Exact, file, Candidates::default());
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // A Go literal names a type, by package; see `calls::go`.
      if crate::calls::go::is_literal(lang, raw.kind) {
        let (target, confidence, candidates) = crate::calls::go::resolve_literal(
          root,
          deps,
          &fp.file,
          &raw.source,
          raw.receiver.as_deref(),
          &raw.bare_name,
          type_by_name,
          callable_meta,
        );
        let edge = raw_to_edge(
          raw,
          target,
          confidence,
          rel_path(root, &fp.file),
          candidates.into(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // A Go call without a receiver takes Go's scope; see `calls::go`.
      if crate::calls::go::is_bare_call(lang, raw.receiver.as_deref(), raw.kind) {
        let (target, confidence, candidates) = crate::calls::go::resolve_bare(
          root,
          deps,
          &fp.file,
          &raw.source,
          &raw.bare_name,
          symbols,
          marks,
        );
        let edge = raw_to_edge(
          raw,
          target,
          confidence,
          rel_path(root, &fp.file),
          candidates.into(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // An explicit receiver disqualifies same-file binding: a local
      // homonym must not shadow `connection.getCtx()` — the receiver
      // says the target lives on another object (issue #31). Self-like
      // receivers (`self`, `this`, …) and receiver-less calls still
      // bind locally, and a type-qualified call (`Foo::bar()`,
      // `Foo.bar()`) binds only to a local qn actually scoped under
      // that type.
      let self_like = receiver_is_self_like_for(lang, raw.receiver.as_deref());
      // `crate`/`super` name a *different* scope than the caller's
      // own: `crate::helper()` means the crate root and
      // `super::helper()` the parent module, never a sibling. Route
      // them through the anchored SelfRel walk below instead of
      // sibling preference, which would hand `crate::helper()` to the
      // caller-scope homonym tagged Exact. (In OO languages a bare
      // `super.m()` receiver names the parent type — also never the
      // caller's own scope.)
      let scope_shifting = receiver_is_scope_shifting(raw.receiver.as_deref());
      let on_base = is_on_base(lang, raw.receiver.as_deref(), &raw.source)
        .then(|| types.class_around(&raw.source))
        .flatten();

      // -------- Pass A: same-file -------- //
      // A held import is no call on this file's own declarations, whatever
      // the object is called (`cls.get()` in TypeScript), and a Rust literal
      // (`Conf { .. }`) names a type, never a function. `Conf::new()` is a
      // construction there too, and a call.
      let literal = construct::is_literal(lang, raw.kind, raw.receiver.as_deref());
      if held.is_none() && !literal && defined_by_name.contains_key(raw.bare_name.as_str()) {
        let local_target = if self_like && !scope_shifting || on_base.is_some() {
          let call = OwnCall {
            lang,
            source: &raw.source,
            name: &raw.bare_name,
            kind: raw.kind,
            receiver: raw.receiver.as_deref(),
            through_path: raw.through_path,
            is_typed: raw.receiver_type.is_some(),
            nesting: &raw.nesting,
            in_header: raw.receiver_scope == ReceiverScope::Header,
          };
          let only = |callable| only_ones.get(&(callable, call.name)).copied();
          let found = call.target(types, callable_meta, |qn| defined_qns.contains(qn), only);
          let named = symbols.named(&raw.bare_name);
          let on_self = call.receiver.is_some() && on_base.is_none();
          let is_test = || {
            marks.is_marked(&raw.source)
              || *file_is_test.get_or_init(|| marks.is_test_file(&fp.file))
          };
          let is_sure = |qn: &Qn| !receiver::is_overridden(&raw.source, qn, named, is_test, types);
          found.filter(|qn| !on_self || is_sure(qn))
        } else if raw.receiver_type.is_some() {
          // A receiver with a type is a value, also where a local binding
          // shadows a class of its name (`go(Service: Other)`, then
          // `Service.work()`): the receiver rule below decides, as the
          // update does (#277).
          None
        } else {
          raw.receiver.as_deref().and_then(|recv| {
            // Receivers can arrive namespace-qualified
            // (`Foo\Greeter::m()` in PHP, `a::b::Type::m()`
            // elsewhere). Normalize the separators and require
            // the *complete* receiver path to match a local qn.
            // No terminal-segment fallback: `other::Type::m()`
            // explicitly names another scope's `Type`, and
            // discarding the qualifiers would hand the edge to
            // an unrelated same-file homonym tagged Exact. A
            // miss falls through to pass B/C, where the dep
            // graph either confirms the target (`Inferred`) or
            // the edge stays honestly `Ambiguous`.
            let normalized = recv.replace(['\\', '.'], "::");
            // Rust self-relative prefixes (`crate::`, `self::`,
            // `super::…`) never appear inside qns — those start
            // with the repo-relative file path. Each prefix
            // picks its own anchor (see the match arms below);
            // matching is always *anchored equality*, never a
            // bare suffix, and a miss falls through to pass
            // B/C — no terminal-segment fallback. Elsewhere
            // `super.open()` is a method of the base, and no
            // `open` of a scope around the class.
            let rust = lang == Some(Lang::Rust);
            #[derive(Clone, Copy)]
            enum SelfRel {
              Crate,
              SelfMod,
              Super(usize),
            }
            let mut rest = normalized.as_str();
            let mut rel: Option<SelfRel> = None;
            loop {
              if let Some(r) = rest.strip_prefix("crate::") {
                rest = r;
                rel = Some(SelfRel::Crate);
              } else if let Some(r) = rest.strip_prefix("self::") {
                rest = r;
                rel.get_or_insert(SelfRel::SelfMod);
              } else if let Some(r) = rest.strip_prefix("super::").filter(|_| rust) {
                rest = r;
                rel = Some(match rel {
                  Some(SelfRel::Super(n)) => SelfRel::Super(n + 1),
                  _ => SelfRel::Super(1),
                });
              } else if rest == "super" && rust {
                // A chain ending in the bare keyword has no
                // trailing `::` for the arm above to strip:
                // `super::super::helper()` arrives with
                // receiver "super::super", and a plain
                // `super::helper()` as just "super". Consume
                // it like its prefixed form, leaving an
                // empty rest.
                rest = "";
                rel = Some(match rel {
                  Some(SelfRel::Super(n)) => SelfRel::Super(n + 1),
                  _ => SelfRel::Super(1),
                });
              } else if rest == "crate" {
                // Same bare-keyword form for the crate
                // anchor: `crate::helper()` arrives with
                // receiver "crate".
                rest = "";
                rel = Some(SelfRel::Crate);
              } else {
                break;
              }
            }
            if let Some(rel) = rel {
              // rest is empty when the receiver was nothing
              // but prefix keywords ("super::super") — the
              // target then sits directly in the anchored
              // scope, with no path segments in between.
              let want_tail = if rest.is_empty() {
                format!("::{}", raw.bare_name)
              } else {
                format!("::{}::{}", rest, raw.bare_name)
              };
              let caller = raw.source.as_str();
              return match rel {
                // `crate::P` anchors at the *crate root*
                // (`src/lib.rs` / `src/main.rs`), which is
                // the caller's own file only when the caller
                // lives there. Anywhere else the two differ,
                // and anchoring at the caller's file binds
                // `crate::inner::Foo::method()` to a
                // same-file `mod inner` decoy while the real
                // `crate::inner` is another file — so the
                // arm fires exactly where it would be wrong.
                // Off the crate root the edge falls through
                // to pass B/C, which resolve it against the
                // whole project.
                SelfRel::Crate => {
                  let file = caller.split_once("::").map_or(caller, |(f, _)| f);
                  if !is_crate_root(file) {
                    return None;
                  }
                  local(format!("{}{}", file, want_tail))
                }
                // `self::P` starts at the caller's
                // enclosing scope; each `super::` skips one
                // more level before the walk begins, so an
                // ancestor decoy at the caller's own level
                // cannot shadow the parent. (A method's qn
                // carries type segments the resolver can't
                // tell from modules, so the walk continues
                // upward past the start — anchored equality
                // keeps any hit real.)
                SelfRel::SelfMod | SelfRel::Super(_) => {
                  let skip = match rel {
                    SelfRel::Super(n) => n,
                    _ => 0,
                  };
                  let mut cur = caller;
                  std::iter::from_fn(|| {
                    let i = cur.rfind("::")?;
                    cur = &cur[..i];
                    Some(cur)
                  })
                  .skip(skip)
                  .find_map(|base| local(format!("{}{}", base, want_tail)))
                }
              };
            }
            let full = format!("::{}::{}", normalized, raw.bare_name);
            // Bind only a candidate whose lexical scope encloses
            // the *caller* (innermost wins) — that is what the
            // path means in the source. The filter applies to a
            // single match too: one `Foo::method` declared in a
            // sibling module is a decoy, not the target, and
            // must defer to pass B/C rather than take same-file
            // Exact just for being alone. With several matches
            // (`mod a`/`mod b` each with `Foo::method`) the same
            // rule keeps the edge honestly Ambiguous instead of
            // taking whichever match came first.
            let caller = raw.source.as_str();
            // A qn that ends in `::path::name` is named `name`.
            defined_by_name
              .get(raw.bare_name.as_str())
              .into_iter()
              .flatten()
              .copied()
              .filter(|q| q.0.ends_with(&full))
              .filter(|q| {
                let scope = &q.0[..q.0.len() - full.len()];
                caller == scope || caller.starts_with(&format!("{}::", scope))
              })
              .max_by_key(|q| q.0.len())
              .cloned()
          })
        };
        if let Some(qn) = local_target {
          let edge = raw_to_edge(
            raw,
            CallTarget::Resolved(qn),
            Confidence::Exact,
            rel_path(root, &fp.file),
            Candidates::default(),
          );
          forward.entry(edge.source.clone()).or_default().push(edge);
          continue;
        }
        // Explicit receiver with no locally-scoped match: fall
        // through to pass B/C rather than mis-bind.
      }

      // -------- Pass A (cont): a type of the file, built by a call -------- //
      // `Tax(2)` beside `class Tax`; see `calls::construct`.
      let in_file = if raw.receiver_local {
        None
      } else {
        lookup.in_file(&built(&raw, lang))
      };
      if let Some(qn) = in_file {
        let edge = raw_to_edge(
          raw,
          CallTarget::Resolved(qn),
          Confidence::Exact,
          rel_path(root, &fp.file),
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // -------- Pass A (cont): the module the receiver names -------- //
      // `crate::engine::compute()`, `util::helper()` after
      // `use super::util;` and `utils.run()` after `import utils` name one
      // module, so the call is to the declaration of its name there, not to
      // whichever function of that name the caller's imports reach (#203,
      // #228). A module that does not declare the name (a re-export) leaves
      // the call to the passes below. The edge keeps the module either way,
      // so the update looks the name up again.
      if let Some(module) = module_ref {
        let found = module_call(
          &module,
          &raw.bare_name,
          raw.kind,
          &fp.file,
          &aliases,
          &suffix_idx,
          root,
          type_by_name,
          callable_meta,
          package_names,
          marks.namespaces(),
          marks.external_modules(),
          &lookup,
        );
        raw.module_ref = Some(Box::new(module));
        if let Some(qn) = found {
          let edge = raw_to_edge(
            raw,
            CallTarget::Resolved(qn),
            Confidence::Exact,
            rel_path(root, &fp.file),
            Candidates::default(),
          );
          forward.entry(edge.source.clone()).or_default().push(edge);
          continue;
        }
      }

      // -------- Pass A (cont): import resolution -------- //
      // Same gate: `obj.parse()` must not bind to an imported free
      // function `parse`, nor `self.parse()` (#167). Scope-shifting
      // receivers bypass imports too: `crate::helper()` explicitly names a
      // path, not the imported `helper` binding. A property of a
      // module-level object that holds an import passes it (`held`). A name
      // that a Python function binds itself is not the one the file imports.
      let python = lang == Some(Lang::Python);
      let own_name = python && raw.receiver.is_none() && raw.receiver_local;
      let on_self = is_on_self(raw.receiver.as_deref(), raw.through_path);
      if (self_like && !scope_shifting && !own_name && !on_self) || held.is_some() {
        if let Some(binding) = import_lookup.get(&raw.bare_name) {
          let bare = !raw.receiver_local && (raw.receiver.is_none() || raw.through_path);
          let key = (raw.bare_name.clone(), bare, raw.kind);
          let found = imported.entry(key).or_insert_with(|| {
            resolve_via_imports(
              binding,
              &fp.file,
              lang,
              &aliases,
              &suffix_idx,
              root,
              symbol_table,
              type_by_name,
              callable_meta,
              marks.external_modules(),
              bare.then_some(&reexports),
              raw.kind,
            )
          });
          match found.clone() {
            Imported::Declared(target) => {
              raw.import = Some(Box::new(binding.clone()));
              let edge = raw_to_edge(
                raw,
                CallTarget::Resolved(target),
                Confidence::Exact,
                rel_path(root, &fp.file),
                Candidates::default(),
              );
              forward.entry(edge.source.clone()).or_default().push(edge);
              continue;
            }
            // The module is a project file that does not declare the
            // name: it re-exports it (`pub use`, a barrel), or the import
            // is stale. The passes below look the name up by what it is
            // called where it is declared, which is also what the
            // incremental update knows it by once the edge is resolved.
            Imported::Undeclared(name) => {
              raw.bare_name = name;
              raw.import = Some(Box::new(binding.clone()));
            }
            // The module is not a project file now, but a later update
            // may add it, and only the binding finds it then: the caller
            // is not extracted again.
            Imported::Outside => raw.import = Some(Box::new(binding.clone())),
            Imported::Value => {
              raw.import = Some(Box::new(binding.clone()));
              raw.receiver_scope = ReceiverScope::Own;
              let target = CallTarget::Bare(raw.bare_name.clone());
              let edge = raw_to_edge(
                raw,
                target,
                Confidence::Ambiguous,
                rel_path(root, &fp.file),
                Candidates::default(),
              );
              forward.entry(edge.source.clone()).or_default().push(edge);
              continue;
            }
          }
        }
      }

      // -------- Pass A (cont): a type no binding names -------- //
      // A Kotlin or Scala class in scope, and a Python or Rust type a star
      // import brings in; see `calls::construct`. The update repeats it.
      let in_scope = if raw.receiver_local || raw.import.is_some() {
        None
      } else {
        let functions = symbols.named(&raw.bare_name);
        lookup.unbound(&built(&raw, lang), functions, || {
          in_inline_module(&raw.source)
        })
      };
      if let Some((target, confidence, candidates)) = in_scope {
        let edge = raw_to_edge(
          raw,
          target,
          confidence,
          rel_path(root, &fp.file),
          candidates,
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // No function builds a struct literal.
      if literal {
        let target = CallTarget::Bare(raw.bare_name.clone());
        let edge = raw_to_edge(
          raw,
          target,
          Confidence::Ambiguous,
          rel_path(root, &fp.file),
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
        continue;
      }

      // -------- Pass B: global symbol table -------- //
      //
      // Receiver-bearing calls (`obj.method()`) only get pass B
      // promotion when the dep graph confirms a relationship — without
      // a resolved type for `obj`, single-name matches are too noisy
      // (e.g. `builder.hidden()` would resolve to any project method
      // happening to be called `hidden`). Defer them to pass C.
      // Scope-shifting receivers defer too: `crate::helper()` whose
      // one global `helper` sits in a sibling module names a symbol
      // that does not exist — promoting the single match binds Exact
      // to a scope the keyword explicitly rules out. Pass B cannot
      // check the anchor, so the edge goes to pass C's dep filter.
      // A held import is a call on an object whatever the object is
      // called (`cls.load()` in TypeScript).
      let held_import = through_held_import(raw.import.as_deref(), raw.receiver_import.as_deref());
      let has_receiver = !self_like || scope_shifting || held_import;
      // Only a function this file's language can call is a candidate:
      // a Python call never reaches a Ruby method, however unique its
      // name (issue #96).
      let cands = reachable_from(lang, symbols.named(&raw.bare_name));
      // A Go name in lower case is its own package's alone.
      let cands = crate::calls::go::drop_unexported(
        lang,
        root,
        deps,
        &fp.file,
        &raw.source,
        &raw.bare_name,
        cands,
      );
      let cands = drop_methods(lang, raw.receiver.as_deref(), cands);
      // A C++ function with internal linkage is its own file's alone, and so is a
      // private one of Kotlin or Java.
      let linked = Linked {
        file: Path::new(&caller_file),
        on_object: raw.receiver.is_some() && !self_like,
        imported: raw.import.is_some(),
      };
      let cands = drop_file_local(&linked, cands);
      let cands = drop_builtin_namesakes(
        lang,
        raw.receiver.as_deref(),
        raw.import.is_some(),
        &raw.bare_name,
        &caller_file,
        || *star_import.get_or_init(|| has_star_import(deps, &fp.file)),
        cands,
      );
      let cands = if on_object(
        raw.object_receiver,
        raw.receiver_import.as_deref(),
        deps,
        &fp.file,
      ) || on_self && !held_import
      {
        drop_free_functions(
          lang,
          module_receiver(raw.receiver.as_deref(), held_import),
          cands,
          resolved_alias,
        )
      } else {
        cands
      };
      let cands = drop_test_only(cands, || {
        marks.is_marked(&raw.source) || *file_is_test.get_or_init(|| marks.is_test_file(&fp.file))
      });
      // The receiver's type, or a builtin method name; see `calls::receiver`.
      let call = receiver::Call {
        lang,
        source: &raw.source,
        name: &raw.bare_name,
        receiver: raw.receiver.as_deref(),
        receiver_type: raw.receiver_type.as_deref(),
        on_value: raw.object_receiver && raw.receiver_import.is_none() && !held_import,
        on_self: self_like && !scope_shifting && raw.receiver.is_some(),
        path: raw.path_root.is_some() || raw.through_path,
        type_origin: receiver::type_origin(
          lang,
          raw.receiver_type.as_deref(),
          raw.receiver_type_import.as_deref(),
          deps,
          &fp.file,
          scopes,
          (!in_inline_module(&raw.source)).then_some(&reexports.rust),
        ),
        file: &caller_file,
      };
      let narrowed = match &on_base {
        Some(class) => receiver::on_base(lang, class, cands, types),
        None => receiver::narrow(&call, cands, types),
      };
      let (cands, hold, all) = match narrowed {
        Narrowed::Typed { cands, exact: true } => {
          let edge = raw_to_edge(
            raw,
            CallTarget::Resolved(cands[0].qn.clone()),
            Confidence::Exact,
            rel_path(root, &fp.file),
            Candidates::default(),
          );
          forward.entry(edge.source.clone()).or_default().push(edge);
          continue;
        }
        Narrowed::Typed { cands, .. } if cands.is_empty() => {
          // The receiver's type ruled every project method out.
          let target = CallTarget::Bare(raw.bare_name.clone());
          let mut edge = raw_to_edge(
            raw,
            target,
            Confidence::Ambiguous,
            rel_path(root, &fp.file),
            Candidates::default(),
          );
          edge.ruled_out_by_type = true;
          forward.entry(edge.source.clone()).or_default().push(edge);
          continue;
        }
        Narrowed::Typed { cands, .. } | Narrowed::Unchanged(cands) => (cands, false, Vec::new()),
        Narrowed::Likely { cands, all } => (cands, false, all),
        Narrowed::Hold(cands) => (cands, true, Vec::new()),
      };
      if cands.len() == 1 && !has_receiver && !hold {
        let edge = raw_to_edge(
          raw,
          CallTarget::Resolved(cands[0].qn.clone()),
          Confidence::Exact,
          rel_path(root, &fp.file),
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
      } else if !cands.is_empty() {
        // Defer to pass C — either ambiguous (>1) or
        // receiver-bearing single match.
        ambiguous_buffer.push((raw, cands, hold, all));
      } else {
        // 0 candidates: keep as Bare. Could be external, could
        // be dynamically dispatched. We don't try to distinguish
        // External here (would require deeper import tracking).
        let target = CallTarget::Bare(raw.bare_name.clone());
        let edge = raw_to_edge(
          raw,
          target,
          Confidence::Ambiguous,
          rel_path(root, &fp.file),
          Candidates::default(),
        );
        forward.entry(edge.source.clone()).or_default().push(edge);
      }
    }

    // ---------- Pass C: dep-graph disambiguation for ambiguous bares. ----------
    let closure = OnceCell::new();
    for (raw, cands, hold, all) in ambiguous_buffer {
      let pick = |cands, hold| {
        disambiguate(
          deps,
          &fp.file,
          &raw.source,
          raw.receiver.as_deref(),
          &raw.bare_name,
          cands,
          hold,
          closure.get_or_init(|| reach.closure(&fp.file)),
          lists,
        )
      };
      let mut picked = pick(cands, hold);
      if !all.is_empty() && !matches!(picked.0, CallTarget::Resolved(_)) {
        picked = pick(all, true);
      }
      let (target, confidence, candidates) = picked;
      let edge = raw_to_edge(
        raw,
        target,
        confidence,
        rel_path(root, &fp.file),
        candidates,
      );
      forward.entry(edge.source.clone()).or_default().push(edge);
    }

    // Make sure every defined function shows up in `forward`, even the
    // leaves that called nothing — `callees` should return a clean
    // "no callees" instead of "function not found".
    for qn in fp.defined {
      forward.entry(qn).or_default();
    }
    forward
  };

  let files: Vec<HashMap<Qn, Vec<CallEdge>>> = passes.into_par_iter().map(resolve_file).collect();
  let mut forward: HashMap<Qn, Vec<CallEdge>> = HashMap::new();
  for (qn, edges) in files.into_iter().flatten() {
    forward.entry(qn).or_default().extend(edges);
  }
  forward
}

/// The scope whose names a call by `source` sees first: the one around it, or its
/// own for what a type or a Ruby module runs itself (`init { … }`). What a Python
/// or TypeScript class calls stands outside of it, in its decorators and bases.
pub(crate) fn scope_of<'q>(
  source: &'q Qn,
  types: &TypeTables,
  callable_meta: &HashMap<Qn, CallableMeta>,
) -> &'q str {
  let outside = matches!(
    qn_lang(source),
    Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
  );
  let runs_itself = || match callable_meta.get(source) {
    Some(meta) => meta.kind == "namespace",
    None => types.meta(source).is_some(),
  };
  match !outside && runs_itself() {
    true => source.as_str(),
    false => source.as_str().rsplit_once("::").map_or("", |(s, _)| s),
  }
}

/// What `calls::construct` reads of a raw edge.
fn built(raw: &RawEdge, lang: Option<Lang>) -> Built<'_> {
  Built {
    lang,
    source: &raw.source,
    receiver: construct::scope_written(raw.receiver.as_deref(), raw.through_path),
    name: &raw.bare_name,
    kind: raw.kind,
    line: raw.line,
    implicit: raw.receiver_scope == ReceiverScope::Implicit,
    in_header: raw.receiver_scope == ReceiverScope::Header,
  }
}

/// Import bindings by local name.
type Bindings = HashMap<String, ImportBinding>;

/// The file's bindings by local name: one map for a call of the name
/// (`resolve()`), one for the head of a receiver (`resolve::run()`). In
/// Rust a module lives in another namespace than a function, so a binding
/// of a whole module (`use a::resolve::{self};`) never answers a call of
/// its name, and in the second map no other binding of its name replaces
/// it. Elsewhere one map keeps the last binding of each name and serves
/// both, so the second is `None`.
///
/// The third value holds the Rust names that two bindings of one kind
/// give to different paths in the head map (`#[cfg(unix)] use
/// crate::sys::unix as imp;` beside `#[cfg(windows)] use
/// crate::sys::windows as imp;`). The file alone does not tell which one
/// compiles, so such a head names no module (`module_ref_of`). The call
/// map keeps the last binding, as before. A `use` below the top of the
/// file (`inner`, in a function body or an inline `mod`) that binds a head
/// to another path than the top-level binding does the same: the resolver
/// keeps no scope of a `use`, so the file does not tell which one a call
/// sees.
fn binding_lookups(
  imports: &[ImportBinding],
  inner: &[ImportBinding],
  lang: Option<Lang>,
) -> (Bindings, Option<Bindings>, HashSet<String>) {
  let rust = lang == Some(Lang::Rust);
  let mut calls = Bindings::new();
  let mut heads = Bindings::new();
  let mut split: HashSet<String> = HashSet::new();
  for b in imports {
    if !(rust && b.whole_module) {
      calls.insert(b.local.clone(), b.clone());
    }
    let held = heads.get(&b.local);
    let held_module = held.is_some_and(|k| k.whole_module);
    if rust && (b.whole_module || !held_module) {
      if held.is_some_and(|k| k.whole_module == b.whole_module && k.module != b.module) {
        split.insert(b.local.clone());
      }
      heads.insert(b.local.clone(), b.clone());
    }
  }
  if rust {
    for b in inner {
      if heads.get(&b.local).is_some_and(|k| k.module != b.module) {
        split.insert(b.local.clone());
      }
    }
  }
  (calls, rust.then_some(heads), split)
}

/// Pass B's test rule: a production caller does not reach a candidate that
/// is test code (#177). Test code is not part of the program the production
/// code runs in, so the match is a coincidence of names, and it read as a
/// production dependency on a test helper. Both sides are judged as
/// `--tests` judges them, per declaration: a Rust test inside `src/lib.rs`
/// is a test, and a `#[cfg(test)]` helper is test code wherever it sits. A
/// test keeps every candidate, and an import names its target through pass
/// A instead. `delta.rs` applies it too, so an update and a cold build
/// agree.
pub(crate) fn drop_test_only<'a>(
  mut cands: Vec<&'a Cand<'a>>,
  caller_is_test: impl FnOnce() -> bool,
) -> Vec<&'a Cand<'a>> {
  if cands.iter().any(|c| c.is_test) && !caller_is_test() {
    cands.retain(|c| !c.is_test);
  }
  cands
}

/// Is this repo-relative file a Rust crate root — the module `crate::`
/// names? Only there does the caller's file segment coincide with the crate
/// root, which is what the `crate::` anchor needs (`src/bin/*.rs` binaries
/// are roots of their own crates too). The `bin` test is anchored to Cargo's
/// layout: `tools/bin/helper.rs` and `vendor/bin/x.rs` are ordinary files,
/// not crate roots, and anchoring `crate::` at them mis-binds every call.
fn is_crate_root(file: &str) -> bool {
  let name = file.rsplit('/').next().unwrap_or(file);
  matches!(name, "lib.rs" | "main.rs") || file.contains("/src/bin/") || file.starts_with("src/bin/")
}

/// A receiver that is a scope keyword rather than an object: absent
/// (`foo()`), or one of the language self/scope keywords. Anything else —
/// a variable, field, or type name — means the call targets another object,
/// so same-file and single-global-match promotion must not claim it.
/// (`self`/`Self`/`crate`/`super` — Rust; `this` — Java/TS/C#/C++/Kotlin/
/// Scala; `$this` — PHP; `cls` — Python, the conventional first parameter of
/// a `@classmethod`, where `cls.helper()` means the enclosing class exactly
/// as `self.helper()` does. PHP's `static::` arrives as `self` and its
/// `parent::` as `super`, so listing the bare words would only ever match
/// user variables named `static`/`parent`, which are common and NOT self-like.)
///
/// Nuance: `crate` and `super` are keywords but name a scope *other than*
/// the caller's own, so both pass A and pass B refine this gate with
/// [`receiver_is_scope_shifting`]: same-file binding routes them through
/// the anchored SelfRel walk instead of sibling preference, and pass B
/// withholds single-global-match promotion — the one match may sit in a
/// scope the keyword explicitly rules out, and pass B cannot check the
/// anchor. `delta.rs` mirrors pass B through both functions.
pub(crate) fn receiver_is_self_like(recv: Option<&str>) -> bool {
  matches!(
    recv,
    None
      | Some("self")
      | Some("Self")
      | Some("cls")
      | Some("crate")
      | Some("super")
      | Some("this")
      | Some("$this")
  )
}

/// Whether a call in `source` is on the base of its class: `super.run()`, also
/// for PHP's `parent::run()`, Python's `super().run()` and C#'s `base.Run()`.
pub(crate) fn is_on_base(lang: Option<Lang>, recv: Option<&str>, source: &Qn) -> bool {
  let Some(recv) = recv else {
    return false;
  };
  match lang {
    // Not `super().client().run()`, and `super(Mid, self).run()` begins above
    // `Mid`, which may be another class.
    Some(Lang::Python) => {
      let given = recv.strip_prefix("super(");
      let given = given.and_then(|r| r.strip_suffix(')'));
      given.is_some_and(|given| {
        let class = given.split(',').next().unwrap_or_default().trim();
        let own = source.as_str().rsplit("::").nth(1);
        !given.contains(['(', ')']) && (class.is_empty() || own == Some(class))
      })
    }
    Some(Lang::CSharp) => recv == "base",
    _ => recv == "super" && lang != Some(Lang::Rust) && has_super(lang),
  }
}

/// Whether `qn` is a method of the caller's own class and `e` a call on its base, which is
/// never that one. It can be in the list of `e`, which other classes share.
pub(crate) fn is_below_super(e: &CallEdge, qn: &Qn) -> bool {
  let class = |qn: &Qn| qn.as_str().len() - qn.name().len();
  let is_own = e.source.as_str()[..class(&e.source)] == qn.as_str()[..class(qn)];
  is_own && is_on_base(Lang::from_path(&e.file), e.receiver.as_deref(), &e.source)
}

/// Whether `super` is a keyword of `lang` for what is around or above: the base
/// of a class, in Rust a module. Elsewhere it is a name as any other, and in
/// Ruby a call, whose result may be any object.
fn has_super(lang: Option<Lang>) -> bool {
  matches!(
    lang,
    Some(
      Lang::Rust
        | Lang::TypeScript
        | Lang::Tsx
        | Lang::JavaScript
        | Lang::Java
        | Lang::Kotlin
        | Lang::Scala
        | Lang::Php
    )
  )
}

/// Whether a call is on the caller's own object or type, `self.run()` or
/// Rust's `Self::run()`, which has methods and no functions. `self::run()`
/// is one of the module (`through_path`).
pub(crate) fn is_on_self(recv: Option<&str>, through_path: bool) -> bool {
  let of_module = through_path && recv != Some("Self");
  recv.is_some() && !of_module && receiver_is_self_like(recv) && !receiver_is_scope_shifting(recv)
}

/// Language-aware [`receiver_is_self_like`]: C has no `self`/`this`/`cls`
/// receiver keywords, so any named receiver (`self->run()`) is an ordinary
/// object receiver.
pub(crate) fn receiver_is_self_like_for(lang: Option<Lang>, recv: Option<&str>) -> bool {
  if lang == Some(Lang::C) {
    return recv.is_none();
  }
  receiver_is_self_like(recv) && (recv != Some("super") || has_super(lang))
}

/// A scope-keyword receiver that names a scope *other than* the caller's
/// own — the refinement pass A and pass B apply on top of
/// [`receiver_is_self_like`] (see its doc). Keyword *chains*
/// ("super::super") never appear here: they are not self-like in the first
/// place, so both passes already treat them as receiver-bearing.
pub(crate) fn receiver_is_scope_shifting(recv: Option<&str>) -> bool {
  matches!(recv, Some("crate") | Some("super"))
}

/// Whether `recv` is an object (`CallEdge::object_receiver`): not absent,
/// not a self or scope keyword, not a path (`a::b`, `A\\B`), and its head
/// is not a name the file imports (`imports`). `this.socket` is an object;
/// `utils` in `utils.helper()` after `import utils` is a module. An import
/// whose module is external is an object too, but that depends on the dep
/// graph, so `on_object` decides it when the candidates are dropped.
pub(crate) fn receiver_is_object_for(
  lang: Option<Lang>,
  recv: Option<&str>,
  imports: impl Fn(&str) -> bool,
) -> bool {
  let Some(recv) = recv else {
    return false;
  };
  // C has no namespaces, modules or self keywords to name in a receiver, so
  // a `::` in one stands in a string (`lookup("::")->run()`).
  if lang == Some(Lang::C) {
    return true;
  }
  // A string literal is no path, whatever it holds (`"a::b".upper()`).
  let literal = recv.starts_with(['"', '\'', '`']);
  if receiver_is_self_like_for(lang, Some(recv))
    || (!literal && (recv.contains("::") || recv.contains('\\')))
  {
    return false;
  }
  let head = receiver_head(recv);
  head.is_empty() || !imports(head)
}

/// Whether a call went through a property of a module-level object that
/// holds an import (`api.get()` with `const api = { get: fetchUser }`,
/// #147). Pass A gives such a call both bindings: `import`, the one it
/// resolves through, and `receiver_import`, which the object-receiver rule
/// reads. No other call has both: pass A looks up `import` only for a call
/// with no receiver or a self keyword, and `receiver_import` only for a
/// receiver that is neither. The stored edge keeps both, so an update
/// answers as the cold build did.
pub(crate) fn through_held_import(
  import: Option<&ImportBinding>,
  receiver_import: Option<&ImportBinding>,
) -> bool {
  import.is_some() && receiver_import.is_some()
}

/// The receiver whose head may name a module for `drop_free_functions`:
/// none for a held import, whose receiver is an object even when it shares
/// a file's name (`const util = { fetch: get }`).
pub(crate) fn module_receiver(recv: Option<&str>, held_import: bool) -> Option<&str> {
  if held_import {
    None
  } else {
    recv
  }
}

/// Whether `head` names an import of `file` that resolves to a project
/// file but has no import binding of that name: a Go alias
/// (`import x "example.com/m/util"`), or the first name of a Python dotted
/// import (`import pkg.sub` binds `pkg`; its binding records `sub`). An
/// import of an external package (`import e "errors"`,
/// `import werkzeug.utils`) is not one, so `e.New()` cannot take a project
/// `New`. The names come from the imports before resolution, which keep
/// every alias (the dep edges keep one import per target file), and an
/// import resolves when the dep graph does not list it as external.
pub(crate) fn names_a_resolved_alias(deps: &DepGraph, file: &Path, head: &str) -> bool {
  let python = Lang::from_path(file) == Some(Lang::Python);
  let external = deps.external.get(file);
  deps.module_imports(file).any(|i| {
    let names = match i.local_name.as_deref() {
      Some(alias) => alias == head,
      None => {
        python
          && i.kind == ImportKind::Bare
          && i
            .raw_path
            .as_deref()
            .and_then(|p| p.split_once('.'))
            .is_some_and(|(first, _)| first == head)
      }
    };
    let spec = i.raw_path.as_deref().unwrap_or(&i.spec);
    names && i.kind.is_import() && !external.is_some_and(|ext| ext.iter().any(|x| x == spec))
  })
}

/// The first name in a receiver: `this` in `this.socket`, `os` in
/// `os.path`, `utils` in `(utils)` or `( utils )`; empty for `(a + b)` or
/// `[a, b]`.
pub(crate) fn receiver_head(recv: &str) -> &str {
  let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
  // Parentheses around a name or a dotted name do not change it, and
  // neither does whitespace inside them: adapters keep the receiver as
  // written, so `( utils )` and `(\n  utils\n)` reach here as they are.
  let recv = recv
    .strip_prefix('(')
    .and_then(|r| r.strip_suffix(')'))
    .map(str::trim)
    .filter(|r| r.chars().all(|c| is_name(c) || c == '.'))
    .unwrap_or(recv);
  recv.split(|c: char| !is_name(c)).next().unwrap_or("")
}

/// Whether a call without a receiver can reach a method in `lang`. In
/// Python, TypeScript, JavaScript, Rust and PHP it cannot, since a method is
/// called through `self`, `this` or `Self::`: a bare `serialize()` inside
/// the method `Record.serialize` is the module's function `serialize`,
/// never the method itself (#167, #109). Go resolves its bare calls by
/// package instead (`calls::go`). Java, C#, Kotlin, Scala, C++ and Ruby
/// reach the enclosing type's methods with a bare call, so they keep every
/// candidate.
pub(crate) fn bare_call_reaches_methods(lang: Option<Lang>) -> bool {
  let is_script = matches!(
    lang,
    Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Php)
  );
  !is_script && !matches!(lang, Some(Lang::Rust | Lang::C))
}

/// Whether a call with the receiver `recv`, written in `lang`, can reach the
/// callable `meta` describes by the method rule: anything through a receiver,
/// and no method without one where a bare call reaches none
/// ([`bare_call_reaches_methods`]).
pub(crate) fn admits_by_method_rule(
  lang: Option<Lang>,
  recv: Option<&str>,
  meta: Option<&CallableMeta>,
) -> bool {
  recv.is_some()
    || bare_call_reaches_methods(lang)
    || meta.is_none_or(|m| m.kind != "method" && !(lang == Some(Lang::C) && m.cpp_member))
}

/// `cands` without the methods a call with no receiver (`recv`) cannot reach
/// in `lang`; see [`admits_by_method_rule`].
pub(crate) fn drop_methods<'a>(
  lang: Option<Lang>,
  recv: Option<&str>,
  mut cands: Vec<&'a Cand<'a>>,
) -> Vec<&'a Cand<'a>> {
  cands.retain(|c| admits_by_method_rule(lang, recv, c.meta));
  cands
}

/// What of a call says whether it reaches a file-local callable: its `file`, whether it
/// has a receiver other than `this`, and whether an import of the file gives its name.
pub(crate) struct Linked<'a> {
  pub file: &'a Path,
  pub on_object: bool,
  pub imported: bool,
}

impl<'a> Linked<'a> {
  pub fn of(e: &'a CallEdge) -> Self {
    let is_self = receiver_is_self_like_for(Lang::from_path(&e.file), e.receiver.as_deref());
    Linked {
      file: &e.file,
      on_object: e.receiver.is_some() && !is_self,
      imported: e.import.is_some(),
    }
  }
}

/// Whether `call` can reach a callable by its linkage: a file-local callable
/// (a C++ `static` function, one in an unnamed namespace, or a private one of
/// Kotlin or Java) takes calls from its own file alone (#172, #166). A call
/// elsewhere that names it is to another function of that name, in C++ one
/// that file declares and another translation unit, or a library, defines.
///
/// An object can hold a function that its TypeScript or JavaScript module
/// does not export, `{ run }` for `api.run()`, and an import leads to the one
/// that a `.d.ts` does.
pub(crate) fn admits_by_linkage(call: &Linked, meta: Option<&CallableMeta>) -> bool {
  // The caller's language is read last: hardly any callable has a mark, and
  // a name like `run` has thousands of candidates.
  meta.is_none_or(|m| {
    if !(m.file_local || m.c_unreachable_external) || m.file == call.file {
      return true;
    }
    match m.file_local {
      true => {
        let is_type = || crate::calls::build::is_stub(&m.file.to_string_lossy());
        is_held(m) && (call.on_object || call.imported && is_type())
      }
      false => Lang::from_path(call.file) != Some(Lang::C),
    }
  })
}

/// Whether the file-local callable `m` is one that an object can hand to another file.
pub(crate) fn is_held(m: &CallableMeta) -> bool {
  let lang = Lang::from_path(&m.file);
  matches!(lang, Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript))
}

/// `cands` without the file-local callables of other files that `call` does not reach; see
/// [`admits_by_linkage`].
pub(crate) fn drop_file_local<'a>(
  call: &Linked,
  mut cands: Vec<&'a Cand<'a>>,
) -> Vec<&'a Cand<'a>> {
  cands.retain(|c| admits_by_linkage(call, c.meta));
  cands
}

/// The names Python's builtins module gives every module.
const PYTHON_BUILTINS: &[&str] = &[
  "__import__",
  "abs",
  "aiter",
  "all",
  "anext",
  "any",
  "ascii",
  "bin",
  "bool",
  "breakpoint",
  "bytearray",
  "bytes",
  "callable",
  "chr",
  "classmethod",
  "compile",
  "complex",
  "delattr",
  "dict",
  "dir",
  "divmod",
  "enumerate",
  "eval",
  "exec",
  "exit",
  "filter",
  "float",
  "format",
  "frozenset",
  "getattr",
  "globals",
  "hasattr",
  "hash",
  "help",
  "hex",
  "id",
  "input",
  "int",
  "isinstance",
  "issubclass",
  "iter",
  "len",
  "list",
  "locals",
  "map",
  "max",
  "memoryview",
  "min",
  "next",
  "object",
  "oct",
  "open",
  "ord",
  "pow",
  "print",
  "property",
  "quit",
  "range",
  "repr",
  "reversed",
  "round",
  "set",
  "setattr",
  "slice",
  "sorted",
  "staticmethod",
  "str",
  "sum",
  "super",
  "tuple",
  "type",
  "vars",
  "zip",
];

/// Pass B's rule for a Python call of a builtin's name (`open()`,
/// `format()`) without a receiver (#166). Python looks a bare name up in
/// the module, its imports and then the builtins, and pass A has tried the
/// module's definitions and its module-level imports, so the call is the
/// builtin, not another module's function of that name. A star import
/// (`from m import *`) can bring the name in without a binding, so a file
/// that has one keeps every candidate; `star_import` is asked only when the
/// rule applies. Only builtins: an import inside a function, or one that two
/// branches of an `if` have, records no binding, so for other names a missing
/// binding proves nothing. `caller_file` is the caller's file as a qn names it.
pub(crate) fn drop_builtin_namesakes<'a>(
  lang: Option<Lang>,
  recv: Option<&str>,
  imported: bool,
  name: &str,
  caller_file: &str,
  star_import: impl FnOnce() -> bool,
  mut cands: Vec<&'a Cand<'a>>,
) -> Vec<&'a Cand<'a>> {
  if lang != Some(Lang::Python)
    || recv.is_some()
    || imported
    || !PYTHON_BUILTINS.contains(&name)
    || star_import()
  {
    return cands;
  }
  cands.retain(|c| c.qn.file() == caller_file);
  cands
}

/// Whether `file` star-imports a module (`from m import *`), which brings
/// names in without a binding.
pub(crate) fn has_star_import(deps: &DepGraph, file: &Path) -> bool {
  let brings_in = |i: &crate::deps::extract::RawImport| {
    i.kind == ImportKind::StarFrom && i.scope.is_of_module() && !i.scope.is_late()
  };
  let imports = deps.imports.get(file);
  imports.is_some_and(|imports| imports.iter().any(brings_in))
}

/// `cands` without the free functions a call on the object `recv` cannot
/// reach: `groupsToKeep.add(id)` is not a call to a project function
/// `add`. A free function stays when the receiver's head names its module:
/// a scope segment of its qn (Go's package `util` in `util.Helper()`, Rust's
/// `inner::real()`) or its file (`utils.helper()` for `utils.py`, the
/// folder for `mod.rs`, `__init__.py` or `index.ts`). Every candidate stays
/// when the head is the alias of a resolved import (`resolved_alias`, see
/// `names_a_resolved_alias`). Kotlin and Scala
/// extension functions are free functions called on an object, Elixir
/// has no methods, and a C++ method defined outside its class
/// (`void Redirector::Close() {}`) is a `function` in the IR, so their
/// candidates stay as they are. Only Kotlin's `this.load()` is no plain
/// function for sure, as the object is known.
pub(crate) fn drop_free_functions<'a>(
  lang: Option<Lang>,
  recv: Option<&str>,
  mut cands: Vec<&'a Cand<'a>>,
  resolved_alias: impl Fn(&str) -> bool,
) -> Vec<&'a Cand<'a>> {
  let admits = admits_on_object(lang, recv, resolved_alias);
  cands.retain(|c| admits(c.qn, c.meta));
  cands
}

/// The rule of [`drop_free_functions`]: whether a call on the object `recv`
/// can reach the callable a qn and its meta name.
pub(crate) fn admits_on_object<'r>(
  lang: Option<Lang>,
  recv: Option<&'r str>,
  resolved_alias: impl Fn(&str) -> bool,
) -> impl Fn(&Qn, Option<&CallableMeta>) -> bool + 'r {
  let head = receiver_head(recv.unwrap_or_default());
  // C has no modules, namespaces, or methods, so a receiver (`ops.run()` /
  // `ops->run()`) is always a struct function-pointer member and never a
  // free function or C++ method.
  let none = lang == Some(Lang::C);
  let all = matches!(
    lang,
    Some(Lang::Kotlin | Lang::Scala | Lang::Elixir | Lang::Cpp)
  ) || (!none && resolved_alias(head));
  let is_this = lang == Some(Lang::Kotlin) && head == "this";
  move |qn, meta| {
    let is_method = meta.is_none_or(|m| m.kind != "function" || is_this && m.extension);
    all && !is_this || (!none && (is_method || names_module_of(head, qn)))
  }
}

/// Whether `head` names the module that declares `qn`; see
/// `drop_free_functions`.
fn names_module_of(head: &str, qn: &Qn) -> bool {
  let file = qn.file();
  let scope = qn
    .as_str()
    .strip_prefix(file)
    .unwrap_or_default()
    .trim_start_matches("::");
  // The scope segments before the name.
  if let Some((scopes, _name)) = scope.rsplit_once("::") {
    if scopes.split("::").any(|s| s == head) {
      return true;
    }
  }
  let path = Path::new(file);
  let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
  let module = if matches!(stem, "mod" | "__init__" | "index") {
    path
      .parent()
      .and_then(|d| d.file_name())
      .and_then(|s| s.to_str())
      .unwrap_or("")
  } else {
    stem
  };
  module == head
}

/// The scopes a scope receiver can name, keyed by the declaring language.
#[derive(Default)]
pub struct Scopes {
  paths: HashSet<(Option<Lang>, String)>,
  /// Each path without one or more leading segments (`Utils` for
  /// `Jekyll::Utils`): what a receiver may name through ancestors.
  tails: HashSet<(Option<Lang>, String)>,
  /// The names a Rust path into the project can start with; see
  /// `path_outside`.
  rust_roots: HashSet<String>,
  /// The project's Rust dependencies, by the names their paths start with
  /// (`parse_cargo_dependencies`), less the project's own crates: a
  /// workspace member's dependency on another member, and any `path`
  /// dependency.
  rust_deps: HashSet<String>,
  /// The traits the project's Rust types implement, by name, with the
  /// path each impl writes and the type that implements it: the Rust
  /// types' bases (`Default` → `{("Default", "Config")}` for
  /// `impl Default for Config`). An `impl` in another file than its type
  /// (`impl_Config`) counts for the type.
  rust_traits: HashMap<String, HashSet<(String, String)>>,
  /// The project's Rust modules named `std`, `core` or `alloc`, by qn
  /// (`src/lib.rs::core` for `mod core;` or `mod core { … }` there).
  pub(crate) rust_std_modules: HashSet<String>,
}

/// Every scope path the project declares, with the language that declares
/// it: each declaration enclosing a callable or a scope, and each scope
/// itself, a type or a namespace (`module Shop; class Cart` declares `Shop`
/// and `Shop::Cart`). One dotted declaration is one scope: a declaration
/// named `Shop.Cart` does not declare `Shop`. Also the names a Rust path
/// into the project starts with: those `path_roots` gives for the Rust
/// declarations and the crates under `root` (`rust_crate_names`), and the
/// name of each Rust type, trait, type alias and module. An `impl` block
/// names no type of its own: the project can implement its trait for `Vec`.
pub(crate) fn scope_paths<'a>(
  root: &Path,
  callables: impl Iterator<Item = &'a Qn>,
  scopes: impl Iterator<Item = &'a Qn>,
  types: impl Iterator<Item = (&'a Qn, &'a crate::calls::graph::TypeMeta)>,
) -> Scopes {
  let mut out = Scopes {
    rust_traits: types
      .filter(|(qn, _)| qn_lang(qn) == Some(Lang::Rust))
      .flat_map(|(qn, meta)| {
        let ty = qn.name().strip_prefix("impl_").unwrap_or(qn.name());
        meta.bases.iter().map(move |b| {
          let path = b.split('<').next().unwrap_or(b).trim();
          // `impl StdError for MyErr` after `use std::error::Error as
          // StdError;` implements `std::error::Error`.
          let path = meta
            .base_renames
            .iter()
            .find(|(written, _)| written == path)
            .map_or(path, |(_, renamed)| renamed.as_str());
          let name = path.rsplit("::").next().unwrap_or(path).trim();
          (name.to_string(), (path.to_string(), ty.to_string()))
        })
      })
      .fold(
        HashMap::new(),
        |mut m: HashMap<String, HashSet<(String, String)>>, (t, impl_)| {
          m.entry(t).or_default().insert(impl_);
          m
        },
      ),
    ..Scopes::default()
  };
  let mut rust_files: Vec<&Qn> = Vec::new();
  let mut rust_scopes: Vec<&Qn> = Vec::new();
  let mut add = |qn: &'a Qn, drop: usize| {
    let lang = qn_lang(qn);
    let parts: Vec<&str> = qn.0.split("::").skip(1).collect();
    for end in 1..=parts.len().saturating_sub(drop) {
      let path = dotted_path(&parts[..end]);
      for start in 1..path.len() {
        out.tails.insert((lang, path[start..].join("::")));
      }
      out.paths.insert((lang, path.join("::")));
    }
    if lang == Some(Lang::Rust) {
      rust_files.push(qn);
      if drop == 0 {
        rust_scopes.push(qn);
        if matches!(qn.name(), "std" | "core" | "alloc") {
          out.rust_std_modules.insert(qn.to_string());
        }
      }
    }
  };
  for qn in callables {
    add(qn, 1);
  }
  for qn in scopes {
    add(qn, 0);
  }
  let manifests = rust_manifests(root, rust_files.iter().copied());
  let mut crates = crate_names_of(&manifests);
  // A `path` dependency is a crate in the project's own tree, also one
  // whose `lib.rs` only re-exports (`pub use foo_core::*;`) and one the
  // key renames (`kernel = { package = "foo-core", path = … }`). A member
  // can inherit one (`kernel.workspace = true`) from the workspace's
  // `Cargo.toml` above its own, so those up to `root` are read too.
  let dep_manifests = with_manifests_above(root, manifests);
  let deps: Vec<(String, bool)> = dep_manifests
    .iter()
    .flat_map(|m| crate::deps::manifest::parse_cargo_dependencies(m))
    .collect();
  crates.extend(deps.iter().filter(|(_, p)| *p).map(|(d, _)| d.clone()));
  crates.sort();
  crates.dedup();
  out.rust_deps = deps
    .into_iter()
    .map(|(d, _)| d)
    .filter(|d| !crates.contains(d))
    .collect();
  out.rust_roots = path_roots(crates, rust_files.into_iter(), std::iter::empty());
  out.rust_roots.extend(
    rust_scopes
      .into_iter()
      .map(|qn| qn.name())
      .filter(|name| !name.starts_with("impl_"))
      .map(str::to_string),
  );
  out
}

/// The name a file's module goes by at the start of a call path
/// (`config::load()`): its stem, or its directory's name for a file that
/// stands for its directory (`mod.rs`, `__init__.py`, `index.ts`).
pub(crate) fn module_name(path: &str) -> String {
  let p = Path::new(path);
  let stem = p
    .file_stem()
    .map(|s| s.to_string_lossy().into_owned())
    .unwrap_or_default();
  if matches!(stem.as_str(), "mod" | "__init__" | "index") {
    if let Some(dir) = p.parent().and_then(Path::file_name) {
      return dir.to_string_lossy().into_owned();
    }
  }
  stem
}

/// The names the project's Rust crates go by at the start of a path, with
/// hyphens as underscores: the package at `root`, and the package of each
/// crate that holds one of `qns`. A workspace member in `crates/core` can
/// be named `foo-core`, which no directory gives.
pub(crate) fn rust_crate_names<'a>(root: &Path, qns: impl Iterator<Item = &'a Qn>) -> Vec<String> {
  crate_names_of(&rust_manifests(root, qns))
}

/// The package names of `manifests`, sorted, once each.
fn crate_names_of(manifests: &[PathBuf]) -> Vec<String> {
  let mut out: Vec<String> = manifests
    .iter()
    .filter_map(|m| crate::deps::manifest::parse_cargo_name(m))
    .collect();
  out.sort();
  out.dedup();
  out
}

/// The `Cargo.toml` at `root` and the nearest one above each file of
/// `qns`, once each: a library, a binary, a test or an example crate.
fn rust_manifests<'a>(root: &Path, qns: impl Iterator<Item = &'a Qn>) -> Vec<PathBuf> {
  let dirs: HashSet<&Path> = qns.filter_map(|q| Path::new(q.file()).parent()).collect();
  let mut out = vec![root.join("Cargo.toml")];
  let mut seen: HashSet<PathBuf> = HashSet::new();
  for dir in dirs {
    for d in dir.ancestors() {
      if d.as_os_str().is_empty() || !seen.insert(d.to_path_buf()) {
        break;
      }
      let manifest = root.join(d).join("Cargo.toml");
      if manifest.is_file() {
        out.push(manifest);
        break;
      }
    }
  }
  out
}

/// `manifests` and every `Cargo.toml` above one of them up to `root`,
/// once each.
fn with_manifests_above(root: &Path, manifests: Vec<PathBuf>) -> Vec<PathBuf> {
  let mut seen: HashSet<PathBuf> = manifests.iter().cloned().collect();
  let mut out = manifests.clone();
  for m in &manifests {
    let above = m.parent().and_then(Path::parent).into_iter();
    for d in above.flat_map(Path::ancestors) {
      if !d.starts_with(root) {
        break;
      }
      let manifest = d.join("Cargo.toml");
      if manifest.is_file() && seen.insert(manifest.clone()) {
        out.push(manifest);
      }
    }
  }
  out
}

/// The first segments a call path into the project can start with: the
/// names of the project's crates (`crate_names`), every directory and
/// module that holds one of `qns`, and every inline module among
/// `namespaces`. `review` keeps a call through a path that starts here
/// (#144), and the resolver makes a Rust call through any other path
/// `External` (#145).
pub(crate) fn path_roots<'a>(
  crate_names: Vec<String>,
  qns: impl Iterator<Item = &'a Qn>,
  namespaces: impl Iterator<Item = &'a Qn>,
) -> HashSet<String> {
  let mut out: HashSet<String> = HashSet::new();
  out.extend(crate_names);
  let files: HashSet<&str> = qns
    .filter_map(|q| q.as_str().split_once("::").map(|(f, _)| f))
    .collect();
  for f in files {
    out.insert(module_name(f));
    if let Some(dirs) = Path::new(f).parent() {
      for d in dirs.iter() {
        let d = d.to_string_lossy();
        out.insert(d.replace('-', "_"));
        out.insert(d.into_owned());
      }
    }
  }
  out.extend(namespaces.filter_map(|q| q.as_str().rsplit("::").next().map(str::to_string)));
  out
}

/// A Rust `use` binding with the head of its path followed through the
/// file's other `use` aliases (`binding`), as [`path_root_through`] follows
/// a path's root: `cfg::Config` after `use crate::config as cfg;` is
/// `crate::config::Config`. A path from the root (`::a::B`) and a cycle end
/// the walk.
pub(crate) fn use_through<'b>(
  mut b: ImportBinding,
  binding: impl Fn(&str) -> Option<&'b ImportBinding>,
) -> ImportBinding {
  let mut seen = vec![b.local.clone()];
  while !b.module.starts_with("::") {
    let (head, rest) = b.module.split_once("::").unwrap_or((&b.module, ""));
    if seen.iter().any(|s| s == head) {
      break;
    }
    let Some(next) = binding(head) else {
      break;
    };
    seen.push(head.to_string());
    b.module = if rest.is_empty() {
      next.module.clone()
    } else {
      format!("{}::{rest}", next.module)
    };
  }
  b
}

/// Where a Rust path starts once a `use` binding of its first segment is
/// followed (`CallEdge::path_root`): the first segment of the binding's
/// module, so `WalkBuilder` after `use ignore::WalkBuilder;` starts at
/// `ignore`. A binding whose module starts at another binding is followed
/// on (`use crate::config as cfg; use cfg::Config;`). `None` for a path
/// that starts at a keyword this way (`use crate::a::Config;`), which is
/// always in the project.
pub(crate) fn path_root_through<'b>(
  root: Option<String>,
  binding: impl Fn(&str) -> Option<&'b ImportBinding>,
) -> Option<String> {
  let mut root = root?;
  let mut seen: Vec<String> = Vec::new();
  while let Some(b) = binding(&root) {
    let first = b.module.trim_start_matches("::").split("::").next()?;
    if first.is_empty() || matches!(first, "crate" | "self" | "super" | "Self") {
      return None;
    }
    // A binding that names itself, or a cycle, ends the walk.
    if first == root || seen.iter().any(|s| s == first) {
      return Some(first.to_string());
    }
    seen.push(std::mem::replace(&mut root, first.to_string()));
  }
  Some(root)
}

/// Whether a Rust call goes through a path that starts outside the project
/// (`CallEdge::path_root`): at no name `Scopes::rust_roots` holds, such as
/// `std`, `Vec` or another crate's name. Such a call is not bound by name
/// to a project `read` or `Config::new` (#145); `resolve_outside` decides
/// it.
pub(crate) fn path_outside(root: Option<&str>, scopes: &Scopes) -> bool {
  root.is_some_and(|r| !scopes.rust_roots.contains(r))
}

/// Whether a Rust path that starts at `root` may name a dependency as well
/// as a project module (`vendor` beside `mod vendor;`): in a child module
/// it names the dependency, and which module a file is in is not known
/// here.
pub(crate) fn path_unsure(root: &str, scopes: &Scopes) -> bool {
  scopes.rust_deps.contains(root)
}

/// The target of a call `path_outside` rules out: `External` with the path
/// as written, `std::fs::read`.
pub(crate) fn outside_target(receiver: Option<&str>, name: &str) -> CallTarget {
  CallTarget::External(format!("{}::{}", receiver.unwrap_or_default(), name))
}

/// The receiver `resolve_outside` decides a call by: the one written,
/// without generic arguments (`From` for `From::<u8>` and for
/// `From::<Vec<a::B>>`), and with the name a `use … as` binding renames in
/// place of its alias (`Default` for `D` after
/// `use std::default::Default as D;`). `binding` is the import binding the
/// receiver names, `CallEdge::receiver_import`. The target keeps the
/// receiver as written.
pub(crate) fn outside_receiver(receiver: &str, binding: Option<&ImportBinding>) -> String {
  if let Some(imported) = binding
    .filter(|b| b.local == receiver)
    .and_then(|b| b.imported.as_deref())
  {
    return imported.to_string();
  }
  let mut out = String::with_capacity(receiver.len());
  let mut depth = 0usize;
  for c in receiver.chars() {
    match c {
      '<' => depth += 1,
      '>' => depth = depth.saturating_sub(1),
      _ if depth == 0 => out.push(c),
      _ => {}
    }
  }
  out
    .split("::")
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("::")
}

/// Resolve a call through a Rust path outside the project
/// (`path_outside`). Such a path can name a trait of std or another crate
/// (`Default::default()`, `From::from(x)`) that the project implements for
/// its own types (`Scopes::rust_traits`). Which impl the call reaches only
/// type inference can tell, and the call graph takes no type from the code
/// around a call (the declared-types rule in `wiki/calls.md`), so when a
/// type that implements the trait declares a method of the call's name,
/// the call binds none of them: it stays `Bare`, `Ambiguous`. A std type
/// named like such a trait (`std::io::Error::new` beside a project
/// `impl std::error::Error for MyErr`) reaches no method of a type that
/// does not implement it, nor of one that implements the trait by another
/// std path (`same_std_path`). A path through a type the project does not declare
/// (`u8::from(k)`, `String::from(s)`) may reach the project's `impl` for
/// that type: a possible callee, which pass C decides. Any other such call
/// reaches no project function and is `External`. The receiver is read
/// as `outside_receiver` spells it.
pub(crate) fn resolve_outside<'a>(
  receiver: Option<&str>,
  binding: Option<&ImportBinding>,
  name: &str,
  scopes: &Scopes,
  symbols: &'a Symbols<'a>,
) -> Scoped<'a> {
  let rust_methods = || {
    symbols
      .named(name)
      .iter()
      .filter(|c| c.lang == Some(Lang::Rust))
  };
  let decided_by = receiver.map(|r| outside_receiver(r, binding));
  let last = decided_by
    .as_deref()
    .and_then(|r| r.rsplit("::").next())
    .filter(|t| !t.is_empty());
  let implementers = last.and_then(|r| scopes.rust_traits.get(r)).map(|impls| {
    impls
      .iter()
      .filter(|(path, _)| same_std_path(decided_by.as_deref().unwrap_or_default(), path))
      .map(|(_, ty)| ty.as_str())
      .collect::<HashSet<&str>>()
  });
  if let Some(types) = implementers.filter(|t| !t.is_empty()) {
    let of_implementer = |qn: &&Qn| {
      enclosing_parts(qn).last().is_some_and(|t| {
        let t = t.strip_prefix("impl_").unwrap_or(t);
        types.contains(t.split('<').next().unwrap_or(t))
      })
    };
    if rust_methods().any(|c| of_implementer(&c.qn)) {
      return Scoped::Done(CallTarget::Bare(name.to_string()), Confidence::Ambiguous);
    }
  }
  // The path starts outside the project, so a last name the project
  // declares too (`std::sync::Mutex`, `Error` after `use std::io::Error;`)
  // is the outside type of that name, not the project's. A method of the
  // project's `impl` for another type sits under `impl_<type>`.
  let through = last.filter(|t| !scopes.rust_roots.contains(*t));
  let cands: Vec<&Cand> = match through {
    Some(t) => rust_methods()
      .filter(|c| {
        enclosing_parts(c.qn).last().is_some_and(|p| {
          p.strip_prefix("impl_")
            .is_some_and(|rest| rest.split('<').next() == Some(t))
        })
      })
      .collect(),
    None => Vec::new(),
  };
  if cands.is_empty() {
    Scoped::Done(outside_target(receiver, name), Confidence::Exact)
  } else {
    Scoped::Ambiguous(cands)
  }
}

/// Whether `target` has the shape `resolve_outside` gives a call through a
/// type the project does not declare: the project's `impl` for the type
/// the receiver names (`impl_String::make` for `String::make()`), bound by
/// pass C, `Inferred`. When the path starts in the project again (a
/// `type String = …;` arrives), the incremental update resolves such an
/// edge again, as it does an `External` one; pass C binds the same edge
/// the same way when the path starts in the project, so resolving it again
/// changes nothing there.
pub(crate) fn outside_impl_target(
  target: &CallTarget,
  confidence: Confidence,
  receiver: Option<&str>,
  binding: Option<&ImportBinding>,
) -> bool {
  let CallTarget::Resolved(qn) = target else {
    return false;
  };
  let Some(receiver) = receiver else {
    return false;
  };
  let decided_by = outside_receiver(receiver, binding);
  let last = decided_by.rsplit("::").next().unwrap_or_default();
  confidence == Confidence::Inferred
    && !last.is_empty()
    && enclosing_parts(qn).last().is_some_and(|p| {
      p.strip_prefix("impl_")
        .is_some_and(|rest| rest.split('<').next() == Some(last))
    })
}

/// Whether two Rust paths may name one item: unless both start in the
/// standard library (`std`, `core` or `alloc`, which re-export one
/// another), the paths cannot tell, so they may. `std::io::Error` and
/// `std::error::Error` are two items; `core::fmt::Display` and
/// `std::fmt::Display` are one. A path through a `prelude` module cannot
/// tell either: `std::prelude::v1::Default` re-exports
/// `std::default::Default`.
fn same_std_path(a: &str, b: &str) -> bool {
  let in_std = |p: &str| -> Option<Vec<String>> {
    let mut segs = p.split("::").map(str::trim);
    matches!(segs.next(), Some("std" | "core" | "alloc"))
      .then(|| segs.map(str::to_string).collect::<Vec<_>>())
      .filter(|segs| !segs.iter().any(|s| s == "prelude"))
  };
  match (in_std(a), in_std(b)) {
    (Some(a), Some(b)) => a == b,
    _ => true,
  }
}

/// Qn parts as one path, with a dotted part split as pass A splits a
/// receiver (`Shop.Cart` reads as `Shop::Cart`).
fn dotted_path<'a>(parts: &[&'a str]) -> Vec<&'a str> {
  parts
    .iter()
    .flat_map(|p| p.split('.'))
    .filter(|p| !p.is_empty())
    .collect()
}

/// The language of the file a qn is declared in.
pub(crate) fn qn_lang(qn: &Qn) -> Option<Lang> {
  Lang::from_path(Path::new(qn.file()))
}

/// The languages whose bare calls reach one another's functions: TypeScript,
/// TSX and JavaScript are one family, Java, Kotlin and Scala another, C and
/// C++ another (so `.c` calls reach `.h` declarations), and every other
/// language is on its own.
pub(crate) fn lang_family(lang: Lang) -> Lang {
  match lang {
    Lang::Tsx | Lang::JavaScript => Lang::TypeScript,
    Lang::Kotlin | Lang::Scala => Lang::Java,
    Lang::C => Lang::Cpp,
    other => other,
  }
}

/// Whether a bare call written in `lang` can reach `qn`: the two are in one
/// language family. A language not known on either side rules nothing out.
pub(crate) fn can_reach(lang: Option<Lang>, qn: &Qn) -> bool {
  langs_reach(lang, qn_lang(qn))
}

fn langs_reach(from: Option<Lang>, to: Option<Lang>) -> bool {
  match (from, to) {
    (Some(a), Some(b)) => lang_family(a) == lang_family(b),
    _ => true,
  }
}

/// The candidates a bare call written in `lang` can reach (see `can_reach`).
pub(crate) fn reachable_from<'a>(lang: Option<Lang>, cands: &'a [Cand<'a>]) -> Vec<&'a Cand<'a>> {
  cands.iter().filter(|c| langs_reach(lang, c.lang)).collect()
}

/// The scope a callable sits in: its qn parts after the file, without its
/// own name.
fn enclosing_parts(qn: &Qn) -> Vec<&str> {
  let parts: Vec<&str> = qn.0.split("::").skip(1).collect();
  parts[..parts.len().saturating_sub(1)].to_vec()
}

/// The outcome of a call on a scope receiver.
pub(crate) enum Scoped<'a> {
  Done(CallTarget, Confidence),
  /// Several callables in that scope share the name; pass C narrows them.
  Ambiguous(Vec<&'a Cand<'a>>),
}

/// Resolve `name` called by `caller` on a scope `receiver`, among the scopes
/// and callables of the caller's language. An absolute receiver names that
/// path from the top level. A lexical one names the innermost scope of that
/// path the project defines, searched from the caller's own scope outward,
/// one `::` segment at a time, as Ruby and C++ look a name up. A callable
/// of that name in it is the target. A scope that does not define the name
/// (an inherited or generated method) leaves the call bare; no such scope at
/// all makes it external, unless a lexical receiver may name a scope found
/// through ancestors. Where the language tells functions apart by `arity`
/// (Elixir), a callable must take it and be public.
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn resolve_scoped<'a>(
  caller: &Qn,
  receiver: &str,
  lookup: ReceiverScope,
  name: &str,
  arity: Option<usize>,
  nesting: &[String],
  symbols: &'a Symbols<'a>,
  scopes: &Scopes,
) -> Scoped<'a> {
  let lang = qn_lang(caller);
  let is_scope = |path: &[&str]| scopes.paths.contains(&(lang, path.join("::")));
  let normalized = receiver.replace(['\\', '.'], "::");
  let path: Vec<&str> = normalized.split("::").filter(|p| !p.is_empty()).collect();
  // The scopes the path is looked up in, innermost first, ending at the
  // top level: the caller's enclosing scopes, or the ones written around
  // it where a scope is named apart (`RawEdge::nesting`).
  let bases: Vec<Vec<&str>> = match lookup {
    ReceiverScope::Lexical if !nesting.is_empty() => nesting
      .iter()
      .map(|s| dotted_path(&s.split("::").collect::<Vec<_>>()))
      .chain(std::iter::once(Vec::new()))
      .collect(),
    ReceiverScope::Lexical => {
      // What a class runs itself sees its own names first.
      let all: Vec<&str> = caller.0.split("::").skip(1).collect();
      let enclosing = match is_scope(&dotted_path(&all)) {
        true => all,
        false => enclosing_parts(caller),
      };
      (0..=enclosing.len())
        .rev()
        .map(|depth| dotted_path(&enclosing[..depth]))
        .collect()
    }
    _ => vec![Vec::new()],
  };
  let found = bases.into_iter().find_map(|mut scope| {
    scope.extend(&path);
    is_scope(&scope).then_some(scope)
  });
  let Some(scope) = found else {
    // Ruby also finds a constant through ancestors (`include Jekyll`
    // makes `Utils` mean `Jekyll::Utils`), which this lookup does not
    // walk. A scope of that name in the caller's language is then a likely
    // target, so the call stays unresolved.
    let a_scope_of_that_name =
      lookup == ReceiverScope::Lexical && scopes.tails.contains(&(lang, path.join("::")));
    if a_scope_of_that_name {
      return Scoped::Done(CallTarget::Bare(name.to_string()), Confidence::Ambiguous);
    }
    return Scoped::Done(
      CallTarget::External(format!("{}.{}", receiver, name)),
      Confidence::Exact,
    );
  };
  let cands: Vec<&Cand> = symbols
    .named(name)
    .iter()
    .filter(|c| c.lang == lang && dotted_path(&enclosing_parts(c.qn)) == scope)
    .filter(|c| {
      c.meta
        .is_none_or(|m| m.accepts(arity, Some(ImportOnly::Any)))
    })
    .collect();
  match cands.len() {
    0 => Scoped::Done(CallTarget::Bare(name.to_string()), Confidence::Ambiguous),
    1 => Scoped::Done(CallTarget::Resolved(cands[0].qn.clone()), Confidence::Exact),
    _ => Scoped::Ambiguous(cands),
  }
}

/// What an import binding says about a call to its local name.
#[derive(Clone)]
pub(crate) enum Imported {
  /// The module is a project file that declares the imported name.
  Declared(Qn),
  /// The module is a project file that does not declare the name: the
  /// name to look the call up by elsewhere.
  Undeclared(String),
  /// The module is not a project file, or the language has no resolver.
  Outside,
  /// The module is a project file that exports a variable of the name. Whatever
  /// function it holds, it is none of that name in another file.
  Value,
}

/// Whether a call is on an object for the object-receiver rule: its stored
/// flag (`CallEdge::object_receiver`), or a receiver that names an import
/// binding whose import the dep graph lists as external
/// (`CallEdge::receiver_import`). `client` in `from vendor import client`
/// cannot be a project module, so `client.get()` cannot reach a project
/// free function, whether `client` is a value or a module. The dep graph is
/// the current one, so a cold build and an update agree when the module is
/// added or removed later.
pub(crate) fn on_object(
  object_receiver: bool,
  receiver_import: Option<&ImportBinding>,
  deps: &DepGraph,
  file: &Path,
) -> bool {
  object_receiver || receiver_import.is_some_and(|b| names_an_external_import(deps, file, b))
}

/// Whether the dep graph lists the module `binding` comes from as an
/// external import of `file`. The dep graph records an import's module as
/// the binding does (`vendor.client`, `vendor`), so the module tells apart
/// the imports of one line (`import os, helpers`). A module the dep graph
/// does not list is not external.
pub(crate) fn names_an_external_import(
  deps: &DepGraph,
  file: &Path,
  binding: &ImportBinding,
) -> bool {
  deps
    .external
    .get(file)
    .is_some_and(|ext| ext.contains(&binding.module))
}

/// Resolve `from <module> import <name>` (or equivalent) by mapping `module`
/// to a project file via the suffix index, then looking `name` up among the
/// declarations of that file.
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn resolve_via_imports(
  binding: &ImportBinding,
  from_file: &Path,
  lang: Option<Lang>,
  aliases: &crate::deps::manifest::ProjectAliases,
  idx: &crate::deps::resolver::SuffixIndex,
  root: &Path,
  symbol_table: &HashMap<String, Vec<Qn>>,
  type_by_name: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
  external_modules: &HashSet<Qn>,
  reexports: Option<&Reexports>,
  kind: CallKindCompat,
) -> Imported {
  let Some(lang) = lang else {
    return Imported::Outside;
  };
  let mut ctx = resolve_ctx(from_file, lang, aliases, root);
  ctx.is_require = binding.require;
  let module = binding_module(binding, lang);
  // The name the module declares: `real` in `real as alias`. A binding of
  // a whole module or a default export has none, and goes by its local name.
  let name = binding.imported.as_deref().unwrap_or(&binding.local);

  // No function builds a struct literal (`Conf { x: 1 }`). `self::new()` is none.
  let is_new = binding.local == "new";
  let literal = lang == Lang::Rust && kind == CallKindCompat::Construct && !is_new;
  let is_function = |qn: &&Qn| {
    let meta = callable_meta.get(*qn).filter(|_| !literal);
    meta.is_some_and(|m| m.kind == "function")
  };
  // `Some(1)` after `use crate::a::Some;` is the prelude's where that is a
  // struct with named fields, which no call builds. It is also not the file's
  // where the function or its inline module binds the name.
  let can_build = |qn: &&Qn| {
    let builds = |r: &Reexports| construct::can_build_as(kind, qn, r.types);
    lang != Lang::Rust || reexports.is_some_and(builds)
  };
  // A function in `file`, or a type there: a construction targets its
  // type's qn. A method is not something a module exports, so `A::real`
  // is not the `real` it exports.
  let declared_in = |file: &Path| -> Option<Qn> {
    let rel = file_rel(root, file);
    symbol_table
      .get(name)
      .into_iter()
      .flatten()
      .filter(is_function)
      .chain(
        type_by_name
          .get(&crate::calls::graph::type_key(Lang::from_path(file), name))
          .into_iter()
          .flatten()
          .filter(|qn| qn.name() == name && can_build(qn)),
      )
      .filter(|cand| cand.file() == rel)
      .filter_map(|cand| Some((import_scope(cand, &rel, name, binding, lang)?, cand)))
      // The deepest match, and the first of equals: `max_by_key` would take
      // the last.
      .fold(
        None,
        |best: Option<(usize, &Qn)>, (depth, cand)| match best {
          Some((d, _)) if d >= depth => best,
          _ => Some((depth, cand)),
        },
      )
      .map(|(_, cand)| cand.clone())
  };

  // Python reads `from X import name` as an attribute of `X` first and
  // imports a submodule `X.name` only when `X` has none, so a package whose
  // `__init__.py` defines `helper` gives that `helper` even beside a
  // `helper.py`. The binding's module is `X.name` either way (see
  // `joined_module` in the adapter), and `resolve_from_import` tries the
  // submodule first.
  // For a class the last binding of its name counts (`Reexports::python`).
  if lang == Lang::Python {
    if let Some(imported) = binding.imported.as_deref() {
      let parent =
        python_import_parent(&module, imported).and_then(|p| resolve_spec(&p, &ctx, idx));
      let declared = parent.and_then(|parent| declared_in(&parent));
      if let Some(qn) = declared {
        let held = reexports.and_then(|r| r.of_binding(binding, lang, from_file, kind));
        let function = Some(qn).filter(|qn| is_function(&qn));
        return held.or(function).map_or_else(
          || Imported::Undeclared(name.to_string()),
          Imported::Declared,
        );
      }
    }
  }

  // Rust: `use super::f;` in `src/a/child.rs`, which is `mod child;`
  // inside the inline `mod a { … }` of `src/lib.rs`, imports `a::f`, not
  // the `f` at the top of `src/lib.rs`. The module walk gives the inline
  // modules the path starts in, and the declaration must sit under them.
  // The walk reads folders, so the inline module must declare the child
  // the file sits in (`mod child;`). A `#[path]` module is not declared
  // by the name of its file, so its `super` is not known: no declaration.
  if lang == Lang::Rust {
    if let Some((file, inline, items)) =
      crate::deps::resolver::resolve_rust_item(&module, &ctx, idx)
    {
      if !inline.is_empty() {
        let declared = crate::deps::resolver::rust_inline_decls(&module, &ctx, idx)
          .iter()
          .all(|(decl_file, path)| {
            let decl = format!("{}::{}", file_rel(root, decl_file), path.join("::"));
            external_modules.contains(&Qn::new(decl))
          });
        if !declared {
          return Imported::Undeclared(name.to_string());
        }
        let segs: Vec<&str> = module.split("::").collect();
        let mut want = file_rel(root, &file);
        for seg in inline
          .iter()
          .map(String::as_str)
          .chain(segs[segs.len().saturating_sub(items)..].iter().copied())
        {
          want.push_str("::");
          want.push_str(seg);
        }
        let found = symbol_table
          .get(name)
          .into_iter()
          .flatten()
          .filter(is_function)
          .chain(
            type_by_name
              .get(&crate::calls::graph::type_key(Some(lang), name))
              .into_iter()
              .flatten()
              .filter(can_build),
          )
          .find(|qn| qn.as_str() == want);
        return match found {
          Some(qn) => Imported::Declared(qn.clone()),
          None => Imported::Undeclared(name.to_string()),
        };
      }
    }
  }

  // A binding of one declaration (`from a import real`) may name it in
  // the module's spec; see `resolve_from_import`.
  let target_file = if binding.imported.is_some() {
    resolve_from_import(&module, &ctx, idx)
  } else {
    resolve_spec(&module, &ctx, idx)
  };
  let Some(target_file) = target_file else {
    return Imported::Outside;
  };
  // A module that passes the type on is followed to where it is declared. In
  // Python the import is of the module itself here, and no class in it is meant.
  let declared = declared_in(&target_file).filter(|qn| lang != Lang::Python || is_function(&qn));
  let is_script = matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript);
  let is_value = || {
    let held = format!("{}::{name}", file_rel(root, &target_file));
    let values = reexports.map_or(&[][..], |r| r.types.values(name));
    is_script && values.iter().any(|(qn, ..)| qn.as_str() == held)
  };
  // `const Box = make()` beside `interface Box`.
  let is_called = |qn: &Qn| is_function(&qn) || kind != CallKindCompat::Call || !is_value();
  let declared = declared.filter(is_called);
  match declared.or_else(|| reexports?.of_binding(binding, lang, from_file, kind)) {
    Some(qn) => Imported::Declared(qn),
    None if is_value() => Imported::Value,
    None => Imported::Undeclared(name.to_string()),
  }
}

/// The context the dep resolver reads an import of `from_file` in.
pub(crate) fn resolve_ctx<'a>(
  from_file: &'a Path,
  lang: Lang,
  aliases: &'a crate::deps::manifest::ProjectAliases,
  root: &Path,
) -> ResolveCtx<'a> {
  ResolveCtx::from_aliases(from_file, lang, aliases, root)
}

/// The module spec of `binding` as the dep resolver reads it. A Python
/// relative binding keeps its leading dots (`.globals.helper`), while the
/// resolver reads the `./` form the dep graph builds from the same import
/// (#150): one conversion for both.
pub(crate) fn binding_module(binding: &ImportBinding, lang: Lang) -> String {
  match binding.module.strip_prefix('.') {
    Some(_) if lang == Lang::Python => {
      let dots = binding.module.len() - binding.module.trim_start_matches('.').len();
      crate::deps::extract::normalise_python(&binding.module, dots)
    }
    _ => binding.module.clone(),
  }
}

/// Whether `seg` can be one segment of a Rust path as the module walk
/// reads it: a plain name, with no generic arguments or other syntax.
fn plain_segment(seg: &str) -> bool {
  !seg.is_empty() && seg.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The inline modules (`mod tests { … }`) around `caller`, outermost
/// first: the segments of its qn after the file that each name one of the
/// file's namespaces. A type or a function ends them.
pub(crate) fn inline_modules(caller: &Qn, namespaces: &HashSet<&str>) -> Vec<String> {
  let file = caller.file();
  let mut prefix = file.to_string();
  let mut out = Vec::new();
  let Some(rest) = caller
    .as_str()
    .strip_prefix(file)
    .and_then(|r| r.strip_prefix("::"))
  else {
    return out;
  };
  for seg in rest.split("::") {
    prefix = format!("{prefix}::{seg}");
    if !namespaces.contains(prefix.as_str()) {
      break;
    }
    out.push(seg.to_string());
  }
  out
}

/// The module a call's receiver names, for pass A's module lookup (#203,
/// #228); see `ModuleRef`. `heads` holds the file's bindings by the name a
/// receiver starts with, `split_heads` the Rust names that two `use` lines
/// bind to different paths (see `binding_lookups`), and `inline` the inline
/// modules around the caller.
///
/// Rust: a receiver that is a plain path starting at `crate`, `self`,
/// `super`, a `use` binding, or (at the top of the file) any other name,
/// which can be the crate's own name or a child module. `Self` names a
/// type. Python and TS/JS: a receiver that is one binding of a whole
/// module, or Python's `from pkg import a`. Other languages bind no module
/// a call can go through: Go binds a package directory, and the JVM
/// languages bind types.
///
/// In Python and TS/JS a module and a value share one namespace, so a
/// receiver the caller binds itself (`receiver_local`: a parameter, a
/// local, a loop or `catch` variable) shadows the module binding and names
/// no module.
///
/// A Rust method call (`config.load()`, `self.load()`) is on a value,
/// which Rust looks up apart from modules, so only a path call counts:
/// `path_call` says the callee is a path that starts at a name
/// (`CallSite::path_root`, or `CallSite::path_in_project` when a `use` in
/// an inline module led the name into the project), and a path that
/// starts at a keyword shows its `::` in the receiver. A name the body
/// declares or binds itself is neither, so it names no module.
pub(crate) fn module_ref_of(
  lang: Option<Lang>,
  receiver: Option<&str>,
  path_call: bool,
  receiver_local: bool,
  heads: &HashMap<String, ImportBinding>,
  split_heads: &HashSet<String>,
  inline: &[String],
) -> Option<ModuleRef> {
  let recv = receiver?;
  match lang? {
    Lang::Rust => {
      let segs: Vec<&str> = recv.split("::").collect();
      if !segs.iter().all(|s| plain_segment(s)) {
        return None;
      }
      let path_ref = |path: String| {
        let first = path.split("::").next().unwrap_or_default();
        let bare = !matches!(first, "crate" | "self" | "super");
        ModuleRef::RustPath { path, bare }
      };
      match segs[0] {
        "Self" => None,
        // `self.f()` is a method call; `self::f()` pass A matched in the
        // caller's own file already.
        "self" if segs.len() == 1 => None,
        "crate" => Some(path_ref(recv.to_string())),
        _ if segs.len() == 1 && !path_call && segs[0] != "super" => None,
        "self" | "super" => Some(path_ref(crate::deps::extract::rust_path_from_file(
          recv, inline,
        ))),
        // Two `use` lines bind the head to different modules (under
        // `#[cfg]`): neither is known to compile, so passes B and C decide.
        head if split_heads.contains(head) => None,
        head => {
          if let Some(b) = heads.get(head) {
            // A `use` sits at the top of the file, so its path starts at
            // the file's module whatever module the call is in: a call in
            // `mod tests` sees it through `use super::*`. The `self` of
            // `extern crate self as facade;` is the crate, not the file's
            // module, and is not looked up.
            if b.module == "self" || !b.module.split("::").all(plain_segment) {
              return None;
            }
            let mut path = b.module.clone();
            for seg in &segs[1..] {
              path.push_str("::");
              path.push_str(seg);
            }
            return Some(path_ref(path));
          }
          // A bare name inside an inline module names a child of that
          // module, which is rarely a file, or the crate's own name; it is
          // not walked.
          inline.is_empty().then(|| path_ref(recv.to_string()))
        }
      }
    }
    Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
      // A parameter or a local of the caller's named like the module is a
      // value that shadows the binding: `a.helper()` calls its method.
      if receiver_local {
        return None;
      }
      let b = heads.get(recv)?;
      let python_member = lang == Some(Lang::Python) && b.imported.is_some();
      (b.whole_module || python_member).then(|| ModuleRef::Binding(b.clone()))
    }
    _ => None,
  }
}

/// Look `name` up in the module `module` names (`CallEdge::module_ref`),
/// for a call in `from_file`. The answer is the declaration of `name`
/// there, which a cold build and the update both bind `Exact`. `None`
/// when the module is not a project file, or does not declare the name. A
/// type it only passes on is followed to its declaration (`lookup`); a
/// function (`pub use`, a barrel, a name an `__init__.py` imports) is left
/// to passes B and C.
///
/// Rust: the module walk (`resolve_rust_item`) gives the file and the
/// items of the path inside it, and the declaration must sit under them:
/// `crate::engine::Engine::new` is `src/engine.rs::Engine::new`, and
/// `super::f` from a file under an inline `mod a { mod child; }` is
/// `src/lib.rs::a::f`, when `a` declares that file's module. A `const` or
/// `static` there is no target. Python
/// and TS/JS: a function or a type at the top of the file. Python's
/// `from pkg import a` names a module only when `pkg` neither declares
/// nor imports an `a` (Python takes the attribute first) and `pkg/a.py` or
/// `pkg/a/` exists.
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn module_call(
  module: &ModuleRef,
  name: &str,
  kind: CallKindCompat,
  from_file: &Path,
  aliases: &crate::deps::manifest::ProjectAliases,
  idx: &crate::deps::resolver::SuffixIndex,
  root: &Path,
  type_by_name: &HashMap<String, Vec<Qn>>,
  callable_meta: &HashMap<Qn, CallableMeta>,
  package_names: &HashSet<Qn>,
  namespaces: &HashSet<Qn>,
  external_modules: &HashSet<Qn>,
  lookup: &Lookup,
) -> Option<Qn> {
  let lang = Lang::from_path(from_file)?;
  // Rust: the modules the file declares at its top (`mod engine;` is the
  // namespace `src/main.rs::engine`), so a first segment that names a
  // module file no `mod` declares is no module of the crate, and the
  // package's own name in `main.rs` after `mod engine;` is the module,
  // as the dep graph reads them.
  let rel = file_rel(root, from_file);
  let mods: Vec<String> = namespaces
    .iter()
    .chain(external_modules)
    .filter_map(|qn| qn.0.strip_prefix(&rel)?.strip_prefix("::"))
    .filter(|m| !m.contains("::"))
    .map(str::to_string)
    .collect();
  let mut ctx = resolve_ctx(from_file, lang, aliases, root);
  if lang == Lang::Rust {
    ctx.rust_mods = Some(&mods);
  }
  let is_type = |qn: &Qn| {
    type_by_name
      .get(&crate::calls::graph::type_key(Some(lang), qn.name()))
      .is_some_and(|qns| qns.contains(qn))
  };
  match module {
    ModuleRef::RustPath { path, bare } => {
      // A bare path starts at the crate's own name (the library root, or,
      // inside the library, a child module of that name, which the walk
      // decides), or else at a child module of the file's module, which
      // the walk must then find a module file for: at the name or below it.
      // The file must declare that child (`mod first;` or an inline
      // `mod first { … }`): a folder of that name does not make it one, and
      // the name can be a dependency (`foo::x::helper()` beside
      // `src/foo/x/mod.rs`).
      let (spec, head) = match path.split("::").next() {
        Some(first) if *bare && Some(first) != ctx.rust_crate_name => {
          let declared = Qn::new(format!("{}::{first}", file_rel(root, from_file)));
          if !namespaces.contains(&declared) {
            return None;
          }
          (format!("self::{path}"), 1)
        }
        _ => (path.clone(), 0),
      };
      let (file, inline, items) = crate::deps::resolver::resolve_rust_item(&spec, &ctx, idx)?;
      // The walk reads folders, so an inline module it enters from another
      // file must declare the child that file is (`mod tcp;` inside
      // `mod net`), as for `use super::f;` in `resolve_via_imports`: a
      // `#[path]` module is not declared by the name of its file, so its
      // `super` is not known.
      if !inline.is_empty()
        && !crate::deps::resolver::rust_inline_decls(&spec, &ctx, idx)
          .iter()
          .all(|(decl_file, path)| {
            let decl = format!("{}::{}", file_rel(root, decl_file), path.join("::"));
            external_modules.contains(&Qn::new(decl))
          })
      {
        return None;
      }
      let segs: Vec<&str> = spec.split("::").collect();
      if segs.len() - 1 - items < head {
        return None;
      }
      let mut want = file_rel(root, &file);
      for seg in inline
        .iter()
        .map(String::as_str)
        .chain(segs[segs.len() - items..].iter().copied())
      {
        want.push_str("::");
        want.push_str(seg);
      }
      let qn = Qn::new(format!("{want}::{name}"));
      // A `const` or `static` is a field: `HANDLER()` calls the function
      // the value holds, and the value's own calls are its initializer's.
      let callable = callable_meta.get(&qn).is_some_and(|m| m.kind != "field");
      (callable || is_type(&qn) && lookup.can_build(&qn, kind))
        .then_some(qn)
        .or_else(|| lookup.at_rust_path(&format!("{path}::{name}"), kind))
    }
    ModuleRef::Binding(binding) => {
      let spec = binding_module(binding, lang);
      let is_function = |qn: &Qn| callable_meta.get(qn).is_some_and(|m| m.kind == "function");
      let top = |file: &Path, name: &str| {
        let qn = Qn::new(format!("{}::{name}", file_rel(root, file)));
        (is_function(&qn) || is_type(&qn)).then_some(qn)
      };
      ctx.is_require = binding.require;
      let file = match binding.imported.as_deref() {
        _ if binding.whole_module => resolve_spec(&spec, &ctx, idx)?,
        Some(member) if lang == Lang::Python => {
          let parent =
            python_import_parent(&spec, member).and_then(|p| resolve_spec(&p, &ctx, idx));
          // A name the package binds at module level (an import, an
          // assignment, a `def`, also under `try` or `if`), or any name
          // after a star import, is the package's attribute, which Python
          // takes before the submodule.
          let binds = |p: &Path, name: &str| {
            package_names.contains(&Qn::new(format!("{}::{name}", file_rel(root, p))))
          };
          if parent
            .as_ref()
            .is_some_and(|p| top(p, member).is_some() || binds(p, member) || binds(p, "*"))
          {
            return None;
          }
          let file = resolve_spec(&spec, &ctx, idx)?;
          let stem = file.file_stem().and_then(|s| s.to_str());
          let module = match stem {
            Some("__init__") => file
              .parent()
              .and_then(|d| d.file_name())
              .and_then(|s| s.to_str()),
            _ => stem,
          };
          if module != Some(member) {
            return None;
          }
          file
        }
        _ => return None,
      };
      if lang != Lang::Python {
        return top(&file, name);
      }
      // A class only where nothing below binds its name again.
      let class = lookup.in_python_module(&file, name);
      class.or_else(|| top(&file, name).filter(is_function))
    }
  }
}
/// The module `from X import name` imports `name` from, given the binding's
/// spec `X.name` (or `./name`, `../name` for a relative one): `X`, or the
/// importer's own package (`./`) for `from . import name`.
pub(crate) fn python_import_parent(module: &str, name: &str) -> Option<String> {
  let with_separator = module.strip_suffix(name)?;
  let parent = with_separator.strip_suffix(['/', '.'])?;
  // `./` and `../` name a package by its dots alone and keep the separator;
  // `./tools/` is the module `./tools`, which a trailing slash would read
  // as a directory.
  let parent = if parent.chars().all(|c| c == '.' || c == '/') {
    with_separator
  } else {
    parent
  };
  (!parent.is_empty()).then(|| parent.to_string())
}

/// Whether an import binding names `cand`, a declaration of `name` in the
/// file the binding resolved to (`rel`), and if so how deep a match it is:
/// the deepest wins, and the first of equals.
///
/// An import that names one declaration (`imported` is set) names one at
/// module level: `mod inner { fn real() }` is not the `real` a
/// `use crate::a::real` names, which may be a re-export (`pub use`) the
/// passes below follow. Rust is the exception, since its path goes on into
/// the file: `use crate::a::inner::real` names `inner::real`, so the scope
/// must be the tail of the path before the name, and the longest such tail
/// wins. For the same reason that path does not name a `real` at the top
/// of the file; see `rust_path_ends_at_file`. A binding of a whole module or a default export goes by its local
/// name and keeps the first match, as all matches rank 0.
fn import_scope(
  cand: &Qn,
  rel: &str,
  name: &str,
  binding: &ImportBinding,
  lang: Lang,
) -> Option<usize> {
  if binding.imported.is_none() {
    return Some(0);
  }
  let scope = cand
    .as_str()
    .strip_prefix(rel)
    .and_then(|s| s.strip_prefix("::"))
    .and_then(|s| s.strip_suffix(name))
    .map(|s| s.trim_end_matches("::"))
    .unwrap_or("");
  let depth = if scope.is_empty() {
    0
  } else {
    scope.split("::").count()
  };
  if depth == 0 {
    return (lang != Lang::Rust || rust_path_ends_at_file(&binding.module, name, rel)).then_some(0);
  }
  let path_ends_in_scope = lang == Lang::Rust
    && binding
      .module
      .strip_suffix(name)
      .and_then(|m| m.strip_suffix("::"))
      .is_some_and(|m| m == scope || m.ends_with(&format!("::{scope}")));
  path_ends_in_scope.then_some(depth)
}

/// Whether a Rust `use` path names a declaration at the top of `rel`, the
/// file it resolved to: the segment before the name is the file's module
/// (`a` for `src/a.rs` and `src/a/mod.rs`), a crate root's crate name, or
/// a path keyword, or the name is the file's module (see below).
/// `crate::a::inner::real` names `real` in `mod inner`,
/// which may only re-export it, not the `real` at the top of `src/a.rs`.
/// A nested module named as its file (`crate::a::a::real`) passes: the
/// path alone does not say which `a` is the file.
fn rust_path_ends_at_file(module: &str, name: &str, rel: &str) -> bool {
  let Some(parent) = module.strip_suffix(name).and_then(|m| m.strip_suffix("::")) else {
    return true;
  };
  let last = parent.rsplit("::").next().unwrap_or(parent);
  if matches!(last, "crate" | "self" | "super") {
    return true;
  }
  let path = Path::new(rel);
  let module_name = match path.file_stem().and_then(|s| s.to_str()) {
    // A crate root: the path names it by the crate's name.
    Some("lib" | "main") => return true,
    Some("mod") => path
      .parent()
      .and_then(|d| d.file_name())
      .and_then(|s| s.to_str()),
    stem => stem,
  };
  // `crate::deps::resolver::resolve` may resolve to `resolve.rs` itself:
  // the name is the file's module, and its own `resolve` is what the
  // parent module re-exports under that name.
  module_name.is_none_or(|m| m == last || m == name)
}
/// Pass C's decision for one ambiguous bare edge: filter the candidates to
/// those the caller's file can actually reach through the dep graph, then
/// resolve (single survivor) or stay honestly ambiguous.
///
/// Shared with the incremental updater in `graph_cache::delta` so a partial
/// update and a cold build of the same content produce the same edge. That
/// mattered concretely: the updater used to assign the *unfiltered* global
/// symbol-table entry as an edge's candidate set, so one unrelated file edit
/// gave every `Vec::new()` in the project a candidate the dep filter had
/// ruled out — inflating `callers CliError.new`'s unresolved-site count from
/// 1023 to 1073 with no source change behind it.
///
/// `hold` keeps one survivor `Ambiguous`: a builtin method name on a value
/// of unknown type has a candidate outside the project too
/// (`receiver::Narrowed::Hold`, #277). With no other than the caller itself
/// in reach, it is one that is not (`sink.close()` in `close`, #168).
#[allow(clippy::too_many_arguments)] // resolution context is genuinely wide
pub(crate) fn disambiguate(
  deps: &DepGraph,
  src_file: &Path,
  source: &Qn,
  receiver: Option<&str>,
  bare_name: &str,
  mut cands: Vec<&Cand>,
  hold: bool,
  closure: &Closure,
  lists: &Lists,
) -> (CallTarget, Confidence, Candidates) {
  let in_closure = |c: &&Cand| closure.contains(c);
  // A Go file sees its own package's names in every one of its files
  // without an import, as the closure holds the caller's own file (#183):
  // `s.listen()` in `server.go` reaches `listen` in `server_ops.go`. They
  // count only when the imports offer none, so a call the closure already
  // answered (`lib.X.Read()`, beside a `Read` of the caller's package)
  // keeps its answer, and never for a receiver that names an import
  // (`http.Get()`, whose package is outside the project).
  let own = crate::calls::go::in_package_of(source);
  let in_package = |c: &&Cand| own(c.qn);
  let is_other = |c: &&Cand| !hold || c.qn != source;
  if cands.iter().any(|c| in_closure(c) && is_other(c)) {
    cands.retain(in_closure);
  } else if Lang::from_path(src_file) == Some(Lang::Go)
    && cands.iter().any(|c| in_package(c) && is_other(c))
    && !crate::calls::go::names_an_import(deps, src_file, receiver)
  {
    cands.retain(in_package);
  } else {
    // No dep-relationship — ambiguous over the full set.
    return (
      CallTarget::Bare(bare_name.to_string()),
      Confidence::Ambiguous,
      lists.share(&cands),
    );
  }
  if cands.len() == 1 && !hold {
    return (
      CallTarget::Resolved(cands[0].qn.clone()),
      Confidence::Inferred,
      Candidates::default(),
    );
  }
  // Multiple survivors — keep as ambiguous with the surviving set.
  (
    CallTarget::Bare(bare_name.to_string()),
    Confidence::Ambiguous,
    lists.share(&cands),
  )
}

fn rel_path(root: &Path, file: &Path) -> PathBuf {
  file
    .strip_prefix(root)
    .map(|p| p.to_path_buf())
    .unwrap_or_else(|_| file.to_path_buf())
}

#[cfg(test)]
mod tests {
  use super::rust_path_ends_at_file;

  #[test]
  fn a_rust_path_ends_at_the_file_it_names() {
    assert!(rust_path_ends_at_file("crate::a::real", "real", "src/a.rs"));
    assert!(rust_path_ends_at_file(
      "crate::a::real",
      "real",
      "src/a/mod.rs"
    ));
    assert!(rust_path_ends_at_file("super::real", "real", "src/a.rs"));
    assert!(rust_path_ends_at_file("crate::real", "real", "src/lib.rs"));
    assert!(rust_path_ends_at_file(
      "other::real",
      "real",
      "other/src/lib.rs"
    ));
    assert!(!rust_path_ends_at_file(
      "crate::a::inner::real",
      "real",
      "src/a.rs"
    ));
    assert!(!rust_path_ends_at_file(
      "crate::a::inner::real",
      "real",
      "src/a/mod.rs"
    ));
    assert!(rust_path_ends_at_file(
      "crate::deps::resolver::resolve",
      "resolve",
      "src/deps/resolver/resolve.rs"
    ));
  }
}
