//! `implements` — the transitive subtype closure of a type.
//!
//! The hard part is not the walk but the edges: a supertype reference is
//! written as a name, and a name can be declared in more than one package.
//! Matching those by simple name merges the declarations, and every subtype
//! of one is then reported as a subtype of the other. `the resolver pins a
//! reference to a single declaration where the source says which one is
//! meant, and reports the reference instead of guessing where it does not.
//!
//! Shared by the CLI and the MCP tool so the two cannot drift.

use crate::core::{Declaration, DeclarationKind, ParseResult, JSON_SCHEMA_IMPLEMENTS};
mod cpp_aliases;
mod csharp_project;
mod csharp_resolution;
mod rust_modules;
mod ts_modules;

use crate::deps::extract::HierarchyImports;
use crate::deps::resolver::Lang;
use csharp_project::{CSharpProject, CSharpProjects};
use ts_modules::TsModules;

use crate::type_reference::{normalize_type_name, TypeReference};
use rust_modules::{Anchor, Module};
use serde::Serialize;
use std::borrow::Cow;
use std::cell::RefCell;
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
  /// Every declaration the reference could have meant, sorted. Each
  /// carries where it is declared, because a qualified name does not
  /// always tell them apart: in a language with no namespace syntax both
  /// candidates are just `Base`.
  pub candidates: Vec<BaseCandidate>,
  /// Whether the reference could also mean a type the walk does not
  /// declare: the file binds the name more than once, and one binding
  /// names nothing in the given paths. `candidates` then lists only the
  /// declarations the walk holds, possibly just one.
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub outside_walk: bool,
}

/// One declaration a supertype reference could have meant.
#[derive(Clone, Serialize)]
pub struct BaseCandidate {
  pub qname: String,
  #[serde(skip)]
  target: String,
  /// File holding the declaration, with `/` between components on every
  /// platform.
  pub path: String,
  pub start_line: usize,
}

fn _candidate(types: &[TypeEntry<'_>], candidate: usize) -> BaseCandidate {
  let t = &types[candidate];
  let mut segments: Vec<_> = t.qname.split('.').map(str::to_owned).collect();
  if t.lang == "csharp" {
    let owners = std::iter::successors(Some(candidate), |&i| types[i].owner);
    for (segment, owner) in segments.iter_mut().rev().zip(owners) {
      let arity = types[owner].type_parameter_count;
      if arity == 1 {
        segment.push_str("<T>");
      } else if arity > 1 {
        let arguments = (1..=arity)
          .map(|i| format!("T{i}"))
          .collect::<Vec<_>>()
          .join(", ");
        segment.push_str(&format!("<{arguments}>"));
      }
    }
  }
  BaseCandidate {
    qname: t.qname.clone(),
    target: segments.join("."),
    path: crate::project_root::posix_display(t.path),
    start_line: t.decl.start_line,
  }
}

impl std::fmt::Display for BaseCandidate {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "{} ({}:{})",
      note_field(&self.target),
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
  let types = _collect_types(results, &imports.rust_modules, &imports.csharp_projects);
  let index = _name_index(&types);
  let member_ancestors = RefCell::new(HashMap::new());

  // The target is a type reference like any other, so it goes through the
  // same narrowing: `implements TextCodec` names both `TextCodec`s and
  // answers for both, `implements jdbc.codec.TextCodec` names one.
  let target_reference = TypeReference::parse(type_name);
  let target_segments = &target_reference.segments;
  let target_simple = target_segments.last().cloned().unwrap_or_default();
  let declared = index.get(&target_simple);
  let mut roots: Vec<usize> = declared
    .map(|v| _resolve_target(&types, v, &target_reference))
    .unwrap_or_default();
  let absolute_target = type_name.trim_start().starts_with('\\');
  if absolute_target {
    roots.retain(|&c| types[c].lang == "php" && types[c].qname == target_segments.join("."));
  }
  let csharp_global_target = _csharp_global(type_name).map(TypeReference::parse);
  if let Some(target) = &csharp_global_target {
    let qname = target.segments.join(".");
    roots.retain(|&c| types[c].lang != "csharp" || types[c].qname == qname);
  }
  roots.sort_unstable();

  // Resolve every supertype reference once, up front: which declaration it
  // means does not depend on which parent we happen to be expanding.
  let mut edges: Vec<Vec<usize>> = vec![Vec::new(); types.len()];
  let mut unpinned = Vec::new();
  let mut external = Vec::new();
  for (i, t) in types.iter().enumerate() {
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
        BaseRef::Several {
          candidates,
          outside,
        } => unpinned.push((i, b.as_str(), candidates, outside)),
        BaseRef::None => {}
        BaseRef::External(path) => external.push((i, path)),
      }
    }
  }
  let exact_spelling = |path: &Spelling| {
    let target = csharp_global_target
      .as_ref()
      .filter(|_| path.lang == "csharp")
      .unwrap_or(&target_reference);
    (!absolute_target || path.lang == "php")
      && target.segments == path.reference.segments
      && target.matches_spelling(&path.reference, path.lang)
  };
  let exact_declaration = |index: usize| {
    let ty = &types[index];
    let target = csharp_global_target
      .as_ref()
      .filter(|_| ty.lang == "csharp")
      .unwrap_or(&target_reference);
    ty.qname
      .split('.')
      .eq(target.segments.iter().map(String::as_str))
  };
  let qualified = target_segments.len() > 1;
  let external_exact = qualified
    && external
      .iter()
      .map(|(_, path)| path)
      .chain(unpinned.iter().flat_map(|(_, _, _, outside)| outside))
      .any(exact_spelling);
  let prefer_exact = qualified && (external_exact || roots.iter().copied().any(exact_declaration));
  if prefer_exact {
    roots.retain(|&root| exact_declaration(root));
  }
  let applies = |path: &Spelling| {
    if csharp_global_target.is_some() {
      return exact_spelling(path);
    }
    if prefer_exact && path.reference.segments.len() > 1 {
      return exact_spelling(path);
    }
    path.matches(&target_reference, absolute_target, declared.is_some())
  };

  let root_ids: HashSet<_> = roots.iter().map(|&r| types[r].identity).collect();
  let applies_external =
    |path: &Spelling| (root_ids.is_empty() || (qualified && exact_spelling(path))) && applies(path);
  let mut spellings = Vec::new();
  let mut direct = Vec::new();
  for &root in &root_ids {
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
  direct.sort_unstable();
  direct.dedup();

  let external_spellings = _external_spellings(spellings);
  let mut closure = Vec::new();
  let mut seen = HashSet::new();
  let mut reached_from = HashMap::new();
  let mut frontier: Vec<_> = direct
    .into_iter()
    .map(|(subtype, origin)| (subtype, origin, Vec::new()))
    .collect();
  while !frontier.is_empty() {
    let mut next = Vec::new();
    for (part, origin, via) in frontier {
      let subtype = types[part].identity;
      if Some(subtype) == origin || !seen.insert((origin, subtype)) {
        continue;
      }
      match reached_from.entry(subtype) {
        std::collections::hash_map::Entry::Vacant(slot) => {
          slot.insert(origin);
          closure.push((part, via.clone()));
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
          if *slot.get() != origin {
            slot.insert(None);
          }
        }
      }
      if transitive {
        for &child in &edges[subtype] {
          let mut chain = via.clone();
          chain.push(types[part].decl.name.clone());
          next.push((child, origin, chain));
        }
      }
    }
    frontier = next;
  }

  let matches = closure
    .into_iter()
    .map(|(i, via)| _impl_match(types[i].path, types[i].decl, via))
    .collect();

  let mut ambiguous: Vec<AmbiguousBase> = unpinned
    .into_iter()
    .filter(|(part, _, cands, outside)| {
      let subtype = types[*part].identity;
      !reached_from.contains_key(&subtype)
        && (cands.iter().any(|&candidate| {
          let candidate = types[candidate].identity;
          (root_ids.contains(&candidate) && candidate != subtype)
            || (transitive
              && reached_from
                .get(&candidate)
                .is_some_and(|&origin| origin != Some(subtype)))
        }) || outside.iter().any(&applies_external))
    })
    .map(|(subtype, base, cands, outside)| {
      let t = &types[subtype];
      let mut candidates: Vec<BaseCandidate> =
        cands.iter().map(|&c| _candidate(&types, c)).collect();
      candidates.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
      AmbiguousBase {
        path: crate::project_root::posix_display(t.path),
        start_line: t.decl.start_line,
        name: t.decl.name.clone(),
        base: base.to_string(),
        candidates,
        outside_walk: !outside.is_empty(),
      }
    })
    .collect();
  ambiguous.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));

  let target_candidates = if roots.len() > 1 && _one_type(&types, &roots).is_none() {
    roots.iter().map(|&r| _candidate(&types, r)).collect()
  } else {
    Vec::new()
  };

  ImplementsReport {
    matches,
    target_found: !roots.is_empty() || !ambiguous.is_empty(),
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

/// Render the qualifications that apply to the requested hierarchy.
pub(crate) fn implements_notes(
  report: &ImplementsReport,
  target: &str,
  surface: NoteSurface,
) -> Vec<String> {
  let target = note_field(target);
  let mut out = Vec::new();
  if !report.external_spellings.is_empty() {
    out.push(format!(
      "# note: '{}' is not declared in the given path(s) and is written {} \
             different ways there ({}); the answer covers all of them. Qualify the target \
             to pick one.",
      target,
      report.external_spellings.len(),
      report
        .external_spellings
        .iter()
        .map(|name| note_field(name))
        .collect::<Vec<_>>()
        .join(", ")
    ));
  }
  if !report.target_candidates.is_empty() {
    let distinct: HashSet<_> = report.target_candidates.iter().map(|c| &c.qname).collect();
    let targets: HashSet<_> = report.target_candidates.iter().map(|c| &c.target).collect();
    let paths: HashSet<_> = report.target_candidates.iter().map(|c| &c.path).collect();
    let hint = if distinct.len() == report.target_candidates.len() {
      "Qualify the target to pick one."
    } else if paths.len() == 1 && targets.len() > distinct.len() {
      "Specify type arguments to select a generic declaration."
    } else if paths.len() > 1 {
      "Narrow the search paths to select a source root."
    } else {
      "The declarations share the same search path."
    };
    out.push(format!(
      "# note: '{}' is declared in {} places ({}); the answer covers all of them. {hint}",
      target,
      report.target_candidates.len(),
      report
        .target_candidates
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(", ")
    ));
  }
  if !report.ambiguous.is_empty() {
    let shown = report.ambiguous.len().min(crate::defaults::AMBIGUOUS_SHOWN);
    out.push(format!(
      "# note: {} supertype reference(s) left out of the answer — the name can mean \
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
/// Every type-shaped kind is collected, enums and C# delegates included.
/// They are legitimate `implements` targets — an answer of "this enum has
/// no subtypes" is a real answer, not a rejected query — and in Java, C#
/// and Kotlin an enum implements interfaces, so it belongs in a closure as
/// a subtype too.
struct TypeEntry<'a> {
  /// Index of the owning `ParseResult`, so a reference can consult the
  /// imports of the file it was written in.
  file: usize,
  /// The adapter's language name. A supertype reference never crosses a
  /// language, so this bounds the candidates before any rule runs.
  lang: &'static str,
  path: &'a Path,
  decl: &'a Declaration,
  type_parameter_count: usize,
  project: CSharpProject,
  rust_module: Option<Rc<Module>>,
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
  modules: &[Option<Rc<Module>>],
  projects: &[CSharpProject],
) -> Vec<TypeEntry<'a>> {
  let mut out = Vec::new();
  for (file, r) in results.iter().enumerate() {
    _collect_types_in(&r.declarations, r, file, "", None, &mut out);
  }
  for entry in &mut out {
    entry.rust_module = modules[entry.file].clone();
    entry.project = projects[entry.file];
  }
  if out.iter().any(_is_partial) {
    _identify_partial_types(&mut out);
  }
  out
}

/// Resolve enclosing types before their members so nested declarations inherit
/// the identity of their enclosing partial type, including its generic arity.
fn _identify_partial_types(types: &mut [TypeEntry<'_>]) {
  let mut partials = HashMap::new();
  for i in 0..types.len() {
    let owner = types[i].owner.map(|owner| types[owner].identity);
    let t = &mut types[i];
    t.owner = owner;
    if _is_partial(t) && t.project.permits_partial_merge() {
      let key = (t.project, owner, t.qname.clone(), t.type_parameter_count);
      t.identity = *partials.entry(key).or_insert(i);
    }
  }
}

fn _collect_types_in<'a>(
  decls: &'a [Declaration],
  result: &'a ParseResult,
  file: usize,
  package: &str,
  owner: Option<usize>,
  out: &mut Vec<TypeEntry<'a>>,
) {
  use DeclarationKind::*;
  for d in decls {
    match d.kind {
      Namespace => {
        let package = _join_dot(package, &d.name);
        _collect_types_in(&d.children, result, file, &package, None, out);
      }
      Class | Struct | Interface | Record | Enum | Delegate => {
        let prefix = owner.map_or(package, |i| out[i].qname.as_str());
        let index = out.len();
        out.push(TypeEntry {
          file,
          lang: result.language,
          path: &result.path,
          decl: d,
          project: CSharpProject::NoManifest,
          rust_module: None,
          type_parameter_count: result
            .type_parameter_counts
            .get(&d.start_byte)
            .copied()
            .unwrap_or(0),
          owner,
          identity: index,
          package: package.to_string(),
          qname: _join_dot(prefix, &d.name),
        });
        _collect_types_in(&d.children, result, file, package, Some(index), out);
      }
      _ => _collect_types_in(&d.children, result, file, package, owner, out),
    }
  }
}

fn _name_index<'a>(types: &[TypeEntry<'a>]) -> HashMap<String, Vec<usize>> {
  let mut index: HashMap<String, Vec<usize>> = HashMap::new();
  for (i, t) in types.iter().enumerate() {
    index
      .entry(normalize_type_name(&t.decl.name))
      .or_default()
      .push(i);
  }
  index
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
  /// A wildcard: `import a.b.*`, `from a.b import *`, `export * from …`.
  /// Ranks below the referring file's own package, in the resolver as in
  /// the languages.
  OnDemand,
}

#[derive(Clone)]
enum ImportScope {
  Php(std::ops::Range<usize>),
  Line(u32),
  Rust(String),
  CSharp {
    namespace: String,
    bytes: std::ops::Range<usize>,
  },
}

#[derive(Clone)]
enum ImportModule {
  Relative {
    root: PathBuf,
    prefix_len: usize,
  },
  Script {
    file: Option<PathBuf>,
    prefix_len: usize,
  },
}

impl ImportModule {
  fn path(&self) -> Option<&Path> {
    match self {
      Self::Relative { root, .. } => Some(root),
      Self::Script { file, .. } => file.as_deref(),
    }
  }
}

/// One import statement, reduced to what a supertype reference needs from
/// it: the name it binds and the path it names.
#[derive(Clone)]
struct FileImport {
  rust_anchor: Option<Anchor>,
  scope: ImportScope,
  binds: Bind,
  /// Segments of the imported path: `["org", "postgresql", "api",
  /// "codec", "TextCodec"]`, or `["helpers"]` for `from './helpers'`.
  segments: Vec<String>,
  csharp_arities: Vec<usize>,
  csharp_global: bool,
  csharp_static: bool,
  csharp_target_alias: bool,
  /// The file-relative module path and how many leading import segments it replaces.
  resolved: Option<ImportModule>,
  /// Narrower scopes shadow wider ones. All bindings in a scope have the same span.
  scope_span: usize,
}

/// Bindings from the syntax trees that supplied the walked declarations.
/// Project-wide C# directives are available before resolving any base.
struct ImportIndex<'a> {
  rust_modules: Vec<Option<Rc<Module>>>,
  results: &'a [ParseResult],
  csharp_namespaces: HashSet<String>,
  csharp_projects: Vec<CSharpProject>,
  csharp_globals: HashMap<CSharpProject, Vec<FileImport>>,
  ts_modules: TsModules,
  ts_defaults: HashMap<PathBuf, &'a str>,
  cache: RefCell<HashMap<usize, std::rc::Rc<Vec<FileImport>>>>,
}

impl<'a> ImportIndex<'a> {
  fn new(results: &'a [ParseResult]) -> Self {
    let ts_modules = TsModules::new(results);
    let ts_defaults = results
      .iter()
      .filter(|file| file.language == "typescript")
      .filter_map(|file| {
        let name = file.default_export.as_deref()?;
        Some((ts_modules.identity(&file.path).into_owned(), name))
      })
      .collect();
    let mut projects = CSharpProjects::default();
    let mut csharp_namespaces = HashSet::new();
    let csharp_projects: Vec<_> = results
      .iter()
      .map(|file| {
        if file.language == "csharp" {
          _csharp_namespaces(&file.declarations, "", &mut csharp_namespaces);
          projects.project_for(&file.path)
        } else {
          CSharpProject::NoManifest
        }
      })
      .collect();
    let mut csharp_globals: HashMap<_, Vec<_>> = HashMap::new();
    for (result, &project) in results.iter().zip(&csharp_projects) {
      if let (HierarchyImports::CSharp(directives), CSharpProject::One(_)) =
        (&result.hierarchy_imports, project)
      {
        for directive in directives.iter().filter(|directive| directive.global) {
          let mut binding = FileImport::from_raw(&directive.raw, &result.path, Some(Lang::CSharp));
          binding.scope = ImportScope::CSharp {
            namespace: String::new(),
            bytes: 0..usize::MAX,
          };
          csharp_globals.entry(project).or_default().push(binding);
        }
      }
    }
    Self {
      results,
      csharp_namespaces,
      csharp_projects,
      csharp_globals,
      ts_modules,
      ts_defaults,
      rust_modules: rust_modules::index(results),
      cache: RefCell::new(HashMap::new()),
    }
  }

  fn ts_default_name(&self, file: Option<&Path>) -> &str {
    file
      .and_then(|path| self.ts_defaults.get(path))
      .copied()
      .unwrap_or("default")
  }

  fn base_spelling<'b>(&'b self, file: usize, base: &'b str) -> &'b str {
    let properties = &self.results[file].object_properties;
    if !properties.is_empty() {
      let reference = TypeReference::parse(base);
      if let [object, property] = reference.segments.as_slice() {
        for binding in properties {
          if &binding.object == object && &binding.property == property {
            return &binding.value;
          }
        }
      }
    }
    base
  }

  /// The imports of `file` that the declaration can see, innermost
  /// scope first.
  ///
  /// This is the only way in. Scoping was a check applied at the call
  /// sites that remembered it, and three of five did not — an alias from
  /// one Rust `mod` expanded a qualifier in its sibling, and the
  /// out-of-walk path took a rename that was never in scope. Putting the
  /// filter inside the accessor leaves no call site able to forget.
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
    if self.results[file].language == "java" {
      return Cow::Borrowed(imports);
    }
    let mut out: Vec<FileImport> = imports
      .iter()
      .filter_map(|i| {
        let span = match &i.scope {
          ImportScope::Php(bytes) => bytes.contains(&decl.start_byte).then_some(0),
          ImportScope::Rust(scope) => (scope == package).then_some(0),
          ImportScope::CSharp { bytes, .. } => {
            bytes.contains(&decl.start_byte).then_some(bytes.len())
          }
          ImportScope::Line(line) => {
            match _innermost_namespace(&self.results[file].declarations, *line as usize) {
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
    let lang =
      Lang::from_path(path).or_else(|| (result.language == "python").then_some(Lang::Python));
    let entries: Vec<FileImport> = if result.language == "typescript" {
      let lang = lang
        .filter(|lang| matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript))
        .unwrap_or(Lang::JavaScript);
      self.results[file]
        .imports
        .iter()
        .map(|binding| {
          let mut segments = _module_segments(&binding.module);
          let prefix_len = segments.len();
          let selected = self.ts_modules.resolve(&binding.module, path, lang);
          let binds = if binding.is_default {
            segments.push(self.ts_default_name(selected.as_deref()).to_owned());
            Bind::Name(binding.local.clone())
          } else if let Some(item) = &binding.imported {
            segments.push(item.clone());
            Bind::Name(binding.local.clone())
          } else {
            Bind::ModuleName(binding.local.clone())
          };
          FileImport {
            rust_anchor: None,
            scope: ImportScope::Line(binding.line),
            binds,
            segments,
            csharp_arities: Vec::new(),
            csharp_global: false,
            csharp_static: false,
            csharp_target_alias: false,
            resolved: Some(ImportModule::Script {
              file: selected,
              prefix_len,
            }),
            scope_span: usize::MAX,
          }
        })
        .collect()
    } else if self.results[file].language == "java" {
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
            scope: ImportScope::Line(0),
            binds,
            segments: import.segments.clone(),
            csharp_arities: Vec::new(),
            csharp_global: false,
            csharp_static: false,
            csharp_target_alias: false,
            resolved: None,
            scope_span: usize::MAX,
          })
        })
        .collect()
    } else {
      match &result.hierarchy_imports {
        HierarchyImports::Php(bindings) => bindings
          .iter()
          .map(|(bytes, raw)| {
            let mut binding = FileImport::from_raw(raw, path, Some(Lang::Php));
            binding.scope = ImportScope::Php(bytes.clone());
            binding
          })
          .collect(),
        HierarchyImports::CSharp(directives) => {
          let project = self.csharp_projects[file];
          let mut bindings: Vec<_> = directives
            .iter()
            .filter(|directive| !directive.global || !matches!(project, CSharpProject::One(_)))
            .map(|directive| {
              let (namespace, bytes) = _namespace_at_byte(&result.declarations, directive.byte);
              let mut binding = FileImport::from_raw(&directive.raw, path, Some(Lang::CSharp));
              binding.scope = ImportScope::CSharp { namespace, bytes };
              binding
            })
            .collect();
          bindings.extend(
            self
              .csharp_globals
              .get(&project)
              .into_iter()
              .flatten()
              .cloned(),
          );
          bindings
        }
        HierarchyImports::Rust(bindings) => bindings
          .iter()
          .map(|(byte, raw)| {
            let (scope, _) = _namespace_at_byte(&result.declarations, *byte);
            let mut binding = FileImport::from_raw(raw, path, Some(Lang::Rust));
            if raw.kind == crate::deps::graph::ImportKind::Mod {
              binding.binds = Bind::ModuleName(binding.segments.join("."));
              binding.segments.insert(0, "self".to_string());
            }
            binding.rust_anchor = Anchor::resolve(
              self.rust_modules[file].as_deref(),
              &scope,
              &mut binding.segments,
            );
            binding.scope = ImportScope::Rust(scope);
            binding
          })
          .collect(),
        HierarchyImports::Cpp { bindings, .. } => bindings
          .iter()
          .map(|raw| FileImport::from_raw(raw, path, Some(Lang::Cpp)))
          .collect(),
        HierarchyImports::Plain { lang, bindings } => bindings
          .iter()
          .map(|raw| FileImport::from_raw(raw, path, Some(*lang)))
          .collect(),
        HierarchyImports::Adapter => Vec::new(),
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
  ) -> Self {
    use crate::deps::graph::ImportKind::{Glob, StarFrom};
    let path = raw.raw_path.as_deref().unwrap_or(&raw.spec);
    let (mut segments, csharp_arities, csharp_global) =
      if lang == Some(crate::deps::resolver::build::Lang::CSharp) {
        let absolute = _csharp_global(path);
        let reference = TypeReference::parse(absolute.unwrap_or(path));
        (reference.segments, reference.arities, absolute.is_some())
      } else {
        (_module_segments(path), Vec::new(), false)
      };
    let binds = if lang == Some(crate::deps::resolver::build::Lang::Python)
      && raw.kind == crate::deps::graph::ImportKind::Bare
    {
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
    } else if lang.is_some_and(_imports_a_namespace) {
      // C# `using Example.Api;` names a namespace, not a type called
      // `Api`, and the enclosing namespace's own types win over it —
      // which is what `OnDemand` means to the resolver.
      Bind::OnDemand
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
    Self {
      scope: ImportScope::Line(raw.line),
      rust_anchor: None,
      csharp_arities,
      csharp_global,
      csharp_static: lang == Some(Lang::CSharp)
        && raw.kind == crate::deps::graph::ImportKind::Static,
      csharp_target_alias: lang == Some(Lang::CSharp)
        && !csharp_global
        && segments
          .first()
          .is_some_and(|head| csharp_resolution::has_alias_qualifier(path, head)),
      binds,
      resolved: _relative_module(module_spec, from),
      // Compilation-unit scope. `visible_from` narrows this for scoped imports.
      scope_span: usize::MAX,
      segments,
    }
  }
}

/// Does this extension name a source file rather than part of a module's
/// own name? A specifier's extension is dropped only for these, so a module
/// directory called `v1.2` keeps its name.
fn _is_a_source_extension(ext: &str) -> bool {
  matches!(
    ext,
    "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "py" | "rs"
  )
}

/// Is a namespace, rather than the file, the scope a simple type name is
/// looked up in? These languages let one file hold several namespaces, and
/// a type in one of them is not visible in another.
fn _namespace_is_the_scope(lang: &str) -> bool {
  matches!(lang, "csharp" | "cpp" | "php")
}

/// Does a simple type name, not found in its own namespace, go on to the
/// enclosing ones? It does in C# and C++; PHP resolves an unqualified class
/// name in the current namespace only.
fn _namespaces_nest(lang: &str) -> bool {
  matches!(lang, "csharp" | "cpp")
}

/// Is a module in this language a file rather than a declaration?
///
/// A qualified reference in these languages can identify a source file as well as a declaration.
fn _module_is_a_file(lang: &str) -> bool {
  matches!(lang, "python" | "typescript" | "rust")
}

/// Does an ordinary import in this language name a namespace to search
/// rather than the item it imports? C# is the one that does: every plain
/// `using` is a namespace import, and a specific type arrives only through
/// `using Alias = A.B.C`, which the alias branch above already handles.
fn _imports_a_namespace(lang: crate::deps::resolver::build::Lang) -> bool {
  matches!(lang, crate::deps::resolver::build::Lang::CSharp)
}

/// Does this language's import specifier spell out the item it imports, so
/// that its last segment is a type name rather than a module name?
///
/// `import org.postgresql.api.codec.TextCodec` does; `import { Base } from
/// './base'` does not, and reading `base` as the bound type there would
/// keep the import from matching anything.
fn _specifier_ends_at_the_item(lang: crate::deps::resolver::build::Lang) -> bool {
  use crate::deps::resolver::build::Lang::*;
  matches!(lang, Java | Kotlin | Scala | Rust | Python | Php)
}

/// Where `spec` points when it is relative to the file that wrote it. The
/// extractors normalise every language's relative form to `./x` / `../x`,
/// so one rule covers Python, TypeScript and JavaScript alike.
fn _relative_module(spec: &str, from: &Path) -> Option<ImportModule> {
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
  // NodeNext TypeScript writes the *emitted* extension — `./base.js` for
  // a declaration that lives in `base.ts` — and the comparison is against
  // a path with its extension already stripped, so strip one here too.
  if dir
    .extension()
    .and_then(|e| e.to_str())
    .is_some_and(_is_a_source_extension)
  {
    dir.set_extension("");
  }
  Some(ImportModule::Relative {
    root: dir,
    prefix_len: _module_segments(spec).len(),
  })
}

/// Is `outer` the same namespace as `inner`, or an ancestor of it? The
/// comparison is on a dot boundary, so `A` encloses `A.B` and `Ax` does not.
fn _encloses(outer: &str, inner: &str) -> bool {
  !outer.is_empty()
    && (inner == outer
      || inner
        .strip_prefix(outer)
        .is_some_and(|rest| rest.starts_with('.')))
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

fn _csharp_global(name: &str) -> Option<&str> {
  name
    .trim_start()
    .strip_prefix("global")?
    .trim_start()
    .strip_prefix("::")
}

fn _csharp_namespaces(declarations: &[Declaration], parent: &str, names: &mut HashSet<String>) {
  for d in declarations
    .iter()
    .filter(|d| d.kind == DeclarationKind::Namespace)
  {
    let mut path = parent.to_owned();
    for name in crate::core::qualified_segments(&d.name) {
      path = _join_dot(&path, name);
      names.insert(path.clone());
    }
    _csharp_namespaces(&d.children, &path, names);
  }
}

/// The declarations a reference written on `from` may even consider.
///
/// A supertype reference never crosses a language: a Java `extends` clause
/// cannot name a TypeScript interface, whatever the two call themselves.
/// The name index is language-blind because a *target* may legitimately
/// span languages, so the bound belongs here — and it belongs in one place,
/// because the rename path does its own lookup and inherited the unfiltered
/// candidates when this test lived at the other call site.
fn _candidates_for(
  types: &[TypeEntry<'_>],
  index: &HashMap<String, Vec<usize>>,
  from: usize,
  name: &str,
) -> Vec<usize> {
  let lang = types[from].lang;
  index
    .get(name)
    .map(Vec::as_slice)
    .unwrap_or_default()
    .iter()
    .copied()
    .filter(|&c| c != from && types[c].lang == lang)
    .collect()
}

/// What a supertype reference resolves to.
enum BaseRef {
  /// Exactly one declaration in the walk — an edge.
  One(usize),
  Several {
    candidates: Vec<usize>,
    outside: Vec<Spelling>,
  },
  External(Spelling),
  /// The written name binds a module, which cannot itself be a base type.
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
    if !target.matches_spelling(&self.reference, self.lang) {
      return false;
    }
    let target = &target.segments;
    let segments = &self.reference.segments;
    if segments.last() != target.last() || segments.is_empty() {
      return false;
    }
    if absolute {
      return self.lang == "php" && segments == target;
    }
    if self.lang == "rust" && target.first().is_some_and(|s| s == "crate") {
      return segments == target;
    }
    if self.lang == "php" {
      return segments.ends_with(target);
    }
    if segments.len() == 1 {
      return !need_qualifier
        || (self.lang == "java"
          && matches!(target.as_slice(), [java, lang, _] if java == "java" && lang == "lang"));
    }
    segments.ends_with(target)
  }
}

#[derive(Clone, Copy)]
struct Lookup<'q, 'r> {
  imports: &'q ImportIndex<'r>,
  types: &'q [TypeEntry<'r>],
  index: &'q HashMap<String, Vec<usize>>,
  member_ancestors: &'q RefCell<HashMap<usize, Option<Vec<usize>>>>,
  from: usize,
}

/// Keep the nearest copies of a qualified type declared in several source trees.
fn _nearest_source_root(
  types: &[TypeEntry<'_>],
  from: usize,
  spelling: &[String],
  candidates: &mut Vec<usize>,
) {
  let Some(&first) = candidates.first() else {
    return;
  };
  let first = &types[first];
  if !candidates.iter().all(|&i| {
    let t = &types[i];
    t.qname == first.qname && t.type_parameter_count == first.type_parameter_count
  }) {
    return;
  }
  if _module_is_a_file(first.lang) {
    // The declaration name omits its module. Only a reference that identifies
    // the same module path for every candidate can select between source roots.
    if spelling.len() <= first.qname.split('.').count()
      || !candidates
        .iter()
        .all(|&i| _qualifiers_agree(&types[i], spelling))
    {
      return;
    }
  }
  if matches!(types[from].project, CSharpProject::One(_))
    && candidates.iter().any(|&i| _is_partial(&types[i]))
  {
    _narrow(candidates, |&i| types[i].project == types[from].project);
  }
  let from_dir = types[from].path.parent().unwrap_or(Path::new(""));
  let shared = |i: &usize| {
    from_dir
      .components()
      .zip(
        types[*i]
          .path
          .parent()
          .unwrap_or(Path::new(""))
          .components(),
      )
      .take_while(|(a, b)| a == b)
      .count()
  };
  if let Some(best) = candidates.iter().map(shared).max() {
    candidates.retain(|i| shared(i) == best);
  }
}

/// The declaration that stands for `candidates` when they are the parts of
/// one C# `partial` type. Edges attach to the first of them, and
/// [`_parts_of_one_type`] shares them with the rest.
fn _one_type(types: &[TypeEntry<'_>], candidates: &[usize]) -> Option<usize> {
  let identity = types[*candidates.first()?].identity;
  candidates
    .iter()
    .all(|&c| types[c].identity == identity)
    .then_some(identity)
}

fn _is_partial(t: &TypeEntry<'_>) -> bool {
  t.lang == "csharp" && t.decl.modifiers.iter().any(|m| m == "partial")
}

impl Lookup<'_, '_> {
  fn candidates(&self, path: &TypeReference) -> Vec<usize> {
    path.segments.last().map_or_else(Vec::new, |name| {
      let mut live = _candidates_for(self.types, self.index, self.from, name);
      live.retain(|&c| path.matches_declaration(self.types, c, false));
      live
    })
  }

  /// Convert a spelling and its surviving declarations to an edge, an external name, or a tie.
  fn finish(&self, mut live: Vec<usize>, spelling: Spelling) -> BaseRef {
    if live.len() > 1 {
      _nearest_source_root(
        self.types,
        self.from,
        &spelling.reference.segments,
        &mut live,
      );
      if let Some(one) = _one_type(self.types, &live) {
        return BaseRef::One(one);
      }
    }
    match live.as_slice() {
      [] => BaseRef::External(spelling),
      [one] => BaseRef::One(*one),
      _ => BaseRef::Several {
        candidates: live,
        outside: Vec::new(),
      },
    }
  }

  fn resolve(&self, base: &str) -> BaseRef {
    let from = self.from;
    let types = self.types;
    let file = types[from].file;
    let lang = types[from].lang;
    let base = if matches!(lang, "java" | "csharp" | "cpp") {
      crate::type_reference::without_block_comments(base)
    } else {
      Cow::Borrowed(base)
    };
    let base = self.imports.base_spelling(file, &base);
    let mut reference = TypeReference::parse(base);
    if lang == "rust" {
      if let Some(anchor) = Anchor::resolve(
        types[from].rust_module.as_deref(),
        &types[from].package,
        &mut reference.segments,
      ) {
        let Some(root) = anchor.root() else {
          return BaseRef::None;
        };
        reference.arities = vec![0; reference.segments.len()];
        let mut live = self.candidates(&reference);
        live.retain(|&c| anchor.matches(&types[c], &reference.segments));
        return self.finish(
          live,
          Spelling {
            reference,
            lang,
            module: Some(root.to_owned()),
          },
        );
      }
    }
    let segments = &reference.segments;
    let Some(simple) = segments.last() else {
      return BaseRef::None;
    };
    let qualified = segments.len() > 1;
    let file_imports = self.imports.all(file);
    let visible =
      self
        .imports
        .visible_from(&file_imports, file, types[from].decl, &types[from].package);
    let php_global = lang == "php" && base.trim_start().starts_with('\\');
    let php_relative = lang == "php"
      && segments
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("namespace"));
    let spelling = Spelling {
      reference: reference.clone(),
      lang,
      module: None,
    };
    if let HierarchyImports::Cpp { aliases, .. } = &self.imports.results[file].hierarchy_imports {
      let scope = types[from]
        .owner
        .map_or(types[from].package.as_str(), |i| types[i].qname.as_str());
      let known = |head: &[String], at| {
        let qname = head.join(".");
        types.iter().any(|entry| {
          entry.lang == "cpp"
            && (entry.file != file || entry.decl.start_byte < at)
            && (entry.qname == qname || _encloses(&qname, &entry.qname))
        })
      };
      if let Some(reference) =
        cpp_aliases::expand(aliases, base, scope, types[from].decl.start_byte, known)
      {
        let qname = reference.segments.join(".");
        let mut live = self.candidates(&reference);
        live.retain(|&c| types[c].qname == qname);
        return self.finish(
          live,
          Spelling {
            reference,
            ..spelling
          },
        );
      }
    }
    if matches!(lang, "cpp" | "ruby") && base.trim_start().starts_with("::") {
      let qname = reference.segments.join(".");
      let mut live = self.candidates(&reference);
      live.retain(|&c| types[c].qname == qname);
      return self.finish(live, spelling);
    }
    if lang == "csharp" {
      if let Some(path) = _csharp_global(base) {
        return self.csharp_absolute(TypeReference::parse(path), spelling);
      }
      return self.resolve_csharp(&visible, spelling, base);
    }
    if lang == "java" && qualified {
      return self.java_qualified(&visible, spelling);
    }
    let mut live = self.candidates(&reference);
    if !php_global && !php_relative {
      if !qualified {
        let members = if lang == "java" {
          self.inherited_lexical_member(simple, 0)
        } else {
          _lexical_member(types, &live, from)
        };
        if let Some(members) = members {
          return self.finish(members, spelling);
        }
      }
      if let Some(bound) = self.bound(visible.iter(), &reference) {
        return bound;
      }
    }

    if lang == "php" {
      let mut path = Vec::new();
      if !php_global {
        path.extend(_type_ref_segments(&types[from].package));
      }
      path.extend_from_slice(&segments[usize::from(php_relative)..]);
      let qname = path.join(".");
      live.retain(|&c| types[c].qname == qname);
      return self.finish(
        live,
        Spelling {
          reference: TypeReference::parse(&qname),
          ..spelling
        },
      );
    }
    if lang == "java" {
      return self.java_unqualified(live, &visible, spelling);
    }
    if qualified {
      live.retain(|&c| _qualifiers_agree(&types[c], segments));
      if _module_is_a_file(lang) || live.len() <= 1 {
        return self.finish(live, spelling);
      }
    }
    let in_scope = |c: &usize| qualified || types[*c].owner.is_none();
    if live.len() == 1 && in_scope(&live[0]) {
      return self.finish(live, spelling);
    }

    // 2. Declared in the same file — and, where a namespace rather than the
    //    file is the scope, in the same namespace. A C#, C++ or PHP file may
    //    hold several namespaces, and a type in one of them is not in scope
    //    in another just because the two share a file: preferring it sent
    //    `namespace B { class Child : Base }` to the `A.Base` beside it
    //    rather than to the `B.Base` in another file.
    let package = &types[from].package;
    let file_is_not_a_scope = _namespace_is_the_scope(lang);
    _narrow(&mut live, |c| {
      in_scope(c)
        && types[*c].file == file
        && (!file_is_not_a_scope || &types[*c].package == package)
    });

    // 3. Named by an explicit single-type import. This outranks the
    //    referring file's own package, and has to: `org.postgresql.jdbc.codec`
    //    declares `TextCodec` and its members still import
    //    `org.postgresql.api.codec.TextCodec`, which is the one they mean
    //    (JLS 6.4.1 — a single-type import shadows a type of the same name
    //    from the compilation unit's package).
    if !qualified {
      _narrow(&mut live, |c| {
        _imported(&types[*c], &visible, simple, false)
      });
    }

    // 4. Declared in the same package — Java's own rule, and Kotlin's. C#
    //    and C++ go on outward through the enclosing namespaces, innermost
    //    first and the global namespace last, so in `namespace A.B` an
    //    `A.Base` outranks an unrelated `C.Base`. A file with no package
    //    clause has none, and an empty package must not merge every such
    //    file into one scope.
    if !package.is_empty() {
      let depth = |c: &usize| {
        if !in_scope(c) {
          return None;
        }
        let p = &types[*c].package;
        let enclosing = _namespaces_nest(lang) && (p.is_empty() || _encloses(p, package));
        (p == package || enclosing).then(|| p.split('.').filter(|s| !s.is_empty()).count())
      };
      if let Some(innermost) = live.iter().filter_map(depth).max() {
        _narrow(&mut live, |c| depth(c) == Some(innermost));
      }
    }

    // 5. Named by an on-demand import (`import a.b.*`), which ranks below
    //    the file's own package for the same reason it does in the language.
    if !qualified {
      let on_demand: Vec<_> = live
        .iter()
        .copied()
        .filter(|&c| _imported(&types[c], &visible, simple, true))
        .collect();
      if !on_demand.is_empty() {
        return self.finish(on_demand, spelling);
      }
      live.retain(in_scope);
    }

    self.finish(live, spelling)
  }

  fn java_unqualified(
    &self,
    mut candidates: Vec<usize>,
    visible: &[FileImport],
    spelling: Spelling,
  ) -> BaseRef {
    let package = &self.types[self.from].package;
    let local: Vec<_> = candidates
      .iter()
      .copied()
      .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == *package)
      .collect();
    if !local.is_empty() {
      return self.finish(local, spelling);
    }

    let mut imported: Vec<_> = candidates
      .iter()
      .copied()
      .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == "java.lang")
      .collect();
    let mut outside = Vec::new();
    for directive in visible.iter().filter(|i| i.binds == Bind::OnDemand) {
      let mut path = directive.segments.clone();
      path.extend_from_slice(&spelling.reference.segments);
      let spelling = Spelling {
        reference: TypeReference {
          arities: vec![0; path.len()],
          segments: path,
        },
        ..spelling.clone()
      };
      match self.absolute_type(spelling) {
        BaseRef::One(candidate) => imported.push(candidate),
        BaseRef::Several { candidates, .. } => imported.extend(candidates),
        BaseRef::External(path) if !outside.contains(&path) => outside.push(path),
        _ => {}
      }
    }
    imported.sort_unstable();
    imported.dedup();
    if !imported.is_empty() {
      return self.finish(imported, spelling);
    }
    match outside.len() {
      1 => return BaseRef::External(outside.pop().unwrap()),
      2.. => {
        return BaseRef::Several {
          candidates: Vec::new(),
          outside,
        }
      }
      _ => {}
    }
    candidates.retain(|&c| self.types[c].owner.is_none());
    if candidates.len() > 1 {
      return self.finish(candidates, spelling);
    }
    BaseRef::External(spelling)
  }

  fn java_qualified(&self, visible: &[FileImport], spelling: Spelling) -> BaseRef {
    let head = &spelling.reference.segments[0];
    if let Some(members) = self.inherited_lexical_member(head, 0) {
      return self.nested_type(members, spelling);
    }
    if let Some(bound) = self.bound(visible.iter(), &spelling.reference) {
      return bound;
    }
    let candidates = _candidates_for(self.types, self.index, self.from, head);
    let package = &self.types[self.from].package;
    let local: Vec<_> = candidates
      .into_iter()
      .filter(|&c| self.types[c].owner.is_none() && self.types[c].package == *package)
      .collect();
    if !local.is_empty() {
      return self.nested_type(local, spelling);
    }
    self.absolute_type(spelling)
  }

  fn csharp_absolute(&self, path: TypeReference, mut spelling: Spelling) -> BaseRef {
    spelling.reference = path;
    self.absolute_type(spelling)
  }

  fn absolute_type(&self, mut spelling: Spelling) -> BaseRef {
    let reference = &spelling.reference;
    for (offset, segment) in reference.segments.iter().enumerate() {
      let qname = reference.segments[..=offset].join(".");
      let heads: Vec<_> = _candidates_for(self.types, self.index, self.from, segment)
        .into_iter()
        .filter(|&c| {
          let t = &self.types[c];
          t.owner.is_none()
            && t.qname == qname
            && (t.lang != "csharp" || t.type_parameter_count == reference.arities[offset])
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

  fn inherited_lexical_member(&self, name: &str, arity: usize) -> Option<Vec<usize>> {
    std::iter::successors(self.types[self.from].owner, |&owner| {
      self.types[owner].owner
    })
    .map(|owner| {
      let mut members = self.member_types(owner, name, arity);
      members.retain(|&member| member != self.types[self.from].identity);
      members
    })
    .find(|members| !members.is_empty())
  }

  fn member_types(&self, start: usize, name: &str, arity: usize) -> Vec<usize> {
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![(start, true)];
    let package = &self.types[start].package;
    while let Some((owner, same_package)) = pending.pop() {
      if !seen.insert((owner, same_package)) {
        continue;
      }
      let direct = self.index.get(name).into_iter().flatten().filter_map(|&i| {
        let t = &self.types[i];
        let accessible = owner == start
          || t.lang != "java"
          || match t.decl.visibility.as_str() {
            "private" => false,
            "internal" => same_package,
            _ => true,
          };
        (t.owner == Some(owner)
          && accessible
          && (t.lang != "csharp" || t.type_parameter_count == arity))
          .then_some(t.identity)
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
    for &part in &self.index[&name] {
      if self.types[part].identity != owner {
        continue;
      }
      let lookup = Lookup {
        from: part,
        ..*self
      };
      for base in &self.types[part].decl.bases {
        if let BaseRef::One(parent) = lookup.resolve(base) {
          parents.push(self.types[parent].identity);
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
    _nearest_source_root(self.types, self.from, &reference.segments[..1], &mut heads);
    for h in &mut heads {
      *h = self.types[*h].identity;
    }
    heads.sort_unstable();
    heads.dedup();
    let tied = heads.len() > 1;
    let mut candidates = Vec::new();
    let mut outside = Vec::new();
    for head in heads {
      let mut parents = vec![head];
      for (name, &arity) in reference.segments.iter().zip(&reference.arities).skip(1) {
        parents = parents
          .into_iter()
          .flat_map(|owner| self.member_types(owner, name, arity))
          .collect();
        parents.sort_unstable();
        parents.dedup();
      }
      if parents.is_empty() {
        let mut path = TypeReference::parse(&self.types[head].qname);
        for (arity, i) in path
          .arities
          .iter_mut()
          .rev()
          .zip(std::iter::successors(Some(head), |&i| self.types[i].owner))
        {
          *arity = self.types[i].type_parameter_count;
        }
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
    if tied {
      BaseRef::Several {
        candidates,
        outside,
      }
    } else {
      self.finish(candidates, outside.pop().unwrap_or(spelling))
    }
  }

  /// Expand the innermost bindings of the head, keeping every meaning at that scope.
  fn bound<'a>(
    &self,
    visible: impl Iterator<Item = &'a FileImport>,
    reference: &TypeReference,
  ) -> Option<BaseRef> {
    let head = reference.segments.first()?;
    let mut bindings = visible
      .filter(|i| matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if n == head))
      .peekable();
    let scope = bindings.peek()?.scope_span;
    let mut candidates = Vec::new();
    let mut external = Vec::new();
    let mut module_only = false;
    for binding in bindings.take_while(|i| i.scope_span == scope) {
      let rest = &reference.segments[1..];
      if matches!(binding.rust_anchor, Some(Anchor::Invalid))
        || rest.is_empty() && matches!(binding.binds, Bind::ModuleName(_))
      {
        module_only = true;
        continue;
      }
      let mut path = reference.through(binding);
      if matches!(binding.binds, Bind::ModuleName(_))
        && rest.first().is_some_and(|name| name == "default")
      {
        path.segments[binding.segments.len()] = self
          .imports
          .ts_default_name(binding.resolved.as_ref().and_then(ImportModule::path))
          .to_owned();
      }
      let mut live = self.candidates(&path);
      live.retain(|&c| {
        let entry = &self.types[c];
        if let Some(ImportModule::Script { file, prefix_len }) = &binding.resolved {
          file.as_deref().is_some_and(|selected| {
            self.imports.ts_modules.identity(entry.path) == selected
              && entry
                .qname
                .split('.')
                .eq(path.segments[*prefix_len..].iter().map(String::as_str))
          })
        } else {
          _matches_import_path(entry, binding, &path.segments)
        }
      });
      let spelling = Spelling {
        reference: path,
        lang: self.types[self.from].lang,
        module: binding
          .rust_anchor
          .as_ref()
          .and_then(Anchor::root)
          .map(Path::to_owned)
          .or_else(|| {
            binding
              .resolved
              .as_ref()
              .and_then(ImportModule::path)
              .map(Path::to_owned)
          }),
      };
      let resolved = if spelling.lang == "java" {
        self.absolute_type(spelling)
      } else {
        self.finish(live, spelling)
      };
      match resolved {
        BaseRef::One(one) => candidates.push(one),
        BaseRef::Several {
          candidates: more,
          outside,
        } => {
          candidates.extend(more);
          external.extend(outside);
        }
        BaseRef::External(path) if !external.contains(&path) => external.push(path),
        _ => {}
      }
    }
    candidates.sort_unstable();
    candidates.dedup();
    Some(match (candidates.as_slice(), external.len(), module_only) {
      ([one], 0, false) => BaseRef::One(*one),
      ([], 1, false) => BaseRef::External(external.pop().unwrap()),
      ([], 0, _) => BaseRef::None,
      _ => BaseRef::Several {
        candidates,
        outside: external,
      },
    })
  }
}

fn _lexical_member(
  types: &[TypeEntry<'_>],
  candidates: &[usize],
  from: usize,
) -> Option<Vec<usize>> {
  let mut owner = types[from].owner;
  while let Some(scope) = owner {
    let members: Vec<_> = candidates
      .iter()
      .copied()
      .filter(|&c| types[c].owner == Some(scope))
      .collect();
    if !members.is_empty() {
      return Some(members);
    }
    owner = types[scope].owner;
  }
  None
}

fn _imported(t: &TypeEntry<'_>, imports: &[FileImport], simple: &str, on_demand: bool) -> bool {
  imports.iter().any(|i| {
    let applies = match &i.binds {
      Bind::OnDemand => on_demand,
      Bind::Module => !on_demand,
      Bind::ModuleName(_) => false,
      Bind::Name(_) => false,
    };
    applies && _import_names(t, i, simple)
  })
}

/// Keep the candidates `keep` accepts, unless it accepts none — a rule that
/// rejects everything has nothing to say about which candidate is meant.
fn _narrow(live: &mut Vec<usize>, keep: impl Fn(&usize) -> bool) {
  if live.len() > 1 && live.iter().any(&keep) {
    live.retain(keep);
  }
}

/// The declarations a target names. An unqualified target names every
/// declaration of that simple name — the answer then covers all of them and
/// says so. A qualified one names only what the qualifier fits, and fitting
/// nothing is a rejected query rather than an answer for everything:
/// `implements nosuch.pkg.Widget` must not quietly answer for `a.b.Widget`.
fn _resolve_target(
  types: &[TypeEntry<'_>],
  candidates: &[usize],
  target: &TypeReference,
) -> Vec<usize> {
  candidates
    .iter()
    .copied()
    .filter(|&c| {
      target.matches_declaration(types, c, true)
        && (target.segments.len() < 2 || _qualifiers_agree(&types[c], &target.segments))
    })
    .collect()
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
/// Either name can be the longer one. A Java qname is absolute, so
/// `jdbc.codec.TextCodec` is checked as a suffix of it. A Rust or Python
/// declaration knows no package, so `crate::net::Client` is longer than the
/// qname `Client`, and the segments the qname does not account for have to
/// show up in the path of the file that declares it — otherwise every
/// invented qualifier would match every bare name.
///
/// Rust paths rooted in `crate` identify a logical module. In C# the reserved
/// prefix `global::` starts the namespace path.
fn _qualifiers_agree(t: &TypeEntry<'_>, segments: &[String]) -> bool {
  if t.lang == "rust" && segments.first().is_some_and(|s| s == "crate") {
    return t
      .rust_module
      .as_deref()
      .is_some_and(|m| m.declares(segments, &t.qname));
  }
  let have: Vec<&str> = t.qname.split('.').collect();
  if have.len() >= segments.len() {
    return have[have.len() - segments.len()..]
      .iter()
      .zip(segments)
      .all(|(a, b)| a == b);
  }
  if t.lang == "java" {
    return false;
  }
  let (extra, tail) = segments.split_at(segments.len() - have.len());
  if !tail.iter().zip(&have).all(|(a, b)| a == b) {
    return false;
  }
  let extra = if t.lang == "csharp" && extra.first().is_some_and(|s| s == "global") {
    &extra[1..]
  } else {
    extra
  };
  let mut path = _path_segments(t.path);
  if _directory_module(t) {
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

/// Does `qname` end with the segments the reference spelled out? A bare
/// reference (one segment) matches everything, so callers apply this only
/// as a narrowing.

/// Append `name` to the qualified name it sits under, in the one spelling
/// every rule here compares against: dot-separated segments.
///
/// `name` arrives as its language spells it, and two languages spell a
/// namespace with more than one segment in a single declaration — PHP's
/// `namespace App\Base` and C++17's `namespace A::B`. Keeping that
/// spelling left the declaration one segment where a reference to it split
/// into three, so `_qualifiers_agree` could never agree and the edge
/// disappeared without even being reported as ambiguous. Splitting on the
/// same separators as a type reference is what puts both sides in one
/// alphabet; it also drops the generic arguments a declared name may carry,
/// which is what the name index already does to its keys.
fn _join_dot(prefix: &str, name: &str) -> String {
  let name = _type_ref_segments(name).join(".");
  match (prefix.is_empty(), name.is_empty()) {
    (true, _) => name,
    (_, true) => prefix.to_string(),
    _ => format!("{}.{}", prefix, name),
  }
}

/// Could `imp`, written in the referring file, be naming `t`?
///
/// The comparison is against whatever the declaration knows about itself. A
/// declaration inside a namespace knows its qualified name, and the spec
/// has to agree with it — `import org.postgresql.api.codec.TextCodec` does
/// not name `org.postgresql.jdbc.codec.TextCodec`, and a looser check that
/// let a shared directory segment count was how the wrong one got picked. A
/// declaration in a language whose module is a file (Python, TypeScript)
/// knows no namespace, so the spec is matched against the file instead.
fn _import_names(t: &TypeEntry<'_>, imp: &FileImport, simple: &str) -> bool {
  // The path the import spells out, extended to the type it would name:
  // `import a.b.*` and `import { Foo } from './a'` both stop short of it.
  // A specifier that already ends at the item needs nothing appended; one
  // that names a module (`from './base'`) does. The test is whether the
  // specifier's own last segment is the item, not whether the import binds
  // that name — a rename binds `Alias` while still spelling out `a.b.Base`.
  let mut full = imp.segments.clone();
  let ends_at_item =
    matches!(&imp.binds, Bind::Name(_)) && full.last().map(String::as_str) == Some(simple);
  if !ends_at_item {
    full.push(simple.to_string());
  }

  _matches_import_path(t, imp, &full)
}

fn _matches_import_path(t: &TypeEntry<'_>, imp: &FileImport, full: &[String]) -> bool {
  if imp.csharp_global {
    return t.qname == full.join(".");
  }
  if let Some(anchor) = &imp.rust_anchor {
    return anchor.matches(t, full);
  }
  if let Some(ImportModule::Relative { root, prefix_len }) = &imp.resolved {
    // The relative module pins a file. The rest names the exported type
    // or, for Python's `from . import submodule`, the submodule and type.
    let expected = full[*prefix_len..]
      .iter()
      .fold(root.clone(), |p, segment| p.join(segment));
    let path = crate::file_filter::file_identity(t.path);
    let module = if _directory_module(t) {
      path.parent().unwrap_or(&path).to_owned()
    } else {
      path.with_extension("")
    };
    return t
      .qname
      .split('.')
      .fold(module, |p, segment| p.join(segment))
      == expected;
  }
  if matches!(t.lang, "java" | "kotlin" | "php") {
    return t.qname == full.join(".");
  }
  _qualifiers_agree(t, full)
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
  /// both the imported name and the remaining nested types.
  fn through(&self, binding: &FileImport) -> Self {
    let mut segments = binding.segments.clone();
    segments.extend(self.segments.iter().skip(1).cloned());
    let mut arities = binding.csharp_arities.clone();
    arities.resize(binding.segments.len(), 0);
    arities.extend(self.arities.iter().skip(1).copied());
    Self { segments, arities }
  }

  /// A C# source reference specifies arity on every type it names. A query
  /// that omits type arguments on its final name searches all its arities.
  fn matches_declaration(&self, types: &[TypeEntry<'_>], candidate: usize, query: bool) -> bool {
    if types[candidate].lang != "csharp" {
      return true;
    }
    let owners = std::iter::successors(Some(candidate), |&i| types[i].owner)
      .map(|i| types[i].type_parameter_count)
      .chain(std::iter::repeat(0));
    self
      .arities
      .iter()
      .rev()
      .zip(owners)
      .enumerate()
      .all(|(depth, (&written, declared))| {
        (query && depth == 0 && written == 0) || written == declared
      })
  }

  fn matches_spelling(&self, reference: &Self, lang: &str) -> bool {
    lang != "csharp"
      || self
        .arities
        .iter()
        .rev()
        .zip(reference.arities.iter().rev())
        .enumerate()
        .all(|(depth, (&target, &written))| (depth == 0 && target == 0) || target == written)
  }
}

fn _type_ref_segments(name: &str) -> Vec<String> {
  TypeReference::parse(name).segments
}

fn _impl_match(path: &Path, d: &Declaration, via: Vec<String>) -> ImplMatch {
  ImplMatch {
    path: path.to_string_lossy().to_string(),
    start_line: d.start_line,
    kind: d.kind.to_string(),
    name: d.name.clone(),
    via,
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
