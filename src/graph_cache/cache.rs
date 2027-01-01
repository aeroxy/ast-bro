//! Disk persistence for the unified `UnifiedGraph` at
//! `.ast-bro/deps/graph.bin`. Replaces the previous `src/deps/cache.rs`
//! which serialized only `DepGraph`. Schema bump from `deps-index.v1` to
//! `graph-index.v1` forces a one-time rebuild for upgrading users.
//!
//! Mirrors the search-index pattern in `src/search/cache.rs`: mtime/size/
//! xxhash3 delta detection, advisory `fs2` lock, atomic `.tmp` + rename.

use crate::core::JSON_SCHEMA_GRAPH_INDEX;
use crate::deps::build_graph;
use crate::deps::manifest::{alias_sources, JSCONFIG_JSON, PACKAGE_JSON, TSCONFIG_JSON};
use crate::deps::resolver::build::{deps_walk, is_deps_input};
use crate::file_filter::should_skip_path;
use crate::graph_cache::delta::{apply_delta_to_calls, apply_delta_to_deps, refresh_records};
use crate::graph_cache::repeats::{reading, writing};
use crate::graph_cache::UnifiedGraph;
use crate::search::cache::{delta_from_files, hash_file, Delta, FileRecord};
use bincode::serde::{decode_from_slice, encode_to_vec};
use fs2::FileExt;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const CACHE_SCHEMA: &str = JSON_SCHEMA_GRAPH_INDEX;

/// On-disk wrapper combining the unified graph + the file fingerprints used
/// for freshness detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheFile<G = UnifiedGraph, F = Vec<FileRecord>> {
  pub schema: String,
  /// The version of the binary that extracted `graph`. Another version's
  /// adapters may extract differently, so its cache is rebuilt even when
  /// `schema` matches (#81). `schema` changes only with the layout.
  pub version: String,
  pub graph: G,
  /// Mtime/size/hash records for delta detection. Reuses the search
  /// index's `FileRecord` to avoid a parallel implementation.
  pub files: F,
}

/// The bytes of `graph.bin` without their seal.
fn encode(cf: &impl Serialize) -> Result<Vec<u8>, bincode::error::EncodeError> {
  writing(|| encode_to_vec(cf, bincode::config::standard()))
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, bincode::error::DecodeError> {
  reading(|| decode_from_slice(bytes, bincode::config::standard())).map(|(cf, _)| cf)
}

pub fn cache_dir(root: &Path) -> PathBuf {
  let new_root = root.join(".ast-bro");
  migrate_legacy_cache_root(root, &new_root);
  new_root.join("deps")
}

/// Per-process guard so the `.ast-outline` -> `.ast-bro` rename is attempted
/// at most once per repo root, even when called concurrently from parallel
/// walkers or from multiple MCP `tools/call` handlers in the same process.
fn migrate_legacy_cache_root(root: &Path, new_root: &Path) {
  static ATTEMPTED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
  let set = ATTEMPTED.get_or_init(|| Mutex::new(HashSet::new()));
  let mut guard = set.lock().unwrap();
  if !guard.insert(root.to_path_buf()) {
    return;
  }
  let old_root = root.join(".ast-outline");
  if old_root.exists() && !new_root.exists() {
    if let Err(e) = fs::rename(&old_root, new_root) {
      eprintln!("warning: could not rename .ast-outline -> .ast-bro: {e}");
    } else {
      eprintln!("info: auto-renamed .ast-outline -> .ast-bro");
    }
  }
}

pub fn cache_path(root: &Path) -> PathBuf {
  cache_dir(root).join("graph.bin")
}

/// What a process last saw of `graph.bin`, so a long-lived one can tell when
/// another process rewrote or removed it (`--rebuild`, another session's
/// update, `rm -rf .ast-bro`) and load that instead of saving over it
/// (#164). Every save replaces the file through a rename, so its inode (on
/// Unix) and its creation time change even when its size and modification
/// time come out the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
  len: u64,
  modified: Option<std::time::SystemTime>,
  created: Option<std::time::SystemTime>,
  inode: u64,
}

impl DiskStamp {
  fn of(meta: &fs::Metadata) -> Self {
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(not(unix))]
    let inode = 0;
    DiskStamp {
      len: meta.len(),
      modified: meta.modified().ok(),
      created: meta.created().ok(),
      inode,
    }
  }
}

/// The [`DiskStamp`] of `root`'s `graph.bin`, `None` when there is none.
pub fn disk_stamp(root: &Path) -> Option<DiskStamp> {
  fs::metadata(cache_path(root))
    .ok()
    .map(|m| DiskStamp::of(&m))
}

/// What [`save_checked`] did.
pub enum Saved {
  /// Written; the stamp of the file it wrote.
  Written(DiskStamp),
  /// Left alone, because a newer ast-bro wrote it; that file's stamp.
  KeptNewer(DiskStamp),
  /// Not written: the file no longer matched the stamp the caller last saw,
  /// so another process wrote or removed it since.
  Raced,
}

/// The stamp of the cache at `path` when a newer ast-bro than this one
/// wrote it, read from the header alone (the schema and version come
/// first). The stamp comes from the handle the header was read through, so
/// a removal right after still shows as a change.
fn newer_version_stamp(path: &Path) -> Option<DiskStamp> {
  use std::io::Read;
  #[derive(Deserialize)]
  struct Header {
    #[allow(dead_code)]
    schema: String,
    version: String,
  }
  let file = crate::file_filter::open_regular(path).ok()?;
  let stamp = DiskStamp::of(&file.metadata().ok()?);
  let mut head = Vec::new();
  file.take(256).read_to_end(&mut head).ok()?;
  // The limit bounds what a crafted length prefix can make the decoder
  // allocate: the header is two short strings.
  let config = bincode::config::standard().with_limit::<256>();
  let (h, _) = decode_from_slice::<Header, _>(&head, config).ok()?;
  is_newer(&h.version, env!("CARGO_PKG_VERSION")).then_some(stamp)
}

/// Whether version `theirs` is newer than `ours`: by number, and a
/// prerelease below the release of its number, so `4.9.0-rc.1` is newer
/// than 4.8.0 and older than 4.9.0. Two prereleases of one number count as
/// one version. Build metadata (`+…`) orders nothing.
fn is_newer(theirs: &str, ours: &str) -> bool {
  let order = |v: &str| -> Option<(Vec<u64>, bool)> {
    let v = v.split('+').next().unwrap_or(v);
    let (core, release) = match v.split_once('-') {
      Some((core, _)) => (core, false),
      None => (v, true),
    };
    let numbers = core
      .split('.')
      .map(|p| p.parse().ok())
      .collect::<Option<_>>()?;
    Some((numbers, release))
  };
  matches!((order(theirs), order(ours)), (Some(t), Some(o)) if t > o)
}

pub fn lock_path(root: &Path) -> PathBuf {
  cache_dir(root).join("lock")
}

/// Outcome of trying to load the on-disk cache. The `Stale` variant carries
/// enough state for an incremental update — caller can choose to apply the
/// delta in place rather than rebuilding from scratch.
pub enum LoadOutcome {
  /// Cache exists, schema matches, no files changed. Carries the persisted
  /// fingerprints so callers can keep them in memory for cheap re-validation.
  Fresh {
    graph: UnifiedGraph,
    records: Vec<FileRecord>,
    /// The stamp of the file this was read from.
    stamp: DiskStamp,
  },
  /// Cache exists and schema matches, but files changed on disk. The
  /// `delta` distinguishes added / modified / removed / mtime_only so a
  /// per-file patcher can apply only the diff.
  Stale {
    graph: UnifiedGraph,
    delta: Delta,
    prev_records: Vec<FileRecord>,
    stamp: DiskStamp,
  },
  /// No cache, schema mismatch, or unreadable file — caller must rebuild.
  /// `stamp` is the file's when there is one, so the rebuild saves over
  /// only the file found.
  Missing { stamp: Option<DiskStamp> },
}

/// Read the cache and compute its delta against the working tree. Splits
/// the freshness decision (this fn) from the rebuild-vs-patch decision
/// (the caller, in `load_or_build`).
pub fn load_with_delta(root: &Path) -> LoadOutcome {
  // The stamp comes from the handle the bytes are read through, so it is
  // the stamp of exactly the file read, whatever replaces it meanwhile.
  let read = || -> std::io::Result<(Vec<u8>, DiskStamp)> {
    use std::io::Read;
    let mut file = crate::file_filter::open_regular(cache_path(root))?;
    let stamp = DiskStamp::of(&file.metadata()?);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((bytes, stamp))
  };
  let (bytes, stamp) = match read() {
    Ok(read) => read,
    // Seen not to be there: a file another process writes meanwhile is
    // not the one this found.
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      return LoadOutcome::Missing { stamp: None };
    }
    // There but not readable: stamped by a lookup, so the rebuild can
    // replace it.
    Err(_) => {
      return LoadOutcome::Missing {
        stamp: disk_stamp(root),
      };
    }
  };
  // A file whose bytes are not the ones written is rebuilt, as one that does
  // not decode is: damage that still decodes was served as the graph (#202).
  let Some(payload) = crate::search::cache::unseal(&bytes) else {
    return LoadOutcome::Missing { stamp: Some(stamp) };
  };
  let cf: CacheFile = match decode(payload) {
    Ok(cf) => cf,
    Err(_) => return LoadOutcome::Missing { stamp: Some(stamp) },
  };
  if cf.schema != CACHE_SCHEMA || cf.version != env!("CARGO_PKG_VERSION") {
    return LoadOutcome::Missing { stamp: Some(stamp) };
  }
  let delta = compute_graph_delta(root, &cf.files);
  if !delta.requires_rebuild() {
    return LoadOutcome::Fresh {
      graph: cf.graph,
      records: cf.files,
      stamp,
    };
  }
  LoadOutcome::Stale {
    graph: cf.graph,
    delta,
    prev_records: cf.files,
    stamp,
  }
}

/// Build a fresh `UnifiedGraph` (deps half only — call graph is materialised
/// later via `promote_calls`), persist it, and return it with the file
/// fingerprints captured during the build. `found` is the stamp of the
/// `graph.bin` a load found (`Some(None)`: there was none), and the save
/// goes through only while the file still has it, so a build another
/// process finished meanwhile is not replaced (#164); `None` saves
/// regardless, for a forced rebuild.
fn build_with_records(root: &Path, found: Option<Option<DiskStamp>>) -> std::io::Result<Stamped> {
  build_with_records_by(root, found, build_graph)
}

/// A graph, the fingerprints it reflects, and the stamp of the `graph.bin`
/// that holds it (`None` when none does).
pub type Stamped = (UnifiedGraph, Vec<FileRecord>, Option<DiskStamp>);

/// `build_with_records` with the build step passed in, so a test can edit a
/// file while the build reads it.
///
/// The fingerprints are taken before the build reads anything. A file an
/// editor saves while the build runs then keeps its earlier fingerprint,
/// and the next check sees the edit. Taken after the build, they would
/// record the edit against a graph that read the earlier contents, and
/// that graph would load as fresh until another change.
fn build_with_records_by(
  root: &Path,
  found: Option<Option<DiskStamp>>,
  build: impl FnOnce(&Path) -> Result<crate::deps::DepGraph, crate::deps::DepError>,
) -> std::io::Result<Stamped> {
  let records = collect_file_records(root)?;
  let deps = build(root).map_err(std::io::Error::other)?;
  let graph = UnifiedGraph::from_deps(deps);
  let saved = save_checked(root, &graph, &records, found);
  Ok((graph, records, stamp_after_save(saved, found.flatten())))
}

/// The stamp a graph is held under after `saved`: that of the file written
/// or kept, and otherwise `before`, the stamp of the file it was loaded
/// from or, for a build, of the file its load found. That one is a
/// baseline, not proof the file holds the graph: after a lost race the file
/// differs from it, so the next check reloads, and after a failed write the
/// file is as it was. Never a stamp taken after a save that did not write,
/// which could be another process's file (#164). A forced rebuild found no
/// file and holds none, so the next check loads whatever file there is.
fn stamp_after_save(saved: std::io::Result<Saved>, before: Option<DiskStamp>) -> Option<DiskStamp> {
  match saved {
    Ok(Saved::Written(stamp)) | Ok(Saved::KeptNewer(stamp)) => Some(stamp),
    Ok(Saved::Raced) | Err(_) => before,
  }
}

/// Patch `graph` for `delta` and return the records it reflects; `None`
/// when the deps half fails, and the caller rebuilds. The calls half is
/// patched only when the graph has it; a `None` calls half is promoted
/// lazily by the next `callers` / `callees` query.
pub(crate) fn patch(
  graph: &mut UnifiedGraph,
  prev: Vec<FileRecord>,
  root: &Path,
  delta: &Delta,
) -> Option<Vec<FileRecord>> {
  patch_by(graph, prev, root, delta, apply_delta)
}

fn apply_delta(graph: &mut UnifiedGraph, root: &Path, delta: &Delta) -> bool {
  let Ok(imports) = apply_delta_to_deps(&mut graph.deps, root, delta) else {
    return false;
  };
  if let Some(calls) = graph.calls.as_mut() {
    apply_delta_to_calls(calls, &graph.deps, &imports, root, delta);
  }
  true
}

/// `patch` with the patch step passed in, so a test can edit a file while
/// the patch reads it. The fingerprints are taken first, for the reason
/// `build_with_records_by` gives.
fn patch_by(
  graph: &mut UnifiedGraph,
  prev: Vec<FileRecord>,
  root: &Path,
  delta: &Delta,
  apply: impl FnOnce(&mut UnifiedGraph, &Path, &Delta) -> bool,
) -> Option<Vec<FileRecord>> {
  let records = refresh_records(prev, root, delta);
  apply(graph, root, delta).then_some(records)
}

/// Build a fresh `UnifiedGraph` + fingerprints and persist them, returning
/// the graph with the file records it reflects. The shared registry holds
/// the records in memory so it can re-validate against the working tree
/// later without re-reading `graph.bin`.
#[cfg(test)]
pub fn load_or_build_with_records(
  root: &Path,
  force_rebuild: bool,
) -> std::io::Result<(UnifiedGraph, Vec<FileRecord>)> {
  load_or_build_stamped(root, force_rebuild).map(|(graph, records, _)| (graph, records))
}

/// The graph and the file records it reflects, loaded from `graph.bin` and
/// patched for what changed since, or built and saved (`force_rebuild`:
/// always built); with the stamp of the `graph.bin` the graph was read from
/// or saved to, for a process that keeps the graph.
pub fn load_or_build_stamped(root: &Path, force_rebuild: bool) -> std::io::Result<Stamped> {
  if force_rebuild {
    return build_with_records(root, None);
  }
  match load_with_delta(root) {
    LoadOutcome::Fresh {
      graph,
      records,
      stamp,
    } => Ok((graph, records, Some(stamp))),
    LoadOutcome::Stale {
      mut graph,
      delta,
      prev_records,
      stamp,
    } => {
      // A failed patch (e.g. an extractor erroring) falls back to a full
      // rebuild, so the user's query still succeeds.
      let Some(new_records) = patch(&mut graph, prev_records, root, &delta) else {
        return build_with_records(root, Some(Some(stamp)));
      };
      // Best-effort: a write failure leaves the in-memory state correct
      // for this session; the next launch re-detects the delta and patches.
      // Saved only over the file this read, not over one another process
      // wrote or removed meanwhile (#164). The graph patched here is still
      // this call's answer; a process that keeps it reloads on its next
      // check, since the file no longer has the stamp it is held under.
      let saved = save_checked(root, &graph, &new_records, Some(Some(stamp)));
      Ok((graph, new_records, stamp_after_save(saved, Some(stamp))))
    }
    LoadOutcome::Missing { stamp } => build_with_records(root, Some(stamp)),
  }
}

/// Persist a graph + file fingerprints atomically. Writes via `.tmp` +
/// rename, holds an advisory exclusive lock during the write.
#[cfg(test)]
pub fn save(root: &Path, graph: &UnifiedGraph, files: &[FileRecord]) -> std::io::Result<()> {
  save_checked(root, graph, files, None).map(|_| ())
}

/// Persist a graph + file fingerprints atomically, through `.tmp` + rename
/// under an advisory exclusive lock; with `expected` set, only when
/// `graph.bin` still has the stamp the caller last saw (`Some(None)`: there
/// was none): checked under the lock, so a rebuild another process
/// finished meanwhile is not overwritten (#164).
pub fn save_checked(
  root: &Path,
  graph: &UnifiedGraph,
  files: &[FileRecord],
  expected: Option<Option<DiskStamp>>,
) -> std::io::Result<Saved> {
  let saved = write_checked(root, graph, files, expected);
  if let Err(e) = &saved {
    // Every caller saves best-effort, so a cache that cannot be written
    // cost nothing visible: in a read-only checkout each command rebuilt
    // the whole graph from scratch and said nothing, 764 ms a call where a
    // warm one takes 47 (#201). Said once per cache directory, which a
    // long-lived MCP session serving several roots can meet more than once;
    // stderr that cannot be written costs the note, never the answer.
    static NOTED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
      std::sync::OnceLock::new();
    let dir = cache_dir(root);
    let first = NOTED
      .get_or_init(Default::default)
      .lock()
      .map(|mut noted| noted.insert(dir.clone()))
      .unwrap_or(false);
    if first {
      use std::io::Write;
      let _ = writeln!(
        std::io::stderr(),
        "# note: the graph cache could not be written to {}: {e}; it is not kept between runs, so the next run builds the graph again",
        dir.display()
      );
    }
  }
  saved
}

/// [`save_checked`]'s write, whose error it reports.
fn write_checked(
  root: &Path,
  graph: &UnifiedGraph,
  files: &[FileRecord],
  expected: Option<Option<DiskStamp>>,
) -> std::io::Result<Saved> {
  let dir = cache_dir(root);
  fs::create_dir_all(&dir)?;
  write_gitignore(&dir)?;

  let lock = crate::file_filter::create_regular(lock_path(root), false)?;
  lock.lock_exclusive()?;

  // Another process wrote or removed the file since the caller saw it.
  if expected.is_some_and(|stamp| stamp != disk_stamp(root)) {
    fs2::FileExt::unlock(&lock).ok();
    return Ok(Saved::Raced);
  }
  // A cache a newer ast-bro wrote is left alone. A session started before
  // an upgrade otherwise replaced it on every update, and the new binary,
  // reading another version's cache as missing, rebuilt from scratch on
  // every call (#164). This run keeps its graph in memory instead.
  let final_path = cache_path(root);
  if let Some(kept) = newer_version_stamp(&final_path) {
    static NOTED: std::sync::Once = std::sync::Once::new();
    NOTED.call_once(|| {
      eprintln!(
        "# note: {} was written by a newer ast-bro; left as it is, so this run kept its graph in memory",
        final_path.display()
      );
    });
    fs2::FileExt::unlock(&lock).ok();
    return Ok(Saved::KeptNewer(kept));
  }

  let cf = CacheFile {
    schema: CACHE_SCHEMA.to_string(),
    version: env!("CARGO_PKG_VERSION").to_string(),
    graph,
    files,
  };
  let bytes = crate::search::cache::seal(encode(&cf).map_err(std::io::Error::other)?);

  let tmp = final_path.with_extension("bin.tmp");
  // Stamped through the written file's handle, before the rename, which
  // keeps the inode, length and times: a removal right after the rename
  // still shows as a change.
  let written = {
    let mut f = crate::file_filter::create_regular(&tmp, true)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    DiskStamp::of(&f.metadata()?)
  };
  fs::rename(&tmp, &final_path)?;

  fs2::FileExt::unlock(&lock).ok();
  Ok(Saved::Written(written))
}

fn write_gitignore(dir: &Path) -> std::io::Result<()> {
  let p = dir.parent().map(|d| d.join(".gitignore"));
  if let Some(p) = p {
    if !p.exists() {
      fs::write(&p, "*\n")?;
    }
  }
  Ok(())
}

/// The files the graph depends on, each with its metadata when the graph
/// reads its contents, or with `None` when only its existence counts.
///
/// - Contents: every deps input (`deps_walk` + `is_deps_input`, the walk
///   and rule `build_suffix_index` uses), every file `detect_aliases`
///   reads (`alias_sources`: root manifests, nested `tsconfig.json`/
///   `jsconfig.json` and configs any of them extend, and matched workspace
///   member `package.json`s), every walked `Cargo.toml`, whose package name
///   the call graph reads, and
///   every `Cargo.toml` above a walked Rust file up to the root, which the
///   call graph reads whatever the ignore files say.
/// - Existence: every other walked file. A relative import may name any
///   file, and the resolver checks that it exists (`./data.json`,
///   `./logo.svg`), so adding or deleting one can move an edge, while
///   editing one cannot.
///
/// The search corpus is a different set — it skips hidden files and files
/// over its size cap — so tracking it left changes the graph depends on
/// unseen (#123).
fn graph_inputs(root: &Path) -> Vec<(PathBuf, Option<fs::Metadata>)> {
  let mut out = Vec::new();
  let mut walked_tsconfigs = Vec::new();
  let mut walked_pkg_jsons = Vec::new();
  let mut manifests_walked = HashSet::new();
  let mut rust_dirs: HashSet<PathBuf> = HashSet::new();
  for entry in deps_walk(root).flatten() {
    if !entry.file_type().is_some_and(|t| t.is_file()) || should_skip_path(entry.path(), root) {
      continue;
    }
    let path = entry.path();
    if path.extension().is_some_and(|e| e == "rs") {
      if let Some(dir) = path.parent() {
        rust_dirs.insert(dir.to_path_buf());
      }
    }
    match path.file_name().and_then(|n| n.to_str()) {
      Some("Cargo.toml") => {
        manifests_walked.insert(path.to_path_buf());
      }
      Some(TSCONFIG_JSON | JSCONFIG_JSON) => {
        walked_tsconfigs.push(path.to_path_buf());
      }
      Some(PACKAGE_JSON) => {
        walked_pkg_jsons.push(path.to_path_buf());
      }
      _ => {}
    }
    if !is_deps_input(path, root) && !path.file_name().is_some_and(|n| n == "Cargo.toml") {
      out.push((entry.into_path(), None));
      continue;
    }
    let Ok(meta) = entry.metadata() else {
      continue;
    };
    out.push((entry.into_path(), Some(meta)));
  }

  // Upgrade any walked file that `alias_sources` reads from existence-only
  // (`None`) to content-tracked (`Some(meta)`), without a second walk.
  let sources = alias_sources(root, &walked_tsconfigs, &walked_pkg_jsons);
  let source_set: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
  if !source_set.is_empty() {
    for (path, meta) in &mut out {
      if source_set.contains(path.as_path()) {
        manifests_walked.insert(path.clone());
        if meta.is_none() {
          *meta = fs::metadata(path).ok().filter(|m| m.is_file());
        }
      }
    }
  }

  // The call graph reads each `Cargo.toml` above a Rust file up to the
  // root (`resolve::scope_paths`), also one the ignore files leave out of
  // the walk. Same for root/extended configs in `sources`.
  let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
  let manifests_above = rust_dirs
    .iter()
    .flat_map(|d| d.ancestors().take_while(|a| a.starts_with(root)))
    .filter(|d| seen_dirs.insert(d.to_path_buf()))
    .map(|d| d.join("Cargo.toml"))
    .collect::<Vec<_>>();
  for path in sources.into_iter().chain(manifests_above) {
    if !manifests_walked.insert(path.clone()) {
      continue;
    }
    if let Some(meta) = fs::metadata(&path).ok().filter(|m| m.is_file()) {
      out.push((path, Some(meta)));
    }
  }
  out
}

/// Whether the graph reads the contents of `path`, not only whether it
/// exists: a deps input, one of `sources`, the files `alias_sources`
/// lists, or a `Cargo.toml` anywhere, whose package name a Rust path can
/// start with (`resolve::rust_crate_names`: a workspace member in
/// `crates/core` named `foo-core`). Every `Cargo.toml` counts, not only
/// the ones beside a `src/lib.rs`, so a file keeps one kind of record when
/// a library root comes or goes; manifests are few and small.
pub(crate) fn tracks_contents(path: &Path, root: &Path, sources: &[PathBuf]) -> bool {
  is_deps_input(path, root)
    || sources.iter().any(|s| s == path)
    || path.file_name().is_some_and(|n| n == "Cargo.toml")
}

/// The delta of the files the graph depends on, against `cached`.
pub fn compute_graph_delta(root: &Path, cached: &[FileRecord]) -> Delta {
  delta_from_files(graph_inputs(root), root, cached)
}

/// The fingerprints of the files the graph depends on, now. A file whose
/// existence alone counts gets a placeholder record: its contents are never
/// compared, so it is not hashed.
pub fn collect_file_records(root: &Path) -> std::io::Result<Vec<FileRecord>> {
  let record = |(path, meta): (PathBuf, Option<fs::Metadata>)| {
    let rel = rel_posix(root, &path);
    let Some(meta) = meta else {
      return existence_record(rel);
    };
    FileRecord {
      path: rel,
      mtime_ns: mtime_nanos(&meta),
      size: meta.len(),
      content_hash: hash_file(&path).unwrap_or(0),
      chunk_start: 0,
      chunk_end: 0,
    }
  };
  Ok(graph_inputs(root).into_par_iter().map(record).collect())
}

/// The record of a file whose existence alone counts.
pub(crate) fn existence_record(path: String) -> FileRecord {
  FileRecord {
    path,
    mtime_ns: 0,
    size: 0,
    content_hash: 0,
    chunk_start: 0,
    chunk_end: 0,
  }
}

/// `path` relative to `root`, with `/` separators, as records store it.
pub(crate) fn rel_posix(root: &Path, path: &Path) -> String {
  path
    .strip_prefix(root)
    .map(|r| {
      r.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
    })
    .unwrap_or_else(|_| path.display().to_string())
}

/// Nanoseconds since the epoch, as records store a modification time.
pub(crate) fn mtime_nanos(meta: &fs::Metadata) -> i128 {
  let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
  match mtime.duration_since(std::time::SystemTime::UNIX_EPOCH) {
    Ok(d) => d.as_nanos() as i128,
    Err(e) => -(e.duration().as_nanos() as i128),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::graph_cache::shared;

  #[test]
  fn a_checked_save_leaves_a_file_another_process_wrote_since() {
    // A session's save went over a rebuild another process finished while
    // the session patched (#164): the stamp is checked under the lock.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.py"), "def f():\n    return 1\n").unwrap();
    let (graph, records) = load_or_build_with_records(tmp.path(), false).expect("build");
    let seen = disk_stamp(tmp.path());
    assert!(seen.is_some());
    save(tmp.path(), &graph, &records).expect("another process's save");
    let theirs = std::fs::read(cache_path(tmp.path())).unwrap();
    let raced = save_checked(tmp.path(), &graph, &records, Some(seen)).expect("save");
    assert!(matches!(raced, Saved::Raced));
    assert_eq!(std::fs::read(cache_path(tmp.path())).unwrap(), theirs);
    let current = disk_stamp(tmp.path());
    let written = save_checked(tmp.path(), &graph, &records, Some(current)).expect("save");
    // Stamped through the written file's handle before the rename, and the
    // same as the file's stamp after it, or a session would reload on every
    // call.
    let Saved::Written(stamp) = written else {
      panic!("not written");
    };
    assert_eq!(Some(stamp), disk_stamp(tmp.path()));
  }

  #[test]
  fn a_save_that_did_not_write_keeps_the_stamp_the_graph_was_loaded_under() {
    // Another process removed the file between a session's load and its
    // save (#164). The session keeps the stamp it loaded under, so its
    // next check finds the file changed and reloads.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.py"), "def f():\n    return 1\n").unwrap();
    let (graph, records) = load_or_build_with_records(tmp.path(), false).expect("build");
    let loaded = disk_stamp(tmp.path());
    std::fs::remove_file(cache_path(tmp.path())).unwrap();
    let saved = save_checked(tmp.path(), &graph, &records, Some(loaded));
    let held = stamp_after_save(saved, loaded);
    assert!(held.is_some() && held != disk_stamp(tmp.path()));
    // A failed write leaves the file as it was, and so the stamp. A cold
    // build that could not save holds none, never a stamp taken after the
    // failure, which could be another process's file.
    let failed = || Err(std::io::Error::other("disk full"));
    assert_eq!(stamp_after_save(failed(), loaded), loaded);
    assert_eq!(stamp_after_save(failed(), None), None);
  }

  fn write(p: &Path, body: &str) {
    if let Some(parent) = p.parent() {
      fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, body).unwrap();
  }

  fn cached_repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    write(&tmp.path().join("src/lib.rs"), "pub fn f() {}\n");
    load_or_build_with_records(tmp.path(), false).expect("build");
    assert!(matches!(
      load_with_delta(tmp.path()),
      LoadOutcome::Fresh { .. }
    ));
    tmp
  }

  /// A cache written by another version was extracted by other adapters:
  /// files that did not change since would keep that answer (#81).
  #[test]
  fn a_prerelease_is_older_than_its_release() {
    assert!(is_newer("4.9.0-rc.1", "4.8.0"));
    assert!(is_newer("4.9.0", "4.9.0-rc.1"));
    assert!(!is_newer("4.9.0-rc.1", "4.9.0"));
    assert!(!is_newer("4.9.0-rc.2", "4.9.0-rc.1"));
    assert!(!is_newer("4.9.0+build.7", "4.9.0"));
    assert!(!is_newer("4.8.0", "4.8.0"));
    assert!(!is_newer("not a version", "4.8.0"));
  }

  #[test]
  fn a_cache_from_another_version_is_rebuilt() {
    let tmp = cached_repo();
    let bytes = fs::read(cache_path(tmp.path())).unwrap();
    let mut cf: CacheFile = decode(&bytes).unwrap();
    cf.version = "0.0.0".to_string();
    let bytes = encode(&cf).unwrap();
    fs::write(cache_path(tmp.path()), crate::search::cache::seal(bytes)).unwrap();
    assert!(matches!(
      load_with_delta(tmp.path()),
      LoadOutcome::Missing { stamp: Some(_) }
    ));
  }

  /// A cache from before the version was stored does not decode, and is
  /// rebuilt, so adding the field needs no schema bump.
  #[test]
  fn a_cache_with_no_version_is_rebuilt() {
    #[derive(Serialize)]
    struct Unversioned {
      schema: String,
      graph: UnifiedGraph,
      files: Vec<FileRecord>,
    }
    let tmp = cached_repo();
    let bytes = fs::read(cache_path(tmp.path())).unwrap();
    let cf: CacheFile = decode(&bytes).unwrap();
    let old = Unversioned {
      schema: cf.schema,
      graph: cf.graph,
      files: cf.files,
    };
    let bytes = encode(&old).unwrap();
    fs::write(cache_path(tmp.path()), crate::search::cache::seal(bytes)).unwrap();
    assert!(matches!(
      load_with_delta(tmp.path()),
      LoadOutcome::Missing { stamp: Some(_) }
    ));
  }

  /// A byte changed where the file still decodes is caught by the checksum,
  /// and the cache rebuilt, as a truncated one is (#202); a cache written
  /// before the checksum is rebuilt the same way.
  #[test]
  fn a_cache_whose_bytes_changed_is_rebuilt() {
    let tmp = cached_repo();
    let mut bytes = fs::read(cache_path(tmp.path())).unwrap();
    let at = bytes
      .windows(b"src/lib.rs".len())
      .position(|w| w == b"src/lib.rs")
      .unwrap();
    bytes[at] = b'S';
    // The damaged payload still decodes: only the checksum tells.
    assert!(decode::<CacheFile>(&bytes).is_ok());
    fs::write(cache_path(tmp.path()), &bytes).unwrap();
    assert!(matches!(
      load_with_delta(tmp.path()),
      LoadOutcome::Missing { stamp: Some(_) }
    ));

    let unsealed = &bytes[..bytes.len() - 8];
    fs::write(cache_path(tmp.path()), unsealed).unwrap();
    assert!(matches!(
      load_with_delta(tmp.path()),
      LoadOutcome::Missing { stamp: Some(_) }
    ));
  }

  /// A binary from before the version field reads `schema` first and then
  /// `graph` where `version` now is. That misread usually fails, but bincode
  /// does not reject trailing bytes, so only the schema makes the rejection
  /// certain after a downgrade (#81).
  #[test]
  fn an_older_binary_rejects_this_cache_by_its_schema() {
    #[derive(Deserialize)]
    struct SchemaOnly {
      schema: String,
    }
    let tmp = cached_repo();
    let bytes = fs::read(cache_path(tmp.path())).unwrap();
    let head: SchemaOnly = decode(&bytes).unwrap();
    assert_ne!(head.schema, "ast-bro.graph-index.v8");
  }

  /// A call edge stores the imports in scope at its call site (Elixir).
  /// bincode reads fields by position, so a field left out when empty
  /// makes the whole cache undecodable, and every query rebuilds it.
  #[test]
  fn a_call_graph_with_imports_decodes_from_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(&root.join("mix.exs"), "defmodule App.MixProject do\nend\n");
    write(
      &root.join("lib/m.ex"),
      "defmodule M do\n  def f(x), do: x\nend\n",
    );
    write(
      &root.join("lib/u.ex"),
      "defmodule U do\n  import M\n  def go(x), do: f(x)\nend\n",
    );
    shared::forget(root);
    shared::get_or_init(root).expect("cold get_or_init");
    shared::promote_calls(root, |g| {
      crate::calls::build::build_call_graph(root, &g.deps)
    })
    .expect("promote_calls");
    shared::forget(root);

    let bytes = fs::read(cache_path(root)).expect("read promoted cache");
    let cf: CacheFile = decode(&bytes).expect("decode promoted");
    let calls = cf.graph.calls.expect("promoted cache carries calls");
    assert!(
      calls
        .forward
        .values()
        .flatten()
        .any(|e| !e.imports.is_empty()),
      "the edge from `U.go` carries the import of `M`"
    );
  }

  /// Cold build → on-disk cache has `calls: None`. After `promote_calls`,
  /// re-reading and decoding the file directly (NOT via the in-memory
  /// registry) must show `calls: Some(...)`. Then `forget` + `get_or_init`
  /// must return an Arc whose calls half is still present, proving the
  /// load path round-trips the option correctly.
  #[test]
  fn promote_calls_persists_calls_half_to_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    write(
      &root.join("Cargo.toml"),
      "[package]\nname = \"persist_smoke\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    write(
      &root.join("src/lib.rs"),
      "pub fn callee() {}\npub fn caller() { callee(); }\n",
    );

    // 1. Cold build via the production path. Ensures the in-memory
    //    registry slot exists for the later promote_calls call.
    shared::forget(root);
    let cold = shared::get_or_init(root).expect("cold get_or_init");
    assert!(cold.calls.is_none(), "fresh build should not promote");

    let bytes = fs::read(cache_path(root)).expect("read cold cache");
    let cf: CacheFile = decode(&bytes).expect("decode cold");
    assert!(
      cf.graph.calls.is_none(),
      "on-disk cold cache should be calls: None"
    );

    // 2. Promote and re-read the bytes from disk.
    shared::promote_calls(root, |g| {
      crate::calls::build::build_call_graph(root, &g.deps)
    })
    .expect("promote_calls");

    let bytes = fs::read(cache_path(root)).expect("read promoted cache");
    let cf: CacheFile = decode(&bytes).expect("decode promoted");
    let calls = cf
      .graph
      .calls
      .expect("promoted cache must persist calls: Some");
    assert!(
      calls.forward.values().any(|edges| !edges.is_empty()),
      "persisted call graph should carry edges"
    );

    // 3. Drop the in-memory entry and reload — the production load
    //    path must surface calls: Some after rehydration.
    shared::forget(root);
    let reloaded = shared::get_or_init(root).expect("reload after forget");
    assert!(
      reloaded.calls.is_some(),
      "reload from disk must see promoted calls"
    );
  }

  /// The incremental update resolves an unchanged file from the imports
  /// the cache holds, without parsing it again (#93). The cached imports of
  /// `a.py` are changed to name `c` while the file still says `b`: only an
  /// update that decoded them and kept them can give `a.py → c.py`. A
  /// failed decode rebuilds, and a re-parse reads the file; both give
  /// `a.py → b.py`.
  #[test]
  fn an_incremental_update_resolves_an_unchanged_file_from_its_cached_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(&root.join("a.py"), "import b\n");
    write(&root.join("b.py"), "X = 1\n");
    write(&root.join("c.py"), "Y = 1\n");
    load_or_build_with_records(&root, false).expect("build");

    let a = root.join("a.py");
    let bytes = fs::read(cache_path(&root)).unwrap();
    let mut cf: CacheFile = decode(&bytes).unwrap();
    let imports = cf.graph.deps.imports.get_mut(&a).expect("a.py cached");
    assert_eq!(imports.len(), 1);
    imports[0].spec = "c".to_string();
    let bytes = encode(&cf).unwrap();
    fs::write(cache_path(&root), crate::search::cache::seal(bytes)).unwrap();

    // A change elsewhere, so the load takes the incremental path.
    write(&root.join("b.py"), "X = 22\n");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
    let (graph, _) = load_or_build_with_records(&root, false).expect("update");
    let targets: Vec<&PathBuf> = graph.deps.forward[&a].iter().map(|e| &e.target).collect();
    assert_eq!(targets, vec![&root.join("c.py")]);
  }

  /// A tree with every kind of file the graph and the search corpus disagree
  /// on: a hidden source file, one over the search size cap, a `go.mod`,
  /// the root manifests, a member `Cargo.toml`, and Markdown the graph
  /// never reads.
  fn mixed_inputs() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(&root.join("a.py"), "import b\n");
    write(&root.join("b.py"), "X = 1\n");
    write(&root.join(".cfg/h.py"), "import b\n");
    write(
      &root.join("big.py"),
      &format!("import b\n{}\n", "#".repeat(2_100_000)),
    );
    write(&root.join("svc/go.mod"), "module example.com/svc\n");
    write(&root.join("svc/main.go"), "package main\n");
    write(&root.join("Cargo.toml"), "[package]\nname = \"x\"\n");
    write(
      &root.join("crates/core/Cargo.toml"),
      "[package]\nname = \"x-core\"\n",
    );
    write(&root.join("crates/core/src/lib.rs"), "pub fn read() {}\n");
    write(&root.join("tsconfig.json"), "{}\n");
    write(&root.join("composer.json"), "{}\n");
    write(&root.join("README.md"), "# Title\n");
    (tmp, root)
  }

  /// The records cover what the graph depends on (#123): the contents of
  /// every file the index reads, each `go.mod`, the root manifests and each
  /// member `Cargo.toml` (#145); and
  /// the existence of every other file, which a relative import may name.
  /// Only the first set is fingerprinted.
  #[test]
  fn records_cover_the_files_the_deps_graph_reads() {
    let (_tmp, root) = mixed_inputs();
    let records = collect_file_records(&root).unwrap();
    let mut contents: Vec<&str> = Vec::new();
    let mut existence: Vec<&str> = Vec::new();
    for r in &records {
      if *r == existence_record(r.path.clone()) {
        existence.push(&r.path);
      } else {
        contents.push(&r.path);
      }
    }
    contents.sort();
    let idx = crate::deps::resolver::build_suffix_index(&root);
    let mut want: Vec<String> = idx
      .by_file
      .keys()
      .map(|p| {
        p.strip_prefix(&root)
          .unwrap()
          .to_string_lossy()
          .replace('\\', "/")
      })
      .chain(
        [
          "svc/go.mod",
          "Cargo.toml",
          "crates/core/Cargo.toml",
          "tsconfig.json",
          "composer.json",
        ]
        .map(String::from),
      )
      .collect();
    want.sort();
    assert_eq!(contents, want);
    assert_eq!(existence, vec!["README.md"]);
  }

  /// A `Cargo.toml` the ignore files leave out of the walk is still
  /// fingerprinted when it sits above a walked Rust file, since the call
  /// graph reads it; one above no Rust file is not.
  #[test]
  fn records_cover_an_ignored_manifest_above_a_rust_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    write(
      &root.join(".ast-bro-ignore"),
      "crates/core/Cargo.toml\ndocs/Cargo.toml\n",
    );
    write(
      &root.join("crates/core/Cargo.toml"),
      "[package]\nname = \"x-core\"\n",
    );
    write(&root.join("crates/core/src/lib.rs"), "pub fn read() {}\n");
    write(&root.join("docs/Cargo.toml"), "[package]\nname = \"d\"\n");
    write(&root.join("docs/a.md"), "# A\n");
    let records = collect_file_records(&root).unwrap();
    let paths: Vec<&str> = records.iter().map(|r| r.path.as_str()).collect();
    assert!(paths.contains(&"crates/core/Cargo.toml"), "{paths:?}");
    assert!(!paths.contains(&"docs/Cargo.toml"), "{paths:?}");
  }

  /// An edit to a file whose existence alone counts is no change; adding
  /// or deleting one is.
  #[test]
  fn only_the_existence_of_a_non_input_counts() {
    let (_tmp, root) = mixed_inputs();
    load_or_build_with_records(&root, false).expect("build");
    write(&root.join("README.md"), "# Another title, longer\n");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Fresh { .. }));
    fs::remove_file(root.join("README.md")).unwrap();
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
  }

  /// The walk that writes the records and the walk that checks them are
  /// the same one: a build, and then an update, both load as fresh. A
  /// mismatch would show every load as a delta.
  #[test]
  fn the_next_load_is_fresh_after_a_build_and_after_an_update() {
    let (_tmp, root) = mixed_inputs();
    load_or_build_with_records(&root, false).expect("build");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Fresh { .. }));
    write(&root.join(".cfg/h.py"), "import a\n");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
    load_or_build_with_records(&root, false).expect("update");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Fresh { .. }));
    // A file whose existence alone counts, added and then deleted: each is
    // one update, and the update's records hold it.
    write(&root.join("notes.txt"), "later\n");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
    load_or_build_with_records(&root, false).expect("update after an add");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Fresh { .. }));
    fs::remove_file(root.join("notes.txt")).unwrap();
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
    load_or_build_with_records(&root, false).expect("update after a delete");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Fresh { .. }));
  }

  /// A tree where `a.py` imports `b`, for the race tests.
  fn race_tree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(&root.join("a.py"), "import b\n");
    write(&root.join("b.py"), "X = 1\n");
    write(&root.join("c.py"), "Y = 1\n");
    (tmp, root)
  }

  /// An editor saves `a.py` after the build read it: the graph holds the
  /// old import, so the next load must not call it fresh. The fingerprints
  /// are taken before the build for this.
  #[test]
  fn an_edit_during_a_build_is_seen_by_the_next_load() {
    let (_tmp, root) = race_tree();
    build_with_records_by(&root, None, |r| {
      let deps = build_graph(r);
      write(&r.join("a.py"), "import c\nimport b\n");
      deps
    })
    .expect("build");
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
  }

  /// Two processes found no cache and built: the one that finished second
  /// replaced the first one's file, with the call graph it may already have
  /// promoted (#164). A build saves only over the file its load found.
  #[test]
  fn a_build_saves_only_over_the_file_its_load_found() {
    let (_tmp, root) = race_tree();
    let LoadOutcome::Missing { stamp: found } = load_with_delta(&root) else {
      panic!("a cache before any build");
    };
    assert_eq!(found, None);
    let mut theirs = None;
    let (_, _, held) = build_with_records_by(&root, Some(found), |r| {
      let records = collect_file_records(r).unwrap();
      save(r, &UnifiedGraph::from_deps(build_graph(r)?), &records).unwrap();
      theirs = disk_stamp(r);
      build_graph(r)
    })
    .expect("build");
    assert!(theirs.is_some());
    assert_eq!(
      disk_stamp(&root),
      theirs,
      "the other build's file was replaced"
    );
    assert_ne!(held, theirs, "the session would not reload the other build");
  }

  fn set_mtime(p: &Path, secs: u64) {
    let file = fs::File::options().write(true).open(p).unwrap();
    file
      .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
      .unwrap();
  }

  /// A file touched with no change is not parsed again. An editor saves it
  /// after the load hashed it and before the patch: its record must still
  /// describe what the load hashed, so the next load sees the edit.
  #[test]
  fn an_edit_to_a_touched_file_before_the_patch_is_seen_by_the_next_load() {
    let (_tmp, root) = race_tree();
    load_or_build_with_records(&root, false).expect("build");
    set_mtime(&root.join("a.py"), 1_000_000);
    write(&root.join("c.py"), "Y = 2\n");
    let LoadOutcome::Stale {
      mut graph,
      delta,
      prev_records,
      ..
    } = load_with_delta(&root)
    else {
      panic!("the edit to c.py is a delta");
    };
    assert_eq!(delta.mtime_only.len(), 1, "premise: a.py is touched only");
    write(&root.join("a.py"), "import c\n");
    set_mtime(&root.join("a.py"), 2_000_000);
    let records = patch(&mut graph, prev_records, &root, &delta).expect("patch");
    save(&root, &graph, &records).unwrap();
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
  }

  /// The same during a patch: the edit after the patch read the file must
  /// stay visible to the next load.
  #[test]
  fn an_edit_during_a_patch_is_seen_by_the_next_load() {
    let (_tmp, root) = race_tree();
    load_or_build_with_records(&root, false).expect("build");
    write(&root.join("a.py"), "import c\n");
    let LoadOutcome::Stale {
      mut graph,
      delta,
      prev_records,
      ..
    } = load_with_delta(&root)
    else {
      panic!("the edit is a delta");
    };
    let records = patch_by(&mut graph, prev_records, &root, &delta, |g, r, d| {
      let ok = apply_delta(g, r, d);
      write(&r.join("a.py"), "import b\nimport c\n");
      ok
    })
    .expect("patch");
    save(&root, &graph, &records).unwrap();
    assert!(matches!(load_with_delta(&root), LoadOutcome::Stale { .. }));
  }
}
