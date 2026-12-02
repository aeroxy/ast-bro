//! `implements` — the transitive subtype closure of a type.
//!
//! The hard part is not the walk but the edges: a supertype reference is
//! written as a name, and a name can be declared in more than one package.
//! Matching those by simple name merges the declarations, and every subtype
//! of one is then reported as a subtype of the other. `_resolve_base` pins a
//! reference to a single declaration where the source says which one is
//! meant, and reports the reference instead of guessing where it does not.
//!
//! Shared by the CLI and the MCP tool so the two cannot drift.

use crate::core::{Declaration, DeclarationKind, ParseResult, JSON_SCHEMA_IMPLEMENTS};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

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

/// A supertype reference that could mean more than one type, where at
/// least one of the declarations it could mean is inside the answer. The
/// edge is dropped rather than guessed, and a dropped edge is reported for
/// the same reason a `--limit` or `--depth` cutoff is.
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
  /// File holding the declaration, with `/` between components on every
  /// platform.
  pub path: String,
  pub start_line: usize,
}

fn _candidate(t: &TypeEntry<'_>) -> BaseCandidate {
  BaseCandidate {
    qname: t.qname.clone(),
    path: crate::project_root::posix_display(t.path),
    start_line: t.decl.start_line,
  }
}

impl std::fmt::Display for BaseCandidate {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "{} ({}:{})", self.qname, self.path, self.start_line)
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
  /// Whether the target resolved to at least one declaration in the walk.
  /// Separate from `matches` being empty, which is a legitimate answer.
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
  let types = _collect_types(results);
  let index = _name_index(&types);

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
  roots.sort_unstable();

  // Resolve every supertype reference once, up front: which declaration it
  // means does not depend on which parent we happen to be expanding.
  let mut edges: Vec<Vec<usize>> = vec![Vec::new(); types.len()];
  let mut unpinned: Vec<(usize, &str, Vec<usize>, bool)> = Vec::new();
  let mut external = Vec::new();
  let imports = ImportIndex::new(results);
  for (i, t) in types.iter().enumerate() {
    for b in &t.decl.bases {
      match _resolve_base(&imports, &types, &index, i, b) {
        BaseRef::One(target) => edges[target].push(i),
        BaseRef::Several {
          candidates,
          outside,
        } => unpinned.push((i, b.as_str(), candidates, outside)),
        BaseRef::None => external.push((i, b)),
      }
    }
  }
  // A reference to a `partial` type resolves to one of its parts, while a
  // base clause sits on whichever part wrote it. Every part therefore
  // carries the subtypes of all of them, so the walk finds the same
  // subtypes whichever part it reaches.
  for parts in _parts_of_one_type(&types) {
    let mut all: Vec<usize> = parts
      .iter()
      .flat_map(|&p| edges[p].iter().copied())
      .collect();
    all.sort_unstable();
    all.dedup();
    for &p in &parts {
      edges[p] = all.clone();
    }
  }

  // Direct subtypes. When the target resolved, they are the references
  // that resolved to it. When it did not, the supertype is outside the
  // walk — `implements Runnable` over an application tree names the JDK's
  // — and the references that spell that name are the answer.
  //
  // How much a reference has to spell depends on what the walk can say.
  // Where no declaration carries the name, a bare `implements Runnable`
  // can mean nothing else, so it counts. Where the walk *does* declare
  // the name and the qualifier rejected every declaration, a bare
  // reference most likely means one of those declarations, and only a
  // reference whose own qualifier agrees is evidence for the target: that
  // is what keeps `implements no.such.TextCodec` a rejection while
  // `implements java.lang.Runnable` still answers next to an unrelated
  // `mylib.Runnable`.
  let direct: Vec<usize> = if roots.is_empty() {
    let need_qualifier = declared.is_some();
    let mut found: Vec<_> = external
      .into_iter()
      .filter_map(|(i, base)| {
        let spelled = _spelled_reference(&imports, &types, i, base, &target_simple)?;
        _names_external_target(&spelled, target_segments, need_qualifier).then_some(i)
      })
      .collect();
    found.dedup();
    found
  } else {
    let mut v: Vec<usize> = roots
      .iter()
      .flat_map(|&r| edges[r].iter().copied())
      .collect();
    v.sort_unstable();
    v.dedup();
    v
  };
  // Which roots each direct subtype came from, so the walk can keep a type
  // out of its own answer. Every one of them, not the first: a subtype two
  // roots both name is two branches of the walk, and past a cycle they do
  // not see the same nodes. A target the walk does not declare has no root
  // to come from, and `usize::MAX` is an index no type has.
  let origins_of = |d: usize| -> Vec<usize> {
    let out: Vec<usize> = roots
      .iter()
      .copied()
      .filter(|&r| edges[r].contains(&d))
      .collect();
    if out.is_empty() {
      vec![usize::MAX]
    } else {
      out
    }
  };

  let external_spellings = if roots.is_empty() {
    _external_spellings(&imports, &types, &target_simple, &direct)
  } else {
    Vec::new()
  };

  let mut closure: Vec<(usize, Vec<String>)> = Vec::new();
  // Nothing is visited before the walk starts, roots included: a bare
  // target that several declarations answer for can hold one that inherits
  // from another — `b.Base extends a.Base` — and that one is an answer to
  // the query as much as any other subtype is. Seeding the visited set with
  // the roots deleted it, while the note beside the answer went on claiming
  // to cover every declaration the name matched.
  //
  // What a type must not be is its own subtype, and the seeded set was what
  // enforced that. It is not a self-edge — `_candidates_for` already refuses
  // one — but a cycle: `class A extends B` beside `class B extends A` walks
  // out of `A` and back into it, and `implements A` reported `class A [via
  // B]`. Each branch of the walk therefore carries the root it started
  // from, which is the only thing it may not arrive at.
  //
  // Which makes the visited set per branch rather than shared. A type two
  // roots both reach is one answer, but it is two branches, and stopping
  // the second at the shared node would leave whatever lies past it
  // reachable only through the origin the first branch may not return to.
  // The closure dedupes on its own, so a node still appears once, under the
  // first chain that found it.
  let mut seen: HashSet<(usize, usize)> = HashSet::new();
  let mut in_closure: HashSet<usize> = HashSet::new();
  // A direct subtype carries no chain; every hop past it appends the type
  // it came through, and the renderer shows the last one.
  let mut frontier: Vec<(usize, usize, Vec<String>)> = Vec::new();
  for d in direct {
    for origin in origins_of(d) {
      if d == origin || !seen.insert((origin, d)) {
        continue;
      }
      if in_closure.insert(d) {
        closure.push((d, Vec::new()));
      }
      frontier.push((origin, d, Vec::new()));
    }
  }
  while transitive && !frontier.is_empty() {
    let mut next = Vec::new();
    for (origin, parent, via) in frontier {
      for &child in &edges[parent] {
        if child == origin || !seen.insert((origin, child)) {
          continue;
        }
        let mut chain = via.clone();
        chain.push(types[parent].decl.name.clone());
        if in_closure.insert(child) {
          closure.push((child, chain.clone()));
        }
        next.push((origin, child, chain));
      }
    }
    frontier = next;
  }

  let matches = closure
    .iter()
    .map(|(i, via)| _impl_match(types[*i].path, types[*i].decl, via.clone()))
    .collect();

  // An unpinned reference is only worth reporting when pinning it the
  // other way would have grown the answer: one of its candidates is in the
  // answer and the subtype is not there already. Everything else is a
  // collision somewhere else in the repository, which this query is not
  // about.
  //
  // The answer is the closure plus the roots, which the walk no longer
  // visits on its own. What a candidate has to be, though, depends on how
  // deep this answer goes: with `--direct` a reference pinned to anything
  // but a root would have made the referring type a *transitive* subtype,
  // which this answer does not report at all, so reporting it asks the
  // reader to disambiguate something that cannot change what they see.
  let in_answer: HashSet<usize> = in_closure
    .iter()
    .copied()
    .chain(roots.iter().copied())
    .collect();
  let could_grow: HashSet<usize> = if transitive {
    in_answer.clone()
  } else {
    roots.iter().copied().collect()
  };
  let mut ambiguous: Vec<AmbiguousBase> = unpinned
    .into_iter()
    .filter(|(subtype, _, cands, _)| {
      !in_answer.contains(subtype) && cands.iter().any(|c| could_grow.contains(c))
    })
    .map(|(subtype, base, cands, outside)| {
      let t = &types[subtype];
      let mut candidates: Vec<BaseCandidate> =
        cands.iter().map(|&c| _candidate(&types[c])).collect();
      candidates.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
      AmbiguousBase {
        path: crate::project_root::posix_display(t.path),
        start_line: t.decl.start_line,
        name: t.decl.name.clone(),
        base: base.to_string(),
        candidates,
        outside_walk: outside,
      }
    })
    .collect();
  ambiguous.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));

  let target_candidates = if roots.len() > 1 && _one_type(&types, &roots).is_none() {
    roots.iter().map(|&r| _candidate(&types[r])).collect()
  } else {
    Vec::new()
  };

  ImplementsReport {
    matches,
    ambiguous,
    target_candidates,
    target_found: !roots.is_empty(),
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
  report.target_found || (_type_ref_segments(target).len() < 2 && _declares_type(results, target))
}

/// The qualifications an `implements` answer carries, one line each and
/// already prefixed with `# note:`. Written once so the CLI (which sends
/// them to stderr) and MCP (which prepends them to the body, having one
/// channel) cannot word the same caveat two ways.
pub fn implements_notes(report: &ImplementsReport, target: &str) -> Vec<String> {
  let mut out = Vec::new();
  if !report.external_spellings.is_empty() {
    out.push(format!(
      "# note: '{}' is not declared in the given path(s) and is written {} \
             different ways there ({}); the answer covers all of them. Qualify the target \
             to pick one.",
      target,
      report.external_spellings.len(),
      report.external_spellings.join(", ")
    ));
  }
  if !report.target_candidates.is_empty() {
    let distinct: HashSet<_> = report.target_candidates.iter().map(|c| &c.qname).collect();
    let hint = if distinct.len() == report.target_candidates.len() {
      "Qualify the target to pick one."
    } else {
      "Narrow the search paths to select a source root."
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
        a.path,
        a.start_line,
        a.name,
        a.base,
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
      out.push(format!(
        "#   … and {} more (the full list is in --json)",
        report.ambiguous.len() - shown
      ));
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

fn _collect_types(results: &[ParseResult]) -> Vec<TypeEntry<'_>> {
  let mut out = Vec::new();
  for (file, r) in results.iter().enumerate() {
    _collect_types_in(&r.declarations, r, file, "", None, &mut out);
  }
  if out.iter().any(_is_partial) {
    let mut projects = HashMap::new();
    for t in out.iter_mut().filter(|t| t.lang == "csharp") {
      if let Ok(path) = std::path::absolute(t.path) {
        if let Some(dir) = path.parent() {
          t.project = _csharp_project(dir, &mut projects);
        }
      }
    }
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
    if _is_partial(t) && t.project != CSharpProject::Several {
      let key = (t.project, owner, t.qname.clone(), t.type_parameter_count);
      t.identity = *partials.entry(key).or_insert(i);
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CSharpProject {
  NoManifest,
  One(usize),
  Several,
}

/// The closest project directory owns its descendants. Several project files
/// beside one another need MSBuild's compile items to tell their sources apart.
fn _csharp_project(dir: &Path, cache: &mut HashMap<PathBuf, CSharpProject>) -> CSharpProject {
  if let Some(project) = cache.get(dir) {
    return *project;
  }
  let manifest_count = std::fs::read_dir(dir)
    .map(|entries| {
      entries
        .filter_map(Result::ok)
        .filter(|entry| {
          let path = entry.path();
          path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))
            && path.is_file()
        })
        .take(2)
        .count()
    })
    .unwrap_or(0);
  let project = match manifest_count {
    0 => dir
      .parent()
      .filter(|_| !dir.join(".git").exists())
      .map_or(CSharpProject::NoManifest, |parent| {
        _csharp_project(parent, cache)
      }),
    1 => CSharpProject::One(cache.len()),
    _ => CSharpProject::Several,
  };
  cache.insert(dir.to_owned(), project);
  project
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
      .entry(_normalize_type_name(&t.decl.name))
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

/// One import statement, reduced to what a supertype reference needs from
/// it: the name it binds and the path it names.
#[derive(Clone)]
struct FileImport {
  binds: Bind,
  /// Segments of the imported path: `["org", "postgresql", "api",
  /// "codec", "TextCodec"]`, or `["helpers"]` for `from './helpers'`.
  segments: Vec<String>,
  csharp_arities: Vec<usize>,
  /// 1-indexed line the import was written on, which is what places it
  /// inside or outside a namespace body.
  line: u32,
  /// The file-relative module path and how many leading import segments it replaces.
  resolved: Option<(PathBuf, usize)>,
  /// How wide the scope this import serves is, in lines, filled in by
  /// [`ImportIndex::visible_from`] against the file it was read from. It
  /// orders two bindings of one name — the narrower shadows the wider —
  /// and, just as importantly, says when they *tie*: two imports at one
  /// scope are not ordered by anything the source states.
  scope_span: usize,
}

/// The imports of each walked file, extracted on demand and cached for the
/// life of one query, so a file is reparsed at most once however many
/// references consult it.
///
/// TypeScript and JavaScript use the adapter's named bindings. The other
/// languages share their extractor with the dependency graph.
struct ImportIndex<'a> {
  results: &'a [ParseResult],
  ts_defaults: HashMap<PathBuf, Option<&'a str>>,
  cache: RefCell<HashMap<usize, std::rc::Rc<Vec<FileImport>>>>,
}

impl<'a> ImportIndex<'a> {
  fn new(results: &'a [ParseResult]) -> Self {
    let mut ts_defaults = HashMap::new();
    for file in results.iter().filter(|file| file.language == "typescript") {
      let module = file.path.with_extension("");
      let directory = (module.file_name().and_then(|n| n.to_str()) == Some("index"))
        .then(|| module.parent())
        .flatten();
      for path in std::iter::once(module.as_path()).chain(directory) {
        ts_defaults
          .entry(path.to_owned())
          .and_modify(|name| *name = None)
          .or_insert(file.default_export.as_deref());
      }
    }
    Self {
      results,
      ts_defaults,
      cache: RefCell::new(HashMap::new()),
    }
  }

  fn ts_default_name(&self, module: &Option<(PathBuf, usize)>) -> &str {
    module
      .as_ref()
      .and_then(|(path, _)| self.ts_defaults.get(path))
      .copied()
      .flatten()
      .unwrap_or("default")
  }

  /// Can an import written at `import_line` be seen from `decl_line`?
  ///
  /// A C# `using X = …` inside `namespace A` is invisible in a sibling
  /// `namespace B`, and a Rust `use … as …` inside a `mod` block is
  /// invisible outside it. The extractor reports one flat list per file
  /// with no scope attached, but the scope is recoverable: an import
  /// inside a namespace's line range serves only declarations in that
  /// range, and one outside every namespace serves the whole file.
  fn visible_at(&self, file: usize, import_line: u32, decl_line: usize) -> bool {
    match _innermost_namespace(&self.results[file].declarations, import_line as usize) {
      Some((start, end)) => decl_line >= start && decl_line <= end,
      None => true,
    }
  }

  /// How wide the scope an import written at `import_line` serves is, in
  /// lines.
  ///
  /// The whole file is the widest there is. The span orders two visible
  /// bindings of one name, which is a question visibility alone cannot
  /// answer: a `using Base = B.Root` inside
  /// `namespace N` and a file-scope `using Base = A.Root` are both visible
  /// to a class in `N`, and the language says the narrower one is the one
  /// in force.
  fn scope_span(&self, file: usize, import_line: u32) -> usize {
    match _innermost_namespace(&self.results[file].declarations, import_line as usize) {
      Some((start, end)) => end.saturating_sub(start),
      None => usize::MAX,
    }
  }

  /// The dotted name of the namespace whose body holds `line` in `file`,
  /// or the empty string for the compilation unit itself.
  fn namespace_at(&self, file: usize, line: usize) -> String {
    _namespace_at(&self.results[file].declarations, line, "")
  }

  fn base_spelling<'b>(&'b self, file: usize, base: &'b str) -> &'b str {
    if let Some((object, property)) = base.split_once('.') {
      for binding in &self.results[file].object_properties {
        if binding.object == object && binding.property == property {
          return &binding.value;
        }
      }
    }
    base
  }

  /// The imports of `file` that a declaration at `line` can see, innermost
  /// scope first.
  ///
  /// This is the only way in. Scoping was a check applied at the call
  /// sites that remembered it, and three of five did not — an alias from
  /// one Rust `mod` expanded a qualifier in its sibling, and the
  /// out-of-walk path took a rename that was never in scope. Putting the
  /// filter inside the accessor leaves no call site able to forget.
  ///
  /// The order is part of the answer, for the same reason: where two
  /// visible imports bind one name, the inner one shadows the outer, so a
  /// caller that takes the first match takes the binding in force. Sorting
  /// is stable, so imports sharing a scope keep source order.
  fn visible_from(&self, file: usize, line: usize) -> Vec<FileImport> {
    let mut out: Vec<FileImport> = self
      .all(file)
      .iter()
      .filter(|i| self.visible_at(file, i.line, line))
      .map(|i| FileImport {
        scope_span: self.scope_span(file, i.line),
        ..i.clone()
      })
      .collect();
    out.sort_by_key(|i| i.scope_span);
    out
  }

  fn all(&self, file: usize) -> std::rc::Rc<Vec<FileImport>> {
    if let Some(hit) = self.cache.borrow().get(&file) {
      return hit.clone();
    }
    let path = &self.results[file].path;
    let lang = crate::deps::resolver::build::Lang::from_path(path);
    let entries = if matches!(
      lang,
      Some(
        crate::deps::resolver::build::Lang::TypeScript
          | crate::deps::resolver::build::Lang::Tsx
          | crate::deps::resolver::build::Lang::JavaScript
      )
    ) {
      self.results[file]
        .imports
        .iter()
        .map(|binding| {
          let mut segments = _module_segments(&binding.module);
          let resolved = _relative_module(&binding.module, path);
          let binds = if binding.is_default {
            segments.push(self.ts_default_name(&resolved).to_owned());
            Bind::Name(binding.local.clone())
          } else if let Some(item) = &binding.imported {
            segments.push(item.clone());
            Bind::Name(binding.local.clone())
          } else {
            Bind::ModuleName(binding.local.clone())
          };
          FileImport {
            binds,
            segments,
            csharp_arities: Vec::new(),
            resolved,
            line: binding.line,
            scope_span: usize::MAX,
          }
        })
        .collect()
    } else {
      lang
        .into_iter()
        .flat_map(|lang| crate::deps::extract::extract(path, lang))
        .map(|r| FileImport::from_raw(&r, path, lang))
        .collect()
    };
    let parsed: std::rc::Rc<Vec<FileImport>> = std::rc::Rc::new(entries);
    self.cache.borrow_mut().insert(file, parsed.clone());
    parsed
  }
}

impl FileImport {
  fn imported_type(&self) -> Option<&[String]> {
    matches!(&self.binds, Bind::Name(_)).then_some(self.segments.as_slice())
  }

  fn from_raw(
    raw: &crate::deps::extract::RawImport,
    from: &Path,
    lang: Option<crate::deps::resolver::build::Lang>,
  ) -> Self {
    use crate::deps::graph::ImportKind::{Glob, StarFrom};
    let path = raw.raw_path.as_deref().unwrap_or(&raw.spec);
    let (segments, csharp_arities) =
      if matches!(lang, Some(crate::deps::resolver::build::Lang::CSharp)) {
        let reference = TypeReference::parse(path);
        (reference.segments, reference.arities)
      } else {
        (_module_segments(path), Vec::new())
      };
    let binds = if matches!(raw.kind, Glob | StarFrom) {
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
      csharp_arities,
      binds,
      line: raw.line,
      resolved: _relative_module(module_spec, from),
      // Filled in per query by `ImportIndex::visible_from`, which is
      // the only place that knows the file the import was read from.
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
fn _relative_module(spec: &str, from: &Path) -> Option<(PathBuf, usize)> {
  if !spec.starts_with('.') {
    return None;
  }
  let mut dir = from.parent()?.to_path_buf();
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
  Some((dir, _module_segments(spec).len()))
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

/// The dotted name of the innermost namespace in `decls` whose body holds
/// `line`, `prefix` included.
fn _namespace_at(decls: &[Declaration], line: usize, prefix: &str) -> String {
  for d in decls {
    if d.kind != DeclarationKind::Namespace || line < d.start_line || line > d.end_line {
      continue;
    }
    return _namespace_at(&d.children, line, &_join_dot(prefix, &d.name));
  }
  prefix.to_string()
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
  /// Several, with nothing in the referring file to choose between them.
  /// Not an edge: guessing would attach the subtype to a hierarchy it has
  /// no relation to. `outside` is set when one of the meanings in
  /// competition is a type the walk does not declare, so `candidates` can
  /// hold a single declaration and still not be an answer.
  Several {
    candidates: Vec<usize>,
    outside: bool,
  },
  /// Nothing in the walk declares this name — an external supertype
  /// (`extends Exception`), which is the common case, not a problem.
  None,
}

/// Resolve the supertype reference `base`, written on the type at `from`.
///
/// An explicit binding identifies the type even when its declaration is outside the walk.
/// The remaining scope rules narrow declarations visible under the written name.
fn _resolve_base(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  index: &HashMap<String, Vec<usize>>,
  from: usize,
  base: &str,
) -> BaseRef {
  match _resolve_base_by_rules(imports, types, index, from, base) {
    BaseRef::Several {
      mut candidates,
      outside,
    } if !outside => {
      _nearest_source_root(imports, types, from, base, &mut candidates);
      if let Some(one) = _one_type(types, &candidates) {
        return BaseRef::One(one);
      }
      match candidates.as_slice() {
        [one] => BaseRef::One(*one),
        _ => BaseRef::Several {
          candidates,
          outside,
        },
      }
    }
    resolved => resolved,
  }
}

/// Keep the nearest copies of a qualified type declared in several source trees.
fn _nearest_source_root(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  from: usize,
  base: &str,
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
    let simple = _normalize_type_name(&first.decl.name);
    let Some(spelling) = _spelled_reference(imports, types, from, base, &simple) else {
      return;
    };
    if spelling.len() <= first.qname.split('.').count()
      || !candidates
        .iter()
        .all(|&i| _qualifiers_agree(&types[i], &spelling))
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

/// The declarations that [`_one_type`] counts as one type, as groups of two
/// or more.
fn _parts_of_one_type(types: &[TypeEntry<'_>]) -> Vec<Vec<usize>> {
  let mut parts = HashMap::new();
  for (i, t) in types.iter().enumerate() {
    if t.identity != i {
      parts
        .entry(t.identity)
        .or_insert_with(|| vec![t.identity])
        .push(i);
    }
  }
  parts.into_values().collect()
}

/// [`_resolve_base`] before declarations of one type are merged.
fn _resolve_base_by_rules(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  index: &HashMap<String, Vec<usize>>,
  from: usize,
  base: &str,
) -> BaseRef {
  let base = imports.base_spelling(types[from].file, base);
  let lang = types[from].lang;
  let file = types[from].file;
  let mut segments = _type_ref_segments(base);
  let qualified = segments.len() > 1;
  let visible = imports.visible_from(file, types[from].decl.start_line);
  if lang == "php" && segments.first().is_some_and(|s| s == "namespace") {
    // PHP's `namespace\Root` means "Root in this file's namespace", the
    // way `self::` does elsewhere. The keyword is reserved, so a leading
    // segment spelling it is never a real qualifier.
    segments.remove(0);
  }
  let expanded = if segments.len() > 1 {
    _expand_alias_qualifier(imports, &visible, &mut segments)
  } else {
    None
  };
  let simple = segments.last().cloned().unwrap_or_default();
  let mut live = _candidates_for(types, index, from, &simple);
  if !qualified {
    if let Some(member) = _lexical_member(types, &live, from) {
      return member;
    }
    if lang == "csharp" {
      return _resolve_csharp_simple_name(imports, types, index, &visible, live, from, &simple);
    }
    if let Some(bound) = _resolve_binding(&visible, types, index, from, &simple) {
      return bound;
    }
  }
  if live.is_empty() {
    return BaseRef::None;
  }

  // 1. The reference is qualified. This runs before the single-candidate
  //    shortcut below and has to: `implements java.lang.Runnable` written
  //    where the walk declares one unrelated `mylib.Runnable` names the
  //    JDK's, and handing it the only candidate would be the merge this
  //    resolver exists to stop, with no second candidate to make it
  //    visible.
  //
  // A module qualifier is matched against the declaration's file after
  // expanding any import of its leading segment.
  if segments.len() > 1 {
    if let Some(binding) = expanded {
      live.retain(|&c| _matches_import_path(&types[c], binding, &segments));
    } else {
      live.retain(|&c| _qualifiers_agree(&types[c], &segments));
    }
    if _module_is_a_file(lang) {
      return _resolved(live);
    }
    match live.len() {
      0 => return BaseRef::None,
      1 => return BaseRef::One(live[0]),
      _ => {}
    }
  }
  let in_scope = |c: &usize| qualified || types[*c].owner.is_none();
  if live.len() == 1 && in_scope(&live[0]) {
    return BaseRef::One(live[0]);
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
    in_scope(c) && types[*c].file == file && (!file_is_not_a_scope || &types[*c].package == package)
  });

  // 3. Named by an explicit single-type import. This outranks the
  //    referring file's own package, and has to: `org.postgresql.jdbc.codec`
  //    declares `TextCodec` and its members still import
  //    `org.postgresql.api.codec.TextCodec`, which is the one they mean
  //    (JLS 6.4.1 — a single-type import shadows a type of the same name
  //    from the compilation unit's package).
  if !qualified {
    _narrow(&mut live, |c| {
      _imported(&types[*c], &visible, &simple, false)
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
      .filter(|&c| _imported(&types[c], &visible, &simple, true))
      .collect();
    if !on_demand.is_empty() {
      return _resolved(on_demand);
    }
    live.retain(in_scope);
  }

  _resolved(live)
}

/// Resolve an unqualified C# type name the way the compiler does.
///
/// C# walks outward one namespace at a time, starting at the namespace that
/// holds the reference. At each level it looks first at the types that
/// namespace declares, then at the `using` directives written in that
/// namespace's body, and moves on only when neither names the type. The
/// compilation unit comes last: the global namespace's types, then the
/// file-scope `using` directives. So a type in an enclosing namespace
/// outranks a file-scope alias, while an alias written inside the
/// namespace body outranks that type, and a type in another file of the
/// same namespace outranks one beside the reference in an unrelated
/// namespace.
///
/// A reference that no level names falls back to whatever the walk
/// declares under the name, which covers a type made visible by something
/// the walk cannot see, such as a `global using` in another file.
fn _resolve_csharp_simple_name(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  index: &HashMap<String, Vec<usize>>,
  visible: &[FileImport],
  candidates: Vec<usize>,
  from: usize,
  simple: &str,
) -> BaseRef {
  let file = types[from].file;
  let mut level = Some(types[from].package.clone());
  while let Some(namespace) = level {
    let members: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| types[c].owner.is_none() && types[c].package == namespace)
      .collect();
    if !members.is_empty() {
      return _resolved(members);
    }
    let directives: Vec<&FileImport> = visible
      .iter()
      .filter(|i| imports.namespace_at(file, i.line as usize) == namespace)
      .collect();
    // An alias names one type, possibly under another name, and claims
    // the name whether or not the walk holds that type.
    let aliases: Vec<&&FileImport> = directives
      .iter()
      .filter(|i| matches!(&i.binds, Bind::Name(n) if n == simple))
      .collect();
    if !aliases.is_empty() {
      let mut live: Vec<usize> = Vec::new();
      for alias in &aliases {
        let Some(real) = alias.segments.last() else {
          continue;
        };
        live.extend(
          _candidates_for(types, index, from, real)
            .into_iter()
            .filter(|&c| _import_names(&types[c], alias, real)),
        );
      }
      live.sort_unstable();
      live.dedup();
      return _resolved(live);
    }
    let imported: Vec<usize> = candidates
      .iter()
      .copied()
      .filter(|&c| {
        directives
          .iter()
          .any(|i| i.binds == Bind::OnDemand && _import_names(&types[c], i, simple))
      })
      .collect();
    if !imported.is_empty() {
      return _resolved(imported);
    }
    level = (!namespace.is_empty()).then(|| {
      namespace
        .rsplit_once('.')
        .map_or(String::new(), |(outer, _)| outer.to_string())
    });
  }
  _resolved(
    candidates
      .into_iter()
      .filter(|&c| types[c].owner.is_none())
      .collect(),
  )
}

fn _lexical_member(types: &[TypeEntry<'_>], candidates: &[usize], from: usize) -> Option<BaseRef> {
  let mut owner = types[from].owner;
  while let Some(scope) = owner {
    let members: Vec<_> = candidates
      .iter()
      .copied()
      .filter(|&c| types[c].owner == Some(scope))
      .collect();
    if !members.is_empty() {
      return Some(_resolved(members));
    }
    owner = types[scope].owner;
  }
  None
}

fn _resolved(candidates: Vec<usize>) -> BaseRef {
  match candidates.as_slice() {
    [] => BaseRef::None,
    [one] => BaseRef::One(*one),
    _ => BaseRef::Several {
      candidates,
      outside: false,
    },
  }
}

fn _bindings<'a>(visible: &'a [FileImport], name: &str) -> Vec<&'a FileImport> {
  let mut named = visible
    .iter()
    .filter(|i| matches!(&i.binds, Bind::Name(n) | Bind::ModuleName(n) if n == name))
    .peekable();
  let Some(span) = named.peek().map(|i| i.scope_span) else {
    return Vec::new();
  };
  named.take_while(|i| i.scope_span == span).collect()
}

/// Resolve the innermost explicit imports of a bare reference, including imports from outside the walk.
fn _resolve_binding(
  visible: &[FileImport],
  types: &[TypeEntry<'_>],
  index: &HashMap<String, Vec<usize>>,
  from: usize,
  simple: &str,
) -> Option<BaseRef> {
  let at_scope = _bindings(visible, simple);
  if at_scope.is_empty() {
    return None;
  }
  let competing = at_scope.len() > 1;
  let mut live: Vec<usize> = Vec::new();
  // How many of the competing bindings found anything, which is what tells
  // agreement from ignorance when they leave one candidate between them.
  let mut considered = 0;
  let mut contributed = 0;
  for imp in at_scope {
    considered += 1;
    let Some(real) = imp.imported_type().and_then(|path| path.last()) else {
      continue;
    };
    let before = live.len();
    for c in _candidates_for(types, index, from, real) {
      if _import_names(&types[c], imp, real) {
        live.push(c);
      }
    }
    if live.len() > before {
      contributed += 1;
    }
  }
  live.sort_unstable();
  live.dedup();
  // Competing bindings that all land on one declaration agree, and that is
  // an answer. Landing on one because the others name something outside the
  // walk is not: which of them is in force is exactly what is unknown, so
  // the edge is dropped rather than handed to the survivor.
  let agreed = !competing || contributed == considered;
  match live.len() {
    0 => Some(BaseRef::None),
    1 if agreed => Some(BaseRef::One(live[0])),
    _ => Some(BaseRef::Several {
      candidates: live,
      outside: !agreed,
    }),
  }
}

/// Replace a leading qualifier segment that some import of the file binds
/// with the path that import spells out.
///
/// Two shapes need it, and they are the same operation. A module alias:
/// `using Api = Example.Other;` makes `Api.Base` mean
/// `Example.Other.Base`. And an ordinary import of an enclosing type:
/// `import org.example.TestClass` makes `TestClass.Nested.Sub` mean
/// `org.example.TestClass.Nested.Sub` — the partial spelling reads as a
/// trailing run of any same-shaped nesting until the head is expanded, so
/// two such types in different packages were reported as ambiguous when
/// the import had pinned one of them all along.
fn _expand_alias_qualifier<'a>(
  imports: &ImportIndex<'_>,
  visible: &'a [FileImport],
  segments: &mut Vec<String>,
) -> Option<&'a FileImport> {
  let head = &segments[0];
  let import = visible
    .iter()
    .find(|i| matches!(&i.binds, Bind::Name(name) | Bind::ModuleName(name) if name == head))?;
  if matches!(import.binds, Bind::ModuleName(_)) && segments[1] == "default" {
    segments[1] = imports.ts_default_name(&import.resolved).to_owned();
  }
  segments.splice(..1, import.segments.clone());
  Some(import)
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

/// Does the supertype reference `base` name a target the walk cannot see?
///
/// The simple names have to match, and two qualified spellings have to
/// agree: `implements java.lang.Runnable` is not answered by a class
/// extending `mylib.Runnable`. A bare reference matches a qualified target
/// and the other way round, since neither side contradicts the other.
fn _names_external_target(
  segments: &[String],
  target_segments: &[String],
  need_qualifier: bool,
) -> bool {
  if segments.len() < 2 {
    return !need_qualifier;
  }
  target_segments.len() < 2
    || _qualifier_matches(&segments.join("."), target_segments)
    || _qualifier_matches(&target_segments.join("."), segments)
}

/// The path an inheritance clause spells for `simple`, once the imports of
/// the file it was written in have had their say.
///
/// `None` means the clause is about some other type entirely.
///
/// A named import supplies the path for a bare reference; an import of a
/// qualified reference's leading segment supplies the path for that segment.
fn _spelled_reference(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  from: usize,
  base: &str,
  simple: &str,
) -> Option<Vec<String>> {
  let mut segments = _type_ref_segments(imports.base_spelling(types[from].file, base));
  let visible = imports.visible_from(types[from].file, types[from].decl.start_line);
  if segments.len() > 1 {
    _expand_alias_qualifier(imports, &visible, &mut segments);
  } else {
    let name = segments.first()?;
    let bindings = _bindings(&visible, name);
    if let Some(first) = bindings.first() {
      let path = first.imported_type()?;
      if bindings.iter().any(|b| b.imported_type() != Some(path)) {
        return None;
      }
      segments = path.to_vec();
    }
  }
  (segments.last()?.as_str() == simple).then_some(segments)
}

/// The distinct qualified spellings a bare external target answered for.
///
/// `implements Runnable` over a tree where one class writes
/// `java.lang.Runnable` and another writes `otherlib.Runnable` covers two
/// unrelated types, and no declaration in the walk can say they are one.
/// Merging them silently is the defect this resolver exists to stop, so the
/// answer says which spellings it merged. A single spelling, or none beyond
/// the bare name, is not a qualification and reports nothing.
fn _external_spellings(
  imports: &ImportIndex<'_>,
  types: &[TypeEntry<'_>],
  simple: &str,
  direct: &[usize],
) -> Vec<String> {
  let mut out: Vec<String> = Vec::new();
  for &d in direct {
    for b in &types[d].decl.bases {
      // A clause may reach the target under a name the file renamed,
      // in which case the import holds the spelling and the clause
      // itself says only `Alias`. Those are claims too: `a.External
      // as A` and `b.External as B` name two different types.
      let spelled = _spelled_reference(imports, types, d, b, simple);
      let Some(segments) = spelled else { continue };
      // Only a qualified spelling makes a claim. A bare `Runnable`
      // sitting next to `java.lang.Runnable` is ordinary mixed style
      // in one Java file, not two types — counting it would fire this
      // note on most repositories and advise a split that drops half
      // the answer.
      if segments.len() > 1 {
        out.push(segments.join("."));
      }
    }
  }
  out.sort();
  out.dedup();
  // Two qualified spellings that agree are one claim spelled at different
  // depths (`codec.TextCodec` and `org.postgresql.codec.TextCodec`). They
  // need not be neighbours after sorting, so each is compared against the
  // ones already kept rather than against the previous element alone.
  let mut kept: Vec<String> = Vec::new();
  for spelling in out {
    let segments = _type_ref_segments(&spelling);
    if !kept.iter().any(|k| {
      _qualifier_matches(k, &segments) || _qualifier_matches(&spelling, &_type_ref_segments(k))
    }) {
      kept.push(spelling);
    }
  }
  let out = kept;
  if out.len() > 1 {
    out
  } else {
    Vec::new()
  }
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
/// The exception is an *anchor*: a leading segment that names where to start
/// looking rather than a namespace or a directory. Rust writes `crate`,
/// `super` and `self`; C# writes `global`, and generated C# writes it on
/// nearly every reference (`class Child : global::Example.Base`), where
/// reading it as a namespace rejected the declaration it names and dropped
/// the edge in silence. Which word is an anchor is a fact about the
/// language, not about the spelling: `global` is an ordinary directory name
/// in every other one.
fn _qualifiers_agree(t: &TypeEntry<'_>, segments: &[String]) -> bool {
  let have: Vec<&str> = t.qname.split('.').collect();
  if have.len() >= segments.len() {
    return have[have.len() - segments.len()..]
      .iter()
      .zip(segments)
      .all(|(a, b)| a == b);
  }
  let (extra, tail) = segments.split_at(segments.len() - have.len());
  if !tail.iter().zip(&have).all(|(a, b)| a == b) {
    return false;
  }
  let extra: Vec<_> = extra.iter().filter(|s| !_is_an_anchor(t.lang, s)).collect();
  let mut path = _path_segments(t.path);
  if _directory_module(t) {
    path.pop();
  }
  path
    .iter()
    .rev()
    .zip(extra.iter().rev())
    .all(|(a, b)| a == *b)
    && path.len() >= extra.len()
}

fn _directory_module(t: &TypeEntry<'_>) -> bool {
  matches!(
    (t.lang, t.path.file_stem().and_then(|s| s.to_str())),
    ("typescript", Some("index")) | ("python", Some("__init__")) | ("rust", Some("mod"))
  )
}

/// Does this leading segment name where to start looking rather than a
/// namespace or a directory?
///
/// Rust's `crate`, `super` and `self` and C#'s `global` are reserved words,
/// so a segment spelling one is never a real qualifier — in that language.
/// Elsewhere they are ordinary directory names, and `global` is a common one
/// (`src/global/`), so accepting it everywhere would satisfy a qualifier
/// segment for free and let a path that has no such directory match.
fn _is_an_anchor(lang: &str, segment: &str) -> bool {
  match lang {
    "rust" => matches!(segment, "crate" | "super" | "self"),
    "csharp" => segment == "global",
    _ => false,
  }
}

/// Does `qname` end with the segments the reference spelled out? A bare
/// reference (one segment) matches everything, so callers apply this only
/// as a narrowing.
fn _qualifier_matches(qname: &str, segments: &[String]) -> bool {
  if segments.len() < 2 {
    return false;
  }
  let have: Vec<&str> = qname.split('.').collect();
  have.len() >= segments.len()
    && have[have.len() - segments.len()..]
      .iter()
      .zip(segments)
      .all(|(a, b)| a == b)
}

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
  if let Some((dir, prefix_len)) = &imp.resolved {
    // The relative module pins a file. The rest names the exported type
    // or, for Python's `from . import submodule`, the submodule and type.
    let expected = full[*prefix_len..]
      .iter()
      .fold(dir.clone(), |p, segment| p.join(segment));
    let module = if _directory_module(t) {
      t.path.parent().unwrap_or(t.path).to_owned()
    } else {
      t.path.with_extension("")
    };
    return t
      .qname
      .split('.')
      .fold(module, |p, segment| p.join(segment))
      == expected;
  }
  if matches!(t.lang, "java" | "kotlin") {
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

/// A qualified type name and the number of generic arguments on each segment.
#[derive(Clone, Debug)]
struct TypeReference {
  segments: Vec<String>,
  arities: Vec<usize>,
}

impl TypeReference {
  fn parse(raw: &str) -> Self {
    let mut segments = Vec::new();
    let mut arities = Vec::new();
    let mut start = 0;
    let mut name_end = None;
    let mut depth = 0usize;
    let mut arity = 0;
    let mut in_arguments = false;
    for (i, ch) in raw.char_indices().chain(std::iter::once((raw.len(), '.'))) {
      match ch {
        '<' | '[' | '(' | '{' => {
          if depth == 0 && name_end.is_none() && matches!(ch, '<' | '[') {
            name_end = Some(i);
            in_arguments = ch == '<';
            arity = usize::from(in_arguments);
          }
          depth += 1;
        }
        '>' | ']' | ')' | '}' => {
          depth = depth.saturating_sub(1);
          if depth == 0 {
            in_arguments = false;
          }
        }
        ',' if depth == 1 && in_arguments => arity += 1,
        '.' | '\\' | ':'
          if (i == raw.len() || depth == 0)
            && (ch != ':' || raw[i..].starts_with("::") || raw[..i].ends_with(':')) =>
        {
          let name = raw[start..name_end.unwrap_or(i)].trim();
          if !name.is_empty() {
            segments.push(name.to_owned());
            arities.push(arity);
          }
          start = i + ch.len_utf8();
          name_end = None;
          arity = 0;
        }
        _ => {}
      }
    }
    Self { segments, arities }
  }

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

/// The simple name a type reference ends in: `a.b.Map<K, V>` → `Map`.
///
/// Every separator the supported languages use has to be cut, including
/// PHP's backslash — leaving it in made `implements \\Ns\\Root` a name no
/// declaration index could ever carry, which is most PHP inheritance.
fn _normalize_type_name(name: &str) -> String {
  _type_ref_segments(name).pop().unwrap_or_default()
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
