//! Resolve a Rust module path (`crate::a::b`, `super::x`, `mod x;`) by a
//! walk of the module tree, as rustc walks it (#135, #133, #154).
//!
//! A path starts at a module: the crate root for `crate::` and for the
//! package's own crate name (unless, inside the library, a child module of
//! the file's module has that name), the file's own module for `self::`,
//! `mod x;` and a first segment that names one of its child modules, and
//! one module up for each `super::`. Each next segment is a
//! child module, `<dir>/<seg>.rs` or `<dir>/<seg>/mod.rs`, and the rest of
//! the path names an item in the last module file found.
//!
//! The walk asks the suffix index which files exist (`idx.by_file`), never
//! the disk: the index holds what a cold build walked, so an incremental
//! update that resolves the same imports gives the same edges.

use std::path::{Path, PathBuf};

use super::build::SuffixIndex;
use super::resolve::{pick_closest, ResolveCtx};
use crate::core::Visible;

/// A module: the file that defines it, and the folder its child modules
/// live in.
struct Module {
  file: PathBuf,
  dir: PathBuf,
}

/// Resolve the Rust path `spec` (segments joined by `::`). Returns the
/// file and whether the last segment named a module file: `mod x;` names
/// a file, so it resolves only then. A path that starts at no module of
/// this crate (`std::…`, another crate, a first segment that names no
/// child module) goes to the suffix lookup.
pub(super) fn resolve_rust(
  spec: &str,
  ctx: &ResolveCtx<'_>,
  idx: &SuffixIndex,
) -> Option<(PathBuf, bool)> {
  let segs: Vec<&str> = spec.split("::").collect();
  match start(&segs, ctx, idx)? {
    Start::At(module, rest) => {
      let w = walk(module, &segs[rest..], ctx, idx);
      let last = w.last_is_file();
      Some((w.file, last))
    }
    Start::Outside(from) => suffix_lookup(&segs[from..], ctx, idx),
  }
}

/// Resolve the Rust path `spec` to the item it names, for a call: the
/// module file the walk ends at, the inline modules in that file that come
/// before the path's own segments, and how many of the last segments name
/// items inside that file (`Engine` in `crate::engine::Engine`, `inner`
/// for an inline `mod inner { … }`). The inline modules come from a
/// `super` that climbs into one: in `src/a/child.rs` under `mod a { mod
/// child; }`, `super::f` is `a::f` in `src/lib.rs`. `None` when the path
/// starts at no module of this crate: a call through it is not looked up
/// by suffix.
pub fn resolve_rust_item(
  spec: &str,
  ctx: &ResolveCtx<'_>,
  idx: &SuffixIndex,
) -> Option<(PathBuf, Vec<String>, usize)> {
  let segs: Vec<&str> = spec.split("::").collect();
  match start(&segs, ctx, idx)? {
    Start::At(module, rest) => {
      let start_file = module.file.clone();
      let inline = inline_path(&module, idx);
      let w = walk(module, &segs[rest..], ctx, idx);
      // A module file below the start owns the items, not the start's.
      let inline = if w.file == start_file {
        inline
      } else {
        Vec::new()
      };
      Some((w.file, inline, w.items))
    }
    Start::Outside(_) => None,
  }
}

/// The `mod` declarations that the `super` climb of the Rust path `spec`
/// takes for granted where it enters an inline module of another file:
/// for each such step, that file and the path of the declaration in it
/// (`src/lib.rs` and `a::b::child` for `super::super::f` in
/// `src/a/b/child.rs` under `mod a { mod b { mod child; } }`). The walk
/// reads folders, so it takes a folder that no module file owns for an
/// inline module of that name, also when a `#[path]` module elsewhere
/// loads the file. Only these declarations say the file sits in it.
pub fn rust_inline_decls(
  spec: &str,
  ctx: &ResolveCtx<'_>,
  idx: &SuffixIndex,
) -> Vec<(PathBuf, Vec<String>)> {
  let ups = spec.split("::").take_while(|s| *s == "super").count();
  let mut out = Vec::new();
  let mut module = module_of(ctx.from_file.to_path_buf(), idx);
  for _ in 0..ups {
    let Some(parent) = parent_module(&module, idx) else {
      break;
    };
    if parent.file != module.file {
      let mut path = inline_path(&parent, idx);
      if let Some(name) = module.dir.file_name().and_then(|n| n.to_str()) {
        if !path.is_empty() {
          path.push(name.to_string());
          out.push((parent.file.clone(), path));
        }
      }
    }
    module = parent;
  }
  out
}

/// The inline modules `module` sits in inside its file: the folders from
/// the file's own module folder down to `module.dir` (`a` for `mod a {
/// … }` in `src/lib.rs`, whose children live in `src/a/`). Empty for the
/// file's own module.
fn inline_path(module: &Module, idx: &SuffixIndex) -> Vec<String> {
  let own = module_of(module.file.clone(), idx).dir;
  module
    .dir
    .strip_prefix(&own)
    .map(|rel| {
      rel
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
        .collect()
    })
    .unwrap_or_default()
}

/// Where a path starts.
enum Start {
  /// At a module of this crate. The walk goes on from the segment at the
  /// index.
  At(Module, usize),
  /// At no module of this crate: the suffix lookup takes the segments from
  /// the index on.
  Outside(usize),
}

/// The module `segs` starts at: the crate root for `crate` and for the
/// package's own crate name (unless, inside the library, a child module of
/// the file's module has that name), the file's own module for `self` and
/// for a first segment that names one of its child modules, and one module
/// up for each `super`. `None` for `super` above a crate root.
fn start(segs: &[&str], ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<Start> {
  let from = ctx.from_file;
  Some(match segs[0] {
    "crate" => match crate_root(from, idx) {
      Some(root) => Start::At(module_of(root, idx), 1),
      // No crate root above the file: keep the suffix lookup.
      None => Start::Outside(1),
    },
    "self" | "super" => {
      let ups = segs.iter().take_while(|s| **s == "super").count();
      let mut module = module_of(from.to_path_buf(), idx);
      for _ in 0..ups {
        // `super` above a crate root names no module.
        module = parent_module(&module, idx)?;
      }
      Start::At(module, ups.max(1))
    }
    name => {
      // A first segment names a child module of the current module when
      // one has the name and a `mod` declares it (rustc's 2018 paths:
      // `mod common; use common::x;`).
      let here = module_of(from.to_path_buf(), idx);
      let child = child_module(&here.dir, name, idx).is_some()
        && ctx
          .rust_mods
          .is_none_or(|mods| mods.iter().any(|m| m == name));
      if Some(name) == ctx.rust_crate_name {
        // The library's crate root: the root manifest's `[lib] path`, else
        // `src/lib.rs`.
        let lib = idx
          .rust_libs
          .get(&idx.root)
          .cloned()
          .unwrap_or_else(|| idx.root.join("src").join("lib.rs"));
        if !idx.by_file.contains_key(&lib) {
          return Some(Start::Outside(0));
        }
        // The crate's own name is an extern crate only to the package's
        // other crates (`main.rs`, `src/bin/`, `tests/`). A child module
        // of the name comes first: inside the library it shadows the
        // name, and in another crate, where a `mod` must declare it,
        // rustc rejects the path as ambiguous, so the module is the answer
        // kept from before. Without the file's `mod` list (the call
        // resolver) a module file there is not known to be declared, and
        // in a call path a declared module comes before the extern crate:
        // the path may name either, so it starts at no module of the crate.
        let in_lib = crate_root(from, idx).as_ref() == Some(&lib);
        if child && (ctx.rust_mods.is_some() || in_lib) {
          Start::At(here, 0)
        } else if child {
          Start::Outside(0)
        } else {
          Start::At(module_of(lib, idx), 1)
        }
      } else if child {
        Start::At(here, 0)
      } else {
        Start::Outside(0)
      }
    }
  })
}

/// Where a walk ends.
struct Walked {
  /// The last module file found.
  file: PathBuf,
  /// How many segments follow the one that named that file: all of them
  /// when none did.
  items: usize,
  /// Whether the walk had any segment.
  any: bool,
}

impl Walked {
  /// Whether the last segment named that file.
  fn last_is_file(&self) -> bool {
    self.any && self.items == 0
  }
}

/// Follow `segs` down from `start`. A segment with no module file may be
/// an inline module (`mod a { … }`), whose children live in `<dir>/a/`,
/// so the walk goes on below it. The answer is the last module file found,
/// or the start module's file when no segment names one. A module
/// `#[path = "…"]` places goes on from the file it names; only at the
/// top of a file, as one below an inline module is that module's.
fn walk(start: Module, segs: &[&str], ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Walked {
  let Module { mut file, mut dir } = start;
  let mut items = segs.len();
  // The walk is at the top of `file`, not inside one of its inline
  // modules.
  let mut at_top = true;
  for (i, seg) in segs.iter().enumerate() {
    let placed = ctx
      .rust_path_mods
      .filter(|_| at_top)
      .and_then(|m| m.get(&(file.clone(), seg.to_string())))
      .cloned();
    if let Some(placed) = placed {
      let module = module_of(placed, idx);
      file = module.file;
      dir = module.dir;
      items = segs.len() - i - 1;
      continue;
    }
    let child = child_module(&dir, seg, idx);
    dir = dir.join(seg);
    at_top = child.is_some();
    if let Some(child) = child {
      file = child;
      items = segs.len() - i - 1;
    }
  }
  Walked {
    file,
    items,
    any: !segs.is_empty(),
  }
}

/// The file of the child module `seg` of the module whose children live
/// in `dir`: `<dir>/<seg>.rs` or `<dir>/<seg>/mod.rs`, when the index
/// holds one.
fn child_module(dir: &Path, seg: &str, idx: &SuffixIndex) -> Option<PathBuf> {
  [dir.join(format!("{seg}.rs")), dir.join(seg).join("mod.rs")]
    .into_iter()
    .find(|c| idx.by_file.contains_key(c))
}

/// The module `file` defines, and the folder of its child modules.
/// `mod.rs` and a crate root keep their children beside themselves; any
/// other `x.rs` keeps them in `x/` beside it.
fn module_of(file: PathBuf, idx: &SuffixIndex) -> Module {
  let parent = file.parent().unwrap_or(Path::new("")).to_path_buf();
  let dir = match file.file_stem() {
    Some(stem) if file_name(&file) != "mod.rs" && !is_crate_root(&file, idx) => parent.join(stem),
    _ => parent,
  };
  Module { file, dir }
}

/// Whether `file` is a crate root. `lib.rs` and `main.rs` are, unless a
/// module file owns their folder (`src/feature.rs` with `mod lib;`) or,
/// for `lib.rs`, a `[lib] path` names another file in it. Any
/// other file but `mod.rs` is one when no module owns its folder, as
/// `src/bin/tool.rs` or `tests/it.rs`.
fn is_crate_root(file: &Path, idx: &SuffixIndex) -> bool {
  // A file `Cargo.toml` names by `path` (`[lib]`, `[[bin]]`) is a root.
  if idx.rust_targets.contains(file) {
    return true;
  }
  let Some(folder) = file.parent() else {
    return false;
  };
  match file_name(file) {
    "mod.rs" => false,
    // A `[lib] path` that names another file in the folder is the
    // library's root, so `lib.rs` there is a module of it.
    "lib.rs" if lib_path_in(folder, idx).is_some_and(|lib| lib != file) => false,
    "lib.rs" | "main.rs" => ![owning_beside(folder, idx), Some(folder.join("mod.rs"))]
      .into_iter()
      .flatten()
      .any(|c| idx.by_file.contains_key(&c)),
    _ => folder_owner(folder, idx).is_none(),
  }
}

/// The module one above `module`, or `None` above a crate root or when
/// no module file owns the folder above.
fn parent_module(module: &Module, idx: &SuffixIndex) -> Option<Module> {
  if module.file.parent() == Some(module.dir.as_path()) && is_crate_root(&module.file, idx) {
    return None;
  }
  let dir = module.dir.parent()?.to_path_buf();
  let file = folder_owner(&dir, idx)?;
  Some(Module { file, dir })
}

/// The module file that owns `folder`: `<folder>.rs` beside it, `mod.rs`
/// in it, or a crate root in it: a `[lib] path`, `lib.rs`, `main.rs`, then
/// a `[[bin]] path` (the first by name). A library comes before a binary
/// whatever its file name, and the `[lib] path` is the library's root
/// also beside a `lib.rs`. A module comes first: `src/feature.rs` with
/// `mod lib;` owns `src/feature/`, and its `lib.rs` is a child module
/// (`is_crate_root`). A folder with none of them belongs to an inline
/// module (`mod checks { mod x; }`), so the file one folder up owns it.
/// Each file in a Cargo target folder is a crate root (`target_folder`),
/// so no file owns one, and the search stops there, at a folder named
/// `bin`, and at the project root.
fn folder_owner(folder: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  let mut folder = folder;
  loop {
    if target_folder(folder, idx) {
      return None;
    }
    let bin = || first_indexed(idx.rust_targets_in.get(folder), idx);
    let found = [
      owning_beside(folder, idx),
      Some(folder.join("mod.rs")),
      lib_path_in(folder, idx),
      Some(folder.join("lib.rs")),
      Some(folder.join("main.rs")),
    ]
    .into_iter()
    .flatten()
    .find(|c| idx.by_file.contains_key(c))
    .or_else(bin);
    if found.is_some() {
      return found;
    }
    if folder == idx.root || !folder.starts_with(&idx.root) || folder.file_name()? == "bin" {
      return None;
    }
    folder = folder.parent()?;
  }
}

/// Whether `folder` is a Cargo target folder: `tests/`, `examples/` or
/// `benches/` at a package root, or `src/bin/`. Each file in it is a crate
/// root, also beside a `main.rs` (`tests/main.rs` is the test `main`). A
/// folder of one of these names below a `src/` folder, or one that a module
/// owns (`tests.rs` beside it, `tests/mod.rs`), is a module folder.
fn target_folder(folder: &Path, idx: &SuffixIndex) -> bool {
  let Some(parent) = folder.parent() else {
    return false;
  };
  let has = |c: PathBuf| idx.by_file.contains_key(&c);
  match folder.file_name().and_then(|n| n.to_str()) {
    Some("bin") => parent.file_name().is_some_and(|n| n == "src"),
    Some("tests" | "examples" | "benches") => {
      let below_src = parent
        .strip_prefix(&idx.root)
        .unwrap_or(parent)
        .components()
        .any(|c| c.as_os_str() == "src");
      !below_src && !owning_beside(folder, idx).is_some_and(has) && !has(folder.join("mod.rs"))
    }
    _ => false,
  }
}

/// The `[lib] path` in `folder` (the first by name), when a `Cargo.toml`
/// names one there and the index holds the file.
fn lib_path_in(folder: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  first_indexed(idx.rust_libs_in.get(folder), idx)
}

/// The first of `files` (sorted by name) that the index holds.
fn first_indexed(files: Option<&Vec<PathBuf>>, idx: &SuffixIndex) -> Option<PathBuf> {
  files?
    .iter()
    .find(|f| idx.by_file.contains_key(*f))
    .cloned()
}

/// `<folder>.rs` beside `folder`.
fn beside(folder: &Path) -> Option<PathBuf> {
  let mut name = folder.file_name()?.to_os_string();
  name.push(".rs");
  Some(folder.parent()?.join(name))
}

/// [`beside`], unless `Cargo.toml` names that file by `path`: a crate root
/// keeps its children beside itself, so it owns no folder of its name
/// (`[[bin]] path = "src.rs"` owns no file in `src/`).
fn owning_beside(folder: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  beside(folder).filter(|b| !idx.rust_targets.contains(b))
}

/// The least visible names of the module file `of` that the file `from` sees:
/// its private ones from that module and every one below it, its `pub(super)`
/// ones from the module around it and below, its `pub(crate)` ones from its
/// crate.
pub fn rust_sees(from: &Path, of: &Path, idx: &SuffixIndex) -> Visible {
  let with_those_around = |file: &Path| {
    let first = module_of(file.to_path_buf(), idx);
    let modules = std::iter::successors(Some(first), |m| parent_module(m, idx));
    modules.map(|m| m.file).collect::<Vec<_>>()
  };
  let (from, of) = (with_those_around(from), with_those_around(of));
  match of.iter().position(|m| from.contains(m)) {
    Some(0) => Visible::Own,
    Some(1) => Visible::Parent,
    Some(_) => Visible::Crate,
    None => Visible::All,
  }
}

/// The crate root of `file`: its chain of parent modules ends there. A
/// chain that ends at a `mod.rs` no module declares has no known root,
/// unless `Cargo.toml` names that `mod.rs` by `path`.
fn crate_root(file: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  let mut module = module_of(file.to_path_buf(), idx);
  while let Some(parent) = parent_module(&module, idx) {
    module = parent;
  }
  (file_name(&module.file) != "mod.rs" || idx.rust_targets.contains(&module.file))
    .then_some(module.file)
}

fn file_name(file: &Path) -> &str {
  file.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// The suffix lookup for a path that starts at no module of this crate:
/// the whole slash-joined path, then with trailing segments dropped.
fn suffix_lookup(
  segs: &[&str],
  ctx: &ResolveCtx<'_>,
  idx: &SuffixIndex,
) -> Option<(PathBuf, bool)> {
  (1..=segs.len())
    .rev()
    .find_map(|n| pick_closest(idx.lookup(&segs[..n].join("/")), ctx))
    .map(|p| (p, false))
}
