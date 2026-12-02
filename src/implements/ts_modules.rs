use crate::core::ParseResult;
use crate::deps::extract::HierarchyImports;
use crate::deps::manifest::{detect_aliases, ProjectAliases};
use crate::deps::resolver::resolve::resolve_typescript_module;
use crate::deps::resolver::{Lang, ResolveCtx};
use crate::file_filter::file_identity;
use crate::surface::imports::TsExportItem;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct Config {
  root: PathBuf,
  aliases: ProjectAliases,
}

pub(super) struct ExportedType {
  pub(super) file: PathBuf,
  pub(super) name: String,
  pub(super) consumed: usize,
}

struct Module {
  lang: Lang,
  exports: HashMap<String, Export>,
  stars: Vec<String>,
}

enum Export {
  Local(String),
  Forward { specifier: String, name: String },
  Namespace(String),
}

#[derive(PartialEq, Eq)]
enum ExportTarget {
  Local { file: PathBuf, name: String },
  Namespace(PathBuf),
}

impl Module {
  fn new(file: &ParseResult) -> Self {
    let lang = Lang::from_path(&file.path).unwrap_or(Lang::JavaScript);
    let mut exports = HashMap::new();
    let mut stars = Vec::new();
    if let HierarchyImports::Script(metadata) = &file.hierarchy_imports {
      for item in &metadata.items {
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
                },
              );
            }
          }
          TsExportItem::StarFrom { from, .. } => stars.push(from.clone()),
          TsExportItem::NamespaceFrom { ns, from, .. } => {
            exports.insert(ns.clone(), Export::Namespace(from.clone()));
          }
        }
      }
    } else {
      exports.extend(file.declarations.iter().map(|declaration| {
        let name = &declaration.name;
        (name.clone(), Export::Local(name.clone()))
      }));
      if let Some(name) = &file.default_export {
        exports.insert("default".to_owned(), Export::Local(name.clone()));
      }
    }
    Self {
      lang,
      exports,
      stars,
    }
  }
}

fn local_export(file: &ParseResult, name: &str) -> Export {
  let Some(import) = file.imports.iter().find(|binding| binding.local == name) else {
    return Export::Local(name.to_owned());
  };
  let name = import
    .is_default
    .then_some("default")
    .or(import.imported.as_deref());
  match name {
    Some(name) => Export::Forward {
      specifier: import.module.clone(),
      name: name.to_owned(),
    },
    None => Export::Namespace(import.module.clone()),
  }
}

#[derive(Default)]
pub(super) struct TsModules {
  identities: HashMap<PathBuf, PathBuf>,
  modules: HashMap<PathBuf, Module>,
  configs: RefCell<HashMap<PathBuf, Option<Rc<Config>>>>,
}

impl TsModules {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let mut modules = HashMap::new();
    let mut identities = HashMap::new();
    for file in results
      .iter()
      .filter(|file| matches!(file.language, "typescript" | "javascript"))
    {
      let identity = file_identity(&file.path);
      identities.insert(file.path.clone(), identity.clone());
      modules.insert(identity, Module::new(file));
    }
    Self {
      identities,
      modules,
      configs: RefCell::default(),
    }
  }

  pub(super) fn identity<'a>(&'a self, path: &'a Path) -> Cow<'a, Path> {
    self.identities.get(path).map_or_else(
      || Cow::Owned(file_identity(path)),
      |p| Cow::Borrowed(p.as_path()),
    )
  }

  pub(super) fn resolve(&self, spec: &str, from: &Path, lang: Lang) -> Option<PathBuf> {
    let from = self.identity(from);
    let parent = from.parent()?;
    let config = self.config_for(parent);
    let mut context = ResolveCtx::new(&from, lang);
    let root = if let Some(config) = &config {
      context.path_aliases = &config.aliases.ts_path_aliases;
      context.base_url = config.aliases.ts_base_url.as_deref();
      &config.root
    } else {
      parent
    };
    resolve_typescript_module(spec, &context, root, None).map(|p| file_identity(&p))
  }

  /// Resolve a sequence of exported namespace members to a walked declaration.
  pub(super) fn exported_type(&self, selected: &Path, exported: &[String]) -> Option<ExportedType> {
    let mut file = selected.to_owned();
    for (offset, name) in exported.iter().enumerate() {
      match self.export_target(file, name.clone())? {
        ExportTarget::Local { file, name } => {
          return Some(ExportedType {
            file,
            name,
            consumed: offset + 1,
          });
        }
        ExportTarget::Namespace(next) => file = next,
      }
    }
    None
  }

  fn export_target(&self, file: PathBuf, name: String) -> Option<ExportTarget> {
    let mut pending = vec![(file, name)];
    let mut seen = HashSet::new();
    let mut target = None;
    while let Some((file, name)) = pending.pop() {
      if !seen.insert((file.clone(), name.clone())) {
        continue;
      }
      let module = self.modules.get(&file)?;
      let candidate = match module.exports.get(&name) {
        Some(Export::Local(local)) => ExportTarget::Local {
          file,
          name: local.clone(),
        },
        Some(Export::Namespace(specifier)) => {
          ExportTarget::Namespace(self.resolve(specifier, &file, module.lang)?)
        }
        Some(Export::Forward { specifier, name }) => {
          let next = self.resolve(specifier, &file, module.lang)?;
          pending.push((next, name.clone()));
          continue;
        }
        None => {
          if name != "default" {
            for specifier in &module.stars {
              let next = self.resolve(specifier, &file, module.lang)?;
              pending.push((next, name.clone()));
            }
          }
          continue;
        }
      };
      if target
        .as_ref()
        .is_some_and(|resolved| resolved != &candidate)
      {
        return None;
      }
      target = Some(candidate);
    }
    target
  }

  fn config_for(&self, dir: &Path) -> Option<Rc<Config>> {
    if let Some(known) = self.configs.borrow().get(dir) {
      return known.clone();
    }
    let config = if ["tsconfig.json", "jsconfig.json"]
      .iter()
      .any(|name| dir.join(name).is_file())
    {
      Some(Rc::new(Config {
        root: dir.to_owned(),
        aliases: detect_aliases(dir),
      }))
    } else if dir.join(".git").exists() {
      None
    } else {
      dir.parent().and_then(|parent| self.config_for(parent))
    };
    self
      .configs
      .borrow_mut()
      .insert(dir.to_owned(), config.clone());
    config
  }
}
