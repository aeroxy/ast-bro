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

/// A module: the file that defines it, if any, and the folder its child
/// modules live in.
struct Module {
  file: Option<PathBuf>,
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
  let from = ctx.from_file;
  let (start, rest) = match segs[0] {
    "crate" => match crate_root(from, idx) {
      Some(root) => (module_of(root, idx), &segs[1..]),
      // No crate root above the file: keep the suffix lookup.
      None => return suffix_lookup(&segs[1..].join("/"), ctx, idx),
    },
    "self" => (module_of(from.to_path_buf(), idx), &segs[1..]),
    "super" => {
      let ups = segs.iter().take_while(|s| **s == "super").count();
      let mut module = module_of(from.to_path_buf(), idx);
      for _ in 0..ups {
        // `super` above a crate root names no module.
        module = parent_module(&module, idx)?;
      }
      (module, &segs[ups..])
    }
    name if Some(name) == ctx.rust_crate_name => {
      let lib = idx.root.join("src").join("lib.rs");
      if !idx.by_file.contains_key(&lib) {
        return suffix_lookup(&segs.join("/"), ctx, idx);
      }
      // Inside the library a first segment names an item in scope, a
      // child module of the current module, before an extern crate: the
      // crate's own name is an extern crate only to the package's other
      // crates (`main.rs`, `src/bin/`, `tests/`).
      let here = module_of(from.to_path_buf(), idx);
      if child_module(&here, name, idx).is_some() && crate_root(from, idx).as_ref() == Some(&lib) {
        (here, &segs[..])
      } else {
        (module_of(lib, idx), &segs[1..])
      }
    }
    // Any other first segment names a child module of the current module
    // when one has the name (rustc's 2018 paths: `mod common; use
    // common::x;`); else it starts at no module of this crate.
    name => {
      let here = module_of(from.to_path_buf(), idx);
      if child_module(&here, name, idx).is_none() {
        return suffix_lookup(&segs.join("/"), ctx, idx);
      }
      (here, &segs[..])
    }
  };
  walk(start, rest, idx)
}

/// Follow `segs` down from `start`. A segment with no module file may be
/// an inline module (`mod a { … }`), whose children live in `<dir>/a/`,
/// so the walk goes on below it. The answer is the last module file found,
/// or the start module's file when no segment names one.
fn walk(start: Module, segs: &[&str], idx: &SuffixIndex) -> Option<(PathBuf, bool)> {
  let Module { mut file, mut dir } = start;
  let mut last_is_file = false;
  for seg in segs {
    let child = child_module(
      &Module {
        file: None,
        dir: dir.clone(),
      },
      seg,
      idx,
    );
    dir = dir.join(seg);
    last_is_file = child.is_some();
    if child.is_some() {
      file = child;
    }
  }
  file.map(|f| (f, last_is_file))
}

/// The file of `module`'s child module `seg`, `<dir>/<seg>.rs` or
/// `<dir>/<seg>/mod.rs`, when the index holds one.
fn child_module(module: &Module, seg: &str, idx: &SuffixIndex) -> Option<PathBuf> {
  [
    module.dir.join(format!("{seg}.rs")),
    module.dir.join(seg).join("mod.rs"),
  ]
  .into_iter()
  .find(|c| idx.by_file.contains_key(c))
}

/// The module `file` defines, and the folder of its child modules.
fn module_of(file: PathBuf, idx: &SuffixIndex) -> Module {
  let dir = module_dir(&file, idx);
  Module {
    file: Some(file),
    dir,
  }
}

/// The folder of `file`'s child modules. `mod.rs` and a crate root keep
/// them beside themselves; any other `x.rs` keeps them in `x/` beside it.
fn module_dir(file: &Path, idx: &SuffixIndex) -> PathBuf {
  let parent = file.parent().unwrap_or(Path::new("")).to_path_buf();
  match file.file_stem() {
    Some(stem) if file_name(file) != "mod.rs" && !is_crate_root(file, idx) => parent.join(stem),
    _ => parent,
  }
}

/// Whether `file` is a crate root. `lib.rs` and `main.rs` are, unless a
/// module file owns their folder (`src/feature.rs` with `mod lib;`). Any
/// other file but `mod.rs` is one when no module owns its folder, as
/// `src/bin/tool.rs` or `tests/it.rs`.
fn is_crate_root(file: &Path, idx: &SuffixIndex) -> bool {
  let Some(folder) = file.parent() else {
    return false;
  };
  match file_name(file) {
    "mod.rs" => false,
    "lib.rs" | "main.rs" => ![beside(folder), Some(folder.join("mod.rs"))]
      .into_iter()
      .flatten()
      .any(|c| idx.by_file.contains_key(&c)),
    _ => folder_owner(folder, idx).is_none(),
  }
}

/// The module one above `module`, or `None` above a crate root or when
/// no module file owns the folder above.
fn parent_module(module: &Module, idx: &SuffixIndex) -> Option<Module> {
  if let Some(file) = &module.file {
    if file.parent() == Some(module.dir.as_path()) && is_crate_root(file, idx) {
      return None;
    }
  }
  let dir = module.dir.parent()?.to_path_buf();
  let file = folder_owner(&dir, idx)?;
  Some(Module {
    file: Some(file),
    dir,
  })
}

/// The module file that owns `folder`: `<folder>.rs` beside it, `mod.rs`
/// in it, or `lib.rs` or `main.rs` in it (a crate root). A module comes
/// first: `src/feature.rs` with `mod lib;` owns `src/feature/`, and its
/// `lib.rs` is a child module (`is_crate_root`). A folder with
/// none of them belongs to an inline module (`mod checks { mod x; }`), so
/// the file one folder up owns it. Each file in a Cargo target folder is a
/// crate root (`target_folder`), so no file owns one, and the search stops
/// there, at a folder named `bin`, and at the project root.
fn folder_owner(folder: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  let mut folder = folder;
  loop {
    if target_folder(folder, idx) {
      return None;
    }
    let found = [
      beside(folder),
      Some(folder.join("mod.rs")),
      Some(folder.join("lib.rs")),
      Some(folder.join("main.rs")),
    ]
    .into_iter()
    .flatten()
    .find(|c| idx.by_file.contains_key(c));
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
      !below_src && !beside(folder).is_some_and(has) && !has(folder.join("mod.rs"))
    }
    _ => false,
  }
}

/// `<folder>.rs` beside `folder`.
fn beside(folder: &Path) -> Option<PathBuf> {
  let mut name = folder.file_name()?.to_os_string();
  name.push(".rs");
  Some(folder.parent()?.join(name))
}

/// The crate root of `file`: its chain of parent modules ends there. A
/// chain that ends at a `mod.rs` no module declares has no known root.
fn crate_root(file: &Path, idx: &SuffixIndex) -> Option<PathBuf> {
  let mut module = module_of(file.to_path_buf(), idx);
  while let Some(parent) = parent_module(&module, idx) {
    module = parent;
  }
  module.file.filter(|f| file_name(f) != "mod.rs")
}

fn file_name(file: &Path) -> &str {
  file.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// The suffix lookup for a path that starts at no module of this crate:
/// the whole slash-joined key, then with trailing segments dropped.
fn suffix_lookup(key: &str, ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<(PathBuf, bool)> {
  let mut parts: Vec<&str> = key.split('/').collect();
  while !parts.is_empty() {
    if let Some(p) = pick_closest(idx.lookup(&parts.join("/")), ctx.from_file) {
      return Some((p, false));
    }
    parts.pop();
  }
  None
}
