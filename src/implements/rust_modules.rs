use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::file_filter::file_identity;
use crate::surface::manifest::{parse_cargo_targets, CargoTargetDiscovery};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use syn::parse::Parser;

#[derive(Clone)]
pub(super) struct Module {
  root: Rc<Path>,
  path: Vec<String>,
}

#[derive(Clone)]
pub(super) enum Anchor {
  Crate(Rc<Path>),
  Invalid,
}

impl Anchor {
  pub fn resolve(module: Option<&Module>, scope: &str, path: &mut Vec<String>) -> Option<Self> {
    if !matches!(path.first()?.as_str(), "crate" | "self" | "super") {
      return None;
    }
    let Some(module) = module else {
      return Some(Self::Invalid);
    };
    let Some(absolute) = module.anchored(scope, path) else {
      return Some(Self::Invalid);
    };
    *path = absolute;
    Some(Self::Crate(module.root.clone()))
  }

  pub fn root(&self) -> Option<&Path> {
    match self {
      Self::Crate(root) => Some(root),
      Self::Invalid => None,
    }
  }
  pub fn matches(&self, t: &super::TypeEntry<'_>, path: &[String]) -> bool {
    t.rust_module
      .as_deref()
      .is_some_and(|m| self.root() == Some(m.root.as_ref()) && m.declares(path, &t.qname))
  }
}

impl Module {
  fn anchored(&self, inline: &str, path: &[String]) -> Option<Vec<String>> {
    let scope: Vec<_> = std::iter::once("crate".to_string())
      .chain(self.path.iter().cloned())
      .chain(
        inline
          .split('.')
          .filter(|s| !s.is_empty())
          .map(str::to_string),
      )
      .collect();
    crate::surface::rust::resolve_path("crate", &scope, path)
  }

  pub fn declares(&self, path: &[String], qname: &str) -> bool {
    path.iter().map(String::as_str).eq(
      std::iter::once("crate")
        .chain(self.path.iter().map(String::as_str))
        .chain(qname.split('.')),
    )
  }
}

/// Follow the walked crates' module declarations. A file can belong to
/// several crates; a rooted reference then has no single crate of origin.
pub(super) fn index(results: &[ParseResult]) -> Vec<Option<Rc<Module>>> {
  let files: HashMap<_, _> = results
    .iter()
    .enumerate()
    .filter(|(_, r)| r.language == "rust")
    .map(|(i, r)| (file_identity(&r.path), i))
    .collect();
  let mut modules = vec![None; results.len()];
  let mut visits = vec![0; results.len()];
  let mut package_by_dir = HashMap::new();
  let mut package_by_file = vec![None; results.len()];
  for &file in files.values() {
    if let Some(dir) = results[file].path.parent() {
      let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
      } else {
        dir
      };
      package_by_file[file] = cargo_package(&file_identity(dir), &mut package_by_dir);
    }
  }

  let mut roots = BTreeMap::new();
  let mut seen_packages = HashSet::new();
  let mut walked_packages = HashSet::new();
  for package in package_by_file.iter().flatten() {
    let manifest = &package.manifest;
    if !seen_packages.insert(&manifest.manifest_dir) {
      continue;
    }
    let configured = package
      .library_path()
      .into_iter()
      .chain(manifest.configured_binary_paths());
    for path in configured {
      if let Some(&file) = files.get(&file_identity(&path)) {
        roots.entry(file).or_insert(path);
        walked_packages.insert(&package.manifest.manifest_dir);
      }
    }
  }
  let mut inferred = Vec::new();
  for (identity, &file) in &files {
    if let Some(package) = &package_by_file[file] {
      if package.infers_binary_at(identity) {
        roots
          .entry(file)
          .or_insert_with(|| results[file].path.clone());
        walked_packages.insert(&package.manifest.manifest_dir);
      }
    } else {
      let path = &results[file].path;
      if path.ends_with("lib.rs")
        || path.ends_with("main.rs")
        || path
          .parent()
          .is_some_and(|parent| parent.ends_with("src/bin"))
      {
        inferred.push(file);
      }
    }
  }
  for (file, root) in roots {
    visit_crate(file, &root, results, &files, &mut visits, &mut modules);
  }
  inferred.sort_by_key(|&file| (results[file].path.components().count(), &results[file].path));
  for file in inferred {
    if visits[file] == 0 {
      visit_crate(
        file,
        &results[file].path,
        results,
        &files,
        &mut visits,
        &mut modules,
      );
    }
  }
  for file in files.into_values() {
    if visits[file] == 0
      && !package_by_file[file]
        .as_ref()
        .is_some_and(|package| walked_packages.contains(&package.manifest.manifest_dir))
    {
      modules[file] = fallback_module(&results[file].path).map(Rc::new);
    }
  }
  modules
}

fn cargo_package(
  dir: &Path,
  by_dir: &mut HashMap<PathBuf, Option<Rc<CargoTargetDiscovery>>>,
) -> Option<Rc<CargoTargetDiscovery>> {
  if let Some(package) = by_dir.get(dir) {
    return package.clone();
  }
  let package = parse_cargo_targets(&dir.join("Cargo.toml"))
    .filter(|config| config.manifest.package_name.is_some())
    .map(Rc::new)
    .or_else(|| {
      dir
        .parent()
        .and_then(|parent| cargo_package(parent, by_dir))
    });
  by_dir.insert(dir.to_path_buf(), package.clone());
  package
}

fn visit_crate(
  file: usize,
  root: &Path,
  results: &[ParseResult],
  files: &HashMap<PathBuf, usize>,
  visits: &mut [usize],
  modules: &mut [Option<Rc<Module>>],
) {
  let Some(dir) = root.parent() else { return };
  let mut pending = vec![(
    file,
    Module {
      root: Rc::from(file_identity(root).into_boxed_path()),
      path: Vec::new(),
    },
    ModuleDirectory::new(dir),
  )];
  while let Some((file, module, dir)) = pending.pop() {
    if visits[file] == 2 {
      continue;
    }
    visits[file] += 1;
    modules[file] = (visits[file] == 1).then(|| Rc::new(module.clone()));
    children(
      &results[file],
      &results[file].declarations,
      &module,
      &dir,
      files,
      &mut pending,
    );
  }
}

fn fallback_module(path: &Path) -> Option<Module> {
  let parent = path.parent()?;
  let root = parent
    .ancestors()
    .find(|p| p.file_name().is_some_and(|s| s == "src"))
    .unwrap_or_else(|| {
      if path.ends_with("mod.rs") {
        parent.parent().unwrap_or(parent)
      } else {
        parent
      }
    });
  let mut segments: Vec<_> = parent
    .strip_prefix(root)
    .unwrap_or(parent)
    .iter()
    .map(|p| p.to_string_lossy().into_owned())
    .collect();
  if !path.ends_with("mod.rs") {
    segments.extend(path.file_stem().map(|s| s.to_string_lossy().into_owned()));
  }
  Some(Module {
    root: Rc::from(root),
    path: segments,
  })
}

/// Rust searches a conventional `foo.rs`'s submodules under `foo/`, but
/// a `#[path]` in that file is relative to the file's containing directory.
struct ModuleDirectory {
  containing: PathBuf,
  conventional: PathBuf,
}

impl ModuleDirectory {
  fn new(containing: &Path) -> Self {
    Self {
      containing: containing.to_owned(),
      conventional: containing.to_owned(),
    }
  }
}

fn path_attribute(result: &ParseResult, d: &Declaration) -> Option<String> {
  if d.attrs.is_empty() {
    return None;
  }
  let source = std::str::from_utf8(&result.source[d.doc_start_byte..d.start_byte]).ok()?;
  let outer_attrs = |input: syn::parse::ParseStream| {
    // Inner doc comments before the first item belong to its containing module.
    syn::Attribute::parse_inner(input)?;
    syn::Attribute::parse_outer(input)
  };
  let attrs = outer_attrs.parse_str(source).ok()?;
  attrs.into_iter().find_map(|attr| {
    let meta = attr.meta.require_name_value().ok()?;
    if !meta.path.is_ident("path") {
      return None;
    }
    let syn::Expr::Lit(expr) = &meta.value else {
      return None;
    };
    let syn::Lit::Str(path) = &expr.lit else {
      return None;
    };
    Some(path.value())
  })
}

fn children(
  result: &ParseResult,
  decls: &[Declaration],
  parent: &Module,
  directory: &ModuleDirectory,
  files: &HashMap<PathBuf, usize>,
  pending: &mut Vec<(usize, Module, ModuleDirectory)>,
) {
  let walked_file = |path: &Path| files.get(&file_identity(path));
  for d in decls
    .iter()
    .filter(|d| d.kind == DeclarationKind::Namespace)
  {
    let mut module = parent.clone();
    module.path.push(d.name.clone());
    let path = path_attribute(result, d);
    let inline = result.source.get(d.end_byte.saturating_sub(1)) != Some(&b';');
    if inline {
      let child_dir = match path {
        Some(path) => directory.containing.join(path),
        None => directory.conventional.join(&d.name),
      };
      children(
        result,
        &d.children,
        &module,
        &ModuleDirectory::new(&child_dir),
        files,
        pending,
      );
    } else if let Some(path) = path {
      let target = directory.containing.join(path);
      if let (Some(&file), Some(dir)) = (walked_file(&target), target.parent()) {
        pending.push((file, module, ModuleDirectory::new(dir)));
      }
    } else {
      let child_dir = directory.conventional.join(&d.name);
      let flat = child_dir.with_extension("rs");
      if let Some(&file) = walked_file(&flat) {
        let dir = ModuleDirectory {
          containing: directory.conventional.clone(),
          conventional: child_dir,
        };
        pending.push((file, module, dir));
      } else if let Some(&file) = walked_file(&child_dir.join("mod.rs")) {
        pending.push((file, module, ModuleDirectory::new(&child_dir)));
      }
    }
  }
}
