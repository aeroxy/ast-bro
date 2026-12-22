//! Project-manifest reading for resolver hints:
//!
//! - `tsconfig.json` (or, without one, `jsconfig.json`): extract
//!   `compilerOptions.paths` + `baseUrl`, through any relative `extends`.
//! - `Cargo.toml`: extract `[package].name` (with hyphen→underscore).
//! - `composer.json`: extract `autoload.psr-4` map (PHP).
//! - `go.mod`: extract the `module <prefix>` directive.
//!
//! The first three are read at the graph root only. `go.mod` is the
//! exception: a repository may keep its module in a subdirectory or
//! declare several, so the resolver's index walk calls `parse_go_module`
//! for every `go.mod` it meets — see `resolver::build::build_suffix_index`.

use std::path::{Path, PathBuf};

/// The manifests `detect_aliases` reads at the graph root. They are read
/// directly, whatever the ignore files say, so the graph cache tracks them
/// by name rather than through its walk (#123). A config they extend is
/// read too: see `alias_sources`.
pub const ROOT_MANIFESTS: [&str; 4] = [CARGO_TOML, TSCONFIG_JSON, JSCONFIG_JSON, COMPOSER_JSON];
const CARGO_TOML: &str = "Cargo.toml";
const TSCONFIG_JSON: &str = "tsconfig.json";
const JSCONFIG_JSON: &str = "jsconfig.json";
const COMPOSER_JSON: &str = "composer.json";

#[derive(Debug, Clone, Default)]
pub struct ProjectAliases {
  /// Rust crate name (hyphens already converted to underscores). Used
  /// when resolving `crate::x::y` in inter-crate workspaces.
  #[allow(dead_code)]
  pub rust_crate_name: Option<String>,
  /// TS `compilerOptions.paths`, one entry per key, in file order.
  pub ts_path_aliases: Vec<PathAlias>,
  /// TS `compilerOptions.baseUrl`, relative to the root, without a leading
  /// `./`; `""` when it is the root itself. `None` when there is none or it
  /// leaves the root.
  pub ts_base_url: Option<String>,
  /// PHP PSR-4 namespace prefix → directory pairs from `composer.json`.
  /// Prefixes are normalised to slash form (e.g. `App/` from `App\\`).
  pub php_psr4: Vec<(String, String)>,
}

/// One `compilerOptions.paths` entry, ready to match the way `tsc` does
/// (#141): a key with a `*` takes a specifier that starts with the text
/// before it and ends with the text after it, a key without one only the
/// specifier equal to it, and each target is tried in order with the
/// matched part in place of its `*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathAlias {
  /// The key before its `*`, or the whole key when it has none.
  pub prefix: String,
  /// The key after its `*`; `None` for a key without one.
  pub suffix: Option<String>,
  /// The directory the targets resolve against, root-relative: the
  /// effective `baseUrl`, or the directory of the config that sets `paths`
  /// when there is none.
  pub base: String,
  /// The targets in order, as written: each the text before its `*` and
  /// the text after it, or the whole target and `None` when it has no `*`.
  /// A target is joined to `base` only once the matched part is in place,
  /// so normalising cannot eat a character the part needs (`src/.*`).
  pub targets: Vec<(String, Option<String>)>,
}

impl PathAlias {
  /// The part of `spec` this key's `*` matches, `""` for a key without one,
  /// or `None` when the key does not take `spec`.
  pub fn matches<'s>(&self, spec: &'s str) -> Option<&'s str> {
    match &self.suffix {
      None => (spec == self.prefix).then_some(""),
      Some(suffix) => {
        let rest = spec.strip_prefix(self.prefix.as_str())?;
        rest.strip_suffix(suffix.as_str())
      }
    }
  }
}

/// The `paths` entry `tsc` picks for `spec`, with the part its `*`
/// matches: a key equal to the specifier first, then the `*` key with the
/// longest prefix, the first of those in file order on a tie.
pub fn best_path_alias<'a, 's>(
  aliases: &'a [PathAlias],
  spec: &'s str,
) -> Option<(&'a PathAlias, &'s str)> {
  if let Some(exact) = aliases
    .iter()
    .find(|a| a.suffix.is_none() && a.matches(spec).is_some())
  {
    return Some((exact, ""));
  }
  let mut best: Option<(&PathAlias, &str)> = None;
  for alias in aliases.iter().filter(|a| a.suffix.is_some()) {
    if let Some(star) = alias.matches(spec) {
      if best.is_none_or(|(b, _)| alias.prefix.len() > b.prefix.len()) {
        best = Some((alias, star));
      }
    }
  }
  best
}

pub fn detect_aliases(root: &Path) -> ProjectAliases {
  // Read once: `paths` and `baseUrl` come from the same version of the files.
  let ts = read_ts_config(root);
  ProjectAliases {
    rust_crate_name: parse_cargo_name(&root.join(CARGO_TOML)),
    ts_path_aliases: ts.path_aliases(),
    ts_base_url: ts.base_url.clone().flatten(),
    php_psr4: parse_composer_psr4(&root.join(COMPOSER_JSON)),
  }
}

/// Every file `detect_aliases` reads: the root manifests that exist, and
/// each config the root `tsconfig.json` (or `jsconfig.json`) extends. The
/// graph cache tracks their contents, so an edit to a base config reaches
/// the graph like an edit to the root one.
pub fn alias_sources(root: &Path) -> Vec<PathBuf> {
  let mut out: Vec<PathBuf> = ROOT_MANIFESTS
    .iter()
    .map(|name| root.join(name))
    .filter(|p| p.is_file())
    .collect();
  for file in read_ts_config(root).files {
    if !out.contains(&file) {
      out.push(file);
    }
  }
  out
}

/// Parse `module github.com/aero/foo` from `go.mod`. Returns the value.
pub fn parse_go_module(path: &Path) -> Option<String> {
  let s = crate::file_filter::read_regular_to_string(path).ok()?;
  for line in s.lines() {
    let t = line.trim();
    if let Some(rest) = t.strip_prefix("module ") {
      // Could be `module name` or `module "name"`.
      let n = rest.trim().trim_matches('"').trim();
      if !n.is_empty() {
        return Some(n.to_string());
      }
    }
  }
  None
}

/// A `Cargo.toml` as `toml_edit` reads it. `None` when the file cannot be
/// read or is not valid TOML: such a manifest names no crate and no
/// dependency.
pub(crate) fn read_cargo_manifest(path: &Path) -> Option<toml_edit::Document<String>> {
  let s = crate::file_filter::read_regular_to_string(path).ok()?;
  toml_edit::Document::parse(s).ok()
}

/// The library's crate name from a Cargo.toml: `[lib].name` when the
/// manifest sets one, else `[package].name`, with hyphens as underscores.
/// The package's other crates (`main.rs`, `src/bin/`, `tests/`) write that
/// name to reach the library.
pub(crate) fn parse_cargo_name(path: &Path) -> Option<String> {
  let doc = read_cargo_manifest(path)?;
  let name = |table: &str| {
    let name = doc.get(table)?.get("name")?.as_str()?;
    (!name.is_empty()).then(|| name.replace('-', "_"))
  };
  name("lib").or_else(|| name("package"))
}

/// The files a `Cargo.toml` names as crate roots: the `path` of its `[lib]`
/// table and of each `[[bin]]`, `[[example]]`, `[[test]]` and `[[bench]]`
/// table, relative to the manifest's folder. `true` beside a path marks
/// the `[lib]` one. A target without `path` takes Cargo's default file
/// (`src/lib.rs`, `src/main.rs`, `src/bin/…`, `tests/…`), which the module
/// walk knows already. A manifest `read_cargo_manifest` cannot read names
/// no path.
pub(crate) fn parse_cargo_target_paths(path: &Path) -> Vec<(String, bool)> {
  let Some(doc) = read_cargo_manifest(path) else {
    return Vec::new();
  };
  let mut out = Vec::new();
  if let Some(lib) = doc.get("lib").and_then(|l| l.as_table_like()) {
    out.extend(target_path(lib).map(|p| (p, true)));
  }
  for kind in ["bin", "example", "test", "bench"] {
    if let Some(targets) = doc.get(kind) {
      out.extend(
        target_list(targets)
          .into_iter()
          .filter_map(target_path)
          .map(|p| (p, false)),
      );
    }
  }
  out
}

/// The tables of an array of target tables: `[[bin]]` tables, or the
/// inline tables of `bin = [{ … }]` (the same for the other target kinds).
fn target_list(item: &toml_edit::Item) -> Vec<&dyn toml_edit::TableLike> {
  if let Some(tables) = item.as_array_of_tables() {
    return tables
      .iter()
      .map(|t| t as &dyn toml_edit::TableLike)
      .collect();
  }
  item
    .as_array()
    .into_iter()
    .flat_map(|a| a.iter())
    .filter_map(|v| v.as_inline_table())
    .map(|t| t as &dyn toml_edit::TableLike)
    .collect()
}

/// The non-empty `path` string of one target table.
fn target_path(target: &dyn toml_edit::TableLike) -> Option<String> {
  let path = target.get("path")?.as_str()?;
  (!path.is_empty()).then(|| path.to_string())
}

/// The names a `Cargo.toml` gives its dependencies at the start of a path,
/// with hyphens as underscores, in file order, once each: each key of a
/// `[dependencies]` table, a `[dev-dependencies]` or `[build-dependencies]`
/// one, their `[target.…]` forms and `[workspace.dependencies]`. A key is the name
/// the code writes, also when `package = "…"` renames the crate. `true`
/// beside a name marks a `path` dependency, a crate in the project's own
/// tree.
pub(crate) fn parse_cargo_dependencies(path: &Path) -> Vec<(String, bool)> {
  let Some(doc) = read_cargo_manifest(path) else {
    return Vec::new();
  };
  let mut found: Vec<(usize, String, bool)> = Vec::new();
  dependency_keys(doc.as_table(), &mut found);
  found.sort_by_key(|(at, _, _)| *at);
  let mut out: Vec<(String, bool)> = Vec::new();
  for (_, name, path) in found {
    match out.iter_mut().find(|(n, _)| *n == name) {
      Some(dep) => dep.1 |= path,
      None => out.push((name, path)),
    }
  }
  out
}

/// The dependencies of the dependency tables Cargo reads, each with the
/// offset of its key in the file: `dependencies`, `dev-dependencies` and
/// `build-dependencies` at the top of the manifest and under each
/// `target.<cfg>`, and `workspace.dependencies`. A table of that name
/// anywhere else (`[package.metadata.tool.dependencies]`) is a tool's,
/// not Cargo's. A dependency is a `path` dependency when its value is a
/// table with a `path` key: `{ path = "…" }`, `foo.path = "…"` or
/// `[dependencies.foo]` with `path = "…"`. A section can be an inline
/// table (`dependencies = { … }`), as Cargo reads it.
fn dependency_keys(doc: &dyn toml_edit::TableLike, found: &mut Vec<(usize, String, bool)>) {
  fn sections(t: &dyn toml_edit::TableLike) -> Vec<&dyn toml_edit::TableLike> {
    ["dependencies", "dev-dependencies", "build-dependencies"]
      .iter()
      .filter_map(|k| t.get(k).and_then(|i| i.as_table_like()))
      .collect()
  }
  let mut tables: Vec<&dyn toml_edit::TableLike> = Vec::new();
  tables.extend(sections(doc));
  if let Some(targets) = doc.get("target").and_then(|i| i.as_table_like()) {
    for (_, target) in targets.iter() {
      if let Some(target) = target.as_table_like() {
        tables.extend(sections(target));
      }
    }
  }
  if let Some(deps) = doc
    .get("workspace")
    .and_then(|i| i.as_table_like())
    .and_then(|w| w.get("dependencies"))
    .and_then(|i| i.as_table_like())
  {
    tables.push(deps);
  }
  for sub in tables {
    for (name, dep) in sub.iter() {
      if name.is_empty() {
        continue;
      }
      let at = sub
        .key(name)
        .and_then(|k| k.span())
        .map_or(usize::MAX, |span| span.start);
      let path = dep.as_table_like().is_some_and(|t| t.contains_key("path"));
      found.push((at, name.replace('-', "_"), path));
    }
  }
}

/// The TS resolver settings of a project: the root `tsconfig.json`, or
/// `jsconfig.json` when there is none, merged with the configs it extends.
#[derive(Debug, Default)]
struct TsConfig {
  /// `compilerOptions.baseUrl`, relative to the root: `Some(None)` when it
  /// is set but absolute or outside the root, where it names no project
  /// file and joining an absolute path onto the root would replace it.
  base_url: Option<Option<String>>,
  /// `compilerOptions.paths`, and the root-relative directory of the
  /// config that sets it: the targets resolve against that directory when
  /// no `baseUrl` is set.
  paths: Option<(serde_json::Map<String, serde_json::Value>, String)>,
  /// Every config file found, the root one first, once each. A file
  /// that does not parse is here too: an edit that makes it parse again
  /// must reach the cache.
  files: Vec<PathBuf>,
  /// How many configs were read; see `MAX_READS`.
  reads: usize,
}

/// How deep an `extends` chain is followed.
const MAX_EXTENDS: usize = 16;

/// How many configs one project reads. A config two parents extend is
/// read under each, so a deep diamond would otherwise read it
/// exponentially often.
const MAX_READS: usize = 256;

fn read_ts_config(root: &Path) -> TsConfig {
  let mut cfg = TsConfig::default();
  let file = [TSCONFIG_JSON, JSCONFIG_JSON]
    .iter()
    .map(|name| root.join(name))
    .find(|p| p.is_file());
  if let Some(file) = file {
    load_ts_config(root, &file, &mut cfg, &mut Vec::new());
  }
  cfg
}

/// Read `path` into `cfg`: the configs it extends first, in order, so a
/// later one, and then `path` itself, overrides what they set. `baseUrl`
/// and `paths` resolve against the directory of the file that sets them.
///
/// `chain` holds the configs that extend `path`, which stops a cycle. A
/// config two parents extend is read under each: `tsc` merges each
/// parent's effective settings, so the later parent's inherited value wins.
fn load_ts_config(root: &Path, path: &Path, cfg: &mut TsConfig, chain: &mut Vec<PathBuf>) {
  if chain.len() > MAX_EXTENDS || cfg.reads >= MAX_READS || chain.iter().any(|f| f == path) {
    return;
  }
  cfg.reads += 1;
  if !cfg.files.iter().any(|f| f == path) {
    cfg.files.push(path.to_path_buf());
  }
  let Some(v) = crate::file_filter::read_regular_to_string(path)
    .ok()
    .and_then(|s| serde_json::from_str::<serde_json::Value>(&strip_jsonc(&s)).ok())
  else {
    return;
  };
  let Some(dir) = path.parent().and_then(|d| d.strip_prefix(root).ok()) else {
    return;
  };
  let dir = dir
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join("/");
  let extends: Vec<&str> = match v.get("extends") {
    Some(serde_json::Value::String(s)) => vec![s.as_str()],
    Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).collect(),
    _ => Vec::new(),
  };
  for spec in extends {
    if let Some(base) = extended_config(root, &dir, spec) {
      chain.push(path.to_path_buf());
      load_ts_config(root, &base, cfg, chain);
      chain.pop();
    }
  }
  let Some(co) = v.get("compilerOptions") else {
    return;
  };
  // An explicit `null` clears the inherited value, as in `tsc`; an
  // absent property keeps it.
  match co.get("baseUrl") {
    Some(serde_json::Value::Null) => cfg.base_url = None,
    Some(serde_json::Value::String(base)) => cfg.base_url = Some(join_in_root(&dir, base)),
    _ => {}
  }
  match co.get("paths") {
    Some(serde_json::Value::Null) => cfg.paths = None,
    Some(serde_json::Value::Object(paths)) => cfg.paths = Some((paths.clone(), dir)),
    _ => {}
  }
}

/// The config file a relative `extends` names, `.json` optional, when it
/// is inside the root. A package name (`@tsconfig/node20/tsconfig.json`)
/// is not followed: it lives in `node_modules`.
fn extended_config(root: &Path, dir: &str, spec: &str) -> Option<PathBuf> {
  if !(spec.starts_with("./") || spec.starts_with("../")) {
    return None;
  }
  let path = root.join(join_in_root(dir, spec)?);
  if path.is_file() {
    return Some(path);
  }
  let mut with_json = path.into_os_string();
  with_json.push(".json");
  Some(PathBuf::from(with_json)).filter(|p| p.is_file())
}

/// `value` joined onto `dir` (both relative to the root, `/`-separated),
/// normalised: `./src/` and `src/../src` are `src`, `.` is `""`. `None`
/// when `value` is absolute or the result leaves the root.
pub(crate) fn join_in_root(dir: &str, value: &str) -> Option<String> {
  if value.starts_with(['/', '\\']) || Path::new(value).is_absolute() || value.contains(':') {
    return None;
  }
  let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
  for seg in value.split(['/', '\\']) {
    match seg {
      "" | "." => {}
      ".." => {
        parts.pop()?;
      }
      s => parts.push(s),
    }
  }
  Some(parts.join("/"))
}

impl TsConfig {
  /// `paths` under the effective `baseUrl`, one entry per key in file
  /// order, every target kept (#141). A key or a target with more than one
  /// `*` is one `tsc` rejects, and is left out.
  fn path_aliases(&self) -> Vec<PathAlias> {
    let Some((paths, dir)) = &self.paths else {
      return Vec::new();
    };
    let base = match &self.base_url {
      Some(Some(base)) => base.as_str(),
      // The targets sit under a `baseUrl` that names no project file.
      Some(None) => return Vec::new(),
      None => dir.as_str(),
    };
    let mut out = Vec::new();
    for (key, targets) in paths {
      let Some((prefix, suffix)) = split_star(key) else {
        continue;
      };
      // A key stays even when none of its targets can name a project file:
      // `tsc` still picks it over a less specific key, then tries
      // `baseUrl`, not another key.
      let targets: Vec<(String, Option<String>)> = targets
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .filter_map(split_star)
        .collect();
      out.push(PathAlias {
        prefix,
        suffix,
        base: base.to_string(),
        targets,
      });
    }
    out
  }
}

/// `text` split at its `*`: the text before and the text after, or the
/// whole text and `None` when it has no `*`. `None` overall for more than
/// one, which `tsc` rejects.
fn split_star(text: &str) -> Option<(String, Option<String>)> {
  match text.split_once('*') {
    None => Some((text.to_string(), None)),
    Some((_, after)) if after.contains('*') => None,
    Some((before, after)) => Some((before.to_string(), Some(after.to_string()))),
  }
}

/// JSON with comments, as TypeScript reads it, made plain JSON for
/// `serde_json`: `//` and `/* */` comments and trailing commas go, and
/// strings stay byte for byte, `//`, `/*` and `*/` in them included. Only
/// ASCII bytes outside strings are dropped, so the text stays UTF-8. A
/// leading byte order mark goes too: Visual Studio writes one, `tsc`
/// skips it, and `serde_json` rejects it.
fn strip_jsonc(s: &str) -> String {
  let s = s.strip_prefix('\u{feff}').unwrap_or(s);
  let b = s.as_bytes();
  // Comments out, strings copied as they are.
  let mut plain: Vec<u8> = Vec::with_capacity(b.len());
  let mut i = 0;
  while i < b.len() {
    match (b[i], b.get(i + 1)) {
      (b'"', _) => {
        let end = string_end(b, i);
        plain.extend_from_slice(&b[i..end]);
        i = end;
      }
      (b'/', Some(b'/')) => {
        while i < b.len() && b[i] != b'\n' {
          i += 1;
        }
      }
      (b'/', Some(b'*')) => {
        i += 2;
        while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
          i += 1;
        }
        i = (i + 2).min(b.len());
        plain.push(b' ');
      }
      (c, _) => {
        plain.push(c);
        i += 1;
      }
    }
  }
  // Trailing commas out: a `,` followed, past whitespace, by `}` or `]`.
  let mut out: Vec<u8> = Vec::with_capacity(plain.len());
  let mut i = 0;
  while i < plain.len() {
    match plain[i] {
      b'"' => {
        let end = string_end(&plain, i);
        out.extend_from_slice(&plain[i..end]);
        i = end;
      }
      b',' => {
        let next = plain[i + 1..].iter().find(|c| !c.is_ascii_whitespace());
        if !matches!(next, Some(b'}' | b']')) {
          out.push(b',');
        }
        i += 1;
      }
      c => {
        out.push(c);
        i += 1;
      }
    }
  }
  String::from_utf8(out).unwrap_or_default()
}

/// The index just past the string literal that opens at `start`.
fn string_end(b: &[u8], start: usize) -> usize {
  let mut i = start + 1;
  while i < b.len() && b[i] != b'"' {
    if b[i] == b'\\' {
      i += 1;
    }
    i += 1;
  }
  (i + 1).min(b.len())
}

/// Parse `autoload.psr-4` from `composer.json`. Returns prefix → directory
/// pairs ready for the resolver. Prefixes are converted from PHP's
/// backslash-separated form (`App\\`) to the slash form (`App/`) used
/// elsewhere in the deps subsystem.
///
/// PSR-4 allows the target to be a string or an array of strings (multiple
/// directories per prefix). For arrays, we emit one `(prefix, dir)` entry per
/// directory; the resolver tries them in order until one yields a hit.
pub fn parse_composer_psr4(path: &Path) -> Vec<(String, String)> {
  let Ok(s) = crate::file_filter::read_regular_to_string(path) else {
    return Vec::new();
  };
  let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
    return Vec::new();
  };
  let mut out = Vec::new();
  for section in ["autoload", "autoload-dev"] {
    let Some(autoload) = v.get(section) else {
      continue;
    };
    let Some(psr4) = autoload.get("psr-4").and_then(|x| x.as_object()) else {
      continue;
    };
    for (prefix, target) in psr4 {
      // Normalise: `App\\` → `App/`.
      let prefix_norm = prefix.replace('\\', "/");
      let dirs: Vec<String> = if let Some(s) = target.as_str() {
        vec![s.to_string()]
      } else if let Some(arr) = target.as_array() {
        arr
          .iter()
          .filter_map(|x| x.as_str().map(str::to_string))
          .collect()
      } else {
        continue;
      };
      for dir in dirs {
        if dir.is_empty() {
          continue;
        }
        let dir_norm = dir.trim_end_matches('/').to_string();
        out.push((prefix_norm.clone(), dir_norm));
      }
    }
  }
  // Longest prefix wins on tie — sort descending so the resolver picks the
  // most specific match first. (Stable sort preserves array order within
  // a prefix, so multi-dir entries try directories in declaration order.)
  out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
  out
}

/// Best-effort discovery of additional crate roots in a Cargo workspace.
/// Returns paths to each member crate's directory.
#[allow(dead_code)]
pub fn cargo_workspace_members(root: &Path) -> Vec<PathBuf> {
  let s = match crate::file_filter::read_regular_to_string(root.join("Cargo.toml")) {
    Ok(s) => s,
    Err(_) => return Vec::new(),
  };
  let mut in_ws = false;
  let mut members: Vec<String> = Vec::new();
  for raw in s.lines() {
    let line = raw.trim();
    if line.starts_with('[') {
      in_ws = line == "[workspace]";
      continue;
    }
    if in_ws {
      if let Some(rest) = line.strip_prefix("members") {
        if let Some(eq) = rest.find('=') {
          let val = rest[eq + 1..].trim();
          if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            for tok in inner.split(',') {
              let t = tok.trim().trim_matches('"').trim_matches('\'');
              if !t.is_empty() {
                members.push(t.to_string());
              }
            }
          }
        }
      }
    }
  }
  members
    .into_iter()
    .flat_map(|m| crate::path_glob::expand_pattern(&root.join(m)))
    .filter(|p| p.join("Cargo.toml").is_file())
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn deps(toml: &str) -> Vec<(String, bool)> {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("Cargo.toml");
    std::fs::write(&path, toml).unwrap();
    parse_cargo_dependencies(&path)
  }

  #[test]
  fn every_dependency_table_names_its_dependencies() {
    let got = deps(
      "[package]\nname = \"app\"\n\n\
       [dependencies]\nserde = \"1\"\nfoo-core = { path = \"../core\" }\n\
       kernel = { package = \"foo-core\", path = \"../core\" }\n\
       anyhow.workspace = true\n\
       # a comment = no key\n\n\
       [dev-dependencies]\ntempfile = \"3\"\n\n\
       [build-dependencies]\ncc = { version = \"1\" }\n\n\
       [target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n\n\
       [dependencies.local]\npath = \"../local\"\n\n\
       [dependencies.remote]\nversion = \"1\"\n\n\
       [features]\ndefault = []\n",
    );
    let want: Vec<(String, bool)> = [
      ("serde", false),
      ("foo_core", true),
      ("kernel", true),
      ("anyhow", false),
      ("tempfile", false),
      ("cc", false),
      ("libc", false),
      ("local", true),
      ("remote", false),
    ]
    .into_iter()
    .map(|(n, p)| (n.to_string(), p))
    .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn an_inline_dependency_table_names_its_dependencies() {
    // Each dependency section in inline-table form, as Cargo reads it.
    let got = deps(
      "dependencies = { kernel = { package = \"foo-core\", path = \"core\" }, serde = \"1\" }\n\
       dev-dependencies = { tempfile = \"3\" }\n\
       build-dependencies = { cc = { version = \"1\" } }\n\
       target = { 'cfg(unix)' = { dependencies = { libc = \"0.2\" } } }\n\
       workspace = { dependencies = { local = { path = \"../local\" } } }\n\n\
       [package]\nname = \"app\"\n",
    );
    let want: Vec<(String, bool)> = [
      ("kernel", true),
      ("serde", false),
      ("tempfile", false),
      ("cc", false),
      ("libc", false),
      ("local", true),
    ]
    .into_iter()
    .map(|(n, p)| (n.to_string(), p))
    .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn a_dependencies_table_elsewhere_names_no_dependency() {
    // Cargo reads dependencies at the top of the manifest, under
    // `[target.…]` and under `[workspace]` only: a tool's table in
    // `[package.metadata]` or `[workspace.metadata]` with that name is
    // its own, in table and in inline-table form.
    let got = deps(
      "[package]\nname = \"app\"\n\n\
       [dependencies]\nvendor = \"1\"\n\n\
       [package.metadata.example]\ndependencies = { vendor = { path = \"unused\" } }\n\n\
       [package.metadata.tool.dependencies]\nother = { path = \"unused\" }\n\n\
       [workspace.metadata.dependencies]\nthird = { path = \"unused\" }\n\n\
       [target.'cfg(unix)'.metadata.dependencies]\nfourth = { path = \"unused\" }\n\n\
       [workspace.dependencies]\nlocal = { path = \"../local\" }\n\n\
       [target.'cfg(unix)'.dev-dependencies]\nlibc = \"0.2\"\n",
    );
    let want: Vec<(String, bool)> = [("vendor", false), ("local", true), ("libc", false)]
      .into_iter()
      .map(|(n, p)| (n.to_string(), p))
      .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn a_dotted_path_key_names_a_path_dependency() {
    let got = deps(
      "[package]\nname = \"app\"\n\n[dependencies]\n\
       dotted.path = \"../core\"\ndotted.package = \"foo-core\"\n\
       other.version = \"1\"\n",
    );
    let want: Vec<(String, bool)> = [("dotted", true), ("other", false)]
      .into_iter()
      .map(|(n, p)| (n.to_string(), p))
      .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn a_single_quoted_key_names_its_dependency() {
    let got = deps(
      "[package]\nname = \"app\"\n\n[dependencies]\n\
       'kernel' = { package = \"foo-core\", path = \"../core\" }\n\n\
       [dependencies.'local']\npath = \"../local\"\n",
    );
    let want: Vec<(String, bool)> = [("kernel", true), ("local", true)]
      .into_iter()
      .map(|(n, p)| (n.to_string(), p))
      .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn a_comment_after_an_inline_table_is_no_key_of_it() {
    let got = deps(
      "[package]\nname = \"app\"\n\n[dependencies]\n\
       vendor = { version = \"1\" } # previously, path = \"../vendor\"\n\
       hash = { version = \"1\", features = [\"a#b\"] }\n",
    );
    let want: Vec<(String, bool)> = [("vendor", false), ("hash", false)]
      .into_iter()
      .map(|(n, p)| (n.to_string(), p))
      .collect();
    assert_eq!(got, want);
  }

  #[test]
  fn a_table_header_inside_a_multiline_string_is_text() {
    let got = deps(
      "[package]\nname = \"app\"\ndescription = \"\"\"\n[dependencies]\nfake = { path = \"x\" }\n\"\"\"\n\
       [dependencies]\nreal = \"1\"\n",
    );
    assert_eq!(got, vec![("real".to_string(), false)]);
  }

  #[test]
  fn a_lone_triple_quote_in_a_comment_or_a_one_line_string_opens_no_string() {
    let kernel = vec![("kernel".to_string(), true)];
    for line in [
      "# TOML has a ''' literal form",
      "description = \"reads the ''' form\"",
    ] {
      let toml = format!(
        "[package]\nname = \"app\"\n{line}\n\n[dependencies]\n\
         kernel = {{ path = \"../core\", package = \"zreal\" }}\n"
      );
      assert_eq!(deps(&toml), kernel, "{toml}");
    }
    assert_eq!(
      cargo_name("# a \"\"\" block is not used here\n[package]\nname = \"zreal\"\n").as_deref(),
      Some("zreal")
    );
  }

  #[test]
  fn an_escaped_quote_in_a_string_ends_no_string() {
    let got = deps(
      "[package]\nname = \"app\"\n\n[dependencies]\n\
       kernel = { package = \"zreal\", features = [\"a\\\"#b\"], path = \"../core\" }\n",
    );
    assert_eq!(got, vec![("kernel".to_string(), true)]);
  }

  #[test]
  fn a_manifest_that_does_not_parse_names_nothing() {
    let toml = "[package]\nname = \"app\"\n\n[dependencies]\nkernel = { path = \"../core\"\n";
    assert_eq!(deps(toml), Vec::new());
    assert_eq!(cargo_name(toml), None);
  }

  #[test]
  fn a_toml_1_1_inline_table_names_its_dependency() {
    let toml = "[package]\nname = \"app\"\n\n[dependencies]\n\
                kernel = { path = \"../core\",\n  package = \"zreal\", }\n";
    assert_eq!(deps(toml), vec![("kernel".to_string(), true)]);
    assert_eq!(cargo_name(toml).as_deref(), Some("app"));
  }

  fn cargo_name(toml: &str) -> Option<String> {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(CARGO_TOML);
    std::fs::write(&path, toml).unwrap();
    parse_cargo_name(&path)
  }

  #[test]
  fn the_crate_name_is_the_lib_name_else_the_package_name() {
    assert_eq!(
      cargo_name("[package]\nname = \"my-pkg\"\n").as_deref(),
      Some("my_pkg")
    );
    assert_eq!(
      cargo_name("[package]\nname = \"my-pkg\"\n\n[lib]\nname = \"mylib\"\n").as_deref(),
      Some("mylib")
    );
    // A `[lib]` before `[package]`, and one with a path only.
    assert_eq!(
      cargo_name("[lib]\nname = \"a\" # c\n[package]\nname = \"b\"\n").as_deref(),
      Some("a")
    );
    assert_eq!(
      cargo_name("[package]\nname = \"b\"\n[lib]\npath = \"lib.rs\"\n").as_deref(),
      Some("b")
    );
    // A header with a comment or spaces is still that table.
    assert_eq!(
      cargo_name("[package]\nname = \"pkg\"\n[lib] # public library\nname = \"public_api\"\n")
        .as_deref(),
      Some("public_api")
    );
    assert_eq!(
      cargo_name("[ package ] # c\nname = \"pkg\"\n").as_deref(),
      Some("pkg")
    );
    // Another table's `name` is not the crate's.
    assert_eq!(
      cargo_name("[[bin]]\nname = \"tool\"\n[package]\nname = \"b\"\n").as_deref(),
      Some("b")
    );
    // A header inside a multiline string is text, not a table; a string
    // that closes on its own line opens none.
    for quote in ["'''", "\"\"\""] {
      let toml = format!(
        "[package]\nname = \"actual_crate\"\ndescription = {quote}\nA crate.\n[lib]\nname = \"wrong\"\n{quote}\n"
      );
      assert_eq!(cargo_name(&toml).as_deref(), Some("actual_crate"), "{toml}");
      let toml = format!(
        "[package]\nname = \"pkg\"\ndescription = {quote}one line{quote}\n[lib]\nname = \"lib_name\"\n"
      );
      assert_eq!(cargo_name(&toml).as_deref(), Some("lib_name"), "{toml}");
    }
  }

  #[test]
  fn the_lib_and_bin_tables_name_their_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(CARGO_TOML);
    std::fs::write(
      &path,
      "[package]\nname = \"x\"\n[lib]\npath = \"src/mylib.rs\" # c\n\
       [[bin]]\nname = \"s\"\npath = 'src/server.rs'\n[[bin]]\nname = \"t\"\n\
       [[example]]\nname = \"e\"\npath = \"ex/e.rs\"\n[dependencies]\nfoo = { path = \"../foo\" }\n",
    )
    .unwrap();
    assert_eq!(
      parse_cargo_target_paths(&path),
      vec![
        ("src/mylib.rs".to_string(), true),
        ("src/server.rs".to_string(), false),
        ("ex/e.rs".to_string(), false)
      ]
    );
    // A header with a comment or spaces is still that table.
    std::fs::write(
      &path,
      "[lib] # the library\npath = \"src/a.rs\"\n[[ bin ]] # c\npath = \"src/b.rs\"\n",
    )
    .unwrap();
    assert_eq!(
      parse_cargo_target_paths(&path),
      vec![
        ("src/a.rs".to_string(), true),
        ("src/b.rs".to_string(), false)
      ]
    );
    // A header inside a multiline string is text, not a table.
    for quote in ["'''", "\"\"\""] {
      std::fs::write(
        &path,
        format!("[package]\nname = \"x\"\ndescription = {quote}\n[lib]\npath = \"src/wrong.rs\"\n{quote}\n"),
      )
      .unwrap();
      assert_eq!(parse_cargo_target_paths(&path), vec![], "{quote}");
    }
    // A lone triple quote in a comment or in a one-line string opens no
    // multiline string, so the `[lib]` table after it still counts.
    for before in [
      "# use \"\"\" for long text\n",
      "description = \"it's '''quoted'''\"\nkeywords = [\"'''\"]\n",
      "keywords = [\"a\"] # see '''\n",
    ] {
      std::fs::write(
        &path,
        format!("[package]\nname = \"demo\"\n{before}[lib]\npath = \"src/api.rs\"\n"),
      )
      .unwrap();
      assert_eq!(
        parse_cargo_target_paths(&path),
        vec![("src/api.rs".to_string(), true)],
        "{before}"
      );
    }
    // A manifest that is not valid TOML names no path.
    std::fs::write(&path, "[lib]\npath = \"src/api.rs\"\n[lib\n").unwrap();
    assert_eq!(parse_cargo_target_paths(&path), vec![]);
  }

  fn base_url(json: &str) -> Option<String> {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join(TSCONFIG_JSON), json).unwrap();
    read_ts_config(tmp.path()).base_url.flatten()
  }

  #[test]
  fn paths_targets_are_kept_as_written_and_every_key_stays() {
    // A target is joined only after the matched part is in place, so
    // `src/.*` keeps the dot before its `*`, and a key whose only target
    // leaves the root stays to outrank `*` (#141).
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
      tmp.path().join(TSCONFIG_JSON),
      r#"{ "compilerOptions": { "baseUrl": "./lib", "paths": {
        "@dot/*": ["src/.*"], "@out": ["../../outside/x"], "*": ["src/*"], "@bad/*/*": ["x/*"] } } }"#,
    )
    .unwrap();
    let aliases = read_ts_config(tmp.path()).path_aliases();
    let find = |prefix: &str| aliases.iter().find(|a| a.prefix == prefix);
    let dot = find("@dot/").expect("the `@dot/*` key");
    assert_eq!(dot.base, "lib");
    assert_eq!(
      dot.targets,
      vec![("src/.".to_string(), Some(String::new()))]
    );
    assert_eq!(
      best_path_alias(&aliases, "@out").map(|(a, _)| a.prefix.as_str()),
      Some("@out")
    );
    // Two `*`s in a key is a key `tsc` rejects.
    assert!(find("@bad/").is_none(), "{aliases:?}");
  }

  #[test]
  fn base_url_is_read_relative_to_the_root() {
    let with = |b: &str| {
      base_url(&format!(
        r#"{{ "compilerOptions": {{ "baseUrl": "{b}" }} }}"#
      ))
    };
    assert_eq!(with("src").as_deref(), Some("src"));
    assert_eq!(with("./src/").as_deref(), Some("src"));
    assert_eq!(with(".").as_deref(), Some(""));
    assert_eq!(with("./").as_deref(), Some(""));
    assert_eq!(with("src/../lib").as_deref(), Some("lib"));
    // Outside the root there is no project file to name, and an absolute
    // path would replace the root in a join.
    assert_eq!(with("../shared"), None);
    assert_eq!(with("src/../../shared"), None);
    assert_eq!(with("/opt/shared"), None);
    assert_eq!(base_url(r#"{ "compilerOptions": {} }"#), None);
  }

  #[test]
  fn jsonc_keeps_strings_and_drops_comments_and_trailing_commas() {
    let src = "{\n  // line\n  \"a\": \"http://x/*y*/\", /* block\n spans */ \"b\": \"q\\\"//\",\n  \"c\": [1, 2,],\n  \"d\": \"源码\",\n}\n";
    let v: serde_json::Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
    assert_eq!(v["a"], "http://x/*y*/");
    assert_eq!(v["b"], "q\"//");
    assert_eq!(v["c"], serde_json::json!([1, 2]));
    assert_eq!(v["d"], "源码");
  }

  #[test]
  fn an_extends_cycle_is_read_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
      root.join(TSCONFIG_JSON),
      r#"{ "extends": "./a.json", "compilerOptions": { "baseUrl": "src" } }"#,
    )
    .unwrap();
    std::fs::write(root.join("a.json"), r#"{ "extends": "./tsconfig.json" }"#).unwrap();
    let cfg = read_ts_config(root);
    assert_eq!(cfg.base_url.flatten().as_deref(), Some("src"));
    assert_eq!(cfg.files.len(), 2);
  }

  #[test]
  fn jsconfig_is_read_only_without_a_tsconfig() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
      root.join(JSCONFIG_JSON),
      r#"{ "compilerOptions": { "baseUrl": "js" } }"#,
    )
    .unwrap();
    assert_eq!(
      read_ts_config(root).base_url.flatten().as_deref(),
      Some("js")
    );
    std::fs::write(
      root.join(TSCONFIG_JSON),
      r#"{ "compilerOptions": { "baseUrl": "ts" } }"#,
    )
    .unwrap();
    assert_eq!(
      read_ts_config(root).base_url.flatten().as_deref(),
      Some("ts")
    );
  }
}
