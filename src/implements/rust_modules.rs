use crate::core::{Declaration, DeclarationKind, ParseResult};
use crate::file_filter::file_identity;
use std::collections::HashMap;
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
  for (identity, &i) in &files {
    let root = &results[i].path;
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
        root: Rc::from(identity.as_path()),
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
        &files,
        &mut pending,
      );
    }
  }
  for file in files.into_values() {
    if visits[file] == 0 {
      let path = &results[file].path;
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
