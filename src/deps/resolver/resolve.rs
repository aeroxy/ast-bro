//! Resolve a single import string against the suffix index.
//!
//! Two kinds of import need no suffix lookup:
//!
//! - **Relative imports** (`.`, `..`, `./x`, `../x`) name a path from the
//!   importer's directory.
//! - **Manifest aliases** (Go `mymod/` prefix, TS `tsconfig.json`
//!   `compilerOptions.paths`, Rust `crate::` prefix) name one from a
//!   directory that the manifest gives.

use std::path::{Path, PathBuf};

use super::build::{Lang, SuffixIndex};
use super::rust_path::resolve_rust;
use crate::calls::resolve::lang_family;

/// Per-call resolution context — what file is doing the import, and which
/// language we're resolving for.
#[derive(Debug, Clone)]
pub struct ResolveCtx<'a> {
  /// The importer file (used for relative resolution and pick-closest).
  pub from_file: &'a Path,
  pub lang: Lang,
  /// Manifest path-alias mappings (TS `tsconfig.json` `paths` field).
  /// Keys are bare prefixes (`@app/`); values are the substitution paths
  /// (`src/app/`), relative to the root, that the prefix expands to.
  pub path_aliases: &'a [crate::deps::manifest::PathAlias],
  /// TS `tsconfig.json` `compilerOptions.baseUrl`, relative to the root: a
  /// bare specifier no `paths` entry maps resolves under it.
  pub base_url: Option<&'a str>,
  /// Root TS `compilerOptions.paths` used as fallback when the importer's
  /// nearest enclosing nested `tsconfig.json` does not match `spec`.
  pub root_path_aliases: &'a [crate::deps::manifest::PathAlias],
  /// Root TS `compilerOptions.baseUrl` used as fallback when the importer's
  /// nearest enclosing nested `tsconfig.json` does not match `spec`.
  pub root_base_url: Option<&'a str>,
  /// TS/JS workspace packages discovered from root `package.json` `"workspaces"`
  /// or `pnpm-workspace.yaml`.
  pub workspace_packages: &'a [crate::deps::manifest::WorkspacePackage],
  /// TS/JS: `true` for CommonJS `require('...')`, `false` for ESM `import`.
  pub is_require: bool,
  /// PHP PSR-4 prefix → directory pairs from `composer.json`. Prefixes are
  /// already in slash form (`App/`) — see `manifest::parse_composer_psr4`.
  /// Sorted longest-first so the resolver picks the most specific match.
  pub php_psr4: &'a [(String, String)],
  /// The Rust crate name of the root package (`[package] name`, `-` as
  /// `_`): a path that starts with it starts at the library root.
  pub rust_crate_name: Option<&'a str>,
  /// Rust: the names of the `mod x;` declarations at the top of the
  /// importer, when the caller has them. Only a `mod` makes a name a child
  /// module: a first segment that names a module file no `mod` declares
  /// (`use foo::run;` beside `src/foo/mod.rs`) starts outside the crate.
  /// `None` reads any child module file as one.
  pub rust_mods: Option<&'a [String]>,
  /// Rust: the module files `#[path = "…"]` names, by the file that
  /// declares the module and its name (`src/lib.rs`, `general` →
  /// `src/arch/general.rs`), so a path through the module reaches its file.
  /// `None` when the caller has no imports of other files to read.
  pub rust_path_mods: Option<&'a std::collections::HashMap<(PathBuf, String), PathBuf>>,
}

impl<'a> ResolveCtx<'a> {
  #[allow(dead_code)]
  pub fn new(from_file: &'a Path, lang: Lang) -> Self {
    Self {
      from_file,
      lang,
      path_aliases: &[],
      base_url: None,
      root_path_aliases: &[],
      root_base_url: None,
      workspace_packages: &[],
      is_require: false,
      php_psr4: &[],
      rust_crate_name: None,
      rust_mods: None,
      rust_path_mods: None,
    }
  }

  /// Build a `ResolveCtx` from `ProjectAliases`, selecting the nearest
  /// enclosing `tsconfig.json` / `jsconfig.json` for `from_file`, with the
  /// root config retained as fallback.
  pub fn from_aliases(
    from_file: &'a Path,
    lang: Lang,
    aliases: &'a crate::deps::manifest::ProjectAliases,
    root: &Path,
  ) -> Self {
    let ((path_aliases, base_url), (root_path_aliases, root_base_url)) =
      aliases.ts_for_with_fallback(from_file, root);
    Self {
      from_file,
      lang,
      path_aliases,
      base_url,
      root_path_aliases,
      root_base_url,
      workspace_packages: &aliases.workspace_packages,
      is_require: false,
      php_psr4: &aliases.php_psr4,
      rust_crate_name: aliases.rust_crate_name.as_deref(),
      rust_mods: None,
      rust_path_mods: None,
    }
  }
}

/// Resolve `spec` to a file in the project, or `None` if external/unresolvable.
pub fn resolve(spec: &str, ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<PathBuf> {
  let spec = spec.trim();
  if spec.is_empty() {
    return None;
  }

  if matches!(ctx.lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript) {
    return resolve_typescript_module(spec, ctx, &idx.root, Some(idx), None);
  }

  if ctx.lang == Lang::Rust {
    return resolve_rust(spec, ctx, idx).map(|(file, _)| file);
  }

  // Python relative imports come in as a key like `./x/y` or
  // `../pkg/util` — `extract` already accounts for the leading dots.
  // `import ".."` and Python's `from .. import *` have no slash.
  let dots = matches!(spec, "." | "..");
  if dots || spec.starts_with("./") || spec.starts_with("../") {
    return resolve_relative_path(spec, ctx, idx);
  }

  // Go `import "mymod/pkg/foo"` — strip the module prefix. The module may
  // live in a subdirectory of the root, and a root may hold several, so
  // every `go.mod` under it is a candidate. Three orderings decide which
  // one the import belongs to, and a lexical tie-break keeps the result
  // independent of walk order:
  //
  //  - the deepest module directory holding the importer first. That is
  //    the module the importer is part of, and Go resolves an import
  //    within it before consulting anything else; a module elsewhere in
  //    the tree is a separate build even when it declares a longer path
  //    that also matches (`testdata/`, a nested checkout, a vendored copy);
  //  - then longest module path, which is what decides among candidates
  //    that do not hold the importer at all — there a nested module beats
  //    the one containing it;
  //  - then, among equal prefixes, the copy nearest the importer, the way
  //    `pick_closest` picks among suffix hits. A root can hold the same
  //    module twice, and an import must not jump into the other copy.
  //
  // A candidate whose directory holds no such package is skipped rather
  // than ending the search: the module path a nested module declares need
  // not mirror its directory.
  if ctx.lang == Lang::Go {
    let trimmed = spec.trim_matches('"');
    let mut candidates: Vec<(Option<usize>, usize, usize, String)> = Vec::new();
    for (prefix, dir) in &idx.go_modules {
      let Some(rest) = trimmed.strip_prefix(prefix.as_str()) else {
        continue;
      };
      // The remainder has to begin at a path boundary: empty names the
      // module's own root package, `/pkg/foo` a subpackage under it.
      // Anything else is a different module that merely shares a
      // prefix — `example.com/dup` against `example.com/dupfoo`.
      let rest = if rest.is_empty() {
        rest
      } else if let Some(r) = rest.strip_prefix('/') {
        r
      } else {
        continue;
      };
      // The root package lives in the module directory itself; a
      // subpackage lives at `<module dir>/<rest>`.
      let key = match (dir.as_str(), rest) {
        ("", r) => r.to_string(),
        (d, "") => d.to_string(),
        (d, r) => format!("{}/{}", d, r),
      };
      let mod_dir = idx.root.join(dir);
      // Depth of the module directory when it holds the importer, so
      // the innermost enclosing module wins; `None` — which sorts
      // below every `Some` — when it does not hold the importer.
      let enclosing = ctx
        .from_file
        .starts_with(&mod_dir)
        .then(|| mod_dir.components().count());
      let closeness = shared_leading_segments(ctx.from_file, &mod_dir);
      candidates.push((enclosing, prefix.len(), closeness, key));
    }
    candidates.sort_by(|a, b| {
      b.0
        .cmp(&a.0)
        .then_with(|| b.1.cmp(&a.1))
        .then_with(|| b.2.cmp(&a.2))
        .then_with(|| a.3.cmp(&b.3))
    });
    for (_, _, _, key) in candidates {
      if let Some(found) = find_dir_file(idx, &key, ctx.from_file) {
        return Some(found);
      }
    }
    // Stdlib, a third-party dependency, or no go.mod at all → external.
    return None;
  }

  // Java/Kotlin/C#/Scala: `import com.foo.Bar;` — slash-joined suffix.
  if matches!(
    ctx.lang,
    Lang::Java | Lang::Kotlin | Lang::CSharp | Lang::Scala
  ) {
    let key = spec.replace('.', "/");
    // Try as-is first (matches `<package>/<TypeName>` index entries).
    if let Some(p) = pick_closest(idx.lookup(&key), ctx) {
      return Some(p);
    }
    // Try with last segment stripped — handles `import foo.Bar.Inner`
    // where Inner is a nested class inside `foo/Bar.java`.
    if let Some((parent, _)) = key.rsplit_once('/') {
      if let Some(p) = pick_closest(idx.lookup(parent), ctx) {
        return Some(p);
      }
    }
    return None;
  }

  // PHP: `use App\Core\Foo;` arrives normalised to `App/Core/Foo`.
  // Resolution order: PSR-4 prefix → suffix lookup → last-segment fallback.
  if ctx.lang == Lang::Php {
    // 1. PSR-4 prefix replacement (longest-first; `php_psr4` is pre-sorted).
    for (prefix, dir) in ctx.php_psr4 {
      if let Some(rest) = spec.strip_prefix(prefix.as_str()) {
        let key = if dir.is_empty() {
          rest.to_string()
        } else {
          format!("{}/{}", dir.trim_end_matches('/'), rest)
        };
        if let Some(p) = pick_closest(idx.lookup(&key), ctx) {
          return Some(p);
        }
        // Direct file existence check — handles cases where the
        // suffix index doesn't have a matching key (e.g., file at
        // root is indexed by stem only).
        let abs = idx.root.join(format!("{}.php", key));
        if abs.is_file() {
          return Some(abs);
        }
      }
    }
    // 2. Direct suffix lookup — covers projects without composer.json
    // where the file layout happens to mirror the namespace.
    if let Some(p) = pick_closest(idx.lookup(spec), ctx) {
      return Some(p);
    }
    // 3. Last-segment fallback — class name only (e.g. `Foo` from
    // `App\Core\Foo`). Mirrors the Java nested-class fallback above.
    if let Some(last) = spec.rsplit('/').next() {
      if last != spec {
        if let Some(p) = pick_closest(idx.lookup(last), ctx) {
          return Some(p);
        }
      }
    }
    return None;
  }

  // C / C++: only relative includes resolve. System headers (`<vector>` etc.)
  // arrive here without a `./` prefix and have no project-local target.
  if matches!(ctx.lang, Lang::C | Lang::Cpp) {
    return None;
  }

  // Ruby: a path with `./` or `../` is resolved above. Any other of a
  // `require`, `load` or `autoload` targets $LOAD_PATH or an installed gem.
  if ctx.lang == Lang::Ruby {
    return None;
  }

  // Elixir: the file defining the module, by exact name — `Foo.Missing`
  // must not fall back to `Foo`. Stdlib and dependency modules stay external.
  if ctx.lang == Lang::Elixir {
    return pick_closest(idx.elixir_modules.get(spec).map(|v| v.as_slice()), ctx);
  }

  // Python `from a.b import c` arrives normalised to `a/b/c` already; see
  // `resolve_from_import` for a `c` that is not a module. The suffix index
  // holds every language's files, and a Python import names a Python
  // module: `import requests` is not `web/requests.ts` (#127). Nor is it
  // every file whose path ends in the name: `import time` is not
  // `pkg/time.py`, which Python calls `pkg.time` (#173), so a candidate
  // has to sit at an import root. A package is also looked up by its
  // `__init__.py`, which the index holds at every depth, so `import a.b`
  // finds `src/a/b/__init__.py` as well as `a/b/__init__.py`.
  let key = spec.replace('.', "/");
  if ctx.lang != Lang::Python {
    return pick_closest(idx.lookup(&key), ctx);
  }
  let package = format!("{key}/__init__");
  let mut cands: Vec<PathBuf> = [key.as_str(), package.as_str()]
    .into_iter()
    .flat_map(|k| idx.lookup(k).unwrap_or_default())
    .filter(|p| Lang::from_path(p) == Some(Lang::Python) && at_import_root(p, &key, idx))
    .cloned()
    .collect();
  cands.sort();
  cands.dedup();
  pick_closest(Some(&cands), ctx)
}

/// Whether `file`, found under the slash-joined Python module `key`, is
/// that module as an absolute import names it: the folder above the key's
/// first name is the root or holds no `__init__.py`, the way `src/` or a
/// folder holding `pyproject.toml` does not. A package's own folder is no
/// import root: under `pkg/__init__.py`, `pkg/time.py` is `pkg.time` and
/// never `time`. A namespace package has no `__init__.py` to tell it from
/// a root, so such a folder is taken for one, as before.
fn at_import_root(file: &Path, key: &str, idx: &SuffixIndex) -> bool {
  let mut module = file.with_extension("");
  // `a/b/__init__.py` is the module `a/b`, unless the key names the
  // `__init__` module itself.
  if module.file_name().is_some_and(|n| n == "__init__")
    && key.rsplit('/').next() != Some("__init__")
  {
    module.pop();
  }
  let Some(root) = module.ancestors().nth(key.split('/').count()) else {
    return false;
  };
  root == idx.root
    || !["__init__.py", "__init__.pyi"]
      .iter()
      .any(|init| idx.by_file.contains_key(&root.join(init)))
}

/// Resolve a Rust `mod x;`, whose spec is `self::x`: it names a module
/// file, so it resolves only when the last segment finds one. A missing
/// file stays external instead of falling back to the importer itself.
/// A `mod x;` with `#[path = "…"]` (spec `MOD_PATH_ATTR` and the path)
/// is the file at that path from the importer's folder, when the index
/// holds it.
pub fn resolve_mod(spec: &str, ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<PathBuf> {
  if let Some(rel) = spec.strip_prefix(crate::deps::extract::MOD_PATH_ATTR) {
    let file = lexical_join(ctx.from_file.parent()?, rel);
    return idx.by_file.contains_key(&file).then_some(file);
  }
  resolve_rust(spec.trim(), ctx, idx)
    .filter(|(_, names_a_file)| *names_a_file)
    .map(|(file, _)| file)
}

/// `dir` joined with the relative path `rel`, with `.` and `..` folded
/// away as text, not through the disk.
pub(crate) fn lexical_join(dir: &Path, rel: &str) -> PathBuf {
  let mut out = dir.to_path_buf();
  for part in Path::new(rel).components() {
    match part {
      std::path::Component::CurDir => {}
      std::path::Component::ParentDir => {
        out.pop();
      }
      other => out.push(other),
    }
  }
  out
}

/// Resolve a Python `from a.b import c`, whose spec is `a.b.c`: `c` may be
/// a module (`a/b/c.py`) or a name `a/b.py` declares, so the last segment
/// is dropped once when the whole does not resolve, as the relative form
/// does (`resolve_relative_path`). A plain `import a.b` names the module
/// `a.b` and takes `resolve` alone: `tools/a.py` is not it.
pub fn resolve_from_import(spec: &str, ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<PathBuf> {
  resolve(spec, ctx, idx).or_else(|| {
    if ctx.lang != Lang::Python || spec.starts_with('.') {
      return None;
    }
    let (parent, _) = spec.rsplit_once(['/', '.'])?;
    resolve(parent, ctx, idx)
  })
}

/// Walk a relative `./x/y` style path against `from_file`'s directory.
fn resolve_relative_path(spec: &str, ctx: &ResolveCtx<'_>, idx: &SuffixIndex) -> Option<PathBuf> {
  // `#include "/opt/x.h"` comes as `.//opt/x.h`, as in PHP and Ruby. In TS
  // that is a file below the importer's folder.
  let absolute = spec.strip_prefix("./").filter(|_| !is_ts(ctx.lang));
  let absolute = absolute.filter(|path| Path::new(path).has_root());
  let target = lexical_join(ctx.from_file.parent()?, absolute.unwrap_or(spec));
  let is_ours = |p: &Path| p.starts_with(&idx.root) && p.is_file();
  // `import ".."` asks for the `index.ts` of that folder, and not for a
  // `src.ts` beside it.
  if matches!(spec.rsplit('/').next(), Some("" | "." | "..")) {
    return folder_index(&target, ctx.lang, is_ours);
  }
  // Ruby reads `require './app'` from the folder it runs in, which is that of the
  // file or one above it. `extract` puts the extension behind a
  // `require_relative`, which starts at the file.
  if ctx.lang == Lang::Ruby && !spec.ends_with(".rb") {
    let named = format!("{spec}.rb");
    let folders = ctx.from_file.ancestors().skip(1);
    let mut folders = folders.take_while(|dir| dir.starts_with(&idx.root));
    let other = |p: &PathBuf| is_ours(p) && p != ctx.from_file;
    let found = folders.find_map(|dir| Some(lexical_join(dir, &named)).filter(other));
    // `load './Rakefile'` names the file itself.
    return found.or_else(|| probe_path(&target, ctx, is_ours));
  }
  probe_path(&target, ctx, is_ours)
}

fn is_ts(lang: Lang) -> bool {
  matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
}

/// What an import of TS or JS can leave out at the end, in the order tried.
const TS_EXTENSIONS: [&str; 10] = [
  ".ts", ".tsx", ".mts", ".cts", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".json",
];

/// The file an import of the folder `dir` means.
fn folder_index(dir: &Path, lang: Lang, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
  let index = |e: &&str| dir.join(format!("index{e}"));
  match lang {
    Lang::Python => {
      let inits = ["__init__.py", "__init__.pyi"].iter();
      inits.map(|name| dir.join(name)).find(|p| exists(p))
    }
    _ if is_ts(lang) => TS_EXTENSIONS.iter().map(index).find(|p| exists(p)),
    _ => None,
  }
}

/// Resolve a TypeScript or JavaScript module specifier (`spec`) relative to
/// `ctx.from_file`, through nearest and root `tsconfig.json`/`jsconfig.json`
/// `paths` / `baseUrl`, and through monorepo workspace packages under `root`.
///
/// Shared by `deps` (passing `index: Some(idx)`) and `implements` (passing
/// `index: None` and the set of walked file identities so built gitignored
/// `dist/` outputs still prefer walked `src/` files).
pub(crate) fn resolve_typescript_module(
  spec: &str,
  ctx: &ResolveCtx<'_>,
  root: &Path,
  index: Option<&SuffixIndex>,
  walked: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<PathBuf> {
  use crate::deps::manifest::join_in_root;

  let spec = spec.trim();
  if spec.is_empty() {
    return None;
  }

  let dots = matches!(spec, "." | "..");
  if dots || spec.starts_with("./") || spec.starts_with("../") {
    let target = lexical_join(ctx.from_file.parent()?, spec);
    let exists = |p: &Path| (index.is_none() || p.starts_with(root)) && p.is_file();
    // `import ".."` asks for the `index.ts` of that folder, and not for a
    // `src.ts` beside it.
    if matches!(spec.rsplit('/').next(), Some("" | "." | "..")) {
      return folder_index(&target, ctx.lang, exists);
    }
    return probe_typescript_path(&target, ctx.lang, exists);
  }

  // tsconfig path aliases, then `baseUrl`. Any other bare specifier
  // names a package: it is not whichever project file's path happens to
  // end in it (#127).
  // `target` is normalised and root-relative.
  let under_root = |target: String| {
    if index.is_some_and(|idx| !may_name_an_indexed_file(idx, &target)) {
      return None;
    }
    probe_typescript_path(&root.join(target), ctx.lang, |p| {
      index.map_or_else(|| p.is_file(), |idx| idx.by_file.contains_key(p))
    })
  };
  let try_ts_settings = |path_aliases: &[crate::deps::manifest::PathAlias],
                         base_url: Option<&str>|
   -> Option<PathBuf> {
    // One key, picked as `tsc` picks it, and its targets in order (#141).
    if let Some((alias, star)) = crate::deps::manifest::best_path_alias(path_aliases, spec) {
      for (before, after) in &alias.targets {
        // A target's `*` takes the matched part. A key without a `*` has
        // none to give, and `tsc` reads such a target's `*` literally.
        let target = match after {
          Some(_) if alias.suffix.is_none() => continue,
          Some(after) => format!("{before}{star}{after}"),
          None => before.clone(),
        };
        // Joined once whole: `configs/../src/x` is `src/x`, and a target
        // that leaves the root names no project file.
        if let Some(p) = join_in_root(&alias.base, &target).and_then(&under_root) {
          return Some(p);
        }
      }
    }
    if let Some(base) = base_url {
      if let Some(p) = join_in_root(base, spec).and_then(&under_root) {
        return Some(p);
      }
    }
    None
  };
  if let Some(p) = try_ts_settings(ctx.path_aliases, ctx.base_url) {
    return Some(p);
  }
  if !ctx.root_path_aliases.is_empty() || ctx.root_base_url.is_some() {
    if let Some(p) = try_ts_settings(ctx.root_path_aliases, ctx.root_base_url) {
      return Some(p);
    }
  }
  resolve_workspace_package(spec, ctx, root, index, walked)
}

fn probe_typescript_path(
  target: &Path,
  lang: Lang,
  exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
  if matches!(lang, Lang::TypeScript | Lang::Tsx) {
    if let Some(p) = ts_source_for_js_specifier(target, &exists) {
      return Some(p);
    }
  }
  if exists(target) {
    return Some(target.to_path_buf());
  }
  for e in TS_EXTENSIONS {
    let p = with_ext(target, e);
    if exists(&p) {
      return Some(p);
    }
  }
  folder_index(target, lang, exists)
}

/// The file `target` names: the path itself, with the language's
/// extensions, or as a directory's index (`index.ts`, `__init__.py`).
/// `exists` says whether a candidate is there.
fn probe_path(
  target: &Path,
  ctx: &ResolveCtx<'_>,
  exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
  if is_ts(ctx.lang) {
    return probe_typescript_path(target, ctx.lang, exists);
  }
  if exists(target) {
    return Some(target.to_path_buf());
  }
  if ctx.lang == Lang::Python {
    for e in [".py", ".pyi"] {
      let p = with_ext(target, e);
      if exists(&p) {
        return Some(p);
      }
    }
    if let Some(init) = folder_index(target, ctx.lang, &exists) {
      return Some(init);
    }
    // The imported name may not be its own file — drop the trailing
    // segment and try again. `from .helpers import greet` → first
    // tries `helpers/greet.py`, then falls back to `helpers.py`.
    if let Some(parent) = target.parent() {
      for e in [".py", ".pyi"] {
        let p = with_ext(parent, e);
        if exists(&p) {
          return Some(p);
        }
      }
      return folder_index(parent, ctx.lang, exists);
    }
  }
  None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExportResolution {
  Found(PathBuf),
  Blocked,
  NotFound,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportPass {
  /// Only active runtime conditions (`source`, `typescript`, `import`/`module`
  /// or `require`, `node`, `default`).
  Runtime,
  /// Searching for custom/browser conditions (also descending through active
  /// ancestor branches without accepting a target until a custom condition is
  /// entered; never crossing `import`/`module` <-> `require` or `types`/`typings`).
  Other,
  /// Inside a custom condition branch during the custom-condition pass:
  /// accepts targets and descends through active or nested custom conditions
  /// (never crossing `import`/`module` <-> `require` or `types`/`typings`).
  InOther,
  /// Declaration-only `types`/`typings` fallback (descending through active or
  /// custom ancestor branches without accepting targets until a `types`/`typings`
  /// branch is entered; never crossing `import`/`module` <-> `require`).
  Types,
}

/// Evaluate a preserved `ExportTarget` tree in manifest declaration order:
/// - `ExportPass::Runtime`: active runtime conditions (`source`, `typescript`,
///   `import`/`module` or `require`, `node`, `default`). A matching `null`
///   branch returns `Blocked` immediately so later conditions cannot bypass it.
/// - `ExportPass::Other`: searching for custom/browser conditions, descending
///   through active ancestor branches without accepting targets until a custom
///   condition is entered (never crossing `import`/`module` <-> `require` or
///   `types`/`typings`).
/// - `ExportPass::InOther`: inside a custom condition branch, accepting targets
///   and descending through active or nested custom conditions.
/// - `ExportPass::Types`: declaration-only `types`/`typings` fallback,
///   including ones nested inside active or custom condition branches.
fn eval_export_target(
  node: &crate::deps::manifest::ExportTarget,
  active_conditions: &[&str],
  is_require: bool,
  pass: ExportPass,
  expand: &impl Fn(&str) -> String,
  try_target: &impl Fn(&str) -> Option<PathBuf>,
) -> ExportResolution {
  use crate::deps::manifest::ExportTarget;

  let is_opposite = |c: &str| {
    if is_require {
      matches!(c, "import" | "module")
    } else {
      c == "require"
    }
  };
  let is_types = |c: &str| matches!(c, "types" | "typings");

  match node {
    ExportTarget::Null => match pass {
      ExportPass::Runtime | ExportPass::InOther => ExportResolution::Blocked,
      ExportPass::Other | ExportPass::Types => ExportResolution::NotFound,
    },
    ExportTarget::Path(raw) => match pass {
      ExportPass::Runtime | ExportPass::InOther => match try_target(&expand(raw)) {
        Some(p) => ExportResolution::Found(p),
        None => ExportResolution::NotFound,
      },
      ExportPass::Other | ExportPass::Types => ExportResolution::NotFound,
    },
    ExportTarget::Array(items) => {
      let mut saw_non_blocked = false;
      for item in items {
        match eval_export_target(
          item,
          active_conditions,
          is_require,
          pass,
          expand,
          try_target,
        ) {
          ExportResolution::Found(p) => return ExportResolution::Found(p),
          ExportResolution::Blocked => {}
          ExportResolution::NotFound => saw_non_blocked = true,
        }
      }
      if !items.is_empty() && !saw_non_blocked {
        ExportResolution::Blocked
      } else {
        ExportResolution::NotFound
      }
    }
    ExportTarget::Conditions(entries) => {
      for (cond, child) in entries {
        let c = cond.as_str();
        let active = active_conditions.contains(&c);
        let custom = !active && !is_opposite(c) && !is_types(c);
        let next_pass = match pass {
          ExportPass::Runtime if active => ExportPass::Runtime,
          ExportPass::Other if active => ExportPass::Other,
          ExportPass::Other if custom => ExportPass::InOther,
          ExportPass::InOther if active || custom => ExportPass::InOther,
          ExportPass::Types if is_types(c) => ExportPass::Runtime,
          ExportPass::Types if active || custom => ExportPass::Types,
          _ => continue,
        };
        let res = eval_export_target(
          child,
          active_conditions,
          is_require,
          next_pass,
          expand,
          try_target,
        );
        match res {
          ExportResolution::Found(p) => return ExportResolution::Found(p),
          ExportResolution::Blocked => {
            // Only an active (or matched `types`) branch blocks sibling
            // conditions and subsequent passes; `null` under an inactive custom
            // condition (e.g. `"browser": null`) only disables that branch.
            if !custom {
              return ExportResolution::Blocked;
            }
          }
          ExportResolution::NotFound => {}
        }
      }
      ExportResolution::NotFound
    }
  }
}

/// Resolve a TS/JS bare specifier against monorepo workspace packages
/// discovered from `package.json` `"workspaces"` / `pnpm-workspace.yaml` (#302).
fn resolve_workspace_package(
  spec: &str,
  ctx: &ResolveCtx<'_>,
  root: &Path,
  index: Option<&SuffixIndex>,
  walked: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<PathBuf> {
  use crate::deps::manifest::{best_package_export, join_in_dir, join_in_root};

  if ctx.workspace_packages.is_empty() {
    return None;
  }

  let mut matches: Vec<(&crate::deps::manifest::WorkspacePackage, Option<&str>)> = Vec::new();
  for pkg in ctx.workspace_packages {
    if spec == pkg.name {
      matches.push((pkg, None));
    } else if let Some(rest) = spec.strip_prefix(pkg.name.as_str()) {
      if let Some(subpath) = rest.strip_prefix('/') {
        if !subpath.is_empty() {
          matches.push((pkg, Some(subpath)));
        }
      }
    }
  }
  if matches.is_empty() {
    return None;
  }
  // Longest package name first, then nearest to the importer on duplicate names.
  matches.sort_by(|a, b| {
    b.0
      .name
      .len()
      .cmp(&a.0.name.len())
      .then_with(|| {
        let ca = shared_leading_segments(ctx.from_file, &root.join(&a.0.dir));
        let cb = shared_leading_segments(ctx.from_file, &root.join(&b.0.dir));
        cb.cmp(&ca)
      })
      .then_with(|| a.0.dir.cmp(&b.0.dir))
  });

  // Probe a workspace path preferring executable implementations over `.d.ts`:
  // 1. TypeScript source counterpart (`.ts`/`.tsx`/`.mts`/`.cts`) for JS specifiers
  //    regardless of importer language,
  // 2. the exact target (e.g. `index.js` instead of sibling `index.d.ts`),
  // 3. `probe_typescript_path` fallback (extension probing, `index.*`, or `.d.ts`).
  let probe_pkg_rel = |rel: String, exists: &dyn Fn(&Path) -> bool| -> Option<PathBuf> {
    if index.is_some_and(|idx| !may_name_an_indexed_file(idx, &rel)) {
      return None;
    }
    let abs = root.join(&rel);
    if let Some(name) = abs.file_name().and_then(|n| n.to_str()) {
      let runtime_subs: Option<(&str, &[&str])> = if let Some(stem) = name.strip_suffix(".js") {
        Some((stem, &[".ts", ".tsx"]))
      } else if let Some(stem) = name.strip_suffix(".jsx") {
        Some((stem, &[".tsx"]))
      } else if let Some(stem) = name.strip_suffix(".mjs") {
        Some((stem, &[".mts"]))
      } else {
        name.strip_suffix(".cjs").map(|stem| (stem, &[".cts"][..]))
      };
      if let Some((stem, exts)) = runtime_subs {
        if let Some(src) = exts
          .iter()
          .map(|e| abs.with_file_name(format!("{stem}{e}")))
          .find(|c| exists(c))
        {
          return Some(src);
        }
      }
    }
    if exists(&abs) {
      return Some(abs);
    }
    probe_typescript_path(&abs, ctx.lang, exists)
  };
  let try_src_rel =
    |pkg_dir: &str, src_rel: &str, exists: &dyn Fn(&Path) -> bool| -> Option<PathBuf> {
      // Map declaration output paths (`.d.ts`/`.d.mts`/`.d.cts`) to runtime TS sources first.
      let dts_subs: Option<(&str, &[&str])> = if let Some(stem) = src_rel.strip_suffix(".d.ts") {
        Some((stem, &[".ts", ".tsx"]))
      } else if let Some(stem) = src_rel.strip_suffix(".d.mts") {
        Some((stem, &[".mts"]))
      } else {
        src_rel
          .strip_suffix(".d.cts")
          .map(|stem| (stem, &[".cts"][..]))
      };
      if let Some((stem, exts)) = dts_subs {
        for ext in exts {
          if let Some(joined) = join_in_dir(pkg_dir, &format!("{stem}{ext}")) {
            if let Some(p) = probe_pkg_rel(joined, exists) {
              return Some(p);
            }
          }
        }
      }
      join_in_dir(pkg_dir, src_rel).and_then(|joined| probe_pkg_rel(joined, exists))
    };
  // Candidate `src/` paths when a compiled output under `dist/`, `build/`, or
  // `lib/` (optionally with a build-target subdir like `modern/` or `esm/`) is
  // not present or not walked.
  let try_src_fallbacks = |pkg_dir: &str,
                           rel_in_pkg: &str,
                           exists: &dyn Fn(&Path) -> bool|
   -> Option<PathBuf> {
    let rest = rel_in_pkg
      .strip_prefix("dist/")
      .or_else(|| rel_in_pkg.strip_prefix("build/"))
      .or_else(|| rel_in_pkg.strip_prefix("lib/"))?;
    if let Some(p) = try_src_rel(pkg_dir, &format!("src/{rest}"), exists) {
      return Some(p);
    }
    if let Some((first, inner)) = rest.split_once('/') {
      if matches!(
        first,
        "esm" | "cjs" | "mjs" | "modern" | "legacy" | "umd" | "types" | "lib" | "browser" | "node"
      ) {
        if let Some(p) = try_src_rel(pkg_dir, &format!("src/{inner}"), exists) {
          return Some(p);
        }
      }
    }
    None
  };

  // Try `target` strictly inside `pkg_dir`; when a compiled output path under
  // `dist/`, `build/`, or `lib/` is gitignored and therefore not indexed/walked,
  // fall back to `src/`.
  let try_pkg_target = |pkg_dir: &str, target: &str| -> Option<PathBuf> {
    // Guard against `..` escaping `pkg_dir` (even while staying inside the repo).
    let rel_in_pkg = join_in_root("", target)?;
    if let Some(idx) = index {
      let exists = |p: &Path| idx.by_file.contains_key(p);
      if let Some(p) = join_in_dir(pkg_dir, &rel_in_pkg).and_then(|j| probe_pkg_rel(j, &exists)) {
        return Some(p);
      }
      return try_src_fallbacks(pkg_dir, &rel_in_pkg, &exists);
    }
    let on_disk = |p: &Path| p.is_file();
    if let Some(walked) = walked {
      let in_walk =
        |p: &Path| p.is_file() && walked.contains(&crate::file_filter::file_identity(p));
      if let Some(p) = join_in_dir(pkg_dir, &rel_in_pkg).and_then(|j| probe_pkg_rel(j, &in_walk)) {
        return Some(p);
      }
      if let Some(p) = try_src_fallbacks(pkg_dir, &rel_in_pkg, &in_walk) {
        return Some(p);
      }
      if let Some(p) = try_src_fallbacks(pkg_dir, &rel_in_pkg, &on_disk) {
        return Some(p);
      }
      return join_in_dir(pkg_dir, &rel_in_pkg).and_then(|j| probe_pkg_rel(j, &on_disk));
    }
    if let Some(p) = join_in_dir(pkg_dir, &rel_in_pkg).and_then(|j| probe_pkg_rel(j, &on_disk)) {
      return Some(p);
    }
    try_src_fallbacks(pkg_dir, &rel_in_pkg, &on_disk)
  };

  let active_conditions: &[&str] = if ctx.is_require {
    &["source", "typescript", "require", "node", "default"]
  } else {
    &[
      "source",
      "typescript",
      "import",
      "module",
      "node",
      "default",
    ]
  };
  for (pkg, subpath) in matches {
    if let Some(exports) = &pkg.exports {
      let export_key = match subpath {
        None => ".".to_string(),
        Some(sub) => format!("./{sub}"),
      };
      if let Some((entry, star)) = best_package_export(exports, &export_key) {
        let expand = |raw: &str| {
          if entry.suffix.is_some() {
            raw.replace('*', star)
          } else {
            raw.to_string()
          }
        };
        let try_target = |t: &str| try_pkg_target(&pkg.dir, t);
        for pass in [ExportPass::Runtime, ExportPass::Other, ExportPass::Types] {
          match eval_export_target(
            &entry.target,
            active_conditions,
            ctx.is_require,
            pass,
            &expand,
            &try_target,
          ) {
            ExportResolution::Found(p) => return Some(p),
            ExportResolution::Blocked => return None,
            ExportResolution::NotFound => {}
          }
        }
      }
      // Explicit `"exports"` encapsulates the package — do not bypass it.
      continue;
    }

    match subpath {
      None => {
        // Runtime implementation entries first (respecting `require` vs `import`),
        // then `index` / `src/index`, and declaration-only `types` last.
        let runtime: [Option<&str>; 2] = if ctx.is_require {
          [pkg.main.as_deref(), pkg.module.as_deref()]
        } else {
          [pkg.module.as_deref(), pkg.main.as_deref()]
        };
        for entry in runtime.into_iter().flatten() {
          if let Some(p) = try_pkg_target(&pkg.dir, entry) {
            return Some(p);
          }
        }
        if let Some(p) = try_pkg_target(&pkg.dir, "index") {
          return Some(p);
        }
        if let Some(p) = try_pkg_target(&pkg.dir, "src/index") {
          return Some(p);
        }
        if let Some(types) = pkg.types.as_deref() {
          if let Some(p) = try_pkg_target(&pkg.dir, types) {
            return Some(p);
          }
        }
      }
      Some(sub) => {
        if let Some(p) = try_pkg_target(&pkg.dir, sub) {
          return Some(p);
        }
      }
    }
  }
  None
}

/// Whether a `baseUrl` candidate (`rel`, root-relative) can name an
/// indexed file at all. The suffix index keys a file by its path without
/// the last extension, so every file `probe_path` could find has one of
/// these keys: `rel` (`rel.ts`), `rel.d` (`rel.d.ts`), `rel/index`,
/// `rel/index.d`, or `rel` without its own extension (`lib/x.js`). Most
/// bare specifiers are packages, and ruling one out takes a few short
/// lookups where the probe builds and hashes up to 21 absolute paths, for
/// every call through the import. An Elixir file is in `by_file` but not
/// in `by_suffix`; no TS import names one.
fn may_name_an_indexed_file(idx: &SuffixIndex, rel: &str) -> bool {
  let index = if rel.is_empty() {
    "index".to_string()
  } else {
    format!("{rel}/index")
  };
  let without_ext = rel
    .rsplit_once('.')
    .filter(|(_, ext)| !ext.contains('/'))
    .map(|(stem, _)| stem);
  let has = |key: &str| idx.by_suffix.contains_key(key);
  has(rel)
    || has(&format!("{rel}.d"))
    || has(&index)
    || has(&format!("{index}.d"))
    || without_ext.is_some_and(has)
    // A JS-extension specifier can name a declaration file
    // (`types.js` → `types.d.ts`), which is keyed `types.d` (#134).
    || without_ext.is_some_and(|stem| has(&format!("{stem}.d")))
}

/// The TypeScript source a JS-extension specifier names. Under
/// `"module": "nodenext"` / `"node16"` a TS file imports the emitted file,
/// `./x.js` for `x.ts`, and tsc substitutes its own extensions for the JS
/// one before it looks for the JS file itself (#134): `.js` → `.ts`, `.tsx`,
/// `.d.ts`; `.jsx` → `.tsx`, `.d.ts`; `.mjs` → `.mts`, `.d.mts`; `.cjs` →
/// `.cts`, `.d.cts`.
fn ts_source_for_js_specifier(target: &Path, exists: &impl Fn(&Path) -> bool) -> Option<PathBuf> {
  // Only the file name is rewritten, so a directory whose name is not
  // UTF-8 keeps its bytes.
  let name = target.file_name()?.to_str()?;
  let (stem, substitutes): (&str, &[&str]) = if let Some(stem) = name.strip_suffix(".js") {
    (stem, &[".ts", ".tsx", ".d.ts"])
  } else if let Some(stem) = name.strip_suffix(".jsx") {
    (stem, &[".tsx", ".d.ts"])
  } else if let Some(stem) = name.strip_suffix(".mjs") {
    (stem, &[".mts", ".d.mts"])
  } else if let Some(stem) = name.strip_suffix(".cjs") {
    (stem, &[".cts", ".d.cts"])
  } else {
    return None;
  };
  substitutes
    .iter()
    .map(|e| target.with_file_name(format!("{stem}{e}")))
    .find(|p| exists(p))
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
  let mut s = p.as_os_str().to_string_lossy().into_owned();
  s.push_str(ext);
  PathBuf::from(s)
}

/// For Go: given a relative directory like `pkg/foo`, return any source
/// file inside it that we've indexed, the lexicographically first one of
/// the package an import compiles: a `_test.go` file is never part of it.
/// An external test package (`package foo_test`) imports its own
/// directory, so its file must point at the package and not at itself
/// (the caller drops a self-edge) or at another test file (two of them
/// would form a false cycle). A directory of test files alone still
/// resolves, to one other than the importer.
fn find_dir_file(idx: &SuffixIndex, rel_dir: &str, importer: &Path) -> Option<PathBuf> {
  let dir_abs = idx.root.join(rel_dir);
  let is_test = |f: &Path| {
    f.file_name()
      .and_then(|n| n.to_str())
      .is_some_and(|n| n.ends_with("_test.go"))
  };
  idx
    .by_file
    .keys()
    .filter(|f| {
      f.parent() == Some(dir_abs.as_path())
        && f
          .extension()
          .and_then(|e| e.to_str())
          .is_some_and(|e| e.eq_ignore_ascii_case("go"))
    })
    .min_by_key(|f| (is_test(f), f.as_path() == importer, f.as_path()))
    .cloned()
}

/// How many leading components two paths share. The measure of "nearest
/// the importer" used whenever several candidates are equally valid.
fn shared_leading_segments(a: &Path, b: &Path) -> usize {
  a.components()
    .zip(b.components())
    .take_while(|(x, y)| x == y)
    .count()
}

/// When multiple files match a suffix, prefer the one whose path shares
/// the most leading components with the importer. The index holds every
/// language's files under extensionless keys, so a file the importer's
/// language cannot import is no match: `util.c` is not `./util` in
/// JavaScript, nor `App/Foo.c` the class `App\Foo` in PHP.
pub(super) fn pick_closest(
  candidates: Option<&[PathBuf]>,
  ctx: &ResolveCtx<'_>,
) -> Option<PathBuf> {
  let family = lang_family(ctx.lang);
  let mut best: Option<(usize, &PathBuf)> = None;
  for c in candidates? {
    if Lang::from_path(c).map(lang_family) != Some(family) {
      continue;
    }
    let common = shared_leading_segments(ctx.from_file, c);
    match best {
      None => best = Some((common, c)),
      Some((prev_common, prev_c)) => {
        if common > prev_common || (common == prev_common && c < prev_c) {
          best = Some((common, c));
        }
      }
    }
  }
  best.map(|(_, p)| p.clone())
}
