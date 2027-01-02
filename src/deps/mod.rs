//! `ast-bro deps|reverse-deps|cycles|graph` — file-level
//! dependency-graph analysis.
//!
//! Two-stage pipeline:
//! 1. `extract`: per-language tree-sitter pass produces normalised
//!    `RawImport` records.
//! 2. `resolver`: a single suffix-index resolver maps each `RawImport`
//!    to a concrete file path inside the project.
//!
//! The resulting `DepGraph` powers `deps`, `reverse-deps`, `cycles`,
//! `graph`, and the dep-aware ranking boost in `find-related`.

pub mod cli;
pub mod extract;
pub mod graph;
pub mod manifest;
pub mod options;
pub mod render;
pub mod resolver;
pub mod scc;
pub mod traverse;

pub use graph::{DepEdge, DepGraph};
pub use options::DepError;

use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::deps::extract::extract;
use crate::deps::graph::ImportKind;
use crate::deps::manifest::{detect_aliases, ProjectAliases};
use crate::deps::resolver::{
  build_suffix_index, resolve, resolve_from_import, resolve_mod, Lang, ResolveCtx, SuffixIndex,
};

/// Build a `DepGraph` from scratch by walking `root`, parsing every
/// supported file, and resolving each import.
///
/// The build is parallel across files via rayon. Suffix-index build
/// happens first (single pass), then per-file extraction + resolution
/// runs in parallel.
pub fn build_graph(root: &Path) -> Result<DepGraph, DepError> {
  let start = Instant::now();
  let root_canon = root.canonicalize().map_err(|e| DepError::Io {
    path: root.to_path_buf(),
    source: e,
  })?;

  let idx = build_suffix_index(&root_canon);
  let aliases = detect_aliases(&root_canon, &idx.ts_configs, &idx.package_jsons);

  // Per-file extract in parallel; the index has already filtered the walk.
  let mut g = DepGraph::empty(root_canon.clone());
  g.imports = idx
    .by_file
    .par_iter()
    .map(|(file, info)| (file.clone(), extract(file, info.language)))
    .collect();
  resolve_all(&mut g, &idx, &aliases);
  g.stats.build_ms = start.elapsed().as_millis() as u64;
  Ok(g)
}

/// The Rust modules `#[path = "…"]` places, by declaring file and name,
/// read from every file's imports: a path through such a module (`use
/// crate::general::g;`) walks into the file the attribute names. Two
/// declarations of one name in a file that lead to two files (tokio's `cfg`
/// arms of `mod imp;` for unix and for windows, or a `#[path]` arm beside a
/// plain `mod imp;`) place it nowhere the walk can know, also when one of
/// the files is missing. The dep walk and the receiver-type follower read
/// the same map.
pub(crate) fn rust_path_mods(
  graph: &DepGraph,
  idx: &SuffixIndex,
) -> std::collections::HashMap<(PathBuf, String), PathBuf> {
  let mut placed: std::collections::HashMap<(PathBuf, String), Option<PathBuf>> =
    std::collections::HashMap::new();
  let mut plain: std::collections::HashSet<(PathBuf, String)> = std::collections::HashSet::new();
  for (file, imports) in &graph.imports {
    for ri in imports {
      let (Some(name), Some(dir)) = (ri.raw_path.clone(), file.parent()) else {
        continue;
      };
      let Some(rel) = ri.spec.strip_prefix(crate::deps::extract::MOD_PATH_ATTR) else {
        if ri.kind == ImportKind::Mod && ri.spec == format!("self::{name}") {
          plain.insert((file.clone(), name));
        }
        continue;
      };
      let target = resolver::resolve::lexical_join(dir, rel);
      placed
        .entry((file.clone(), name))
        .and_modify(|t| {
          if t.as_ref() != Some(&target) {
            *t = None;
          }
        })
        .or_insert(Some(target));
    }
  }
  placed
    .into_iter()
    .filter(|(k, _)| !plain.contains(k))
    .filter_map(|(k, t)| Some((k, t?)))
    .filter(|(_, t)| idx.by_file.contains_key(t))
    .collect()
}

/// Derive `forward` and `external` from `graph.imports` against `idx`, and
/// recount the stats. The cold build and the incremental update both end
/// here, so an unchanged file resolves the same way in both (#93). Leaves
/// `stats.build_ms` to the caller.
pub(crate) fn resolve_all(graph: &mut DepGraph, idx: &SuffixIndex, aliases: &ProjectAliases) {
  let rust_path_mods = rust_path_mods(graph, idx);
  let resolved: Vec<(PathBuf, Vec<DepEdge>, Vec<String>)> = graph
    .imports
    .par_iter()
    .map(|(file, imports)| {
      let Some(info) = idx.by_file.get(file) else {
        return (file.clone(), Vec::new(), Vec::new());
      };
      // The `mod x;` declarations at the top of the file: `self::x`, or
      // the file a `#[path]` names.
      let rust_mods: Vec<String> = imports
        .iter()
        .filter(|ri| ri.kind == ImportKind::Mod)
        .filter_map(|ri| {
          let name = ri.raw_path.as_ref()?;
          let top = ri.spec == format!("self::{name}")
            || ri.spec.starts_with(crate::deps::extract::MOD_PATH_ATTR);
          top.then(|| name.clone())
        })
        .collect();
      let mut ctx = ResolveCtx::from_aliases(file, info.language, aliases, &idx.root);
      ctx.rust_mods = Some(&rust_mods);
      ctx.rust_path_mods = Some(&rust_path_mods);
      let mut edges = Vec::new();
      let mut external = Vec::new();
      for ri in imports.iter().filter(|ri| ri.kind.is_import()) {
        ctx.is_require = ri.require;
        let target = match ri.kind {
          // `using X.Y;` names a namespace, and no type `Y` (#352).
          ImportKind::Bare if info.language == Lang::CSharp => None,
          ImportKind::From => resolve_from_import(&ri.spec, &ctx, idx),
          ImportKind::Mod => resolve_mod(&ri.spec, &ctx, idx),
          _ => resolve(&ri.spec, &ctx, idx),
        };
        match target {
          // A self-edge from a path collision — skip.
          Some(target) if target == *file => {}
          Some(target) => edges.push(DepEdge {
            target,
            kind: ri.kind,
            line: ri.line,
            local_name: ri.local_name.clone(),
            raw_path: ri.raw_path.clone(),
            scope: ri.scope,
          }),
          None => external.push(ri.raw_path.clone().unwrap_or_else(|| ri.spec.clone())),
        }
      }
      let mut seen = std::collections::HashSet::new();
      external.retain(|module| seen.insert(module.clone()));
      (file.clone(), edges, external)
    })
    .collect();

  graph.forward.clear();
  graph.external.clear();
  for (file, edges, external) in resolved {
    // Every file goes into `forward`, even with no edges, so the graph
    // knows it.
    if !external.is_empty() {
      graph.external.insert(file.clone(), external);
    }
    graph.forward.insert(file, edges);
  }
  graph::dedup_edges(graph);

  graph.stats.file_count = graph.forward.len();
  graph.stats.edge_count = graph.forward.values().map(|v| v.len()).sum();
  graph.stats.external_count = graph.external.values().map(|v| v.len()).sum();
}

// `load_or_build` and `collect_file_records` moved to `crate::graph_cache::cache`
// when the unified deps+calls cache landed. All consumers now go through
// `graph_cache::shared::get_or_init` so the in-process `Arc<UnifiedGraph>` is
// reused across MCP `tools/call`s instead of re-deserialising per call.
