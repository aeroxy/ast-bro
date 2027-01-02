//! `DepGraph` and edge types — the canonical in-memory representation
//! of the file-level import graph for a project.
//!
//! The graph stores only forward edges; the reverse map is computed
//! on-demand by `reverse_adjacency()` — avoids the invariant-maintenance
//! burden and is cheap enough at our scale (single-pass invert, ~5ms
//! even on huge repos).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::JSON_SCHEMA_DEPS_INDEX;
use crate::deps::extract::{RawImport, UseScope};

/// What kind of import statement produced an edge. Used for filtering and
/// human-readable output. Keep this enum stable across schema versions —
/// new variants append at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportKind {
  /// Rust `use foo::bar::Baz;`
  Use,
  /// Rust `mod foo;` referencing an external file.
  Mod,
  /// Python `from a.b import c` (or `import a.b`).
  From,
  /// TS/JS `import x from 'y'`, Java `import com.foo.Bar`, Kotlin `import com.foo.Bar`,
  /// Scala `import a.b.c`. The "default" import kind for most languages.
  Bare,
  /// `import { Foo, Bar } from './x'` — at least one named binding.
  NamedFrom,
  /// `export * from './x'` / Python `from x import *` / Kotlin `import com.foo.*`.
  StarFrom,
  /// `using static X.Y.z;` (C#) / `import static X.Y.z;` (Java).
  Static,
  /// `using A = X.Y;` (C#), `import com.foo.Bar as Quux` (Kotlin), `as` rename in TS.
  Alias,
  /// Globbed wildcard import where we don't expand members.
  Glob,
  /// A module used without an import statement (`Foo.Bar.baz(…)`).
  Reference,
  /// The protocol an Elixir `defimpl` implements.
  Impl,
  /// An outer `package` line of a Scala file, whose members the file sees:
  /// `package cats` above `package data`. No import, so it has no edge.
  Package,
  /// The `__all__` of a Python module: the names that a star import of it
  /// brings in (`RawImport::exports`), with `*` among them where there may be
  /// more. No import either.
  Exports,
  /// A name that a Python module binds other than by an import, a function or
  /// a class. No import either.
  Assigned,
}

impl ImportKind {
  /// Whether this is an import, and not a fact about the file that its
  /// imports are read with.
  pub fn is_import(self) -> bool {
    !matches!(self, Self::Package | Self::Exports | Self::Assigned)
  }
}

impl ImportKind {
  pub fn label(self) -> &'static str {
    match self {
      Self::Use => "use",
      Self::Mod => "mod",
      Self::From => "from",
      Self::Bare => "import",
      Self::NamedFrom => "named",
      Self::StarFrom => "star",
      Self::Static => "static",
      Self::Alias => "alias",
      Self::Glob => "glob",
      Self::Reference => "ref",
      Self::Impl => "impl",
      Self::Package => "package",
      Self::Exports => "__all__",
      Self::Assigned => "assigned",
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepEdge {
  pub target: PathBuf,
  pub kind: ImportKind,
  pub line: u32,
  /// Local binding the importer sees (`as Quux`, `using A = X.Y`).
  /// `None` when the import preserves the original name.
  ///
  /// No `skip_serializing_if` here on purpose: `DepEdge` is serialized
  /// into the bincode cache, which uses positional encoding. A skipped
  /// field breaks decoding — the next byte is interpreted as this
  /// field's discriminant, throwing the entire downstream read off by
  /// one. (We learned this the hard way: the cache silently failed to
  /// round-trip and `load_if_fresh` quietly fell through to "rebuild
  /// from scratch every time", which is exactly the per-file
  /// invalidation regression we shipped this change to fix.)
  #[serde(default)]
  pub local_name: Option<String>,
  /// Dotted/source path before resolution. Useful for inner-class
  /// display ("com.foo.Bar.Inner") and to keep raw context for debugging.
  /// See `local_name` above for why no `skip_serializing_if`.
  #[serde(default)]
  pub raw_path: Option<String>,
  /// Where the import stands: a late one (`UseScope::is_late`) is no part of an
  /// import cycle.
  #[serde(default)]
  pub scope: UseScope,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphStats {
  pub file_count: usize,
  pub edge_count: usize,
  pub external_count: usize,
  /// Build duration in milliseconds — populated by `build`.
  pub build_ms: u64,
}

/// On-disk + in-memory representation of the project's file-level
/// import graph. `forward` is the source of truth; everything else
/// is derivable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepGraph {
  /// Schema version of the *cache file* on disk. Bumped when the
  /// shape of `DepGraph`/`DepEdge` changes in a non-backwards-
  /// compatible way.
  pub schema: String,
  /// All known files in the project. Always non-empty after a
  /// successful build (a project with zero source files is rejected
  /// upstream).
  pub forward: HashMap<PathBuf, Vec<DepEdge>>,
  /// Imports that couldn't be resolved to a file in the project.
  /// Useful for `--external` reporting and debugging.
  pub external: HashMap<PathBuf, Vec<String>>,
  /// Every file's imports before resolution, keyed like `forward`.
  /// `forward` and `external` are derived from these: an incremental
  /// update parses only the changed files and resolves every file again,
  /// because an added, removed, or edited file can change where an
  /// unchanged file's import resolves (#93).
  pub imports: HashMap<PathBuf, Vec<RawImport>>,
  pub root: PathBuf,
  pub built_at: SystemTime,
  pub stats: GraphStats,
}

impl DepGraph {
  pub fn empty(root: PathBuf) -> Self {
    Self {
      schema: JSON_SCHEMA_DEPS_INDEX.to_string(),
      forward: HashMap::new(),
      external: HashMap::new(),
      imports: HashMap::new(),
      root,
      built_at: SystemTime::now(),
      stats: GraphStats::default(),
    }
  }

  /// Single-pass invert of `forward` into a reverse adjacency list.
  /// Cheap (~5ms even for large repos) — built fresh per call.
  pub fn reverse_adjacency(&self) -> HashMap<PathBuf, Vec<PathBuf>> {
    let mut rev: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for (src, edges) in &self.forward {
      for edge in edges {
        rev
          .entry(edge.target.clone())
          .or_default()
          .push(src.clone());
      }
    }
    // Deterministic order so snapshot tests are stable.
    for v in rev.values_mut() {
      v.sort();
      v.dedup();
    }
    rev
  }

  /// The edges of the imports that the module `file` has the names of: an
  /// import in a Python function is that function's.
  pub fn module_edges(&self, file: &Path) -> impl Iterator<Item = &DepEdge> {
    let edges = self.forward.get(file).into_iter().flatten();
    edges.filter(|e| e.scope != UseScope::Function)
  }

  /// [`Self::module_edges`], before resolution.
  pub fn module_imports(&self, file: &Path) -> impl Iterator<Item = &RawImport> {
    let imports = self.imports.get(file).into_iter().flatten();
    imports.filter(|i| i.scope != UseScope::Function)
  }

  /// Edges sorted by (source, target) for stable diffs.
  pub fn sorted_edges(&self) -> Vec<(&PathBuf, &DepEdge)> {
    let edges = self.forward.iter();
    let mut all: Vec<_> = edges
      .flat_map(|(f, es)| es.iter().map(move |e| (f, e)))
      .collect();
    all.sort_by_key(|(from, e)| (*from, &e.target));
    all
  }

  /// Same as `sorted_edges` but bucketed by source file. Mainly used
  /// by the tree renderer.
  #[allow(dead_code)]
  pub fn grouped(&self) -> BTreeMap<PathBuf, Vec<DepEdge>> {
    let mut out = BTreeMap::new();
    for (k, v) in &self.forward {
      let mut sorted = v.clone();
      sorted.sort_by(|a, b| a.target.cmp(&b.target));
      out.insert(k.clone(), sorted);
    }
    out
  }

  /// Repo-relative path display helper (POSIX separators), falling back
  /// to the absolute path when stripping fails.
  pub fn rel(&self, p: &Path) -> String {
    match p.strip_prefix(&self.root) {
      Ok(r) => r
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/"),
      Err(_) => p.display().to_string(),
    }
  }

  /// Whether `p` is under the POSIX `scope` (relative to `self.root`).
  /// Empty / matching scope passes everything.
  pub fn in_scope(&self, p: &Path, scope: &str) -> bool {
    if scope.is_empty() {
      return true;
    }
    let rel = self.rel(p);
    if rel == scope {
      return true;
    }
    if rel.len() <= scope.len() {
      return false;
    }
    rel.starts_with(scope) && rel.as_bytes()[scope.len()] == b'/'
  }

  /// Return a clone restricted to nodes (and edges between nodes) under
  /// `scope`. Empty scope returns a clone of the original.
  pub fn subgraph_for_scope(&self, scope: &str) -> DepGraph {
    if scope.is_empty() {
      return self.clone();
    }
    let mut forward: HashMap<PathBuf, Vec<DepEdge>> = HashMap::new();
    for (src, edges) in &self.forward {
      if !self.in_scope(src, scope) {
        continue;
      }
      let kept: Vec<DepEdge> = edges
        .iter()
        .filter(|e| self.in_scope(&e.target, scope))
        .cloned()
        .collect();
      forward.insert(src.clone(), kept);
    }
    let external: HashMap<PathBuf, Vec<String>> = self
      .external
      .iter()
      .filter(|(p, _)| self.in_scope(p, scope))
      .map(|(p, v)| (p.clone(), v.clone()))
      .collect();
    let imports: HashMap<PathBuf, Vec<RawImport>> = self
      .imports
      .iter()
      .filter(|(p, _)| self.in_scope(p, scope))
      .map(|(p, v)| (p.clone(), v.clone()))
      .collect();
    let edge_count: usize = forward.values().map(|v| v.len()).sum();
    let external_count: usize = external.values().map(|v| v.len()).sum();
    DepGraph {
      schema: self.schema.clone(),
      forward,
      external,
      imports,
      root: self.root.clone(),
      built_at: self.built_at,
      stats: GraphStats {
        file_count: self.stats.file_count,
        edge_count,
        external_count,
        build_ms: self.stats.build_ms,
      },
    }
  }
}

/// Drop duplicate `(source, target)` edges, keeping the first occurrence: of
/// an import that runs when the file loads if there is one, else of one whose
/// name the module has.
/// Run once at the end of `build_graph` to collapse repeated imports
/// (e.g. one file importing several names from the same module).
pub fn dedup_edges(graph: &mut DepGraph) {
  let rank = |e: &DepEdge| (e.scope.is_late(), !e.scope.is_of_module());
  for edges in graph.forward.values_mut() {
    let mut best = HashMap::new();
    for e in edges.iter() {
      let known = best.entry(e.target.clone()).or_insert_with(|| rank(e));
      *known = rank(e).min(*known);
    }
    edges.retain(|e| best.get(&e.target) == Some(&rank(e)) && best.remove(&e.target).is_some());
  }
}
