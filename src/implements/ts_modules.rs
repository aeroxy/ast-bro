use crate::core::ParseResult;
use crate::deps::extract::{CjsExportTarget, HierarchyImports};
use crate::deps::manifest::{
  detect_ts_config_in, detect_ts_workspace_packages, has_workspace_root_manifest, TsConfigSettings,
  WorkspacePackage,
};
use crate::deps::resolver::resolve::resolve_typescript_module;
use crate::deps::resolver::{Lang, ResolveCtx};
use crate::file_filter::file_identity;
use crate::surface::imports::TsExportItem;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct RootProject {
  root: PathBuf,
  root_ts: TsConfigSettings,
  workspace_packages: Vec<WorkspacePackage>,
}

#[derive(Eq, Hash, PartialEq)]
pub(super) struct ExportedType {
  pub(super) file: PathBuf,
  pub(super) name: String,
  pub(super) consumed: usize,
}

#[derive(Default)]
pub(super) struct ExportedTypes {
  pub(super) types: HashSet<ExportedType>,
  pub(super) outside_walk: bool,
  pub(super) conflicting: bool,
  pub(super) unfollowable: bool,
  pub(super) unfollowable_files: Vec<PathBuf>,
}

struct Module {
  lang: Lang,
  exports: HashMap<String, Export>,
  stars: Vec<String>,
  cjs_named_only: bool,
  cjs_dynamic: bool,
  is_ambient_global_dts: bool,
}

enum Export {
  Local(String),
  Forward {
    specifier: String,
    name: String,
    is_require: bool,
  },
  Namespace {
    specifier: String,
    is_require: bool,
  },
}

#[derive(Eq, Hash, PartialEq)]
enum ExportTarget {
  Local { file: PathBuf, name: String },
  Namespace(PathBuf),
}

#[derive(Default)]
struct ExportTargets {
  targets: HashSet<ExportTarget>,
  outside_walk: bool,
  unfollowable: bool,
  unfollowable_files: Vec<PathBuf>,
}

impl Module {
  fn new(file: &ParseResult) -> Self {
    let lang = Lang::from_path(&file.path).unwrap_or(Lang::JavaScript);
    let mut exports = HashMap::new();
    let mut stars = Vec::new();
    let mut cjs_named_only = false;
    let mut cjs_dynamic = false;
    let mut has_module_syntax = false;
    if let HierarchyImports::Script(metadata) = &file.hierarchy_imports {
      has_module_syntax = metadata.has_module_syntax;
      cjs_dynamic = metadata.cjs_dynamic;
      for item in &metadata.es.items {
        match item {
          TsExportItem::Local { name, .. } => {
            exports.insert(name.clone(), Export::Local(name.clone()));
          }
          TsExportItem::Default { name, .. } => {
            exports.insert("default".to_owned(), local_export(file, name));
          }
          TsExportItem::Named { bindings, .. } => {
            for binding in bindings {
              let name = binding.alias.as_ref().unwrap_or(&binding.name);
              exports.insert(name.clone(), local_export(file, &binding.name));
            }
          }
          TsExportItem::NamedFrom { from, bindings, .. } => {
            for binding in bindings {
              let name = binding.alias.as_ref().unwrap_or(&binding.name);
              exports.insert(
                name.clone(),
                Export::Forward {
                  specifier: from.clone(),
                  name: binding.name.clone(),
                  is_require: false,
                },
              );
            }
          }
          TsExportItem::StarFrom { from, .. } => stars.push(from.clone()),
          TsExportItem::NamespaceFrom { ns, from, .. } => {
            exports.insert(
              ns.clone(),
              Export::Namespace {
                specifier: from.clone(),
                is_require: false,
              },
            );
          }
        }
      }
      if let Some(target) = &metadata.cjs_default {
        exports
          .entry("default".to_owned())
          .or_insert_with(|| cjs_export(file, target));
      }
      for (name, target) in &metadata.cjs_named {
        exports
          .entry(name.clone())
          .or_insert_with(|| cjs_export(file, target));
      }
      stars.extend(metadata.cjs_stars.iter().cloned());
      cjs_named_only =
        !exports.contains_key("default") && (!metadata.cjs_named.is_empty() || cjs_dynamic);
    }
    let is_dts = file
      .path
      .file_name()
      .and_then(|n| n.to_str())
      .is_some_and(|n| n.ends_with(".d.ts") || n.ends_with(".d.mts") || n.ends_with(".d.cts"));
    let is_ambient_global_dts = is_dts
      && !has_module_syntax
      && file.imports.is_empty()
      && exports.is_empty()
      && stars.is_empty()
      && !cjs_dynamic;
    Self {
      lang,
      exports,
      stars,
      cjs_named_only,
      cjs_dynamic,
      is_ambient_global_dts,
    }
  }
}

fn cjs_export(file: &ParseResult, target: &CjsExportTarget) -> Export {
  match target {
    CjsExportTarget::Local(name) => local_export(file, name),
    CjsExportTarget::RequireDefault(specifier) => Export::Forward {
      specifier: specifier.clone(),
      name: "default".to_owned(),
      is_require: true,
    },
    CjsExportTarget::RequireMember { specifier, name } => Export::Forward {
      specifier: specifier.clone(),
      name: name.clone(),
      is_require: true,
    },
  }
}

fn local_export(file: &ParseResult, name: &str) -> Export {
  let Some(import) = file.imports.iter().find(|binding| binding.local == name) else {
    return Export::Local(name.to_owned());
  };
  let target_name = import
    .is_default
    .then_some("default")
    .or(import.imported.as_deref())
    .or_else(|| import.require.then_some("default"));
  match target_name {
    Some(name) => Export::Forward {
      specifier: import.module.clone(),
      name: name.to_owned(),
      is_require: import.require,
    },
    None => Export::Namespace {
      specifier: import.module.clone(),
      is_require: import.require,
    },
  }
}

#[derive(Default)]
pub(super) struct TsModules {
  identities: HashMap<PathBuf, PathBuf>,
  walked: HashSet<PathBuf>,
  modules: HashMap<PathBuf, Module>,
  dir_roots: RefCell<HashMap<PathBuf, PathBuf>>,
  roots: RefCell<HashMap<PathBuf, Rc<RootProject>>>,
  nested_configs: RefCell<HashMap<(PathBuf, PathBuf), Option<Rc<TsConfigSettings>>>>,
}

impl TsModules {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let mut modules = HashMap::new();
    let mut identities = HashMap::new();
    let mut walked = HashSet::new();
    for file in results.iter().filter(|file| file.language == "typescript") {
      let identity = file_identity(&file.path);
      identities.insert(file.path.clone(), identity.clone());
      walked.insert(identity.clone());
      modules.insert(identity, Module::new(file));
    }
    Self {
      identities,
      walked,
      modules,
      dir_roots: RefCell::default(),
      roots: RefCell::default(),
      nested_configs: RefCell::default(),
    }
  }

  pub(super) fn identity<'a>(&'a self, path: &'a Path) -> Cow<'a, Path> {
    self.identities.get(path).map_or_else(
      || Cow::Owned(file_identity(path)),
      |p| Cow::Borrowed(p.as_path()),
    )
  }

  pub(super) fn is_ambient_global_dts(&self, path: &Path) -> bool {
    let id = self.identity(path);
    self
      .modules
      .get(id.as_ref())
      .is_some_and(|m| m.is_ambient_global_dts)
  }

  pub(super) fn resolve(
    &self,
    spec: &str,
    from: &Path,
    lang: Lang,
    is_require: bool,
  ) -> Option<PathBuf> {
    let from = self.identity(from);
    let parent = from.parent()?;
    let root_path = self.root_for(parent);
    let project = self.project_for(&root_path);
    let nested = self.nested_config_for(&project.root, parent);
    let mut context = ResolveCtx::new(&from, lang);
    context.is_require = is_require;
    context.workspace_packages = &project.workspace_packages;
    if let Some(nested_cfg) = &nested {
      context.path_aliases = &nested_cfg.path_aliases;
      context.base_url = nested_cfg.base_url.as_deref();
      context.root_path_aliases = &project.root_ts.path_aliases;
      context.root_base_url = project.root_ts.base_url.as_deref();
    } else {
      context.path_aliases = &project.root_ts.path_aliases;
      context.base_url = project.root_ts.base_url.as_deref();
    }
    resolve_typescript_module(spec, &context, &project.root, None, Some(&self.walked))
      .map(|p| file_identity(&p))
  }

  /// Collect local bindings and report unresolved, conflicting, or unfollowable
  /// branches of an exported path.
  pub(super) fn exported_types(
    &self,
    selected: &Path,
    exported: &[String],
    is_require: bool,
  ) -> ExportedTypes {
    let mut resolved = ExportedTypes::default();
    let mut pending = vec![(selected.to_owned(), 0)];
    let mut seen = HashSet::new();
    while let Some((file, offset)) = pending.pop() {
      let Some(name) = exported.get(offset) else {
        continue;
      };
      if !seen.insert((file.clone(), offset)) {
        continue;
      }
      let result = self.export_targets(file, name, is_require);
      resolved.outside_walk |= result.outside_walk;
      resolved.conflicting |= result.targets.len() > 1;
      resolved.unfollowable |= result.unfollowable;
      for f in result.unfollowable_files {
        if !resolved.unfollowable_files.contains(&f) {
          resolved.unfollowable_files.push(f);
        }
      }
      for target in result.targets {
        match target {
          ExportTarget::Local { file, name } => {
            resolved.types.insert(ExportedType {
              file,
              name,
              consumed: offset + 1,
            });
          }
          ExportTarget::Namespace(next) => pending.push((next, offset + 1)),
        }
      }
    }
    resolved
  }

  fn export_targets(&self, file: PathBuf, name: &str, is_require: bool) -> ExportTargets {
    let mut pending = vec![(file, name, is_require)];
    let mut seen = HashSet::new();
    let mut result = ExportTargets::default();
    while let Some((file, name, req)) = pending.pop() {
      if !seen.insert((file.clone(), name)) {
        continue;
      }
      let Some(module) = self.modules.get(&file) else {
        result.outside_walk = true;
        continue;
      };
      let mut resolve = |specifier, use_require| {
        let next = self.resolve(specifier, &file, module.lang, use_require);
        result.outside_walk |= next.is_none();
        next
      };
      match module.exports.get(name) {
        Some(Export::Local(local)) => {
          result.targets.insert(ExportTarget::Local {
            file,
            name: local.clone(),
          });
        }
        Some(Export::Namespace {
          specifier,
          is_require: use_req,
        }) => {
          if let Some(next) = resolve(specifier.as_str(), *use_req) {
            result.targets.insert(ExportTarget::Namespace(next));
          }
        }
        Some(Export::Forward {
          specifier,
          name,
          is_require: use_req,
        }) => {
          if let Some(next) = resolve(specifier.as_str(), *use_req) {
            pending.push((next, name.as_str(), *use_req));
          }
        }
        None => {
          // Under `esModuleInterop`, a default import of a CommonJS module that
          // exports named properties (`module.exports = { Base }` / `exports.Base`)
          // receives the module object as its default namespace.
          if name == "default" && module.cjs_named_only {
            result.targets.insert(ExportTarget::Namespace(file.clone()));
          }
          if name != "default" {
            for specifier in &module.stars {
              if let Some(next) = resolve(specifier.as_str(), req) {
                pending.push((next, name, req));
              }
            }
          }
          // When a walked module uses dynamic CommonJS exports (e.g.
          // `Object.assign(module.exports, ...)` or `module.exports = fn()`) or
          // was loaded with `require(...)` and exposes no matching static export,
          // mark the lookup unfollowable so the caller reports it `(Ambiguous)`
          // instead of silently dropping the edge.
          if module.cjs_dynamic || (req && module.exports.is_empty() && module.stars.is_empty()) {
            result.unfollowable = true;
            if !result.unfollowable_files.contains(&file) {
              result.unfollowable_files.push(file);
            }
          }
        }
      }
    }
    result
  }

  fn root_for(&self, dir: &Path) -> PathBuf {
    if let Some(known) = self.dir_roots.borrow().get(dir) {
      return known.clone();
    }
    let root = outermost_config_root(dir);
    self
      .dir_roots
      .borrow_mut()
      .insert(dir.to_owned(), root.clone());
    root
  }

  fn project_for(&self, root: &Path) -> Rc<RootProject> {
    if let Some(known) = self.roots.borrow().get(root) {
      return known.clone();
    }
    let root_ts = if has_ts_config(root) {
      detect_ts_config_in(root, root)
    } else {
      TsConfigSettings::default()
    };
    let workspace_packages = detect_ts_workspace_packages(root);
    let project = Rc::new(RootProject {
      root: root.to_owned(),
      root_ts,
      workspace_packages,
    });
    self
      .roots
      .borrow_mut()
      .insert(root.to_owned(), project.clone());
    project
  }

  /// Nearest enclosing `tsconfig.json`/`jsconfig.json` strictly below `root`.
  fn nested_config_for(&self, root: &Path, dir: &Path) -> Option<Rc<TsConfigSettings>> {
    if dir == root || !dir.starts_with(root) {
      return None;
    }
    let key = (root.to_owned(), dir.to_owned());
    if let Some(known) = self.nested_configs.borrow().get(&key) {
      return known.clone();
    }
    let config = if has_ts_config(dir) {
      Some(Rc::new(detect_ts_config_in(root, dir)))
    } else {
      dir
        .parent()
        .and_then(|parent| self.nested_config_for(root, parent))
    };
    self.nested_configs.borrow_mut().insert(key, config.clone());
    config
  }
}

fn has_ts_config(dir: &Path) -> bool {
  ["tsconfig.json", "jsconfig.json"]
    .iter()
    .any(|name| dir.join(name).is_file())
}

/// Outermost directory containing a `.git` marker, workspace manifest
/// (`package.json` `"workspaces"` / `pnpm-workspace.yaml`), or enclosing
/// `tsconfig.json` / `jsconfig.json` / `tsconfig.base.json` above `dir`, so a
/// nested package config can `extends` or target a sibling package and resolve
/// workspace packages within the same repository.
fn outermost_config_root(dir: &Path) -> PathBuf {
  let mut root = dir;
  for ancestor in dir.ancestors() {
    if ancestor.join(".git").exists() {
      return ancestor.to_path_buf();
    }
    if has_ts_config(ancestor)
      || ancestor.join("tsconfig.base.json").is_file()
      || has_workspace_root_manifest(ancestor)
    {
      root = ancestor;
    }
  }
  root.to_path_buf()
}
