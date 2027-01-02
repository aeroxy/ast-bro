use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::file_filter::file_identity;
use crate::surface::manifest::{parse_cargo_targets, CargoTargetDiscovery};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use syn::parse::Parser;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Module {
  pub(super) root: Rc<Path>,
  pub(super) path: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModuleScope {
  pub(super) file: usize,
  /// Dot-joined inline module path within `file` (`""` at file top level).
  pub(super) inline: String,
}

#[derive(Clone, Debug)]
pub(super) enum Anchor {
  /// Resolved to one or more `(crate_root, absolute_path_starting_with_crate)` pairs.
  Crates(Vec<(Rc<Path>, Vec<String>)>),
  /// Referring file was not reached by the static module walk (e.g. macro-declared `mod`).
  Unreached,
  /// `super::` climbed above a reached crate root — genuinely invalid Rust path.
  AboveRoot,
}

impl Anchor {
  pub fn root(&self) -> Option<&Path> {
    match self {
      Self::Crates(targets) if targets.len() == 1 => Some(targets[0].0.as_ref()),
      _ => None,
    }
  }

  pub fn targets(&self) -> Option<&[(Rc<Path>, Vec<String>)]> {
    match self {
      Self::Crates(targets) => Some(targets),
      Self::Unreached | Self::AboveRoot => None,
    }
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

pub(super) struct RustIndex {
  pub(super) file_modules: Vec<Vec<Rc<Module>>>,
  pub(super) module_scopes: HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>>,
  pub(super) all_roots: Vec<Rc<Path>>,
  /// Map from normalized Rust library crate name (`[lib].name` or `[package].name`,
  /// hyphens replaced with underscores) to walked library crate root(s).
  pub(super) lib_crates: HashMap<String, Vec<Rc<Path>>>,
  /// Canonical manifest directory of each file's enclosing Cargo package, if any.
  pub(super) file_package: Vec<Option<Rc<Path>>>,
  /// Canonical manifest directory of each crate root's enclosing Cargo package, if any.
  pub(super) root_package: HashMap<Rc<Path>, Rc<Path>>,
  /// Cargo packages (or inferred root dirs) that contain at least one unreached Rust file.
  unreached_packages: HashSet<Rc<Path>>,
  unreached_without_package: bool,
}

impl RustIndex {
  pub(super) fn has_unreached_for_root(&self, root: &Rc<Path>) -> bool {
    match self.root_package.get(root) {
      Some(pkg) => self.unreached_packages.contains(pkg),
      None => self.unreached_without_package,
    }
  }

  pub(super) fn has_child_module(&self, file: usize, inline_scope: &str, name: &str) -> bool {
    let modules = &self.file_modules[file];
    modules.iter().any(|m| {
      let mut child = m.path.clone();
      child.extend(
        inline_scope
          .split('.')
          .filter(|s| !s.is_empty())
          .map(str::to_string),
      );
      child.push(name.to_string());
      self.module_scopes.contains_key(&(m.root.clone(), child))
    })
  }

  /// Anchor a Rust path written inside `(file, inline_scope)`.
  ///
  /// Handles `crate::`, `self::`, `super::`, local child modules declared in
  /// `(file, inline_scope)`, and walked library crate names (`my_crate::...` or
  /// `::my_crate::...`).
  pub(super) fn anchor_path(
    &self,
    file: usize,
    inline_scope: &str,
    path: &mut Vec<String>,
    leading_colon: bool,
  ) -> Option<Anchor> {
    let head = path.first()?.as_str();
    if leading_colon {
      return self.anchor_lib_crate(head, &path[1..]);
    }
    if matches!(head, "crate" | "self" | "super") {
      let modules = &self.file_modules[file];
      if modules.is_empty() {
        return Some(Anchor::Unreached);
      }
      let mut targets = Vec::with_capacity(modules.len());
      for module in modules {
        let Some(absolute) = module.anchored(inline_scope, path) else {
          return Some(Anchor::AboveRoot);
        };
        targets.push((module.root.clone(), absolute));
      }
      *path = targets[0].1.clone();
      return Some(Anchor::Crates(targets));
    }
    if self.has_child_module(file, inline_scope, head) {
      let modules = &self.file_modules[file];
      let mut targets = Vec::with_capacity(modules.len());
      for module in modules {
        let mut absolute = Vec::with_capacity(1 + module.path.len() + path.len());
        absolute.push("crate".to_string());
        absolute.extend(module.path.iter().cloned());
        absolute.extend(
          inline_scope
            .split('.')
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        );
        absolute.extend(path.iter().cloned());
        targets.push((module.root.clone(), absolute));
      }
      return Some(Anchor::Crates(targets));
    }
    self.anchor_lib_crate(head, &path[1..])
  }

  pub(super) fn anchor_lib_crate(&self, crate_name: &str, rest: &[String]) -> Option<Anchor> {
    let roots = self.lib_crates.get(crate_name)?;
    if roots.is_empty() {
      return None;
    }
    let targets = roots
      .iter()
      .map(|root| {
        let mut full = Vec::with_capacity(1 + rest.len());
        full.push("crate".to_string());
        full.extend_from_slice(rest);
        (root.clone(), full)
      })
      .collect();
    Some(Anchor::Crates(targets))
  }
}

/// Follow the walked crates' module declarations. A file can belong to
/// several crates; references from it are resolved under each membership.
pub(super) fn index(results: &[ParseResult]) -> RustIndex {
  let files: HashMap<_, _> = results
    .iter()
    .enumerate()
    .filter(|(_, r)| r.language == "rust")
    .map(|(i, r)| (file_identity(&r.path), i))
    .collect();
  let mut file_modules: Vec<Vec<Rc<Module>>> = vec![Vec::new(); results.len()];
  let mut module_scopes: HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>> = HashMap::new();
  let mut all_roots_set: HashSet<Rc<Path>> = HashSet::new();
  let mut all_roots: Vec<Rc<Path>> = Vec::new();
  let mut lib_crates: HashMap<String, Vec<Rc<Path>>> = HashMap::new();
  let mut file_package: Vec<Option<Rc<Path>>> = vec![None; results.len()];
  let mut root_package: HashMap<Rc<Path>, Rc<Path>> = HashMap::new();
  let mut package_by_dir = HashMap::new();
  let mut package_by_file = vec![None; results.len()];
  let mut pkg_rc_by_dir: HashMap<PathBuf, Rc<Path>> = HashMap::new();

  let mut intern_pkg = |dir: &Path| -> Rc<Path> {
    let canon = file_identity(dir);
    pkg_rc_by_dir
      .entry(canon.clone())
      .or_insert_with(|| Rc::from(canon.into_boxed_path()))
      .clone()
  };

  for &file in files.values() {
    if let Some(dir) = results[file].path.parent() {
      let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
      } else {
        dir
      };
      package_by_file[file] = cargo_package(&file_identity(dir), &mut package_by_dir);
      if let Some(package) = &package_by_file[file] {
        file_package[file] = Some(intern_pkg(&package.manifest.manifest_dir));
      }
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
    let pkg_rc = intern_pkg(&manifest.manifest_dir);
    if let Some(lib_path) = package.library_path() {
      let lib_id = file_identity(&lib_path);
      if let Some(&file) = files.get(&lib_id) {
        let root_rc: Rc<Path> = Rc::from(lib_id.into_boxed_path());
        roots.entry(file).or_insert(lib_path);
        walked_packages.insert(&package.manifest.manifest_dir);
        root_package.insert(root_rc.clone(), pkg_rc.clone());
        if let Some(crate_name) = package.library_crate_name() {
          let entry = lib_crates.entry(crate_name).or_default();
          if !entry.contains(&root_rc) {
            entry.push(root_rc);
          }
        }
      }
    }
    for path in package.configured_target_paths() {
      let target_id = file_identity(&path);
      if let Some(&file) = files.get(&target_id) {
        let root_rc: Rc<Path> = Rc::from(target_id.into_boxed_path());
        roots.entry(file).or_insert(path);
        walked_packages.insert(&package.manifest.manifest_dir);
        root_package.insert(root_rc, pkg_rc.clone());
      }
    }
  }
  let mut inferred = Vec::new();
  for (identity, &file) in &files {
    if let Some(package) = &package_by_file[file] {
      if package.infers_binary_at(identity) || package.infers_auto_target_at(identity) {
        let root_rc: Rc<Path> = Rc::from(identity.clone().into_boxed_path());
        roots
          .entry(file)
          .or_insert_with(|| results[file].path.clone());
        walked_packages.insert(&package.manifest.manifest_dir);
        if let Some(pkg_rc) = &file_package[file] {
          root_package.insert(root_rc, pkg_rc.clone());
        }
      }
    } else {
      let path = &results[file].path;
      if path.ends_with("lib.rs")
        || path.ends_with("main.rs")
        || path.ends_with("build.rs")
        || path.parent().is_some_and(|parent| {
          parent.ends_with("src/bin")
            || parent.ends_with("tests")
            || parent.ends_with("examples")
            || parent.ends_with("benches")
        })
      {
        inferred.push(file);
      }
    }
  }
  for (file, root) in roots {
    let root_rc: Rc<Path> = Rc::from(file_identity(&root).into_boxed_path());
    if all_roots_set.insert(root_rc.clone()) {
      all_roots.push(root_rc);
    }
    visit_crate(
      file,
      &root,
      results,
      &files,
      &mut file_modules,
      &mut module_scopes,
    );
  }
  inferred.sort_by_key(|&file| (results[file].path.components().count(), &results[file].path));
  let mut inferred_dirs: Vec<PathBuf> = Vec::new();
  for file in inferred {
    if file_modules[file].is_empty() {
      let root = &results[file].path;
      let root_id = file_identity(root);
      let root_rc: Rc<Path> = Rc::from(root_id.clone().into_boxed_path());
      if all_roots_set.insert(root_rc.clone()) {
        all_roots.push(root_rc);
      }
      if let Some(dir) = root_id.parent() {
        inferred_dirs.push(dir.to_path_buf());
      }
      visit_crate(
        file,
        root,
        results,
        &files,
        &mut file_modules,
        &mut module_scopes,
      );
    }
  }

  let mut unreached_packages: HashSet<Rc<Path>> = HashSet::new();
  let mut unreached_without_package = false;
  for (identity, file) in files {
    if !file_modules[file].is_empty() {
      continue;
    }
    let in_walked_package = package_by_file[file]
      .as_ref()
      .is_some_and(|package| walked_packages.contains(&package.manifest.manifest_dir));
    let in_inferred_dir = !in_walked_package
      && package_by_file[file].is_none()
      && inferred_dirs.iter().any(|dir| identity.starts_with(dir));
    if in_walked_package || in_inferred_dir {
      if let Some(pkg_rc) = &file_package[file] {
        unreached_packages.insert(pkg_rc.clone());
      } else {
        unreached_without_package = true;
      }
      continue;
    }
    if let Some(module) = fallback_module(&results[file].path) {
      if all_roots_set.insert(module.root.clone()) {
        all_roots.push(module.root.clone());
      }
      register_scope(&mut module_scopes, &module, file, "");
      register_inline_scopes(
        &results[file],
        &results[file].declarations,
        &module,
        file,
        "",
        &mut module_scopes,
      );
      file_modules[file].push(Rc::new(module));
    }
  }

  RustIndex {
    file_modules,
    module_scopes,
    all_roots,
    lib_crates,
    file_package,
    root_package,
    unreached_packages,
    unreached_without_package,
  }
}

fn register_scope(
  module_scopes: &mut HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>>,
  module: &Module,
  file: usize,
  inline: &str,
) {
  let scopes = module_scopes
    .entry((module.root.clone(), module.path.clone()))
    .or_default();
  if !scopes
    .iter()
    .any(|s| s.file == file && s.inline.as_str() == inline)
  {
    scopes.push(ModuleScope {
      file,
      inline: inline.to_string(),
    });
  }
}

fn register_inline_scopes(
  result: &ParseResult,
  decls: &[Declaration],
  parent: &Module,
  file: usize,
  inline_prefix: &str,
  module_scopes: &mut HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>>,
) {
  for d in decls
    .iter()
    .filter(|d| d.kind == DeclarationKind::Namespace)
  {
    let inline = result.source.get(d.end_byte.saturating_sub(1)) != Some(&b';');
    if !inline {
      continue;
    }
    let mut module = parent.clone();
    module.path.push(d.name.clone());
    let next_inline = if inline_prefix.is_empty() {
      d.name.clone()
    } else {
      format!("{inline_prefix}.{}", d.name)
    };
    register_scope(module_scopes, &module, file, &next_inline);
    register_inline_scopes(
      result,
      &d.children,
      &module,
      file,
      &next_inline,
      module_scopes,
    );
  }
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
  modules: &mut [Vec<Rc<Module>>],
  module_scopes: &mut HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>>,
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
    if module.path.len() >= 32
      || modules[file]
        .iter()
        .any(|existing| existing.root == module.root && existing.path == module.path)
    {
      continue;
    }
    register_scope(module_scopes, &module, file, "");
    modules[file].push(Rc::new(module.clone()));
    children(
      &results[file],
      &results[file].declarations,
      file,
      "",
      &module,
      &dir,
      files,
      module_scopes,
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
  let root_id = if root.as_os_str().is_empty() {
    file_identity(Path::new("."))
  } else {
    file_identity(root)
  };
  Some(Module {
    root: Rc::from(root_id.into_boxed_path()),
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

#[derive(Default)]
struct PathAttributes {
  unconditional: Vec<String>,
  conditional: Vec<String>,
}

fn path_attributes(result: &ParseResult, d: &Declaration) -> PathAttributes {
  let mut paths = PathAttributes::default();
  if d.attrs.is_empty() {
    return paths;
  }
  let Ok(source) = std::str::from_utf8(&result.source[d.doc_start_byte..d.start_byte]) else {
    return paths;
  };
  let outer_attrs = |input: syn::parse::ParseStream| {
    // Inner doc comments before the first item belong to its containing module.
    syn::Attribute::parse_inner(input)?;
    syn::Attribute::parse_outer(input)
  };
  let Ok(attrs) = outer_attrs.parse_str(source) else {
    return paths;
  };
  for attr in attrs {
    collect_path_from_meta(&attr.meta, false, &mut paths);
  }
  paths
}

fn collect_path_from_meta(meta: &syn::Meta, conditional: bool, out: &mut PathAttributes) {
  match meta {
    syn::Meta::NameValue(nv) if nv.path.is_ident("path") => {
      if let syn::Expr::Lit(expr) = &nv.value {
        if let syn::Lit::Str(path) = &expr.lit {
          if conditional {
            out.conditional.push(path.value());
          } else {
            out.unconditional.push(path.value());
          }
        }
      }
    }
    syn::Meta::List(list) if list.path.is_ident("cfg_attr") => {
      let parser = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
      if let Ok(items) = list.parse_args_with(parser) {
        for item in items.into_iter().skip(1) {
          collect_path_from_meta(&item, true, out);
        }
      }
    }
    _ => {}
  }
}

#[allow(clippy::too_many_arguments)]
fn children(
  result: &ParseResult,
  decls: &[Declaration],
  file: usize,
  inline_prefix: &str,
  parent: &Module,
  directory: &ModuleDirectory,
  files: &HashMap<PathBuf, usize>,
  module_scopes: &mut HashMap<(Rc<Path>, Vec<String>), Vec<ModuleScope>>,
  pending: &mut Vec<(usize, Module, ModuleDirectory)>,
) {
  let walked_file = |path: &Path| files.get(&file_identity(path));
  for d in decls
    .iter()
    .filter(|d| d.kind == DeclarationKind::Namespace)
  {
    let mut module = parent.clone();
    module.path.push(d.name.clone());
    let file_stem = d.name.strip_prefix("r#").unwrap_or(&d.name);
    let paths = path_attributes(result, d);
    let include_default = paths.unconditional.is_empty();
    let inline = result.source.get(d.end_byte.saturating_sub(1)) != Some(&b';');
    if inline {
      let next_inline = if inline_prefix.is_empty() {
        d.name.clone()
      } else {
        format!("{inline_prefix}.{}", d.name)
      };
      register_scope(module_scopes, &module, file, &next_inline);
      for path in paths.unconditional.iter().chain(&paths.conditional) {
        let child_dir = directory.containing.join(path);
        children(
          result,
          &d.children,
          file,
          &next_inline,
          &module,
          &ModuleDirectory::new(&child_dir),
          files,
          module_scopes,
          pending,
        );
      }
      if include_default {
        let child_dir = directory.conventional.join(file_stem);
        children(
          result,
          &d.children,
          file,
          &next_inline,
          &module,
          &ModuleDirectory::new(&child_dir),
          files,
          module_scopes,
          pending,
        );
      }
    } else {
      for path in paths.unconditional.iter().chain(&paths.conditional) {
        let target = directory.containing.join(path);
        if let (Some(&child_file), Some(dir)) = (walked_file(&target), target.parent()) {
          pending.push((child_file, module.clone(), ModuleDirectory::new(dir)));
        }
      }
      if include_default {
        let child_dir = directory.conventional.join(file_stem);
        let flat = child_dir.with_extension("rs");
        if let Some(&child_file) = walked_file(&flat) {
          let dir = ModuleDirectory {
            containing: directory.conventional.clone(),
            conventional: child_dir,
          };
          pending.push((child_file, module, dir));
        } else if let Some(&child_file) = walked_file(&child_dir.join("mod.rs")) {
          pending.push((child_file, module, ModuleDirectory::new(&child_dir)));
        }
      }
    }
  }
}
