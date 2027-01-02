//! Manifest fields used to locate a package and its public entry points.

use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct CargoManifest {
  pub package_name: Option<String>,
  pub lib_name: Option<String>,
  pub lib_path: Option<PathBuf>,
  pub bins: Vec<BinTarget>,
  pub workspace_members: Vec<String>,
  pub workspace_exclude: Vec<String>,
  pub manifest_dir: PathBuf,
}

impl CargoManifest {
  pub(crate) fn configured_library_path(&self) -> Option<PathBuf> {
    self
      .lib_path
      .as_ref()
      .map(|path| self.manifest_dir.join(path))
  }

  pub(crate) fn configured_binary_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
    self
      .bins
      .iter()
      .filter_map(|bin| bin.path.as_ref())
      .map(|path| self.manifest_dir.join(path))
  }
}

pub(crate) struct CargoTargetDiscovery {
  pub(crate) manifest: CargoManifest,
  tests: Vec<BinTarget>,
  examples: Vec<BinTarget>,
  benches: Vec<BinTarget>,
  build_path: Option<PathBuf>,
  autobuild: bool,
  autolib: bool,
  autobins: bool,
  autotests: bool,
  autoexamples: bool,
  autobenches: bool,
  library_table: bool,
}

impl CargoTargetDiscovery {
  pub(crate) fn library_crate_name(&self) -> Option<String> {
    let raw = self
      .manifest
      .lib_name
      .as_deref()
      .or(self.manifest.package_name.as_deref())?;
    Some(raw.replace('-', "_"))
  }

  pub(crate) fn library_path(&self) -> Option<PathBuf> {
    self.manifest.configured_library_path().or_else(|| {
      (self.autolib || self.library_table).then(|| self.manifest.manifest_dir.join("src/lib.rs"))
    })
  }

  pub(crate) fn configured_target_paths(&self) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = self.manifest.configured_binary_paths().collect();
    for (targets, dir) in [
      (&self.tests, "tests"),
      (&self.examples, "examples"),
      (&self.benches, "benches"),
    ] {
      for target in targets {
        if let Some(path) = &target.path {
          paths.push(self.manifest.manifest_dir.join(path));
        } else if let Some(name) = &target.name {
          paths.push(
            self
              .manifest
              .manifest_dir
              .join(dir)
              .join(format!("{name}.rs")),
          );
          paths.push(
            self
              .manifest
              .manifest_dir
              .join(dir)
              .join(name)
              .join("main.rs"),
          );
        }
      }
    }
    if let Some(build) = &self.build_path {
      paths.push(self.manifest.manifest_dir.join(build));
    } else if self.autobuild {
      paths.push(self.manifest.manifest_dir.join("build.rs"));
    }
    paths
  }

  pub(crate) fn infers_binary_at(&self, path: &Path) -> bool {
    self.binary_name_at(path).is_some_and(|name| {
      self
        .manifest
        .bins
        .iter()
        .find(|bin| bin.name.as_deref().map(OsStr::new) == Some(name))
        .map_or(self.autobins, |bin| bin.path.is_none())
    })
  }

  pub(crate) fn infers_auto_target_at(&self, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(&self.manifest.manifest_dir) else {
      return false;
    };
    for (dir, enabled, targets) in [
      ("tests", self.autotests, &self.tests),
      ("examples", self.autoexamples, &self.examples),
      ("benches", self.autobenches, &self.benches),
    ] {
      let Ok(in_dir) = relative.strip_prefix(dir) else {
        continue;
      };
      let Some(parent) = in_dir.parent() else {
        continue;
      };
      let name = if parent.as_os_str().is_empty() {
        in_dir.file_stem()
      } else if in_dir.ends_with("main.rs") && parent.components().count() == 1 {
        parent.file_name()
      } else {
        None
      };
      if let Some(name) = name {
        return targets
          .iter()
          .find(|t| t.name.as_deref().map(OsStr::new) == Some(name))
          .map_or(enabled, |t| t.path.is_none());
      }
    }
    false
  }

  fn binary_name_at<'a>(&'a self, path: &'a Path) -> Option<&'a OsStr> {
    let relative = path.strip_prefix(&self.manifest.manifest_dir).ok()?;
    if relative == Path::new("src/main.rs") {
      return self.manifest.package_name.as_deref().map(OsStr::new);
    }
    let path_in_bin = relative.strip_prefix("src/bin").ok()?;
    let parent = path_in_bin.parent()?;
    if parent.as_os_str().is_empty() {
      path_in_bin.file_stem()
    } else if path_in_bin.ends_with("main.rs") && parent.components().count() == 1 {
      parent.file_name()
    } else {
      None
    }
  }
}

#[derive(Debug, Clone)]
pub struct BinTarget {
  pub name: Option<String>,
  pub path: Option<PathBuf>,
}

#[derive(Debug, Default, Clone)]
pub struct PyProject {
  pub project_name: Option<String>,
}

/// Subset of `package.json` we care about for resolving the package's
/// public entry. `exports` is resolved through the full Node.js
/// algorithm — see `resolve_package_entry`.
#[derive(Debug, Default, Clone)]
pub struct PackageJson {
  pub name: Option<String>,
  pub main: Option<String>,
  pub module: Option<String>,
  pub types: Option<String>,
  /// Raw `exports` value, for conditional resolution.
  pub exports: Option<Value>,
  pub manifest_dir: PathBuf,
}

/// Conditions we'll consider when resolving the `exports` field, in
/// preference order. We prefer `types` first because the `.d.ts` it
/// points to carries the same identifier set as the implementation
/// and is what a TypeScript user actually consumes.
pub const EXPORT_CONDITIONS: &[&str] = &[
  "types",
  "typescript",
  "import",
  "module",
  "default",
  "node",
  "require",
  "browser",
];

pub fn parse_cargo_toml(path: &Path) -> Option<CargoManifest> {
  parse_cargo_targets(path).map(|config| config.manifest)
}

pub(crate) fn parse_cargo_targets(path: &Path) -> Option<CargoTargetDiscovery> {
  let raw = crate::file_filter::read_regular_to_string(path).ok()?;
  let toml = raw.parse::<toml_edit::DocumentMut>().ok()?;
  let package = toml.get("package");
  let lib = toml.get("lib");
  let workspace = toml.get("workspace");
  let workspace_paths = |name| {
    workspace
      .and_then(|table| table.get(name))
      .and_then(toml_edit::Item::as_array)
      .into_iter()
      .flat_map(|paths| paths.iter())
      .filter_map(toml_edit::Value::as_str)
      .map(str::to_owned)
      .collect()
  };
  let read_targets = |key: &str| -> Vec<BinTarget> {
    toml
      .get(key)
      .and_then(toml_edit::Item::as_array_of_tables)
      .into_iter()
      .flat_map(|items| items.iter())
      .map(|item| BinTarget {
        name: item
          .get("name")
          .and_then(toml_edit::Item::as_str)
          .map(str::to_owned),
        path: item
          .get("path")
          .and_then(toml_edit::Item::as_str)
          .map(PathBuf::from),
      })
      .collect()
  };
  let bins = read_targets("bin");
  let tests = read_targets("test");
  let examples = read_targets("example");
  let benches = read_targets("bench");
  let build_item = package.and_then(|table| table.get("build"));
  let build_path = build_item
    .and_then(toml_edit::Item::as_str)
    .map(PathBuf::from);
  let autobuild = build_item
    .and_then(toml_edit::Item::as_bool)
    .unwrap_or(true);
  Some(CargoTargetDiscovery {
    manifest: CargoManifest {
      manifest_dir: path.parent().unwrap_or(Path::new(".")).to_path_buf(),
      package_name: package
        .and_then(|table| table.get("name"))
        .and_then(toml_edit::Item::as_str)
        .map(str::to_owned),
      lib_name: lib
        .and_then(|table| table.get("name"))
        .and_then(toml_edit::Item::as_str)
        .map(str::to_owned),
      lib_path: lib
        .and_then(|table| table.get("path"))
        .and_then(toml_edit::Item::as_str)
        .map(PathBuf::from),
      bins,
      workspace_members: workspace_paths("members"),
      workspace_exclude: workspace_paths("exclude"),
    },
    tests,
    examples,
    benches,
    build_path,
    autobuild,
    autolib: package
      .and_then(|table| table.get("autolib"))
      .and_then(toml_edit::Item::as_bool)
      .unwrap_or(true),
    autobins: package
      .and_then(|table| table.get("autobins"))
      .and_then(toml_edit::Item::as_bool)
      .unwrap_or(true),
    autotests: package
      .and_then(|table| table.get("autotests"))
      .and_then(toml_edit::Item::as_bool)
      .unwrap_or(true),
    autoexamples: package
      .and_then(|table| table.get("autoexamples"))
      .and_then(toml_edit::Item::as_bool)
      .unwrap_or(true),
    autobenches: package
      .and_then(|table| table.get("autobenches"))
      .and_then(toml_edit::Item::as_bool)
      .unwrap_or(true),
    library_table: lib.is_some(),
  })
}

pub fn parse_pyproject_toml(path: &Path) -> Option<PyProject> {
  let raw = crate::file_filter::read_regular_to_string(path).ok()?;
  let mut p = PyProject::default();
  let mut section = String::new();
  for raw_line in raw.lines() {
    let line = _strip_comment(raw_line).trim();
    if line.is_empty() {
      continue;
    }
    if let Some(hdr) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
      section = format!("[{}]", hdr);
      continue;
    }
    let (key, value) = match line.split_once('=') {
      Some(kv) => (kv.0.trim(), kv.1.trim()),
      None => continue,
    };
    if section == "[project]" && key == "name" {
      p.project_name = _unquote(value);
    }
  }
  Some(p)
}

pub fn parse_package_json(path: &Path) -> Option<PackageJson> {
  let raw = crate::file_filter::read_regular_to_string(path).ok()?;
  let v: Value = serde_json::from_str(&raw).ok()?;
  let manifest_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();

  let name = v
    .get("name")
    .and_then(|x| x.as_str())
    .map(|s| s.to_string());
  let main = v
    .get("main")
    .and_then(|x| x.as_str())
    .map(|s| s.to_string());
  let module = v
    .get("module")
    .and_then(|x| x.as_str())
    .map(|s| s.to_string());
  let types = v
    .get("types")
    .or_else(|| v.get("typings"))
    .and_then(|x| x.as_str())
    .map(|s| s.to_string());
  let exports = v.get("exports").cloned();

  Some(PackageJson {
    name,
    main,
    module,
    types,
    exports,
    manifest_dir,
  })
}

/// Resolve a `package.json` to its primary public entry file. Implements
/// the relevant subset of Node's `exports` algorithm:
///   1. If `exports` is set, walk it for the `"."` subpath, then pick
///      the best condition (preferred order in `EXPORT_CONDITIONS`).
///   2. Subpath patterns like `"./feature/*"` are recognized but only
///      `"."` is followed.
///   3. Fall back to `module` (ESM hint), then `main` (CommonJS), then
///      `index.{ts,tsx,mts,cts,js,jsx,mjs,cjs}` in the package dir.
///   4. If the resolved file is `.js`/`.cjs`/`.mjs`, also probe the
///      sibling `.ts`/`.tsx` source — that's what most monorepos check
///      into git, and what the user actually wants to inspect.
pub fn resolve_package_entry(pkg: &PackageJson) -> Option<PathBuf> {
  if let Some(ex) = &pkg.exports {
    if let Some(rel) = _resolve_exports_root(ex) {
      if let Some(p) = _exists_with_source_pref(&pkg.manifest_dir.join(rel)) {
        return Some(p);
      }
    }
  }
  if let Some(rel) = pkg
    .types
    .as_deref()
    .or(pkg.module.as_deref())
    .or(pkg.main.as_deref())
  {
    if let Some(p) = _exists_with_source_pref(&pkg.manifest_dir.join(rel)) {
      return Some(p);
    }
  }
  for stem in ["index", "main", "src/index"] {
    for ext in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "d.ts"] {
      let cand = pkg.manifest_dir.join(format!("{}.{}", stem, ext));
      if cand.is_file() {
        return Some(cand);
      }
    }
  }
  None
}

fn _resolve_exports_root(v: &Value) -> Option<String> {
  match v {
    Value::String(s) => Some(s.clone()),
    Value::Object(map) => {
      // Pure subpath map: keys begin with "./". Look up "."
      let is_subpath_map = map.keys().any(|k| k.starts_with("./") || k == ".");
      if is_subpath_map {
        if let Some(dot) = map.get(".") {
          return _resolve_conditional(dot);
        }
        return None;
      }
      // Otherwise the whole object is a conditional map at "."
      _resolve_conditional(v)
    }
    _ => None,
  }
}

fn _resolve_conditional(v: &Value) -> Option<String> {
  match v {
    Value::String(s) => Some(s.clone()),
    Value::Array(arr) => {
      // Array: try each fallback in order.
      for item in arr {
        if let Some(s) = _resolve_conditional(item) {
          return Some(s);
        }
      }
      None
    }
    Value::Object(map) => {
      // Honour our preferred conditions first, then anything
      // remaining.
      for cond in EXPORT_CONDITIONS {
        if let Some(inner) = map.get(*cond) {
          if let Some(s) = _resolve_conditional(inner) {
            return Some(s);
          }
        }
      }
      for (k, inner) in map {
        if EXPORT_CONDITIONS.iter().any(|c| c == k) {
          continue;
        }
        if k.starts_with('.') {
          continue;
        }
        if let Some(s) = _resolve_conditional(inner) {
          return Some(s);
        }
      }
      None
    }
    _ => None,
  }
}

/// If `p` resolves to a `.js` (or `.mjs`/`.cjs`) but a `.ts`/`.tsx` lives
/// next to it, prefer the source. Same for `.d.ts` ↔ `.ts`. This makes
/// `surface` work on monorepos that publish compiled output but check in
/// the source.
fn _exists_with_source_pref(p: &Path) -> Option<PathBuf> {
  if !p.is_file() {
    // Try sibling source if compiled-only path is given.
    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
      let parent = p.parent().unwrap_or(Path::new("."));
      for ext in ["ts", "tsx", "mts", "cts"] {
        let alt = parent.join(format!("{}.{}", stem, ext));
        if alt.is_file() {
          return Some(alt);
        }
      }
    }
    return None;
  }
  let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
  if matches!(ext, "ts" | "tsx" | "mts" | "cts") {
    return Some(p.to_path_buf());
  }
  if matches!(ext, "js" | "jsx" | "mjs" | "cjs") {
    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
      let parent = p.parent().unwrap_or(Path::new("."));
      for ext in ["ts", "tsx", "mts", "cts"] {
        let alt = parent.join(format!("{}.{}", stem, ext));
        if alt.is_file() {
          return Some(alt);
        }
      }
    }
  }
  Some(p.to_path_buf())
}

fn _strip_comment(s: &str) -> &str {
  // Naive — does not handle `#` inside quoted strings, but our keys
  // don't contain them so we get away with it.
  if let Some(i) = s.find('#') {
    &s[..i]
  } else {
    s
  }
}

fn _unquote(v: &str) -> Option<String> {
  let v = v.trim();
  if let Some(s) = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
    Some(s.to_string())
  } else {
    v.strip_prefix('\'')
      .and_then(|s| s.strip_suffix('\''))
      .map(|s| s.to_string())
  }
}
