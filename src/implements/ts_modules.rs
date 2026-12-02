use crate::core::ParseResult;
use crate::deps::manifest::{detect_aliases, ProjectAliases};
use crate::deps::resolver::resolve::resolve_typescript_module;
use crate::deps::resolver::{Lang, ResolveCtx};
use crate::file_filter::file_identity;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct Config {
  root: PathBuf,
  aliases: ProjectAliases,
}

#[derive(Default)]
pub(super) struct TsModules {
  identities: HashMap<PathBuf, PathBuf>,
  configs: RefCell<HashMap<PathBuf, Option<Rc<Config>>>>,
}

impl TsModules {
  pub(super) fn new(results: &[ParseResult]) -> Self {
    let identities = results
      .iter()
      .filter(|file| matches!(file.language, "typescript" | "javascript"))
      .map(|file| (file.path.clone(), file_identity(&file.path)))
      .collect();
    Self {
      identities,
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
