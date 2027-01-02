//! Build a suffix index over all source files in the project.
//!
//! For each file `a/b/c.py` we index every path-suffix (`a/b/c`, `b/c`,
//! `c`) to the absolute file path. Python `__init__.py` also indexes
//! the parent directory name so `import a.b` resolves to `a/b/__init__.py`.
//! Java/Kotlin/Scala/C# also index `<package>.<TypeName>` after a
//! dot→slash conversion (the package is parsed from the file's
//! `package` / `namespace` declaration).
//!
//! Elixir files are indexed by the modules they define, in a table of their
//! own: a module name is not a path suffix.

use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::deps::manifest::{
  parse_cargo_target_paths, parse_go_module, JSCONFIG_JSON, PACKAGE_JSON, TSCONFIG_JSON,
};
use crate::file_filter::add_filters;

/// The walk every deps input comes from: hidden files included, ignore
/// files honoured, and neither a directory skipped for its name (`.git`,
/// `node_modules`, ...) nor a linked worktree of the repository entered. The
/// index build and the graph cache's freshness check both use it, so the
/// cache tracks exactly the files the graph reads (#123). Keep only the
/// entries `is_deps_input` accepts.
pub fn deps_walk(root: &Path) -> ignore::Walk {
  let mut builder = WalkBuilder::new(root);
  builder.hidden(false);
  add_filters(&mut builder, root);
  builder.build()
}

/// Whether the deps graph reads this walked file: a `go.mod`, or a source
/// file in one of the deps languages.
pub fn is_deps_input(path: &Path) -> bool {
  is_go_mod(path) || Lang::from_path(path).is_some()
}

fn is_go_mod(path: &Path) -> bool {
  path.file_name().and_then(|s| s.to_str()) == Some("go.mod")
}

/// Per-file metadata collected during the walk.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct IndexedFile {
  pub path: PathBuf,
  pub language: Lang,
  /// Package / namespace declared inside the file, if any. Used for
  /// Java/Kotlin/Scala/C# `<package>.<TypeName>` suffix indexing.
  pub package: Option<String>,
  /// Top-level type names declared in the file (for FQN suffix indexing).
  /// Empty for languages that don't need it (Rust, Python, TS/JS, Go).
  pub top_level_types: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum Lang {
  Rust,
  Python,
  TypeScript,
  Tsx,
  JavaScript,
  Scala,
  Java,
  Kotlin,
  CSharp,
  Go,
  C,
  Cpp,
  Php,
  Ruby,
  Elixir,
  Other,
}

impl Lang {
  pub fn from_path(p: &Path) -> Option<Self> {
    let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    // `.C` is C++ by the convention GCC and Clang follow, not C.
    if ext == "C" {
      return Some(Self::Cpp);
    }
    // Called for every candidate of every call, so no allocation for an
    // extension that is in lower case already.
    let lower;
    let ext = if ext.bytes().any(|b| b.is_ascii_uppercase()) {
      lower = ext.to_ascii_lowercase();
      lower.as_str()
    } else {
      ext
    };
    let lang = match ext {
      "rs" => Self::Rust,
      "py" | "pyi" => Self::Python,
      "ts" | "mts" | "cts" | "d.ts" => Self::TypeScript,
      "tsx" => Self::Tsx,
      "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
      "scala" | "sc" => Self::Scala,
      "java" => Self::Java,
      "kt" | "kts" => Self::Kotlin,
      "cs" => Self::CSharp,
      "go" => Self::Go,
      "c" => Self::C,
      "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hxx" | "hh" | "h++" | "h" => Self::Cpp,
      "php" => Self::Php,
      "rb" => Self::Ruby,
      "ex" | "exs" => Self::Elixir,
      _ => return None,
    };
    // `Cargo.toml`/`go.mod` etc. don't go through here.
    let _ = name;
    Some(lang)
  }
}

/// The suffix index mapping a normalised slash-joined suffix → list of
/// candidate files. We keep multiple candidates because suffix collisions
/// happen (`utils.py` may exist in two packages); resolution picks the
/// one closest to the importer.
#[derive(Debug, Default)]
pub struct SuffixIndex {
  /// Suffix → candidate files. Suffixes use `/` as a separator regardless
  /// of platform; values are stored as absolute paths.
  pub by_suffix: HashMap<String, Vec<PathBuf>>,
  /// File → its own metadata (language, package, types). Populated for
  /// every walked file.
  pub by_file: HashMap<PathBuf, IndexedFile>,
  /// Every Go module declared under the root: `(module path, module
  /// directory)`. The directory is relative to the root in POSIX form
  /// (`""` when `go.mod` sits at the root). Sorted longest-module-path
  /// first — the order `resolve` starts from, which then re-ranks equal
  /// prefixes by distance from the importer. The sort also keeps the
  /// vector independent of directory-walk order, which is not alphabetical.
  ///
  /// Collected during the walk rather than read from `<root>/go.mod`
  /// alone: the graph root is the repository, and a repository may hold
  /// its module in a subdirectory (or hold several modules).
  pub go_modules: Vec<(String, String)>,
  /// The Rust crate roots a `Cargo.toml` names by `path` (`[lib]`,
  /// `[[bin]]`, `[[example]]`, `[[test]]`, `[[bench]]`), as absolute paths. The module walk takes each for a crate
  /// root, beside Cargo's default files.
  pub rust_targets: HashSet<PathBuf>,
  /// The `[lib] path` of each `Cargo.toml` that sets one: the manifest's
  /// folder → the library's crate root, both absolute. Each is also in
  /// `rust_targets`.
  pub rust_libs: HashMap<PathBuf, PathBuf>,
  /// The `rust_libs` crate roots by the folder they sit in, sorted by
  /// name, so `folder_owner` reads one folder's without a scan.
  pub rust_libs_in: HashMap<PathBuf, Vec<PathBuf>>,
  /// The `rust_targets` by the folder they sit in, sorted by name.
  pub rust_targets_in: HashMap<PathBuf, Vec<PathBuf>>,
  /// Elixir module name (`Foo.Bar`) → the files that define it.
  pub elixir_modules: HashMap<String, Vec<PathBuf>>,
  /// Walked `tsconfig.json` and `jsconfig.json` files (excluding ignored
  /// paths), collected during the walk so `detect_aliases` does
  /// not walk the tree again.
  pub ts_configs: Vec<PathBuf>,
  /// Walked `package.json` files (excluding ignored paths), collected during
  /// the walk for workspace package discovery.
  pub package_jsons: Vec<PathBuf>,
  pub root: PathBuf,
}

impl SuffixIndex {
  pub fn lookup(&self, suffix: &str) -> Option<&[PathBuf]> {
    self.by_suffix.get(suffix).map(|v| v.as_slice())
  }
}

/// Walk `root` and build a suffix index of every indexable source file.
/// Honours `.gitignore`, `.ast-bro-ignore`, and the hardcoded denylist
/// (matches the rest of ast-bro).
pub fn build_suffix_index(root: &Path) -> SuffixIndex {
  let mut idx = SuffixIndex {
    root: root.to_path_buf(),
    ..Default::default()
  };

  let mut elixir_files: Vec<PathBuf> = Vec::new();

  for entry in deps_walk(root).flatten() {
    let path = entry.path();
    if !entry.file_type().is_some_and(|ft| ft.is_file()) {
      continue;
    }
    match path.file_name().and_then(|n| n.to_str()) {
      Some("Cargo.toml") => {
        let dir = path.parent().unwrap_or(root);
        for (target, is_lib) in parse_cargo_target_paths(path) {
          // `.` and `..` folded, as the index keys the file
          // (`src/../src/api.rs` is `src/api.rs`).
          let file = super::resolve::lexical_join(dir, &target);
          if is_lib {
            idx.rust_libs.insert(dir.to_path_buf(), file.clone());
          }
          idx.rust_targets.insert(file);
        }
        continue;
      }
      Some(TSCONFIG_JSON | JSCONFIG_JSON) => {
        idx.ts_configs.push(path.to_path_buf());
        continue;
      }
      Some(PACKAGE_JSON) => {
        idx.package_jsons.push(path.to_path_buf());
        continue;
      }
      _ => {}
    }
    if !is_deps_input(path) {
      continue;
    }
    if is_go_mod(path) {
      if let Some(prefix) = parse_go_module(path) {
        let dir = path
          .parent()
          .and_then(|p| p.strip_prefix(root).ok())
          .map(to_posix)
          .unwrap_or_default();
        idx.go_modules.push((prefix, dir));
      }
      continue;
    }
    let Some(lang) = Lang::from_path(path) else {
      continue;
    };

    // Read package/types only when needed.
    let (package, top_level_types) = match lang {
      Lang::Java | Lang::Kotlin | Lang::Scala | Lang::CSharp => {
        extract_package_and_types(path, lang).unwrap_or((None, Vec::new()))
      }
      _ => (None, Vec::new()),
    };

    let info = IndexedFile {
      path: path.to_path_buf(),
      language: lang,
      package: package.clone(),
      top_level_types: top_level_types.clone(),
    };
    idx.by_file.insert(path.to_path_buf(), info);

    // An Elixir file is found by the modules it defines, never by its
    // path: `import json` in Python must not reach `lib/app/json.ex`.
    if lang == Lang::Elixir {
      elixir_files.push(path.to_path_buf());
      continue;
    }

    // Index relative path suffixes (a/b/c, b/c, c) for the file.
    let rel = match path.strip_prefix(root) {
      Ok(r) => r.to_path_buf(),
      Err(_) => continue,
    };
    index_path_suffixes(&mut idx.by_suffix, path, &rel);

    // Python __init__.py also indexes the parent directory name so
    // `import a.b` finds `a/b/__init__.py`.
    if lang == Lang::Python && path.file_name().and_then(|s| s.to_str()) == Some("__init__.py") {
      if let Some(parent) = rel.parent() {
        if !parent.as_os_str().is_empty() {
          let key = parent
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
          idx
            .by_suffix
            .entry(key.clone())
            .or_default()
            .push(path.to_path_buf());
          // Also index just the package name (last segment).
          if let Some(last) = key.rsplit('/').next() {
            idx
              .by_suffix
              .entry(last.to_string())
              .or_default()
              .push(path.to_path_buf());
          }
        }
      }
    }

    // FQN entries for Java/Kotlin/Scala/C#.
    if let Some(pkg) = package {
      for ty in &top_level_types {
        let fqn = format!("{}.{}", pkg, ty).replace('.', "/");
        idx
          .by_suffix
          .entry(fqn)
          .or_default()
          .push(path.to_path_buf());
        // Also index just the type (commonly seen at top-level).
        idx
          .by_suffix
          .entry(ty.clone())
          .or_default()
          .push(path.to_path_buf());
      }
    }
  }

  // Finding a file's modules needs a parse, so it runs after the walk.
  let defined: Vec<(PathBuf, Vec<String>)> = elixir_files
    .into_par_iter()
    .filter_map(|path| {
      let src = crate::file_filter::read_source(&path).ok()?;
      Some((path, crate::adapters::elixir::defined_modules(&src)))
    })
    .collect();
  for (path, modules) in defined {
    for m in modules {
      idx.elixir_modules.entry(m).or_default().push(path.clone());
    }
  }

  // Dedup + stable sort each candidate list.
  for v in idx
    .by_suffix
    .values_mut()
    .chain(idx.elixir_modules.values_mut())
  {
    v.sort();
    v.dedup();
  }

  // The Rust target files by folder, for `folder_owner`.
  for lib in idx.rust_libs.values() {
    if let Some(folder) = lib.parent() {
      let libs = idx.rust_libs_in.entry(folder.to_path_buf()).or_default();
      if !libs.contains(lib) {
        libs.push(lib.clone());
      }
    }
  }
  for target in &idx.rust_targets {
    if let Some(folder) = target.parent() {
      idx
        .rust_targets_in
        .entry(folder.to_path_buf())
        .or_default()
        .push(target.clone());
    }
  }
  for files in idx
    .rust_libs_in
    .values_mut()
    .chain(idx.rust_targets_in.values_mut())
  {
    files.sort();
  }
  // Longest module path first: `example.com/app/tools` must be tried
  // before `example.com/app`, which is a prefix of it.
  idx.go_modules.sort_by(|a, b| {
    b.0
      .len()
      .cmp(&a.0.len())
      .then_with(|| a.0.cmp(&b.0))
      .then_with(|| a.1.cmp(&b.1))
  });

  idx
}

/// A path relative to the root, rendered with `/` separators on every
/// platform (the form the suffix index and `find_dir_file` speak).
fn to_posix(p: &Path) -> String {
  p.components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join("/")
}

fn index_path_suffixes(
  by_suffix: &mut HashMap<String, Vec<PathBuf>>,
  abs_path: &Path,
  rel_path: &Path,
) {
  // Index every suffix of the path *without* the extension. So
  // `src/foo/bar.rs` indexes `src/foo/bar`, `foo/bar`, `bar`.
  let stem_path = match (rel_path.parent(), rel_path.file_stem()) {
    (Some(parent), Some(stem)) => parent.join(stem),
    (None, Some(stem)) => PathBuf::from(stem),
    _ => return,
  };
  let segs: Vec<String> = stem_path
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect();
  if segs.is_empty() {
    return;
  }
  for start in 0..segs.len() {
    let key = segs[start..].join("/");
    by_suffix
      .entry(key)
      .or_default()
      .push(abs_path.to_path_buf());
  }
}

/// Best-effort package + top-level-type extraction for FQN indexing.
/// Uses tiny regex-y parsing rather than a full AST pass — keeps the
/// suffix index build fast enough that a 10k-file repo finishes in
/// well under a second.
fn extract_package_and_types(path: &Path, lang: Lang) -> Option<(Option<String>, Vec<String>)> {
  let src = crate::file_filter::read_source(path).ok()?;
  let src = src.trim_start_matches('\u{feff}');
  let mut package = match lang {
    Lang::Scala => scala_package(src),
    _ => None,
  };
  let mut types: Vec<String> = Vec::new();

  for raw in src.lines() {
    let line = raw.trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
      continue;
    }

    // Package / namespace declaration.
    if package.is_none() {
      let name = match lang {
        Lang::Java | Lang::Kotlin => line.strip_prefix("package "),
        Lang::CSharp => line
          .strip_prefix("namespace ")
          .or_else(|| line.strip_prefix("internal namespace ")),
        _ => None,
      };
      let name = name.map(|rest| package_name(rest.trim_start()).0);
      package = name.filter(|name| !name.is_empty()).map(str::to_string);
    }

    // Top-level types.
    match lang {
      Lang::Java => {
        if let Some(name) = pick_after(line, &["class ", "interface ", "enum ", "record "]) {
          types.push(name);
        }
      }
      Lang::Kotlin => {
        if let Some(name) = pick_after(
          line,
          &[
            "class ",
            "interface ",
            "object ",
            "enum class ",
            "data class ",
            "sealed class ",
          ],
        ) {
          types.push(name);
        }
        if let Some(name) = pick_after(line, &["fun "]) {
          types.push(name);
        }
      }
      Lang::Scala => {
        if let Some(name) = pick_after(
          line,
          &[
            "class ",
            "object ",
            "trait ",
            "enum ",
            "case class ",
            "case object ",
          ],
        ) {
          types.push(name);
        }
      }
      Lang::CSharp => {
        if let Some(name) = pick_after(
          line,
          &[
            "class ",
            "struct ",
            "interface ",
            "record ",
            "enum ",
            "delegate ",
          ],
        ) {
          types.push(name);
        }
      }
      _ => {}
    }
  }

  types.sort();
  types.dedup();

  Some((package, types))
}

/// The package that the clauses at the top of a Scala file open together: `shop.data` for
/// `package shop` and `package data` (#355). One with braces counts only as the first, as
/// other types can follow it.
fn scala_package(src: &str) -> Option<String> {
  let (mut names, mut rest) = (Vec::new(), past_comments(src));
  while let Some(clause) = rest.strip_prefix("package") {
    let (name, behind) = package_name(past_comments(clause));
    if !clause.starts_with([' ', '\t', '\n', '/']) || matches!(name, "" | "object") {
      break;
    }
    rest = past_comments(behind);
    let is_block = rest.starts_with(['{', ':']);
    if !is_block || names.is_empty() {
      names.push(name);
    }
    if is_block {
      break;
    }
  }
  (!names.is_empty()).then(|| names.join("."))
}

/// `text` behind the blanks, the `;` and the comments at its start, which can be nested.
fn past_comments(mut text: &str) -> &str {
  loop {
    text = text.trim_start_matches(|c: char| c.is_whitespace() || c == ';');
    if text.starts_with("//") {
      text = text.split_once('\n').map_or("", |(_, rest)| rest);
      continue;
    }
    let (mut depth, mut at) = (0, 0);
    loop {
      match text.as_bytes().get(at..at + 2) {
        Some(b"/*") => (depth, at) = (depth + 1, at + 2),
        Some(b"*/") if depth > 0 => (depth, at) = (depth - 1, at + 2),
        Some(_) if depth > 0 => at += 1,
        None if depth > 0 => return "",
        _ => {}
      }
      if depth == 0 {
        break;
      }
    }
    if at == 0 {
      return text;
    }
    text = &text[at..];
  }
}

/// The name of a package or a namespace that `text` starts with, and the rest. A part in
/// backticks can have any character.
fn package_name(text: &str) -> (&str, &str) {
  let mut is_quoted = false;
  let end = text.find(|c: char| {
    is_quoted ^= c == '`';
    let is_end = c.is_whitespace() || matches!(c, ';' | '{' | '/' | ':');
    c == '\n' || !is_quoted && is_end
  });
  text.split_at(end.unwrap_or(text.len()))
}

fn pick_after(line: &str, keywords: &[&str]) -> Option<String> {
  for kw in keywords {
    if let Some(idx) = line.find(kw) {
      // Avoid matching inside strings: require keyword at start or after whitespace/access modifier.
      let before = &line[..idx];
      let prev = before.chars().last();
      let ok = matches!(prev, None | Some(' ') | Some('\t') | Some('('));
      if !ok {
        continue;
      }
      let rest = &line[idx + kw.len()..];
      let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
      if name.is_empty() {
        continue;
      }
      // Skip language-keyword false-positives ("class abstract", etc.).
      if matches!(
        name.as_str(),
        "abstract"
          | "static"
          | "public"
          | "private"
          | "protected"
          | "internal"
          | "open"
          | "sealed"
          | "final"
      ) {
        continue;
      }
      return Some(name);
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::Lang;
  use std::path::Path;

  #[test]
  fn uppercase_c_extension_is_c_plus_plus() {
    assert!(matches!(Lang::from_path(Path::new("w.C")), Some(Lang::Cpp)));
    assert!(matches!(Lang::from_path(Path::new("w.c")), Some(Lang::C)));
  }

  #[test]
  fn an_extension_counts_in_any_case() {
    for (file, lang) in [
      ("a.PY", Lang::Python),
      ("a.Rs", Lang::Rust),
      ("api.H", Lang::Cpp),
      ("view.TSX", Lang::Tsx),
    ] {
      assert_eq!(Lang::from_path(Path::new(file)), Some(lang), "{file}");
    }
  }
}
