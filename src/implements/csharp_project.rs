use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum CSharpProject {
  NoManifest,
  One(usize),
  Several,
  Indeterminate,
}

impl CSharpProject {
  pub(super) fn permits_partial_merge(self) -> bool {
    matches!(self, Self::NoManifest | Self::One(_))
  }
}

#[derive(Default)]
pub(super) struct CSharpProjects {
  by_dir: HashMap<PathBuf, CSharpProject>,
}

impl CSharpProjects {
  /// Find the source file's nearest enclosing C# project up to its repository boundary.
  pub(super) fn project_for(&mut self, source: &Path) -> CSharpProject {
    let Some(dir) = source.parent() else {
      return CSharpProject::Indeterminate;
    };
    let dir = if dir.as_os_str().is_empty() {
      Path::new(".")
    } else {
      dir
    };
    if let Some(&project) = self.by_dir.get(dir) {
      return project;
    }
    let project = match dir.canonicalize() {
      Ok(canonical) => self.nearest(&canonical),
      Err(_) => CSharpProject::Indeterminate,
    };
    self.by_dir.insert(dir.to_owned(), project);
    project
  }

  fn nearest(&mut self, dir: &Path) -> CSharpProject {
    if let Some(&project) = self.by_dir.get(dir) {
      return project;
    }
    let project = match manifest_count(dir) {
      Ok(0) => match (dir.parent(), dir.join(".git").try_exists()) {
        (Some(parent), Ok(false)) => self.nearest(parent),
        (_, Ok(_)) => CSharpProject::NoManifest,
        (_, Err(_)) => CSharpProject::Indeterminate,
      },
      Ok(1) => CSharpProject::One(self.by_dir.len()),
      Ok(_) => CSharpProject::Several,
      Err(_) => CSharpProject::Indeterminate,
    };
    self.by_dir.insert(dir.to_owned(), project);
    project
  }
}

fn manifest_count(dir: &Path) -> io::Result<usize> {
  let mut count = 0;
  for entry in fs::read_dir(dir)? {
    let path = entry?.path();
    if path
      .extension()
      .is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))
      && fs::metadata(path)?.is_file()
    {
      count += 1;
      if count == 2 {
        break;
      }
    }
  }
  Ok(count)
}
