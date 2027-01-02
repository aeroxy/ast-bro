//! `build_call_graph(root, deps)` — populate the call-graph half of the
//! unified cache. Walks every file the dep graph already knows about,
//! re-parses each through `parse_file_for_hook` (so `Declaration::calls`
//! and `ParseResult::imports` are populated), then runs the three resolver
//! passes from `resolve.rs`.
//!
//! Why re-parse instead of cache `ParseResult`s alongside the dep graph:
//! `Declaration` carries the full source `Vec<u8>` — keeping it in the
//! bincode cache would balloon disk size 10× for no win. Re-parsing inside
//! `rayon::par_iter` is fast (the parse-for-hook path is what `map`/`show`
//! already use, and is sub-millisecond per file).

use crate::adapters::kotlin::PLAIN_TYPES;
use crate::calls::graph::{
  add_callable, type_key, type_key_of, CallGraph, CallKindCompat, CallTarget, CallableMeta,
  ObjectSide, Qn, TypeMeta,
};
use crate::calls::pass::{file_rel, qn_from, FilePass, RawEdge};
use crate::calls::resolve::{self, qn_lang};
use crate::core::{CallSite, Declaration, DeclarationKind, ImportBinding, ReceiverScope, Visible};
use crate::deps::resolver::Lang;
use crate::deps::DepGraph;
use crate::main_helpers::parse_file_for_hook;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub fn build_call_graph(root: &Path, deps: &DepGraph) -> CallGraph {
  let start = Instant::now();
  let files: Vec<PathBuf> = deps.forward.keys().cloned().collect();

  let passes: Vec<FilePass> = files
    .par_iter()
    .filter_map(|file| extract_file(root, file, deps))
    .collect();

  // Pull the type half + per-callable locations out before passing the
  // rest to the resolver — the resolver only cares about callable qns
  // and their edges, not their source positions.
  let mut callable_meta: HashMap<Qn, CallableMeta> = HashMap::new();
  let mut types: HashMap<Qn, TypeMeta> = HashMap::new();
  let mut type_by_name: HashMap<String, Vec<Qn>> = HashMap::new();
  let mut implementors: HashMap<String, Vec<Qn>> = HashMap::new();
  let mut namespaces: HashSet<Qn> = HashSet::new();
  let mut tests: HashSet<Qn> = HashSet::new();
  let mut external_modules: HashSet<Qn> = HashSet::new();
  let mut type_aliases: HashSet<Qn> = HashSet::new();
  let mut values: HashSet<(Qn, bool, bool)> = HashSet::new();
  let mut local_classes: HashMap<Qn, Vec<crate::core::LocalClass>> = HashMap::new();
  let mut package_names: HashSet<Qn> = HashSet::new();
  for fp in &passes {
    if !fp.local_classes.is_empty() {
      local_classes.insert(Qn::new(file_rel(root, &fp.file)), fp.local_classes.clone());
    }
    package_names.extend(fp.package_names.iter().cloned());
    namespaces.extend(fp.namespaces.iter().cloned());
    tests.extend(fp.tests.iter().cloned());
    external_modules.extend(fp.external_modules.iter().cloned());
    type_aliases.extend(fp.type_aliases.iter().cloned());
    values.extend(fp.values.iter().cloned());
    for (qn, meta) in fp.defined.iter().zip(fp.callable_locations.iter()) {
      add_callable(&mut callable_meta, qn, meta);
    }
    add_members(&mut callable_meta, &fp.members);
    for (qn, meta) in &fp.types {
      add_type(&mut types, qn, meta);
      let lang = qn_lang(qn);
      type_by_name
        .entry(type_key_of(qn, &meta.kind))
        .or_default()
        .push(qn.clone());
      for base in &meta.bases {
        implementors
          .entry(type_key(lang, base))
          .or_default()
          .push(qn.clone());
      }
    }
  }
  for v in type_by_name.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
  for v in implementors.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }

  // Callers and candidates are judged as test code the way `--tests` judges
  // them, from the marks gathered above (#177).
  let marks = crate::test_marks::TestMarks::of(root, &tests, &namespaces, &external_modules);
  let tables = crate::calls::receiver::TypeTables::new(
    &types,
    &type_by_name,
    &type_aliases,
    &values,
    &namespaces,
    &local_classes,
    &implementors,
    deps,
  );
  let resolved = resolve::run(
    root,
    deps,
    passes,
    &type_by_name,
    &callable_meta,
    &package_names,
    &marks,
    &tables,
  );
  let mut graph = CallGraph::empty(root.to_path_buf());
  graph.symbol_table = resolved.symbol_table;
  graph.forward = resolved.forward;
  graph.callable_meta = callable_meta;
  graph.types = types;
  graph.namespaces = namespaces;
  graph.tests = tests;
  graph.external_modules = external_modules;
  graph.type_aliases = type_aliases;
  graph.values = values;
  graph.local_classes = local_classes;
  graph.package_names = package_names;
  graph.type_by_name = type_by_name;
  graph.implementors = implementors;

  // Stats roll-up.
  let mut stats = crate::calls::graph::GraphStats {
    function_count: graph.forward.len(),
    type_count: graph.types.len(),
    ..Default::default()
  };
  for edges in graph.forward.values() {
    for e in edges {
      stats.edge_count += 1;
      match (&e.target, e.confidence) {
        (CallTarget::Resolved(_), _) => stats.resolved_edge_count += 1,
        (CallTarget::External(_), _) => stats.external_edge_count += 1,
        (CallTarget::Bare(_), _) => stats.ambiguous_edge_count += 1,
      }
    }
  }
  stats.build_ms = start.elapsed().as_millis() as u64;
  graph.stats = stats;
  graph
}

/// The name of a file as the caller of what its statements call outside of every
/// declaration, as Python has it.
pub(crate) const TOP_LEVEL: &str = "<module>";

/// Phase 1 per-file: parse, walk Declarations, emit qns + raw edges + types.
/// Public so the incremental updater in `crate::graph_cache::delta` can
/// re-extract individual files without re-walking the project.
pub fn extract_file(root: &Path, file: &Path, deps: &DepGraph) -> Option<FilePass> {
  let parse = parse_file_for_hook(file)?;
  let rel = file_rel(root, file);

  let mut defined = Vec::new();
  let mut callable_locations = Vec::new();
  let mut raw_edges = Vec::new();
  let mut types = Vec::new();
  let mut namespaces = Vec::new();
  let mut members = Vec::new();
  let held = parse.object_properties.iter();
  let kept = held.filter(|p| p.object.is_empty());
  let mut marks = Marks {
    source: &parse.source,
    self_types: &parse.self_types,
    rust: parse.language == "rust",
    kept: kept.map(|p| p.value.clone()).collect(),
    ..Marks::default()
  };
  walk(
    &parse.declarations,
    &rel,
    parse.language,
    Vec::new(),
    &Nesting::default(),
    &mut defined,
    &mut callable_locations,
    &mut raw_edges,
    &mut types,
    &mut namespaces,
    &mut members,
    &mut marks,
  );
  // The calls of no declaration (#345).
  if !parse.calls.is_empty() {
    let qn = Qn::new(format!("{rel}::{TOP_LEVEL}"));
    let meta = CallableMeta {
      file: PathBuf::from(&rel),
      line: 1,
      kind: "module".to_string(),
      arities: Vec::new(),
      file_local: false,
      extension: false,
      cpp_member: false,
      classes: Vec::new(),
      c_unreachable_external: false,
    };
    members.push((qn.clone(), meta));
    let edges = parse.calls.iter();
    raw_edges.extend(edges.map(|cs| call_to_raw(qn.clone(), cs, &Nesting::default(), &[])));
  }
  // The members of another file's type are none the file knows (`own_file`).
  let here: HashSet<&str> = types.iter().map(|(qn, _)| qn.name()).collect();
  let by_scope = |raw: &&mut RawEdge| raw.receiver_scope != ReceiverScope::Lexical;
  for raw in raw_edges.iter_mut().filter(by_scope) {
    raw.nesting.retain(|ty| here.contains(&*type_key(None, ty)));
  }
  // Two definitions can share a qn (`#[cfg(test)] fn now()` beside
  // `#[cfg(not(test))] fn now()`), and the graph holds them as one node; it
  // is test code only when every one of them is. A qn names its file, so
  // the file's own definitions settle it.
  let production: HashSet<&Qn> = marks.production.iter().collect();
  let tests: Vec<Qn> = marks
    .tests
    .iter()
    .filter(|q| !production.contains(q))
    .cloned()
    .collect();
  let external_modules = marks.external_modules;
  let mut type_aliases = marks.type_aliases;
  if parse.language == "rust" {
    let module_uses = inline_module_renames(
      &parse.declarations,
      deps.imports.get(file).map_or(&[][..], Vec::as_slice),
    );
    rename_rust_bases(&parse.imports, &module_uses, &mut types);
    // `extern crate self as facade;` names the crate in every file of it
    // (the extern prelude), so a path from `facade` starts in the project
    // wherever it is written. No `use` binds a module that is `self`
    // alone.
    type_aliases.extend(
      parse
        .imports
        .iter()
        .filter(|b| b.module == "self")
        .map(|b| qn_from(&rel, std::slice::from_ref(&b.local))),
    );
    type_aliases.extend(
      renaming_uses(deps.imports.get(file).map_or(&[][..], Vec::as_slice))
        .map(|alias| qn_from(&rel, std::slice::from_ref(&alias))),
    );
  }
  let mut local_classes = parse.local_classes;
  if parse.language == "typescript" {
    rename_ts_bases(&parse.imports, &mut types);
    for (_, meta) in types.iter_mut() {
      meta.base_imports = ts_base_imports(&parse.imports, &meta.bases);
    }
    for class in &mut local_classes {
      class.base_imports = ts_base_imports(&parse.imports, &class.bases);
    }
  }
  if matches!(parse.language, "python" | "typescript") {
    mark_value_bases(&parse.declarations, &mut types);
  }
  // The names a package's `__init__.py` binds at module level, which
  // Python takes before a submodule of the same name.
  let package_names: Vec<Qn> =
    if parse.language == "python" && rel.rsplit('/').next() == Some("__init__.py") {
      crate::adapters::python::module_names(&parse.source)
        .into_iter()
        .map(|name| Qn::new(format!("{rel}::{name}")))
        .collect()
    } else {
      Vec::new()
    };

  Some(FilePass {
    file: file.to_path_buf(),
    defined,
    callable_locations,
    imports: parse.imports,
    inner_imports: parse.inner_imports,
    object_properties: parse.object_properties,
    raw_edges,
    types,
    namespaces,
    tests,
    external_modules,
    members,
    type_aliases,
    values: marks.values,
    local_classes,
    package_names,
  })
}

/// The names a module-level Rust `use` renames something to, at the top
/// of a file or in an inline module (`Settings` for `pub use
/// crate::cfg::Config as Settings;`), less those of a path from `std`,
/// `core` or `alloc`, which lead outside the project. A glob `use`
/// (`use crate::re::*;`) may bring such a name into any module, so a path
/// from it may start in the project: the resolver decides it as on main
/// (`CallGraph::type_aliases`). A file that binds the name itself is
/// followed through its own `use` first, and one that neither binds it
/// nor has a glob cannot name it. A name a `use` does not rename is the
/// name of what it brings in: a type or a module the project's names hold
/// already, or something outside the project.
fn renaming_uses(imports: &[crate::deps::extract::RawImport]) -> impl Iterator<Item = String> + '_ {
  imports
    .iter()
    .filter(|i| i.kind == crate::deps::graph::ImportKind::Use)
    .filter_map(|i| {
      let alias = i.local_name.as_deref()?;
      let path = i.raw_path.as_deref()?.trim_start_matches("::");
      let first = path.split("::").next().unwrap_or(path);
      let last = path.rsplit("::").next().unwrap_or(path);
      (alias != "_" && alias != last && !matches!(first, "std" | "core" | "alloc"))
        .then(|| alias.to_string())
    })
}

/// Record a type of a file's pass. Two Rust impls of one outside type in a
/// file (`impl Default for Opts`, `impl From<u8> for Opts`) are two records
/// of one synthetic `impl_Opts`: the type keeps the bases of both, as the
/// resolver reads them from the passes.
pub(crate) fn add_type(types: &mut HashMap<Qn, TypeMeta>, qn: &Qn, meta: &TypeMeta) {
  let mut meta = meta.clone();
  // The later record keeps its place, as before; the bases of both stay,
  // the first record's first.
  if let Some(mut had) = types.remove(qn) {
    // Scala's `object Tax` and `class Tax`, of which only one is the object.
    let class_bases = match (&meta.object, &had.object) {
      (Some(_), None) => had.bases.clone(),
      (None, Some(_)) => meta.bases.clone(),
      _ => Vec::new(),
    };
    for base in meta.bases.drain(..) {
      if !had.bases.contains(&base) {
        had.bases.push(base);
      }
    }
    for rename in meta.base_renames.drain(..) {
      if !had.base_renames.contains(&rename) {
        had.base_renames.push(rename);
      }
    }
    for import in meta.base_imports.drain(..) {
      if !had.base_imports.contains(&import) {
        had.base_imports.push(import);
      }
    }
    if let Some(object) = meta.object.as_mut().or(had.object.as_mut()) {
      object.class_bases.extend(class_bases);
    }
    meta.object = meta.object.or(had.object);
    // `line` is that of one that can be built, if any can.
    if had.by_call && !meta.by_call {
      std::mem::swap(&mut meta.line, &mut had.line);
      meta.kind = had.kind;
      meta.by_call = true;
    }
    meta.self_types.append(&mut had.self_types);
    if matches!(qn_lang(qn), Some(Lang::Scala | Lang::Python)) {
      meta.twins.append(&mut had.twins);
      meta.twins.push(had.line);
    }
    meta.bases = had.bases;
    meta.base_renames = had.base_renames;
    meta.base_imports = had.base_imports;
  }
  types.insert(qn.clone(), meta);
}

/// Record a file's `members` (see `FilePass::members`) after its callables.
/// A Java field and a method can share a name, and so a qn: the method's
/// entry stays, and the field's calls join the method's edges.
pub(crate) fn add_members(
  callable_meta: &mut HashMap<Qn, CallableMeta>,
  members: &[(Qn, CallableMeta)],
) {
  for (qn, meta) in members {
    callable_meta
      .entry(qn.clone())
      .or_insert_with(|| meta.clone());
  }
}

/// The `use … as` renames of each inline module, keyed by the line of each
/// type declared directly in it, each as (alias, path): `("D",
/// "std::default::Default")` for `impl D for Opts` in `mod inner { use
/// std::default::Default as D; … }`. A `use` belongs to the module when
/// its line is inside the module and outside every item of it (a `use` in
/// a function body binds in that body only). A `use` on the line of an
/// item of the module is not read, so a module written on one line keeps
/// the file's renames.
fn inline_module_renames(
  decls: &[Declaration],
  imports: &[crate::deps::extract::RawImport],
) -> HashMap<u32, Vec<(String, String)>> {
  fn walk(
    decls: &[Declaration],
    imports: &[crate::deps::extract::RawImport],
    out: &mut HashMap<u32, Vec<(String, String)>>,
  ) {
    for d in decls {
      if d.kind == DeclarationKind::Namespace && !d.children.is_empty() {
        let own: Vec<(String, String)> = imports
          .iter()
          .filter(|i| i.kind == crate::deps::graph::ImportKind::Use)
          .filter(|i| {
            let line = i.line as usize;
            line >= d.start_line
              && line <= d.end_line
              && !d
                .children
                .iter()
                .any(|c| line >= c.start_line && line <= c.end_line)
          })
          .filter_map(|i| {
            let alias = i.local_name.as_deref()?;
            let path = i.raw_path.as_deref()?.trim_start_matches("::");
            let last = path.rsplit("::").next().unwrap_or(path);
            (alias != "_" && alias != last).then(|| (alias.to_string(), path.to_string()))
          })
          .collect();
        if !own.is_empty() {
          for c in d.children.iter().filter(|c| is_type(c)) {
            out.insert(c.start_line as u32, own.clone());
          }
        }
      }
      walk(&d.children, imports, out);
    }
  }
  let mut out = HashMap::new();
  walk(decls, imports, &mut out);
  out
}

/// Record each Rust base that a `use … as` renames, with the path it
/// renames (`TypeMeta::base_renames`): `impl StdError for MyErr` after
/// `use std::error::Error as StdError;` implements `std::error::Error`,
/// whose last name a call through the outside path reads
/// (`resolve::outside_receiver`). The `use`s of the type's own inline
/// module come first (`module_uses`, from `inline_module_renames`), then
/// the file's.
fn rename_rust_bases(
  imports: &[ImportBinding],
  module_uses: &HashMap<u32, Vec<(String, String)>>,
  types: &mut [(Qn, TypeMeta)],
) {
  for (_, meta) in types.iter_mut() {
    let own = module_uses.get(&meta.line);
    for base in &meta.bases {
      let written = base.split('<').next().unwrap_or(base).trim();
      let renamed = own
        .and_then(|own| own.iter().find(|(alias, _)| alias == written))
        .map(|(_, path)| path.as_str())
        .or_else(|| {
          imports
            .iter()
            .filter(|b| b.local == written)
            .find(|b| b.imported.as_deref().is_some_and(|name| name != written))
            .map(|b| b.module.as_str())
        });
      if let Some(renamed) = renamed {
        meta
          .base_renames
          .push((written.to_string(), renamed.to_string()));
      }
    }
  }
}

/// Record each TypeScript base that an import of the file names under
/// another name, with the name it renames (`TypeMeta::base_renames`):
/// `("Parent", "Base")` for `class Child extends Parent` after `import {
/// Base as Parent } from './base'`, and `("Parent", "")` after the default
/// import `import Parent from './base'`, whose declared name the file does
/// not say. The dep graph keeps no imported names for TypeScript, so the
/// receiver rule reads them from here (`receiver::renamed_bases`).
fn rename_ts_bases(imports: &[ImportBinding], types: &mut [(Qn, TypeMeta)]) {
  for (_, meta) in types.iter_mut() {
    for base in &meta.bases {
      let written = base.split('<').next().unwrap_or(base).trim();
      let renamed = imports
        .iter()
        .filter(|b| b.local == written)
        .find(|b| b.imported.as_deref() != Some(written));
      if let Some(b) = renamed {
        let declared = b.imported.clone().unwrap_or_default();
        meta.base_renames.push((written.to_string(), declared));
      }
    }
  }
}

/// The TypeScript bases whose first name an import of the file binds, each
/// with the module the import names (`TypeMeta::base_imports`). Which file
/// that module is, and what it declares, is the dep graph's to say when
/// the tables are built, so an update reads it as a cold build does.
fn ts_base_imports(imports: &[ImportBinding], bases: &[String]) -> Vec<(String, String)> {
  let mut out = Vec::new();
  for base in bases {
    let written = base.split(['<', '[']).next().unwrap_or(base).trim();
    let head = written.split('.').next().unwrap_or(written);
    if let Some(b) = imports.iter().find(|b| b.local == head) {
      let pair = (written.to_string(), b.module.clone());
      if !out.contains(&pair) {
        out.push(pair);
      }
    }
  }
  out
}

/// Record each Python or TypeScript base that names a value the file
/// declares at its top level (`Alias = Base`, `const Parent = Base`), with
/// no declared name (`TypeMeta::base_renames`): the tables cannot follow
/// it to the type it holds (`receiver::undecided_types`).
fn mark_value_bases(decls: &[Declaration], types: &mut [(Qn, TypeMeta)]) {
  let values: HashSet<&str> = decls
    .iter()
    .filter(|d| !is_type(d) && !d.name.is_empty())
    .map(|d| d.name.as_str())
    .collect();
  if values.is_empty() {
    return;
  }
  for (_, meta) in types.iter_mut() {
    for base in &meta.bases {
      let written = base.split(['<', '[']).next().unwrap_or(base).trim();
      let head = written.split('.').next().unwrap_or(written);
      if values.contains(head) && !meta.base_renames.iter().any(|(w, _)| w == written) {
        meta.base_renames.push((written.to_string(), String::new()));
      }
    }
  }
}

/// The scopes enclosing a declaration as written, outermost first, each
/// under the name its language gives it, and whether any of them is named
/// apart from where it is written (`core::qualified_path`). Only then do
/// they differ from the scopes in the declaration's qn.
#[derive(Default)]
struct Nesting {
  scopes: Vec<String>,
  renamed: bool,
  /// Inside a test: a `#[cfg(test)]` or `tests` module, a `#[test]`.
  test: bool,
  /// Inside a Kotlin enum whose entries may have an `invoke`.
  called_entries: bool,
}

/// What `walk` records about tests in one file.
#[derive(Default)]
struct Marks<'s> {
  source: &'s [u8],
  /// `ParseResult::self_types`.
  self_types: &'s [(usize, Vec<String>)],
  rust: bool,
  /// The functions that a TypeScript or JavaScript module keeps to itself; see
  /// `ObjectProperty`.
  kept: HashSet<String>,
  /// Callables, types and namespaces that are test code.
  tests: Vec<Qn>,
  /// The ones that are not.
  production: Vec<Qn>,
  /// Rust `mod x;` declarations, which load their module from a file.
  external_modules: Vec<Qn>,
  /// Rust `type X = …;` declarations.
  type_aliases: Vec<Qn>,
  /// See `CallGraph::values`.
  values: Vec<(Qn, bool, bool)>,
}

impl Marks<'_> {
  /// Whether `d` is a Kotlin extension.
  fn is_extension(&self, language: &str, d: &Declaration) -> bool {
    language == "kotlin" && self.self_types_at(d).is_some()
  }

  fn self_types_at(&self, d: &Declaration) -> Option<&[String]> {
    let all = self.self_types;
    let at = all.partition_point(|(start, _)| *start < d.start_byte);
    let (start, types) = all.get(at)?;
    (*start == d.start_byte).then_some(types)
  }

  fn self_types_of(&self, d: &Declaration) -> Vec<String> {
    self.self_types_at(d).unwrap_or_default().to_vec()
  }
}

/// Recursive walker collecting:
/// - one `Qn` per callable declaration (functions / methods / ctors).
/// - one `RawEdge` per `CallSite` attached to a callable declaration.
/// - one `(Qn, TypeMeta)` per type declaration (class / struct / interface
///   / enum / record — Rust traits land here as `Interface` via the adapter).
/// - the qn of each of those, and of each namespace, as test code or not,
///   and of each Rust `mod x;`.
#[allow(clippy::too_many_arguments)]
fn walk(
  decls: &[Declaration],
  rel_file: &str,
  language: &str,
  parents: Vec<String>,
  nesting: &Nesting,
  defined: &mut Vec<Qn>,
  callable_locations: &mut Vec<CallableMeta>,
  raw_edges: &mut Vec<RawEdge>,
  types: &mut Vec<(Qn, TypeMeta)>,
  namespaces: &mut Vec<Qn>,
  members: &mut Vec<(Qn, CallableMeta)>,
  marks: &mut Marks,
) {
  for d in decls {
    let test = nesting.test || crate::changes::compare::marks_test(d);
    let qualified = crate::core::qualified_path(language, &parents, d);
    let renamed = nesting.renamed || qualified.is_some();
    let next_parents = qualified.unwrap_or_else(|| {
      let mut path = parents.clone();
      if !d.name.is_empty() {
        path.push(d.name.clone());
      }
      path
    });

    // The scopes around what is in `d`.
    let inner = |path: &[String]| {
      let mut scopes = nesting.scopes.clone();
      scopes.push(path.join("::"));
      // `enum class Mode : (Int) -> Int` has no base that the outline knows.
      let has_base = !d.bases.is_empty() || d.signature.contains("->");
      let called_entries = has_base || d.children.iter().any(|c| c.name == "invoke");
      Nesting {
        scopes,
        renamed,
        test,
        called_entries,
      }
    };
    if d.kind == DeclarationKind::Namespace && !d.name.is_empty() {
      namespaces.push(qn_from(rel_file, &next_parents));
    }

    // A TypeScript `type X = …` is a field in the IR; its signature says so.
    let ts_alias = language == "typescript"
      && d.kind == DeclarationKind::Field
      && parents.is_empty()
      && d
        .signature
        .trim_start_matches("export ")
        .trim_start_matches("declare ")
        .starts_with("type ");
    if ((marks.rust && d.kind == DeclarationKind::Delegate) || ts_alias) && !d.name.is_empty() {
      marks.type_aliases.push(qn_from(rel_file, &next_parents));
    }
    let has_values = match language {
      "kotlin" | "scala" => true,
      "rust" => parents.is_empty(),
      _ => false,
    };
    let is_named = language == "rust" || d.name.starts_with(char::is_uppercase);
    // In Scala a `given` is one too, and `def Item = Alt` starts a path as they do.
    let is_def = language == "scala" && is_callable(d) && !takes_args(d);
    let is_given = language == "scala" && before_name(d).any(|w| w == "given");
    let is_value = is_value(d) || is_def || is_given;
    if has_values && is_named && is_value && !marks.is_extension(language, d) {
      let is_alias = d.kind == DeclarationKind::Delegate;
      let takes_calls = match language {
        "kotlin" if d.kind == DeclarationKind::EnumMember => nesting.called_entries,
        "kotlin" => is_alias || !is_plain(d),
        "rust" => !is_alias,
        _ => !is_def,
      };
      let takes_the_rest = match language {
        "rust" => is_alias,
        // No Scala path starts at a type.
        "scala" => !is_alias,
        _ => true,
      };
      let qn = qn_from(rel_file, &next_parents);
      let private = language == "kotlin" && d.visibility == "private";
      let takes = [(takes_calls, true), (takes_the_rest, false)];
      let takes = takes.iter().filter(|(takes, _)| *takes);
      marks
        .values
        .extend(takes.map(|(_, call)| (qn.clone(), *call, private)));
    }
    let is_variable = language == "typescript" && d.kind == DeclarationKind::Field && !ts_alias;
    if is_variable && parents.is_empty() && !names_another(d) {
      let qn = qn_from(rel_file, &next_parents);
      marks.values.push((qn, true, false));
    }
    let named =
      (is_callable(d) || is_type(d) || d.kind == DeclarationKind::Namespace || !d.calls.is_empty())
        && !d.name.is_empty();
    if named {
      let qn = qn_from(rel_file, &next_parents);
      if marks.rust
        && d.kind == DeclarationKind::Namespace
        && marks.source.get(d.end_byte.wrapping_sub(1)) == Some(&b';')
      {
        marks.external_modules.push(qn.clone());
      }
      if test {
        marks.tests.push(qn);
      } else {
        marks.production.push(qn);
      }
    }
    if is_callable(d) && !d.name.is_empty() {
      let qn = qn_from(rel_file, &next_parents);
      defined.push(qn.clone());
      // A C/C++ free function has no access level, so `private` on one is the
      // adapter's mark for internal linkage. A private method is still callable
      // from the class's other files, but a class of Kotlin or Java has none.
      // A constructor can have a public one beside it that is not written, as
      // that of a Java record. What a `.d.ts` exports is there for who imports it:
      // `test("…")` of a test framework is none of a project's own types for it.
      let is_private = d.visibility == "private";
      let is_function = d.kind == DeclarationKind::Function;
      let file_local = match language {
        "c" | "cpp" => is_private && is_function,
        "java" | "kotlin" => is_private && d.kind != DeclarationKind::Constructor,
        "typescript" => {
          let is_type = is_stub(rel_file) && d.signature.starts_with("export ");
          is_function && parents.is_empty() && (is_type || marks.kept.contains(&d.name))
        }
        _ => false,
      };
      let cpp_member = language == "cpp"
        && match d.kind {
          DeclarationKind::Constructor | DeclarationKind::Destructor => true,
          DeclarationKind::Function => names_class_member(&d.signature, &d.name),
          _ => false,
        };
      // A C++ function inside a namespace is mangled under that namespace and
      // unreachable from C unless declared `extern "C"`. Global C++ functions
      // stay reachable because `extern "C"` is often only in the header.
      let cpp_namespaced = language == "cpp"
        && d.kind == DeclarationKind::Function
        && !parents.is_empty()
        && !d
          .modifiers
          .iter()
          .any(|m| m == crate::adapters::cpp::EXTERN_C);
      let first = marks.self_types_at(d).unwrap_or_default();
      callable_locations.push(CallableMeta {
        file: PathBuf::from(rel_file),
        line: d.start_line as u32,
        kind: d.kind.to_string(),
        arities: crate::calls::elixir::arities(rel_file, d),
        file_local,
        extension: marks.is_extension(language, d),
        cpp_member,
        classes: if cpp_member {
          first.to_vec()
        } else {
          Vec::new()
        },
        c_unreachable_external: file_local || cpp_member || cpp_namespaced,
      });
      for cs in &d.calls {
        raw_edges.push(call_to_raw(qn.clone(), cs, nesting, first));
      }
    } else if is_type(d) && !d.name.is_empty() {
      let qn = qn_from(rel_file, &next_parents);
      // A type makes calls itself: in a decorator, a base's arguments (#333), an
      // `init` block (#294).
      if !d.calls.is_empty() {
        let inner = inner(&next_parents);
        let edges = d.calls.iter();
        raw_edges.extend(edges.map(|cs| call_to_raw(qn.clone(), cs, &inner, &[])));
      }
      types.push((
        qn,
        TypeMeta {
          kind: d.native_kind.clone().unwrap_or_else(|| d.kind.to_string()),
          file: PathBuf::from(rel_file),
          line: d.start_line as u32,
          bases: d.bases.clone(),
          base_renames: Vec::new(),
          base_imports: Vec::new(),
          by_call: built_by_call(language, d),
          visible: Visible::of(&d.visibility),
          private_in: private_in(language, d),
          inner: language == "kotlin" && before_name(d).any(|w| w == "inner"),
          companion: companion_of(language, d),
          object: object_side(language, d).map(Box::new),
          self_types: marks.self_types_of(d),
          twins: Vec::new(),
        },
      ));
    } else if !d.calls.is_empty() && !d.name.is_empty() {
      // A field, property, variable or constant whose initializer or
      // accessors call something (#181), or a Ruby module whose body does: the
      // source of those calls' edges, and no definition a call can bind to.
      let qn = qn_from(rel_file, &next_parents);
      members.push((
        qn.clone(),
        CallableMeta {
          file: PathBuf::from(rel_file),
          line: d.start_line as u32,
          kind: d.kind.to_string(),
          arities: Vec::new(),
          file_local: false,
          extension: false,
          cpp_member: false,
          classes: Vec::new(),
          c_unreachable_external: false,
        },
      ));
      let first = marks.self_types_at(d).unwrap_or_default();
      let is_namespace = d.kind == DeclarationKind::Namespace;
      let own = is_namespace.then(|| inner(&next_parents));
      let nesting = own.as_ref().unwrap_or(nesting);
      for cs in &d.calls {
        raw_edges.push(call_to_raw(qn.clone(), cs, nesting, first));
      }
    }

    if !d.children.is_empty() {
      let inner = inner(&next_parents);
      walk(
        &d.children,
        rel_file,
        language,
        next_parents,
        &inner,
        defined,
        callable_locations,
        raw_edges,
        types,
        namespaces,
        members,
        marks,
      );
    }
  }
}

fn skip_template_args(s: &str) -> &str {
  let trimmed = s.trim_start();
  if !trimmed.starts_with('<') {
    return s;
  }
  let mut depth = 0usize;
  let mut parens = 0usize;
  for (i, c) in trimmed.char_indices() {
    match c {
      '(' => parens += 1,
      ')' => parens = parens.saturating_sub(1),
      '<' if parens == 0 => depth += 1,
      '>' if parens == 0 => {
        depth -= 1;
        if depth == 0 {
          return &trimmed[i + 1..];
        }
      }
      _ => {}
    }
  }
  s
}

/// Whether `signature` declares `name` scoped under a class or namespace
/// (`void Clock::tick() {}`), rather than merely containing `::` in a return
/// or parameter type (`extern "C" std::size_t answer(void)`).
fn names_class_member(signature: &str, name: &str) -> bool {
  let scoped = format!("::{name}");
  signature.match_indices(&scoped).any(|(at, _)| {
    let rest = skip_template_args(&signature[at + scoped.len()..]).trim_start();
    in_declarator(&signature[..at]) && (rest.is_empty() || rest.starts_with('('))
  })
}

/// Whether the apostrophe at `at` separates the digits of a number (`1'000`,
/// `0xFF'FF`) rather than opening a character literal (`L'('`): it does when
/// the alphanumeric token it sits in begins with a digit.
fn is_digit_separator(chars: &[char], at: usize) -> bool {
  let start = chars[..at]
    .iter()
    .rposition(|c| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '\''))
    .map_or(0, |p| p + 1);
  chars.get(start).is_some_and(|c| c.is_ascii_digit())
}

/// Whether what follows `before` in a signature can be the declared name:
/// neither inside parentheses, where a parameter type such as `Clock::tick t`
/// names no member, nor in a trailing return type (`auto f() -> Clock::tick`).
/// A return type may hold parentheses of its own (`decltype(0) Clock::tick()`).
fn in_declarator(before: &str) -> bool {
  let chars: Vec<char> = before.chars().collect();
  let mut parens = 0usize;
  let mut angles = 0usize;
  // The template depth outside each open parenthesis, restored at its `)`,
  // so a comparison in `decltype(1 < 2)` does not open a template.
  let mut outer_angles: Vec<usize> = Vec::new();
  let mut i = 0;
  while i < chars.len() {
    match chars[i] {
      // A string or character literal holds no parenthesis or arrow. An
      // apostrophe inside a number is a digit separator (`1'000`, `0xFF'FF`).
      quote @ ('"' | '\'') if quote == '"' || !is_digit_separator(&chars, i) => {
        i += 1;
        while i < chars.len() && chars[i] != quote {
          i += if chars[i] == '\\' { 2 } else { 1 };
        }
      }
      '(' => {
        parens += 1;
        outer_angles.push(angles);
        angles = 0;
      }
      ')' => {
        if parens > 0 {
          parens -= 1;
          angles = outer_angles.pop().unwrap_or(0);
        }
      }
      '<' => angles += 1,
      '>' => angles = angles.saturating_sub(1),
      // A trailing return type follows the parameters, outside any template
      // argument (`Box<p->value>`), so only an arrow there ends the declarator.
      '-' if chars.get(i + 1) == Some(&'>') => {
        if parens == 0 && angles == 0 {
          return false;
        }
        i += 2;
        continue;
      }
      _ => {}
    }
    i += 1;
  }
  parens == 0
}

/// Whether `file` holds the types of a TypeScript module, and no code.
pub(crate) fn is_stub(file: &str) -> bool {
  let ends = [".d.ts", ".d.mts", ".d.cts"];
  ends.iter().any(|end| file.ends_with(end))
}

/// Whether `d` is a node of the call graph.
///
/// A property counts when it is declared as a function: a Python `@property`
/// and its `@x.setter` are `def`s, and `--no-fields` needs them to be
/// properties, but `callees` and `callers` still look them up as functions.
/// A C# or Kotlin property is not one: no call binds to it.
fn is_callable(d: &Declaration) -> bool {
  use DeclarationKind::*;
  match d.kind {
    Function | Method | Constructor | Destructor | Operator => {
      !crate::adapters::cpp::is_prototype(d)
    }
    Property => {
      let sig = d.signature.trim_start();
      sig.starts_with("def ") || sig.starts_with("async def ")
    }
    _ => false,
  }
}

fn is_type(d: &Declaration) -> bool {
  use DeclarationKind::*;
  matches!(d.kind, Class | Struct | Interface | Enum | Record)
}

/// Whether `d` is one of `CallGraph::values`.
fn is_value(d: &Declaration) -> bool {
  !is_type(d) && !is_callable(d) && d.kind != DeclarationKind::Namespace
}

/// Whether a call of the Scala `def` `d` is written with arguments, as `(using …)` is
/// not. No path starts at such a one: scalac refuses `Item.Leaf` where it is nearest.
fn takes_args(d: &Declaration) -> bool {
  let after = d.signature.split_once(d.name.as_str());
  let head = after.and_then(|(_, after)| after.split([':', '=']).next());
  let args = head.and_then(|head| head.split_once('('));
  args.is_some_and(|(_, a)| !a.starts_with("using ") && !a.starts_with("implicit "))
}

/// Whether no call can mean the Kotlin property `d`, as all of its type or its
/// value shows: a number, a text, an object of the class it is named for (`val
/// Shapes = Shapes(…)`). Kotlin passes over such a one for a class of its name.
fn is_plain(d: &Declaration) -> bool {
  let text = d.signature.as_str();
  let after = ["val ", "var "]
    .iter()
    .find_map(|word| text.split_once(&format!("{word}{}", d.name)));
  let after = after.map_or("", |(_, after)| after.trim_start());
  if let Some(ty) = after.strip_prefix(':') {
    let ty = ty.split('=').next().unwrap_or_default().trim_start();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let (word, rest) = ty.split_at(ty.find(|c| !is_word(c)).unwrap_or(ty.len()));
    // `Int.() -> Int` is a function, and `Tax.Rate` another class.
    let behind = past_brackets(rest.trim_start()).trim_start();
    let is_whole = !ty.contains("->") && !behind.starts_with('.');
    return is_whole && (PLAIN_TYPES.contains(&word) || word == d.name);
  }
  let value = after.strip_prefix('=').unwrap_or_default().trim();
  let is_text = |quote: char| {
    let text = value.strip_prefix(quote)?.strip_suffix(quote)?;
    Some(!text.contains(quote))
  };
  let number = value.trim_start_matches('-');
  let in_number = |c: char| c.is_ascii_hexdigit() || "._xXLuU".contains(c);
  let built = value.strip_prefix(d.name.as_str()).unwrap_or_default();
  is_text('"') == Some(true)
    || is_text('\'') == Some(true)
    || number.starts_with(|c: char| c.is_ascii_digit()) && number.chars().all(in_number)
    || matches!(value, "true" | "false" | "null")
    || built.starts_with('(') && past_brackets(built).is_empty()
}

/// What follows the brackets that `text` starts with (`(…)`, `<…>`), or all of it.
fn past_brackets(text: &str) -> &str {
  let (open, close) = match text.chars().next() {
    Some('(') => ('(', ')'),
    Some('<') => ('<', '>'),
    _ => return text,
  };
  let mut depth = 0;
  let end = text.find(|c| {
    depth += i32::from(c == open) - i32::from(c == close);
    depth == 0
  });
  end.map_or(text, |end| &text[end + 1..])
}

/// Whether the JavaScript variable `d` is a function of another module or object under its
/// own name: `render = dom.render as Render`, `total = require('./total')`.
fn names_another(d: &Declaration) -> bool {
  let is_one = |value: &str| {
    let value = value.trim_matches(['(', ')', '!', ';', ' ']);
    let owner = value.strip_suffix(d.name.as_str());
    let is_module = value.starts_with("require(") && !value.contains(')');
    is_module || owner.is_some_and(|owner| owner.ends_with('.'))
  };
  let value = d.signature.split_once(" = ").map(|(_, value)| value);
  let before_type = value.and_then(|value| value.rsplit_once(" as "));
  value.is_some_and(is_one) || before_type.is_some_and(|(value, _)| is_one(value))
}

/// Whether a plain call of its name builds the type `d`; see
/// `TypeMeta::by_call`. A Kotlin or Scala call of the name of an interface,
/// an object, a `given` or an abstract class is one of a function or of
/// `invoke` or `apply`. Only in Kotlin is each `sealed` class abstract. A Java
/// constructor is a callable of its own, which passes A and B find.
fn built_by_call(language: &str, d: &Declaration) -> bool {
  use DeclarationKind::*;
  let concrete = matches!(d.kind, Class | Record)
    && !before_name(d).any(|w| match w {
      "sealed" => language == "kotlin",
      _ => matches!(w, "object" | "abstract" | "given"),
    });
  match language {
    "python" => d.kind == Class,
    // A tuple struct's fields are named by their places, and `struct Tax();`
    // has none.
    "rust" => {
      let mut children = d.children.iter();
      children.any(|c| c.kind == Field && c.name == "0") || d.signature.ends_with("()")
    }
    "kotlin" | "scala" => concrete,
    "java" => concrete && !d.children.iter().any(|c| c.kind == Constructor),
    _ => false,
  }
}

/// The package or type `p` that a Scala `private[p]` or `protected[p]` names.
fn private_in(language: &str, d: &Declaration) -> Option<String> {
  let mut words = before_name(d).filter(|_| language == "scala");
  let scope = words.find_map(|w| {
    let of = w.strip_prefix("private[").or(w.strip_prefix("protected["));
    of?.strip_suffix(']')
  });
  scope.filter(|s| *s != "this").map(str::to_string)
}

/// The name of the Kotlin class `d`'s companion.
fn companion_of(language: &str, d: &Declaration) -> Option<String> {
  let mut children = d.children.iter().filter(|_| language == "kotlin");
  let companion = children.find(|c| is_type(c) && c.signature.contains("companion object"))?;
  Some(companion.name.clone())
}

fn object_side(language: &str, d: &Declaration) -> Option<ObjectSide> {
  let words: Vec<&str> = match language {
    "scala" => before_name(d).collect(),
    _ => return None,
  };
  words.contains(&"object").then(|| ObjectSide {
    lines: (d.start_line as u32, d.end_line as u32),
    package: words.contains(&"package"),
    bases: d.bases.clone(),
    class_bases: Vec::new(),
  })
}

/// The words of a signature before the name: `public actual object` of
/// `public actual object Charsets`.
fn before_name(d: &Declaration) -> impl Iterator<Item = &str> {
  d.signature.split_whitespace().take_while(|w| {
    w.strip_prefix(d.name.as_str())
      .is_none_or(|rest| rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
  })
}

/// `first` are the types whose members a call without a receiver sees before the
/// scopes around it (`ParseResult::self_types`).
fn call_to_raw(source: Qn, cs: &CallSite, nesting: &Nesting, first: &[String]) -> RawEdge {
  // The lookup walks the qn's scopes unless a scope was named apart.
  let lexical = cs.receiver_scope == ReceiverScope::Lexical && nesting.renamed;
  let on_own = matches!(cs.receiver.as_deref(), None | Some("this"));
  RawEdge {
    source,
    bare_name: cs.name.clone(),
    receiver: cs.receiver.clone(),
    kind: CallKindCompat::from(cs.kind),
    line: cs.line,
    receiver_scope: cs.receiver_scope,
    imports: cs.imports.clone(),
    arity: cs.arity,
    nesting: if lexical {
      nesting.scopes.iter().rev().cloned().collect()
    } else if on_own {
      first.to_vec()
    } else {
      Vec::new()
    },

    import: None,
    object_receiver: false,
    receiver_import: None,
    path_root: cs.path_root.clone(),
    module_ref: None,
    receiver_type: cs.receiver_type.clone(),
    through_path: cs.through_path,
    receiver_type_import: None,
    receiver_local: cs.receiver_local,
    path_in_project: cs.path_in_project,
  }
}
