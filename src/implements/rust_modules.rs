use crate::core::{Declaration, DeclarationKind, ParseResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
    .map(|(i, r)| (r.path.as_path(), i))
    .collect();
  let mut modules = vec![None; results.len()];
  let mut visits = vec![0; results.len()];
  for (&root, &i) in &files {
    let Some(dir) = root.parent() else { continue };
    if !matches!(
      root.file_name().and_then(|n| n.to_str()),
      Some("lib.rs" | "main.rs")
    ) && !dir.ends_with("src/bin")
    {
      continue;
    }
    let mut pending = vec![(
      i,
      Module {
        root: Rc::from(root),
        path: Vec::new(),
      },
      dir.to_owned(),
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
        &files,
        &mut pending,
      );
    }
  }
  for (path, file) in files {
    if visits[file] == 0 {
      // A partial walk may omit lib.rs and its mod statements. Preserve the
      // conventional file module relative to src, or to the fragment's directory.
      let Some(parent) = path.parent() else {
        continue;
      };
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
      modules[file] = Some(Rc::new(Module {
        root: Rc::from(root),
        path: segments,
      }));
    }
  }
  modules
}

fn children(
  result: &ParseResult,
  decls: &[Declaration],
  parent: &Module,
  directory: &Path,
  files: &HashMap<&Path, usize>,
  pending: &mut Vec<(usize, Module, PathBuf)>,
) {
  for d in decls
    .iter()
    .filter(|d| d.kind == DeclarationKind::Namespace)
  {
    let mut module = parent.clone();
    module.path.push(d.name.clone());
    let child_dir = directory.join(&d.name);
    if result.source.get(d.end_byte.saturating_sub(1)) != Some(&b';') {
      children(result, &d.children, &module, &child_dir, files, pending);
      continue;
    }
    let override_path = d.attrs.iter().find_map(|attr| {
      let (name, value) = attr.strip_prefix("#[")?.split_once('=')?;
      (name.trim() == "path")
        .then(|| value.trim().strip_prefix('"')?.split('"').next())
        .flatten()
    });
    if let Some(path) = override_path {
      let target = directory.join(path);
      if let (Some(&file), Some(dir)) = (files.get(target.as_path()), target.parent()) {
        pending.push((file, module, dir.to_owned()));
      }
    } else if let Some(&file) = files
      .get(child_dir.with_extension("rs").as_path())
      .or_else(|| files.get(child_dir.join("mod.rs").as_path()))
    {
      pending.push((file, module, child_dir));
    }
  }
}
