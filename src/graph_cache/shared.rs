//! Process-wide in-memory share of the unified graph.
//!
//! The whole point: in `ast-bro mcp` (and any other long-lived
//! invocation), every tool dispatch should reuse one parsed graph instead
//! of re-loading from disk. We key per repo root and hold the parsed
//! `Arc<UnifiedGraph>` alongside the `FileRecord` fingerprints it was built
//! from. Within a single one-shot CLI run this collapses to "load once,
//! exit"; across repeated MCP `tools/call`s, a second hit is essentially free.
//!
//! Freshness: unlike a load-once cache, `get_or_init` re-validates the cached
//! graph against the working tree on EVERY call — a stat-only `compute_delta`
//! against the in-memory fingerprints in the steady state (no `graph.bin`
//! re-read). When files changed it patches the in-memory graph via the same
//! `apply_delta_*` machinery the cold load uses (no full re-parse of the
//! unchanged corpus) and swaps the `Arc`. This closes the long-lived-session
//! staleness hole where `callers`/`callees`/`deps` would otherwise serve a
//! frozen graph until an explicit `rebuild`. Mirrors the search index's
//! `shared::open_shared` / `Index::is_fresh` design. It also checks
//! `graph.bin` itself, by a stat: an entry whose file another process
//! rewrote or removed is reloaded rather than patched and saved over (#164).
//!
//! Promotion (`promote_calls`) swaps the entire `Arc<UnifiedGraph>` for a
//! new one carrying `calls: Some(...)`. Existing `Arc` clones held by
//! readers stay valid with their pre-promotion view; future `get_or_init`
//! callers see the promoted version.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use crate::graph_cache::cache;
use crate::graph_cache::cache::compute_graph_delta;
use crate::graph_cache::UnifiedGraph;
use crate::search::cache::{Delta, FileRecord};

/// One registry slot: the parsed graph plus the fingerprints it reflects.
/// Both behind `Arc` so cloning the entry out of the lock (to avoid holding
/// the read guard during the filesystem walk) is just two refcount bumps.
#[derive(Clone)]
struct Entry {
  graph: Arc<UnifiedGraph>,
  records: Arc<Vec<FileRecord>>,
  /// `graph.bin` as this process last loaded or saved it. When the file no
  /// longer matches, another process rewrote or removed it, and the entry
  /// is reloaded rather than patched and saved over it (#164).
  disk: Option<cache::DiskStamp>,
}

/// Per-repo memoised graphs. Keyed by the canonical root path so multiple
/// repos worked on in one MCP session each get their own slot.
type Registry = RwLock<HashMap<PathBuf, Entry>>;

static REGISTRY: OnceLock<Registry> = OnceLock::new();

fn registry() -> &'static Registry {
  REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Record `graph` for `key`, stamped `disk`: the stamp of the `graph.bin`
/// it was read from or saved to, as that load or save reported it. A stat
/// taken here instead could stamp this graph with a file another process
/// wrote after it was loaded.
fn store(
  key: PathBuf,
  graph: Arc<UnifiedGraph>,
  records: Arc<Vec<FileRecord>>,
  disk: Option<cache::DiskStamp>,
) {
  registry().write().unwrap().insert(
    key,
    Entry {
      graph,
      records,
      disk,
    },
  );
}

/// Held while [`get_or_init`] loads or patches a graph. It guards no data, so a
/// call that panicked with it leaves nothing wrong behind.
static LOAD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Get the unified graph for `root`, building (and persisting) it if no
/// fresh cache exists. The deps half is always populated; the call half
/// stays `None` until `promote_calls` is invoked.
///
/// Re-validates a cached entry against the working tree on every call: an
/// unchanged tree returns the memoised `Arc` after a cheap stat-walk; a
/// changed tree is patched in place (no `graph.bin` re-read) and the entry
/// swapped, so a long-lived session never serves a stale graph.
pub fn get_or_init(root: &Path) -> std::io::Result<Arc<UnifiedGraph>> {
  let key = root_for(root);

  // Fast path: cached + still fresh. Bind the clone to a `let` so the read
  // guard is released at the `;` — never held across the `compute_delta`
  // walk, and (critically) never held into a later `store` write lock.
  let cached = registry().read().unwrap().get(&key).cloned();
  if let Some(entry) = cached {
    if entry.disk == cache::disk_stamp(&key) {
      let delta = compute_graph_delta(&key, entry.records.as_slice());
      if !delta.requires_rebuild() {
        return Ok(entry.graph);
      }
    }
  }

  // Slow path: serialize the stale-patch / rebuild so two threads that both
  // saw the entry stale don't each load + race on the on-disk write. The MCP
  // server is single-threaded today, but the registry is process-wide and
  // concurrency-designed, so close the TOCTOU properly. Mirrors
  // `search::shared::open_shared`.
  let _guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());

  // Re-read + re-check under the lock — another thread may have refreshed it.
  // Bind to a `let` so the read guard drops before `store`'s write lock
  // (holding a read guard into a write() on the same thread self-deadlocks).
  let cached = registry().read().unwrap().get(&key).cloned();
  if let Some(entry) = cached {
    // When `graph.bin` changed under this entry, another process rebuilt,
    // updated or removed it: fall through and load that, instead of
    // patching this graph and saving it over theirs (#164).
    if entry.disk == cache::disk_stamp(&key) {
      let delta = compute_graph_delta(&key, entry.records.as_slice());
      if !delta.requires_rebuild() {
        return Ok(entry.graph);
      }
      // Stale: patch the in-memory graph and swap. On patch failure, or when
      // another process wrote `graph.bin` while this patched, fall through
      // to a disk reload / full rebuild.
      if let Some((graph, records, disk)) = patch_in_memory(
        &entry.graph,
        entry.records.as_slice(),
        &key,
        &delta,
        entry.disk,
      ) {
        #[cfg(test)]
        IN_MEMORY_PATCHES.with(|n| n.set(n.get() + 1));
        let arc = Arc::new(graph);
        store(key, arc.clone(), records, disk);
        return Ok(arc);
      }
    }
  }

  let (graph, records, disk) = cache::load_or_build_stamped(&key, false)?;
  let arc = Arc::new(graph);
  store(key, arc.clone(), Arc::new(records), disk);
  Ok(arc)
}

#[cfg(test)]
thread_local! {
  /// The in-memory patches this thread's [`get_or_init`] calls made, so a
  /// test can tell one from a reload of `graph.bin`.
  pub(crate) static IN_MEMORY_PATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Patch a cloned copy of `graph` for `delta` using the same per-file
/// patchers the cold load uses, persist best-effort, and return the new
/// graph + refreshed fingerprints. `None` signals the deps patch failed and
/// the caller should fall back to a full rebuild.
///
/// `key` is the canonical root: the walk, the delta, the patch, and the
/// save all use it, as the cold build does, so a file keys the same way in
/// all of them whatever path the caller named the root by.
///
/// The save goes through only while `graph.bin` still has the stamp `disk`
/// the entry was held under; when another process wrote or removed it
/// meanwhile, this returns `None` and the caller loads that instead (#164).
fn patch_in_memory(
  graph: &UnifiedGraph,
  prev_records: &[FileRecord],
  key: &Path,
  delta: &Delta,
  disk: Option<cache::DiskStamp>,
) -> Option<(UnifiedGraph, Arc<Vec<FileRecord>>, Option<cache::DiskStamp>)> {
  let mut g = graph.clone();
  let new_records = cache::patch(&mut g, prev_records.to_vec(), key, delta)?;
  let disk = match cache::save_checked(key, &g, &new_records, Some(disk)) {
    Ok(cache::Saved::Written(stamp)) | Ok(cache::Saved::KeptNewer(stamp)) => Some(stamp),
    Ok(cache::Saved::Raced) => return None,
    // Not written, so the file is as it was.
    Err(_) => disk,
  };
  Some((g, Arc::new(new_records), disk))
}

/// Force a rebuild from disk (drops the in-memory entry, ignores the cache).
pub fn rebuild(root: &Path) -> std::io::Result<Arc<UnifiedGraph>> {
  let key = root_for(root);
  let (graph, records, disk) = cache::load_or_build_stamped(&key, true)?;
  let arc = Arc::new(graph);
  store(key, arc.clone(), Arc::new(records), disk);
  Ok(arc)
}

/// Ensure the call graph half is materialised. If `current.calls` is
/// already `Some`, returns the same `Arc` unchanged. Otherwise builds the
/// call graph (using the current deps half), persists, and swaps the
/// per-root entry to the promoted version. Returns the promoted `Arc`.
pub fn promote_calls<F>(root: &Path, build: F) -> std::io::Result<Arc<UnifiedGraph>>
where
  F: FnOnce(&UnifiedGraph) -> crate::calls::graph::CallGraph,
{
  let current = get_or_init(root)?;
  if current.calls.is_some() {
    return Ok(current);
  }
  let calls = build(&current);
  let promoted = Arc::new(UnifiedGraph {
    deps: current.deps.clone(),
    calls: Some(calls),
  });
  let key = root_for(root);
  // The entry `get_or_init` just stored for this key pairs `current` with the
  // fingerprints it was validated against, so reuse those rather than re-walk:
  // they describe `current.deps == promoted.deps`. promote_calls always runs
  // right after `get_or_init` on the same thread (MCP is single-threaded, the
  // CLI is one-shot), so the entry is still `current` here and the records
  // match. Deliberately NOT re-collecting fresh records on a hypothetical Arc
  // swap: records describing the *live tree* would mask stale `promoted.deps`
  // and defeat the next re-validation. For the same reason an evicted slot
  // gets no records at all rather than fresh ones taken after the build read
  // the files: nothing then tells which contents `promoted` reflects, and
  // empty records make the next check update the whole graph once. (A
  // cross-thread promote would need the CAS-retry the `get_or_init` TOCTOU
  // lock uses; not reachable today, so not paid for.)
  let (records, before) = registry()
    .read()
    .unwrap()
    .get(&key)
    .map(|e| (e.records.clone(), e.disk))
    .unwrap_or_default();
  // Best-effort persist; failure is non-fatal — the in-memory state is
  // still correct for the rest of the session. Saved only over the file
  // `current` came from: when another process wrote or removed it
  // meanwhile, the entry keeps the stamp it had, so the next call finds the
  // file changed and loads it (#164).
  let disk = match cache::save_checked(&key, &promoted, records.as_slice(), Some(before)) {
    Ok(cache::Saved::Written(stamp)) | Ok(cache::Saved::KeptNewer(stamp)) => Some(stamp),
    Ok(cache::Saved::Raced) | Err(_) => before,
  };
  store(key, promoted.clone(), records, disk);
  Ok(promoted)
}

/// Drop the cached entry for `root`.
#[allow(dead_code)]
pub fn forget(root: &Path) {
  let key = root_for(root);
  registry().write().unwrap().remove(&key);
}

/// Canonicalise the repo root for use as a registry key. Falls back to the
/// raw path when canonicalisation fails (e.g. test fixtures).
pub fn root_for(root: &Path) -> PathBuf {
  root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

/// Convenience: run a closure with the unified graph for `root`. Mainly
/// useful in tests; production code holds the `Arc` for as long as needed.
#[allow(dead_code)]
pub fn with_root<R, F: FnOnce(&UnifiedGraph) -> R>(root: &Path, f: F) -> std::io::Result<R> {
  let g = get_or_init(root)?;
  Ok(f(&g))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::fs;

  fn write(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
      fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, body).unwrap();
  }

  /// The graph build is pure parsing (no model), so this runs in CI.
  /// An unchanged tree reuses the cached `Arc`; an edit reloads a fresh one
  /// that reflects the change — proving `get_or_init` re-validates per call
  /// instead of freezing after the first query.
  #[test]
  fn get_or_init_revalidates_on_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
      &root.join("Cargo.toml"),
      "[package]\nname = \"reval\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    write(&root.join("src/a.rs"), "pub fn a() {}\n");

    forget(root);
    let first = get_or_init(root).expect("cold build");
    let second = get_or_init(root).expect("warm reuse");
    assert!(
      Arc::ptr_eq(&first, &second),
      "unchanged tree must reuse the cached Arc"
    );
    let files_before = first.deps.forward.len();

    // Add a second file → the graph must reload into a fresh Arc that
    // knows about the new file. No mtime fiddling needed: `compute_delta`
    // classifies a brand-new path as `added` by membership alone (mtime is
    // only consulted for paths already in the cache), so detection here is
    // mtime-independent.
    write(&root.join("src/b.rs"), "pub fn b() {}\n");
    let third = get_or_init(root).expect("revalidate after add");
    assert!(
      !Arc::ptr_eq(&first, &third),
      "added file must trigger a reload into a fresh Arc"
    );
    assert!(
      third.deps.forward.len() > files_before,
      "reloaded graph must include the added file"
    );

    forget(root);
  }

  /// The MCP server answers a call that panicked with an error and goes on, so
  /// the next call must not fail for it (#353).
  #[test]
  fn a_call_that_panicked_leaves_the_next_one_working() {
    let panicked = std::thread::spawn(|| {
      let _guard = LOAD_LOCK.lock();
      panic!("as a bug would");
    });
    assert!(panicked.join().is_err());
    let tmp = tempfile::tempdir().unwrap();
    write(&tmp.path().join("a.py"), "x = 1\n");
    get_or_init(tmp.path()).expect("the next call");
    forget(tmp.path());
  }

  /// A long-lived session sees an edit to a file the search corpus skips
  /// (#123): here a hidden one, with nothing else changed.
  #[test]
  fn get_or_init_sees_an_edit_to_a_hidden_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(&root.join(".cfg/h.py"), "import x\n");
    write(&root.join("x.py"), "X = 1\n");
    write(&root.join("y.py"), "Y = 1\n");
    let h = root.join(".cfg/h.py");
    let targets = |g: &UnifiedGraph| -> Vec<PathBuf> {
      g.deps.forward[&h]
        .iter()
        .map(|e| e.target.clone())
        .collect()
    };

    forget(&root);
    let first = get_or_init(&root).expect("cold build");
    assert_eq!(targets(&first), vec![root.join("x.py")]);
    write(&h, "import y\n");
    let second = get_or_init(&root).expect("revalidate after edit");
    assert_eq!(targets(&second), vec![root.join("y.py")]);
    forget(&root);
  }

  /// A session may name the root by a path that is not canonical (a temp
  /// directory behind a symlink, `.`). The patch then keys files as the
  /// cold build does, so an edit reaches the call graph: here `f` comes to
  /// call `h`.
  #[test]
  fn a_patch_through_a_non_canonical_root_updates_the_call_graph() {
    let tmp = tempfile::tempdir().unwrap();
    let canon = tmp.path().canonicalize().unwrap();
    let root = canon.join("sub").join("..");
    write(
      &canon.join("m.py"),
      "def g():\n    return 1\n\ndef h():\n    return 2\n\ndef f():\n    return g()\n",
    );
    forget(&root);
    let build = |g: &UnifiedGraph| crate::calls::build::build_call_graph(&canon, &g.deps);
    std::fs::create_dir_all(canon.join("sub")).unwrap();
    promote_calls(&root, build).expect("promote");
    write(
      &canon.join("m.py"),
      "def g():\n    return 1\n\ndef h():\n    return 2\n\ndef f():\n    return h()\n",
    );
    let g = get_or_init(&root).expect("revalidate after edit");
    let calls = g.calls.as_ref().expect("calls half kept");
    let f = crate::calls::graph::Qn::new("m.py::f");
    let targets: Vec<String> = crate::calls::traverse::callees_one_hop(calls, &f)
      .iter()
      .map(|e| match &e.target {
        crate::calls::graph::CallTarget::Resolved(q) => q.to_string(),
        other => format!("{other:?}"),
      })
      .collect();
    assert_eq!(targets, vec!["m.py::h".to_string()]);
    forget(&root);
  }
}
