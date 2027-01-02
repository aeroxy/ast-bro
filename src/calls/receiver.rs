//! The receiver of a method call decides which methods it can reach (#277).
//!
//! Passes B and C match a call by its name. For a call on a value
//! (`names.is_empty()`) they used to keep any project method of that name
//! whose file the caller's imports reach, so `names.is_empty()` on a
//! `Vec<String>` became a call to the project's `Delta::is_empty`. Two rules
//! narrow the candidates of a call on a value or on `self`:
//!
//! - **The receiver's type** (`CallEdge::receiver_type`), where the syntax
//!   gives it: a call reaches a method of that type, or of its nearest
//!   ancestor that has one. A type the project does not declare (`Vec`,
//!   `str`, `List`) reaches no project method. A type alias names no type
//!   whose methods are known here, so it counts as no type.
//! - **Builtin method names**, where the syntax gives no type: a call on a
//!   value whose name is a method of the language's builtin collection,
//!   string, option or iterator types (`is_empty`, `count`, `includes`) has
//!   a candidate outside the project as well, so pass C does not make it
//!   `Inferred` (`RUST_BUILTIN_METHODS` and its siblings).
//!
//! The cold build and the incremental update both call [`narrow`], so they
//! agree. The decision reads the types of other files, so the update
//! decides every edge with a receiver type again (`graph_cache::delta`).

use crate::calls::candidates::Cand;
use crate::calls::graph::{type_key, CallableMeta, Qn, TypeMeta};
use crate::calls::resolve::{
  can_reach, drop_test_only, lang_family, names_an_external_import, path_outside,
  path_root_through, path_unsure, qn_lang, reachable_from, receiver_head, Scopes,
};
use crate::core::{ImportBinding, Visible};
use crate::deps::extract::UseScope;
use crate::deps::graph::ImportKind;
use crate::deps::resolver::Lang;
use crate::deps::{DepEdge, DepGraph};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The project's types, for the receiver rule.
pub struct TypeTables<'a> {
  types: &'a HashMap<Qn, TypeMeta>,
  type_by_name: &'a HashMap<String, Vec<Qn>>,
  /// `CallGraph::values`, by name.
  values: HashMap<&'a str, Vec<&'a (Qn, bool, bool)>>,
  namespaces: &'a HashSet<Qn>,
  /// See [`Self::scala_package`].
  scala_packages: OnceLock<HashMap<String, Vec<Qn>>>,
  /// The project types that name a type among their bases, by its key
  /// (`CallGraph::implementors`).
  implementors: &'a HashMap<String, Vec<Qn>>,
  /// The keys of the type aliases and the other declarations that name a
  /// type by another (`CallGraph::type_aliases`), with their language
  /// family.
  alias_keys: HashSet<(Option<Lang>, String)>,
  /// The project types with a base written under the name their file's
  /// import gives it (`from base import Base as Parent`, then
  /// `class Child(Parent)`), by the key of the name the import renames.
  /// `implementors` keys them by the name as written, so the subtypes of
  /// `Base` miss them; see [`renamed_subtypes`].
  renamed_bases: HashMap<String, Vec<Qn>>,
  /// The same bases by the type that names one and the key of the base as
  /// written, each with the key of the name the import renames, empty for a
  /// default import: such a base is not the project type of the name as
  /// written, so [`ancestry`] does not decide above it.
  aliased_bases: AliasedBases,
  /// Python: by a type's key, the keys of the project types in the
  /// ancestry of each of its bases, for the types with two or more bases
  /// that are not plain ([`python_plain_base`]). It depends only on the
  /// type, so it is built once; see [`mro_beside`].
  mro_bases: HashMap<String, HashSet<String>>,
  /// The keys of `mro_bases` whose walk of a base's ancestry its cap cut
  /// short: an ancestor the set lacks may sit beside the type.
  mro_cut: HashSet<String>,
  /// Python and TypeScript: by the caller's language and an outside type's
  /// key, the keys of the project types in the ancestry of its project
  /// subtypes. It depends only on the type, so [`inherited`] builds it
  /// once per type, on the first call that needs it.
  inherited: Mutex<HashMap<(Option<Lang>, String), Inherited>>,
  /// By the caller's language and a set of types, their [`ancestry`]. It
  /// depends only on the types, and many calls ask for the same ones, so
  /// it is walked once per set.
  ancestries: Mutex<HashMap<TypeSet, Arc<Ancestry>>>,
  /// By the caller's language, a type's key, and whether the walk is
  /// uncapped: the types below it. Like the ancestry, it depends only on
  /// the type.
  subtypes: Mutex<HashMap<SubtypesKey, Arc<Subtypes>>>,
  /// How many walks [`ancestry`] ran, which the tests read.
  walks: AtomicUsize,
  /// Python and TypeScript: the project types with a base the tables
  /// cannot follow to a type, and their subtypes; see [`undecided_types`].
  undecided: HashSet<Qn>,
  /// Those bases, each with the type that names it as written: [`ancestry`]
  /// decides no level above one, as the type it looks up by the base's name
  /// may not be the base.
  undecided_bases: HashSet<(Qn, String)>,
  /// The classes declared inside a function (`CallGraph::local_classes`):
  /// by language family and base key, the names of the methods of those
  /// whose base is a project type; see [`local_classes`].
  local_below: HashMap<(Option<Lang>, String), HashSet<String>>,
  /// By language family, the names of the methods of those whose base the
  /// tables cannot follow.
  local_any: HashSet<(Option<Lang>, String)>,
}

/// The levels of [`ancestry`], how many of them decide a method, whether
/// the walk passed a base the tables cannot follow, and whether its cap
/// cut it short with ancestors left to visit.
type Ancestry = (Vec<HashSet<String>>, usize, bool, bool);

/// A set of types, with the caller's language it is read in.
type TypeSet = (Option<Lang>, Vec<Qn>);

/// The caller's language, a type's key, and whether the walk is uncapped.
type SubtypesKey = (Option<Lang>, String, bool);

/// The types below one, by key.
struct Subtypes {
  /// Those that name it, or a type below it, as a base.
  named: HashSet<String>,
  /// Whether the walk reached them all.
  whole: bool,
  /// Those that name one of them under an import's alias; see
  /// [`renamed_subtypes`].
  renamed: HashSet<String>,
  renamed_whole: bool,
}

/// A shared set of type keys.
type Keys = Arc<HashSet<String>>;

/// [`inherited`]'s keys, and whether the walk's cap cut it short.
type Inherited = (Keys, bool);

/// [`TypeTables::aliased_bases`].
type AliasedBases = HashMap<(Qn, String), String>;

impl<'a> TypeTables<'a> {
  #[allow(clippy::too_many_arguments)]
  pub fn new(
    types: &'a HashMap<Qn, TypeMeta>,
    type_by_name: &'a HashMap<String, Vec<Qn>>,
    aliases: &HashSet<Qn>,
    values: &'a HashSet<(Qn, bool, bool)>,
    namespaces: &'a HashSet<Qn>,
    local_classes: &HashMap<Qn, Vec<crate::core::LocalClass>>,
    implementors: &'a HashMap<String, Vec<Qn>>,
    deps: &DepGraph,
  ) -> Self {
    let alias_keys = aliases
      .iter()
      .map(|qn| {
        let lang = qn_lang(qn);
        (lang.map(lang_family), type_key(lang, qn.name()))
      })
      .collect();
    let (renamed_bases, aliased_bases) = renamed_bases(types, deps);
    let mut by_name: HashMap<&str, Vec<&(Qn, bool, bool)>> = HashMap::new();
    for value in values {
      by_name.entry(value.0.name()).or_default().push(value);
    }
    let mut tables = Self {
      types,
      type_by_name,
      values: by_name,
      namespaces,
      scala_packages: OnceLock::new(),
      implementors,
      alias_keys,
      renamed_bases,
      aliased_bases,
      mro_bases: HashMap::new(),
      mro_cut: HashSet::new(),
      inherited: Mutex::default(),
      ancestries: Mutex::default(),
      subtypes: Mutex::default(),
      walks: AtomicUsize::new(0),
      undecided: HashSet::new(),
      undecided_bases: HashSet::new(),
      local_below: HashMap::new(),
      local_any: HashSet::new(),
    };
    // Before `mro_bases`, which keeps the ancestries it walks: a walk
    // reads `undecided_bases`.
    (tables.undecided, tables.undecided_bases) = undecided_types(&tables, deps);
    (tables.mro_bases, tables.mro_cut) = mro_bases(&tables);
    (tables.local_below, tables.local_any) = self::local_classes(&tables, local_classes, deps);
    tables
  }

  /// The project's types whose key is `name`, a plain name.
  pub(crate) fn named(&self, name: &str) -> &[Qn] {
    self.type_by_name.get(name).map_or(&[], Vec::as_slice)
  }

  /// The type `qn`, if the project declares one.
  pub(crate) fn meta(&self, qn: &Qn) -> Option<&'a TypeMeta> {
    self.types.get(qn)
  }

  /// The innermost type around the function `source`.
  pub(crate) fn class_around(&self, source: &Qn) -> Option<Qn> {
    let mut scope = source.as_str();
    while let Some((around, _)) = scope.rsplit_once("::") {
      scope = around;
      if self.types.contains_key(scope) {
        return Some(Qn::new(scope));
      }
    }
    None
  }

  /// [`Self::meta`] with the graph's own `qn`.
  pub(crate) fn entry(&self, qn: &Qn) -> Option<(&'a Qn, &'a TypeMeta)> {
    self.types.get_key_value(qn)
  }

  /// Where the project declares the Scala package `path`, or one below it.
  pub(crate) fn scala_package(&self, path: &str) -> &[Qn] {
    let found = self.scala_packages.get_or_init(|| {
      let mut found: HashMap<String, Vec<Qn>> = HashMap::new();
      let scala = |qn: &&Qn| qn_lang(qn) == Some(Lang::Scala);
      for package in self.namespaces.iter().filter(scala) {
        let path = package
          .as_str()
          .split_once("::")
          .map_or("", |(_, path)| path);
        let path = path.replace("::", ".");
        for path in std::iter::successors(Some(&*path), |p| Some(p.rsplit_once('.')?.0)) {
          let files = found.entry(path.to_string()).or_default();
          files.push(package.clone());
        }
      }
      found
    });
    found.get(path).map_or(&[], Vec::as_slice)
  }

  /// The project's values called `name` (`CallGraph::values`).
  pub(crate) fn values(&self, name: &str) -> &[&'a (Qn, bool, bool)] {
    self.values.get(name).map_or(&[], Vec::as_slice)
  }
}

/// [`TypeTables::renamed_bases`]: a base the type's file imports under
/// that name from another, whatever project type shares the name the base
/// is written as (`local_name` of a
/// Python `from … import … as` or a Rust `use … as`, which the cache keeps
/// per file, so the update reads the same imports as a cold build). The
/// name it renames is the last segment of the import's path. With them,
/// [`TypeTables::aliased_bases`].
fn renamed_bases(
  types: &HashMap<Qn, TypeMeta>,
  deps: &DepGraph,
) -> (HashMap<String, Vec<Qn>>, AliasedBases) {
  let mut out: HashMap<String, Vec<Qn>> = HashMap::new();
  let mut aliased = HashMap::new();
  for (qn, meta) in types {
    let lang = qn_lang(qn);
    let Some(imports) = deps.imports.get(&deps.root.join(&meta.file)) else {
      continue;
    };
    for base in &meta.bases {
      let key = type_key(lang, base);
      for import in imports {
        if import.local_name.as_deref() != Some(key.as_str()) {
          continue;
        }
        let Some(path) = import.raw_path.as_deref() else {
          continue;
        };
        let declared = path.rsplit(['.', ':', '\\']).next().unwrap_or(path);
        if !declared.is_empty() && declared != key {
          aliased.insert((qn.clone(), key.clone()), type_key(lang, declared));
          out
            .entry(type_key(lang, declared))
            .or_default()
            .push(qn.clone());
        }
      }
    }
  }
  // The dep graph keeps no imported names for TypeScript: its file pass
  // records the bases an import renames (`TypeMeta::base_renames`), with
  // no declared name for a default import.
  for (qn, meta) in types {
    let lang = qn_lang(qn);
    if !matches!(lang, Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript)) {
      continue;
    }
    for (written, declared) in &meta.base_renames {
      let of_type = (qn.clone(), type_key(lang, written));
      aliased.insert(of_type, type_key(lang, declared));
      if !declared.is_empty() {
        out
          .entry(type_key(lang, declared))
          .or_default()
          .push(qn.clone());
      }
    }
  }
  for v in out.values_mut() {
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
  }
  (out, aliased)
}

/// What a call's receiver decides about its candidates.
pub(crate) enum Narrowed<'a> {
  /// No rule applies: the candidates as they were.
  Unchanged(Vec<&'a Cand<'a>>),
  /// The receiver's type decided: the methods of that type or of its
  /// nearest ancestor that has one. `exact` when the type's name names one
  /// project type and one method is left, which makes the call `Exact`.
  Typed {
    cands: Vec<&'a Cand<'a>>,
    exact: bool,
  },
  /// One of `cands`, or else of `all`, as a base that the tables cannot follow
  /// may have the method too. The call keeps `all` if pass C takes none of `cands`.
  Likely {
    cands: Vec<&'a Cand<'a>>,
    all: Vec<&'a Cand<'a>>,
  },
  /// A builtin method name on a value of unknown type, or a call on another
  /// object in a method of its name (`sink.close()` in `close`): pass C must
  /// not make one survivor `Inferred`.
  Hold(Vec<&'a Cand<'a>>),
}

/// The facts of a call that [`narrow`] reads.
pub(crate) struct Call<'a> {
  pub lang: Option<Lang>,
  pub source: &'a Qn,
  pub name: &'a str,
  pub receiver: Option<&'a str>,
  pub receiver_type: Option<&'a str>,
  /// A call on an object (`CallEdge::object_receiver`), not through an
  /// import binding.
  pub on_value: bool,
  /// A call on `self` or `this`.
  pub on_self: bool,
  /// A call through a Rust path (`CallEdge::path_root`,
  /// `CallEdge::through_path`: `json::parse()`, `T::parse()`): no call on
  /// a value, though its one-segment receiver reads as one.
  pub path: bool,
  /// Where the import of the receiver's type leads, and the name it
  /// renames; see [`type_origin`].
  pub type_origin: TypeOrigin,
  /// The caller's file, as a qn starts with it.
  pub file: &'a str,
}

/// Where the import of a receiver's type leads.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Origin {
  /// No import outside the project names the type.
  #[default]
  Project,
  /// The type comes from outside the project: a Rust path or `use` that
  /// starts outside it (`std::io::Error`).
  Outside,
  /// The dep graph lists the import as external, which a package of the
  /// project's own workspace can be too (`@excalidraw/element`): no type
  /// where a project type has the name.
  Unsure,
}

/// What the import of a receiver's type says about it.
#[derive(Clone, PartialEq, Eq, Default)]
pub(crate) struct TypeOrigin {
  pub origin: Origin,
  /// The name the type is declared under, when the import renames it:
  /// `Config` for `Cfg` after `use crate::a::Config as Cfg;`,
  /// or `from a import Config as Cfg`.
  pub declared: Option<String>,
  /// Python and TypeScript: no import binds the type's first name. Such a
  /// name is a global unless the caller's file declares it (`Notification`
  /// is the DOM's), so it is a project type only when that file does.
  pub unbound: bool,
  /// Python: the project files, relative to the root, the import that
  /// binds the type's first name is from. A project type of the name is
  /// the type only where one of them, or the caller's file, declares it:
  /// the file may re-export another class under the name. Empty when no
  /// such import is known.
  pub seen_in: Vec<PathBuf>,
  /// Rust: a plain name no `use` binds, in a file with a glob `use` from
  /// outside the project (`use std::path::*;`), which may bring the name
  /// in. A project type of the name is then the type only where the
  /// caller's file declares it (item 6 of the #284 review).
  pub outside_glob: bool,
  /// TypeScript: a barrel the import leads to re-exports the type's name
  /// by an `export { … } from` line, which is not followed, so the type may
  /// be another file's than the ones `seen_in` lists.
  pub named_re_export: bool,
  /// Rust: where the type's path leads when it is followed through the
  /// `use`s of the files it passes ([`rust_follow`]). `None` outside Rust
  /// and for a type from outside the project.
  pub rust: Option<Followed>,
}

/// Where a Rust type's path leads ([`TypeOrigin::rust`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Followed {
  /// To the project file that declares the type, relative to the root, and
  /// the name it has there: `pub use a::Low as High;` renames it.
  File(PathBuf, String),
  /// To more than one binding of the name, to one from outside the
  /// project, or past a glob from outside: no project type of the name is
  /// known to be the type.
  Unknown,
  /// Nowhere the dep graph shows: a path from a root the resolver does not
  /// walk, or a file that neither declares nor imports the name (a macro
  /// may). The type is decided by its name, as before.
  NoFollow,
  /// Inside the walk only: the file has nothing for the name, so a glob
  /// that leads there does not bring it in.
  Absent,
}

/// What [`rust_follow`] reads beside the dep graph.
pub(crate) struct RustFollowCtx<'a> {
  pub idx: &'a crate::deps::resolver::SuffixIndex,
  pub aliases: &'a crate::deps::manifest::ProjectAliases,
  pub types: &'a TypeTables<'a>,
  pub callable_meta: &'a HashMap<Qn, CallableMeta>,
  /// The modules `#[path]` places ([`crate::deps::rust_path_mods`]).
  pub path_mods: &'a HashMap<(PathBuf, String), PathBuf>,
}

/// Whether the caller `source` is inside an inline module (`mod tests {
/// … }`) of its file, by `inline`, which says whether a qualified name is
/// one: its scope is that module's, which the file's `use`s do not show,
/// so [`rust_follow`] does not follow its types.
pub(crate) fn in_inline_module(source: &Qn, inline: impl Fn(&Qn) -> bool) -> bool {
  let file = source.file();
  let Some(rest) = source
    .0
    .strip_prefix(file)
    .and_then(|r| r.strip_prefix("::"))
  else {
    return false;
  };
  let mut prefix = file.to_string();
  let segs: Vec<&str> = rest.split("::").collect();
  segs[..segs.len().saturating_sub(1)].iter().any(|seg| {
    prefix.push_str("::");
    prefix.push_str(seg);
    inline(&Qn::new(prefix.clone()))
  })
}

/// The names of the `mod x;` declarations at the top of `file`, as the dep
/// graph reads them (`deps::resolve_all`).
fn rust_mods_of(deps: &DepGraph, file: &Path) -> Vec<String> {
  deps
    .imports
    .get(file)
    .into_iter()
    .flatten()
    .filter(|ri| ri.kind == ImportKind::Mod)
    .filter_map(|ri| {
      let name = ri.raw_path.as_ref()?;
      let top = ri.spec == format!("self::{name}")
        || ri.spec.starts_with(crate::deps::extract::MOD_PATH_ATTR);
      top.then(|| name.clone())
    })
    .collect()
}

/// The project file the Rust path `spec` (module segments, then the item)
/// names a module of, read from `file`: `Some(Ok(file))` when the path
/// starts in the crate (`crate`, `self`, `super`, the crate's own name, a
/// module `file` declares), `Some(Err(()))` when it starts outside the
/// project, `None` when neither is known.
fn rust_module_file(
  spec: &str,
  file: &Path,
  deps: &DepGraph,
  scopes: &Scopes,
  ctx: &RustFollowCtx<'_>,
) -> Option<Result<PathBuf, ()>> {
  let spec = spec.trim_start_matches("::");
  let head = spec.split("::").next().unwrap_or("");
  let mods = rust_mods_of(deps, file);
  let crate_name = ctx.aliases.rust_crate_name.as_deref();
  let inside = matches!(head, "crate" | "self" | "super")
    || Some(head) == crate_name
    || mods.iter().any(|m| m == head);
  if !inside {
    return (path_outside(Some(head), scopes) || path_unsure(head, scopes)).then_some(Err(()));
  }
  let mut rctx =
    crate::deps::resolver::ResolveCtx::from_aliases(file, Lang::Rust, ctx.aliases, &ctx.idx.root);
  rctx.rust_mods = Some(&mods);
  rctx.rust_path_mods = Some(ctx.path_mods);
  crate::deps::resolver::resolve(spec, &rctx, ctx.idx).map(Ok)
}

/// Whether the module file `m` the Rust path `spec` led to is the module
/// just before the item, so that the item is a top-level name of `m`:
/// `crate::task::JoinSet` in `task/mod.rs`, not `crate::loom::sync::Condvar`
/// in `loom/mod.rs`, where `sync` is an inline module (or a glob's) the
/// walk found no file for.
fn names_the_file(spec: &str, m: &Path, crate_name: Option<&str>) -> bool {
  let segs: Vec<&str> = spec.trim_start_matches("::").split("::").collect();
  let Some(prev) = segs.len().checked_sub(2).map(|i| segs[i]) else {
    return true;
  };
  if matches!(prev, "self" | "super" | "crate") {
    return true;
  }
  let stem = m.file_stem().and_then(|s| s.to_str()).unwrap_or("");
  match stem {
    "mod" => {
      m.parent()
        .and_then(|d| d.file_name())
        .and_then(|d| d.to_str())
        == Some(prev)
    }
    "lib" | "main" => Some(prev) == crate_name,
    _ => prev == stem,
  }
}

/// How [`follow_in`] came to a module file, which says what it sees there.
#[derive(Clone, Copy)]
struct Via<'a> {
  /// The file that writes the path, or the first of the globs.
  from: &'a Path,
  /// Through a glob, which sees only some of the names.
  glob: bool,
  /// The least visible ones it sees: all by a path, as a path that names a
  /// hidden one does not compile, and through globs what both the last and the
  /// first of them see.
  sees: Visible,
  /// By a path that skips a segment. That may be an inline module, so what
  /// those bind counts as well.
  skipped: bool,
  /// The name is called, so a function of it comes before a type.
  called: bool,
}

impl<'a> Via<'a> {
  fn path(from: &'a Path, called: bool) -> Self {
    Via {
      from,
      glob: false,
      sees: Visible::Own,
      skipped: false,
      called,
    }
  }
}

/// The names a walk has looked up, each with what it found in a file it came to
/// by one way ([`Via::from`], `sees` and `skipped`): `None` while it looks there.
type Seen = Vec<((PathBuf, String, PathBuf, Visible, bool), Option<Followed>)>;

/// [`follow_in`] from the file `spec` leads to: a walk that skipped a
/// segment of the path may name an inline module's item, so it gives no
/// file, though two bindings or one from outside still leave the type
/// unknown.
fn follow_spec(
  spec: &str,
  from: &Path,
  mut via: Via<'_>,
  deps: &DepGraph,
  scopes: &Scopes,
  ctx: &RustFollowCtx<'_>,
  seen: &mut Seen,
) -> Followed {
  let name = spec.rsplit("::").next().unwrap_or(spec);
  match rust_module_file(spec, from, deps, scopes, ctx) {
    Some(Ok(m)) => {
      if via.glob {
        let sees = |file| crate::deps::resolver::rust_sees(file, &m, ctx.idx);
        via.sees = sees(from).min(sees(via.from));
      }
      let skips = !names_the_file(spec, &m, ctx.aliases.rust_crate_name.as_deref());
      let skipped = via.skipped || skips;
      let via = Via { skipped, ..via };
      match follow_in(&m, name, via, deps, scopes, ctx, seen) {
        Followed::File(..) if skips => Followed::NoFollow,
        f => f,
      }
    }
    Some(Err(())) => Followed::Unknown,
    None => Followed::NoFollow,
  }
}

/// Follow the Rust path `spec` of a type, read from `file`, to the file
/// that declares it (aeroxy's rule in the #284 review: `Exact` only for a
/// type followed to its declaration). From the module file the path
/// names, a file that declares the name ends the walk; else the one `use`
/// that binds the name there leads on, and else the file's globs do. Two
/// bindings of the name (a `cfg` pair, tokio's `crate::loom`), one from
/// outside the project, or a glob from outside leave the type unknown.
///
/// `called` says that the name is called, where a function of it is meant
/// before a type: that leaves the type unknown.
pub(crate) fn rust_follow(
  spec: &str,
  called: bool,
  file: &Path,
  deps: &DepGraph,
  scopes: &Scopes,
  ctx: &RustFollowCtx<'_>,
) -> Followed {
  top(follow_spec(
    spec,
    file,
    Via::path(file, called),
    deps,
    scopes,
    ctx,
    &mut Vec::new(),
  ))
}

/// A walk that found nothing for the name leads nowhere the dep graph
/// shows: a macro may declare or import it.
fn top(f: Followed) -> Followed {
  match f {
    Followed::Absent => Followed::NoFollow,
    f => f,
  }
}

/// [`rust_follow`] from the module file `m`, for the name `name`. Two globs can
/// lead there (a `prelude` and the module that it passes on).
fn follow_in(
  m: &Path,
  name: &str,
  via: Via<'_>,
  deps: &DepGraph,
  scopes: &Scopes,
  ctx: &RustFollowCtx<'_>,
  seen: &mut Seen,
) -> Followed {
  let from = via.from.to_path_buf();
  let asked = (
    m.to_path_buf(),
    name.to_string(),
    from,
    via.sees,
    via.skipped,
  );
  if let Some((_, found)) = seen.iter().find(|(a, _)| *a == asked) {
    // A glob back to a module adds nothing to what is found from there.
    let back = if via.glob {
      Followed::Absent
    } else {
      Followed::NoFollow
    };
    return found.clone().unwrap_or(back);
  }
  if seen.len() > 32 {
    return Followed::NoFollow;
  }
  let at = seen.len();
  seen.push((asked, None));
  let found = look_in(m, name, via, deps, scopes, ctx, seen);
  seen[at].1 = Some(found.clone());
  found
}

fn look_in(
  m: &Path,
  name: &str,
  via: Via<'_>,
  deps: &DepGraph,
  scopes: &Scopes,
  ctx: &RustFollowCtx<'_>,
  seen: &mut Seen,
) -> Followed {
  let rel = crate::calls::pass::file_rel(&deps.root, m);
  let own = format!("{rel}::{name}");
  let function = ctx.callable_meta.get(&Qn::new(own.as_str()));
  let mut values = ctx.types.values(name).iter();
  let other = values.any(|(v, takes, _)| v.as_str() == own && *takes == via.called);
  if other || via.called && function.is_some_and(|f| f.kind == "function") {
    return Followed::Unknown;
  }
  let hidden = |qn: &Qn| {
    let meta = ctx.types.meta(qn);
    meta.is_some_and(|t| t.visible > via.sees || via.called && !t.by_call)
  };
  let decls: Vec<&Qn> = ctx
    .types
    .named(&type_key(Some(Lang::Rust), name))
    .iter()
    .filter(|qn| qn.file() == rel && qn.name() == name && !hidden(qn))
    .collect();
  // Only a top-level declaration is the name the path reads; one in an
  // inline module (`mod inner { pub struct T; }`) is `inner::T`.
  if decls.iter().any(|qn| qn.as_str() == own) {
    return Followed::File(PathBuf::from(rel), name.to_string());
  }
  let nested = !decls.is_empty();
  let imports = deps.imports.get(m).into_iter().flatten();
  let imports: Vec<_> = imports
    .filter(|ri| match ri.scope {
      UseScope::Inline => via.skipped,
      UseScope::Module(visible) => visible <= via.sees,
    })
    .collect();
  let bindings: Vec<_> = imports
    .iter()
    .filter(|ri| ri.kind == ImportKind::Use)
    .filter(|ri| {
      let last = ri.spec.rsplit("::").next().unwrap_or(&ri.spec);
      ri.local_name.as_deref().unwrap_or(last) == name
    })
    .collect();
  match bindings.as_slice() {
    [] => {}
    [b] => {
      let via = Via::path(m, via.called);
      return follow_spec(&b.spec, m, via, deps, scopes, ctx, seen);
    }
    _ => return Followed::Unknown,
  }
  let mut found: Option<(PathBuf, String)> = None;
  let mut open = false;
  for g in imports.iter().filter(|ri| ri.kind == ImportKind::Glob) {
    // The glob's spec names the module (`self::std`); give it a name to
    // read the module file of.
    let spec = format!("{}::{name}", g.spec.trim_end_matches("::*"));
    let via = Via { glob: true, ..via };
    let next = follow_spec(&spec, m, via, deps, scopes, ctx, seen);
    match next {
      Followed::File(f, n) if found.as_ref().is_none_or(|(g, m)| *g == f && *m == n) => {
        found = Some((f, n))
      }
      Followed::File(..) | Followed::Unknown => return Followed::Unknown,
      Followed::NoFollow => open = true,
      Followed::Absent => {}
    }
  }
  match found {
    Some((f, n)) if !open && !nested => Followed::File(f, n),
    Some(_) => Followed::Unknown,
    None if open || nested => Followed::NoFollow,
    None => Followed::Absent,
  }
}

/// Narrow the candidates of `call` by its receiver; see the module docs.
pub(crate) fn narrow<'a>(
  call: &Call,
  cands: Vec<&'a Cand<'a>>,
  tables: &TypeTables,
) -> Narrowed<'a> {
  let has_own_type = || {
    let declared = call.type_origin.declared.as_deref();
    let (ty, own) = (declared.or(call.receiver_type), owner_type(call.source));
    ty.zip(own)
      .is_some_and(|(ty, own)| type_key(call.lang, ty) == type_key(call.lang, own))
  };
  match narrow_by_type(call, cands, tables) {
    // `sink.close()` in `close` is mostly the method of another class, unless the type of
    // `sink` says otherwise. Of 11,600 such calls in Java, Python, TypeScript and Rust
    // projects, 190 mean the caller, and the one other `close` in reach is meant less often
    // than not.
    Narrowed::Unchanged(cands)
      if call.on_value && cands.iter().any(|c| c.qn == call.source) && !has_own_type() =>
    {
      Narrowed::Hold(cands)
    }
    narrowed => narrowed,
  }
}

/// [`narrow`], but for the caller itself among the candidates.
fn narrow_by_type<'a>(
  call: &Call,
  mut cands: Vec<&'a Cand<'a>>,
  tables: &TypeTables,
) -> Narrowed<'a> {
  // A call left with no candidates is still decided by its type, so
  // `callers` reads whether the type ruled the name out
  // (`CallEdge::ruled_out_by_type`).
  if call.path || !(call.on_value || call.on_self) {
    return Narrowed::Unchanged(cands);
  }
  let lang = call.lang;
  if let Some(ty) = call.receiver_type {
    match classify(lang, ty, &call.type_origin, call.file, tables) {
      // A project type knows only its declared bases and subtypes. It makes
      // the call `Exact` when exactly one of its methods, its own or its
      // nearest ancestor's, has the name and no subtype overrides it. It
      // removes no candidate otherwise (it holds them when it has no method of
      // the name): a mixin's `self` may sit in a class
      // with another base, a class may match a TS interface or a Python
      // `Protocol` without naming it, and a class may pass calls on
      // (`__getattr__`, `Deref`).
      Kind::Project(type_qns) => {
        if type_qns.len() == 1 && !structural(&type_qns[0], tables) {
          let found = ancestry(lang, &type_qns, tables);
          let (levels, decided, open, cut) = &*found;
          // Past the walk's cap, an ancestor it does not see may have the
          // method, as past a base the tables cannot follow.
          let open = *open || *cut;
          let instead = Instead::of(lang, &type_qns[0], found.clone(), tables);
          let is_own = |qn: &Qn| {
            qn.0.rsplit_once("::").is_some_and(|(owner, _)| {
              owner == type_qns[0].as_str()
                || owner
                  .rsplit("::")
                  .next()
                  .is_some_and(|o| o.starts_with("impl_"))
            })
          };
          let owned_by =
            |c: &Cand, keys: &HashSet<String>| c.owner_key().is_some_and(|o| keys.contains(o));
          let (at, kept): (usize, Vec<&Cand>) = levels
            .iter()
            .enumerate()
            .map(|(i, level)| {
              cands
                .iter()
                .copied()
                .filter(|c| owned_by(c, level) && (i > 0 || is_own(c.qn)))
                .collect::<Vec<_>>()
            })
            .enumerate()
            .find(|(_, kept)| !kept.is_empty())
            .unwrap_or_default();
          let overridden = instead.is_open(call.name) || cands.iter().any(|c| instead.has(c));
          if kept.len() == 1 && !overridden && at < *decided && !signature(kept[0].qn, tables) {
            return Narrowed::Typed {
              cands: vec![kept[0]],
              exact: true,
            };
          }
          // Past a base the tables cannot follow, an ancestor the walk does
          // not know may have the method: the candidates stay as they were,
          // also for a builtin method name, as the type is known.
          if open {
            return Narrowed::Unchanged(cands);
          }
          // Neither the type nor an ancestor has the name. A mixin's base,
          // a derive or a proxy may still give it one (a `Deref` target's
          // method is a real call, so pass C may bind it), so the candidates
          // stay possible callees; but none is the type's, so pass C binds
          // none of them.
          if kept.is_empty() && !derefs(lang, &type_qns[0], tables) {
            // An abstract class calls a method that only the classes below it
            // have: `this.render()`.
            let is_whole = !instead.is_open(call.name);
            if call.on_self && is_whole && cands.iter().any(|c| instead.is_below(c)) {
              cands.retain(|c| instead.has(c));
              return Narrowed::Typed {
                cands,
                exact: false,
              };
            }
            return Narrowed::Hold(cands);
          }
        }
      }
      Kind::Outside(key) => {
        // What the project adds to a type outside it: in Rust the methods of an `impl` for it (`impl_Path`) and of the
        // traits such an `impl` names (`impl PathExt for Path`), and the
        // methods of the project types that extend or implement it (a
        // `dyn Write` may be a project `Sink`).
        let impls = foreign_impls(lang, &key, tables);
        let found = ancestry(lang, &impls, tables);
        let (levels, _, _, impls_cut) = &*found;
        let below = subtypes_of(lang, &key, true, tables);
        // In Python and TypeScript such a subtype also inherits from its
        // other bases (`class Child(Mixin, External)`): an `External` value
        // may run `Mixin.foo`. A Rust `dyn Write` has only `Write`'s
        // methods, whatever else its implementor implements.
        let (inherited, inherited_cut) = if lang == Some(Lang::Rust) {
          (Arc::default(), false)
        } else {
          inherited(lang, &key, &below, tables)
        };
        // A walk its cap cut short may have missed the type that holds a
        // candidate: the candidates stay as they were.
        if *impls_cut || !below.renamed_whole || inherited_cut {
          return Narrowed::Unchanged(cands);
        }
        cands.retain(|c| {
          (!impls.is_empty() && impl_owner(c.qn).is_some_and(|o| type_key(lang, o) == key))
            || c.owner_key().is_some_and(|o| {
              below.named.contains(o)
                || below.renamed.contains(o)
                || inherited.contains(o)
                || levels.iter().skip(1).any(|l| l.contains(o))
            })
        });
        return Narrowed::Typed {
          cands,
          exact: false,
        };
      }
      Kind::Unknown => {}
      Kind::Undecided => return Narrowed::Unchanged(cands),
    }
  }
  if call.on_value && builtin_method(lang, call.name) {
    // A receiver that names the candidate's own type is a call through it
    // (`Boxx.get()`), not on a value of unknown type.
    let head = call.receiver.map(receiver_head).unwrap_or_default();
    if !cands.iter().any(|c| c.owner() == Some(head)) {
      return Narrowed::Hold(cands);
    }
  }
  Narrowed::Unchanged(cands)
}

/// What may run in the place of a method that the class `own` has or inherits.
struct Instead<'t, 'a> {
  lang: Option<Lang>,
  own: String,
  ancestry: Arc<Ancestry>,
  below: Arc<Subtypes>,
  tables: &'t TypeTables<'a>,
}

impl<'t, 'a> Instead<'t, 'a> {
  fn of(lang: Option<Lang>, own: &Qn, ancestry: Arc<Ancestry>, tables: &'t TypeTables<'a>) -> Self {
    let own = type_key(lang, own.name());
    Instead {
      lang,
      ancestry,
      below: subtypes_of(lang, &own, false, tables),
      own,
      tables,
    }
  }

  /// A method of a class below it.
  fn is_below(&self, c: &Cand) -> bool {
    let owner = c.owner_key();
    owner.is_some_and(|o| self.below.named.contains(o) || self.below.renamed.contains(o))
  }

  fn has(&self, c: &Cand) -> bool {
    let levels = &self.ancestry.0;
    let named = &self.below.named;
    let is_beside = |o: &str| mro_beside(self.lang, o, &self.own, levels, named, self.tables);
    let is_above = |o: &str| levels.iter().any(|level| level.contains(o));
    // A type whose base the tables cannot follow may be a subtype.
    let owner = c.qn.as_str().rsplit_once("::").map(|(owner, _)| owner);
    let is_undecided = owner.is_some_and(|o| self.tables.undecided.contains(o));
    self.is_below(c)
      || c.owner_key().is_some_and(is_beside)
      || is_undecided && !c.owner_key().is_some_and(is_above)
  }

  /// Whether a class that the tables do not hold may have the method `name`: one below the
  /// walk's cap, or one declared inside a function, when its base is this type or a subtype,
  /// or one the tables cannot follow.
  fn is_open(&self, name: &str) -> bool {
    let family = self.lang.map(lang_family);
    let has_local = |k: &String| {
      let names = self.tables.local_below.get(&(family, k.clone()));
      names.is_some_and(|names| names.contains(name))
    };
    let (named, renamed) = (&self.below.named, &self.below.renamed);
    let mut all = std::iter::once(&self.own).chain(named).chain(renamed);
    !self.below.whole
      || !self.below.renamed_whole
      || self.tables.local_any.contains(&(family, name.to_string()))
      || all.any(has_local)
  }
}

/// Whether `self.load()` in `source` may be another method than `found`, which its class
/// inherits in the file, as a class below it can have its own (#380). `named` are all of the
/// name, and a test's count for a caller that `is_test`. Asked of Python, TypeScript and
/// JavaScript, as for their types ([`narrow`]).
pub(crate) fn is_overridden(
  source: &Qn,
  found: &Qn,
  named: &[Cand],
  is_test: impl FnOnce() -> bool,
  tables: &TypeTables,
) -> bool {
  let lang = qn_lang(source);
  let is_typed = matches!(
    lang,
    Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
  );
  let owner = |qn: &Qn| qn.as_str().len() - qn.name().len();
  let is_beside = source.as_str()[..owner(source)] == found.as_str()[..owner(found)];
  let class = tables.class_around(source);
  let Some(class) = class.filter(|_| is_typed && !is_beside) else {
    return false;
  };
  let above = ancestry(lang, std::slice::from_ref(&class), tables);
  let instead = Instead::of(lang, &class, above, tables);
  let named = drop_test_only(reachable_from(lang, named), is_test);
  instead.is_open(found.name()) || named.iter().any(|c| instead.has(c))
}

/// What a call on the base of the class `own` reaches (#168): the method of the nearest type
/// above it that has one, `Exact` where the tables know all the way there. `own` itself is
/// never meant. With no such type the method is one of a class outside of the project, a
/// trait's in PHP, and of a mixin the next type's of whatever class it is mixed into.
pub(crate) fn on_base<'a>(
  lang: Option<Lang>,
  own: &Qn,
  mut cands: Vec<&'a Cand<'a>>,
  tables: &TypeTables,
) -> Narrowed<'a> {
  let owner = |c: &Cand| {
    c.qn
      .as_str()
      .rsplit_once("::")
      .map(|(owner, _)| owner.to_string())
  };
  // A list without the methods of `own` would be this class's alone, and edges share
  // theirs (#198), so `callers` leaves those out (`resolve::is_below_super`).
  let all = cands.clone();
  cands.retain(|c| c.owner().is_some() && owner(c).is_none_or(|o| o != own.as_str()));
  let found = ancestry(lang, std::slice::from_ref(own), tables);
  let (levels, decided, open, cut) = &*found;
  let is_known = !open && !cut;
  let level = |c: &Cand| {
    let owner = c.owner_key()?;
    levels.iter().skip(1).position(|l| l.contains(owner))
  };
  let above = cands.iter().filter_map(|c| Some((level(c)? + 1, *c)));
  let mut above: Vec<(usize, &Cand)> = above.collect();
  // The class comes first, also one that the tables do not know.
  let of_class = |(_, c): &(usize, &Cand)| !signature(c.qn, tables);
  if !interfaces_have_bodies(lang) || above.iter().any(of_class) {
    above.retain(of_class);
  } else if !above.is_empty() && (!is_known || has_outside_base(lang, own, tables)) {
    return Narrowed::Hold(all);
  }
  if let Some(nearest) = above.iter().map(|(i, _)| *i).min() {
    // Without the order of the levels, it can be any of them.
    let is_decided = is_known && nearest < *decided;
    above.retain(|(i, _)| !is_decided || *i == nearest);
    let cands: Vec<&Cand> = above.into_iter().map(|(_, c)| c).collect();
    let exact = is_decided && cands.len() == 1;
    return match is_known {
      true => Narrowed::Typed { cands, exact },
      false => Narrowed::Likely { cands, all },
    };
  }
  if !is_known || matches!(lang, Some(Lang::Python | Lang::Scala)) {
    return Narrowed::Hold(all);
  }
  // The graph has no `use` of a trait.
  let is_trait = |owner: String| {
    let meta = tables.meta(&Qn::new(owner));
    lang == Some(Lang::Php) && meta.is_some_and(|t| t.kind == "trait")
  };
  cands.retain(|c| owner(c).is_some_and(is_trait));
  if !cands.is_empty() {
    return Narrowed::Hold(cands);
  }
  Narrowed::Typed {
    cands,
    exact: false,
  }
}

/// Whether `own` or a type above it extends one from outside of the project.
fn has_outside_base(lang: Option<Lang>, own: &Qn, tables: &TypeTables) -> bool {
  let (mut seen, mut todo) = (HashSet::new(), vec![own]);
  while let Some(ty) = todo.pop() {
    if !seen.insert(ty) {
      continue;
    }
    for base in own_bases(lang, ty, tables) {
      let named = tables.named(&type_key(lang, base)).iter();
      let known = todo.len();
      todo.extend(named.filter(|b| can_reach(lang, b)));
      if todo.len() == known {
        return true;
      }
    }
  }
  false
}

/// Whether `super.load()` can run a method that an interface declares.
pub(crate) fn interfaces_have_bodies(lang: Option<Lang>) -> bool {
  matches!(lang, Some(Lang::Kotlin | Lang::Java))
}

/// The first name of a receiver type as written: `std` in
/// `std::io::Error`, `ns` in TypeScript's `ns.T`, `Node` in `Node`.
pub(crate) fn type_head(ty: &str) -> &str {
  ty.split("::")
    .next()
    .unwrap_or(ty)
    .split('.')
    .next()
    .unwrap_or(ty)
}

/// The module a `from` import reads its names from, as the import wrote
/// it: `app.` gives `app`, `..pkg.` gives `..pkg`, and `.` stays `.`.
fn python_parent(m: &str) -> &str {
  if m.trim_start_matches('.').is_empty() {
    m
  } else {
    m.strip_suffix('.').unwrap_or(m)
  }
}

/// Whether `target`, the file of a Python import edge, is the submodule
/// `name` of `parent` (`parent/name.py` or `parent/name/__init__.py`)
/// rather than the module `parent` itself. `parent` is dotted as the import
/// wrote it, with its leading dots when relative (`.`, `..pkg`, `app`), and
/// is read from `file`. A module named like the name it declares is not a
/// submodule of itself: `foo.py` in `from foo import foo, T`.
fn names_submodule(target: &Path, root: &Path, file: &Path, parent: &str, name: &str) -> bool {
  let dots = parent.len() - parent.trim_start_matches('.').len();
  let parts: Vec<&str> = parent
    .trim_start_matches('.')
    .split('.')
    .filter(|p| !p.is_empty())
    .collect();
  let candidates = |dir: PathBuf| {
    [
      dir.join(format!("{name}.py")),
      dir.join(name).join("__init__.py"),
    ]
  };
  if dots > 0 {
    let mut dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
    for _ in 1..dots {
      dir = dir.parent().map(Path::to_path_buf).unwrap_or_default();
    }
    dir.extend(&parts);
    candidates(dir).iter().any(|c| c == target)
  } else {
    // Below the project root: a project folder named like the module
    // (`foo/` holding `foo.py`) is not a package of that name.
    let dir: PathBuf = parts.iter().collect();
    let target = target.strip_prefix(root).unwrap_or(target);
    candidates(dir).iter().any(|c| target.ends_with(c))
  }
}

/// Where the import of a receiver's type leads, by the import of its first
/// name (`binding`, `CallEdge::receiver_type_import`), and the name the
/// import renames. `std::io::Error`, or `Error` after `use std::io::Error;`,
/// is no project `Error`, and a Rust path starts outside the project as
/// `resolve::path_outside` decides. In Python and TypeScript the dep graph
/// lists an import of the project's own workspace package as external as
/// well (`import { Scene } from "@excalidraw/element"`), so an
/// external import there leaves the type unknown (`Origin::Unsure`) where a
/// project type shares its name (`Node` after `import { Node } from
/// "lexical"`).
pub(crate) fn type_origin(
  lang: Option<Lang>,
  ty: Option<&str>,
  binding: Option<&ImportBinding>,
  deps: &DepGraph,
  file: &Path,
  scopes: &Scopes,
  follow: Option<&RustFollowCtx<'_>>,
) -> TypeOrigin {
  let Some(ty) = ty else {
    return TypeOrigin::default();
  };
  // The type with its first name replaced by the one the import renames.
  let renamed = |declared: &str| {
    let head = type_head(ty);
    (declared != head).then(|| format!("{declared}{}", &ty[head.len()..]))
  };
  let from_binding = || {
    binding
      .and_then(|b| b.imported.as_deref().filter(|_| b.local == type_head(ty)))
      .and_then(renamed)
  };
  if lang == Some(Lang::Rust) {
    // Whether a path from `root` may start outside the project: at a root
    // that is also a dependency, or at `std`, `core` or `alloc` where a
    // project module of the name makes it a project name (tokio's
    // `src/loom/std/`) but only the file that declares it (`mod std;` or
    // `mod std { … }`) means that module by it.
    let root_unsure = |r: &str| {
      path_unsure(r, scopes)
        || (matches!(r, "std" | "core" | "alloc")
          && !scopes.rust_std_modules.contains(&format!(
            "{}::{r}",
            crate::calls::pass::file_rel(&deps.root, file)
          )))
    };
    let declared = from_binding();
    if binding.is_none() && !ty.contains("::") {
      // A plain name with no `use`: a project type or not, by its name,
      // unless a glob from outside the project may bring it in. A glob
      // from a root that may also be a project module (`vendor` beside
      // `mod vendor;`) counts too.
      let outside_glob = deps.imports.get(file).into_iter().flatten().any(|i| {
        i.kind == ImportKind::Glob && {
          let root = i
            .spec
            .trim_start_matches("::")
            .split("::")
            .next()
            .unwrap_or("");
          !matches!(root, "" | "crate" | "self" | "super")
            && (path_outside(Some(root), scopes) || root_unsure(root))
        }
      });
      let rust = follow.map(|ctx| {
        let name = ty.split('<').next().unwrap_or(ty).trim();
        top(follow_in(
          file,
          name,
          Via::path(file, false),
          deps,
          scopes,
          ctx,
          &mut Vec::new(),
        ))
      });
      return TypeOrigin {
        outside_glob,
        named_re_export: false,
        rust,
        ..TypeOrigin::default()
      };
    }
    let head = type_head(ty);
    // The path the type is reached by: the `use` that binds its first
    // name, then the rest as written (`task::JoinSet` after `use
    // crate::task;`).
    let spec = {
      let ty = ty.split('<').next().unwrap_or(ty).trim();
      match binding.filter(|b| b.local == head) {
        Some(b) => format!("{}{}", b.module, &ty[head.len()..]),
        None => ty.to_string(),
      }
    };
    let rust = |origin: &Origin| {
      follow
        .filter(|_| *origin == Origin::Project)
        .map(|ctx| rust_follow(&spec, false, file, deps, scopes, ctx))
    };
    if head == "Self" {
      return TypeOrigin::default();
    }
    if matches!(head, "crate" | "self" | "super") {
      return TypeOrigin {
        rust: rust(&Origin::Project),
        ..TypeOrigin::default()
      };
    }
    let root = path_root_through(Some(head.to_string()), |n| binding.filter(|b| b.local == n));
    let origin = if path_outside(root.as_deref(), scopes) {
      Origin::Outside
    } else if root.as_deref().is_some_and(root_unsure) {
      Origin::Unsure
    } else {
      Origin::Project
    };
    return TypeOrigin {
      rust: rust(&origin),
      origin,
      declared,
      unbound: false,
      seen_in: Vec::new(),
      outside_glob: false,
      named_re_export: false,
    };
  }
  // Python and TypeScript: the adapter records the import binding.
  let external = binding.is_some_and(|b| names_an_external_import(deps, file, b));
  let declared = from_binding();
  let origin = if external {
    Origin::Unsure
  } else {
    Origin::Project
  };
  let mut named_re_export = false;
  let seen_in = match binding {
    Some(b) if lang == Some(Lang::Python) && !external => {
      let head = type_head(ty);
      let edges = || {
        deps
          .forward
          .get(file)
          .into_iter()
          .flatten()
          .filter(|e| e.kind != ImportKind::StarFrom)
      };
      let rel = |e: &DepEdge| {
        e.target
          .strip_prefix(&deps.root)
          .ok()
          .map(Path::to_path_buf)
      };
      // `import pkg.sub` binds `pkg` too, but `pkg.User` is read from
      // `pkg/__init__.py`, not from `pkg/sub.py`: a dotted bare import
      // shows the type only when the type is read through it.
      let through = |e: &&DepEdge| match (&e.local_name, &e.raw_path, e.kind) {
        (None, Some(p), k) if k != ImportKind::From && p.contains('.') => ty
          .strip_prefix(p.as_str())
          .is_some_and(|r| r.starts_with('.')),
        _ => true,
      };
      let own: Vec<&DepEdge> = edges()
        .filter(|e| python_binds(e.kind, &e.local_name, &e.raw_path, head))
        .filter(through)
        .collect();
      let mut seen: Vec<PathBuf> = own.iter().copied().filter_map(rel).collect();
      // `from pkg import T` whose edge goes to the submodule `pkg/T.py`:
      // Python reads an attribute `T` of `pkg/__init__.py` first, so that
      // file shows the name too. A type read through the name
      // (`models.User`) is the submodule's.
      for e in own.iter().filter(|_| ty == head) {
        let Some(name) = &b.imported else { continue };
        let Some(m) = b.module.strip_suffix(name.as_str()) else {
          continue;
        };
        if e.kind != ImportKind::From
          || !names_submodule(&e.target, &deps.root, file, python_parent(m), name)
        {
          continue;
        }
        let dir = if e.target.file_name().is_some_and(|f| f == "__init__.py") {
          e.target.parent().and_then(Path::parent)
        } else {
          e.target.parent()
        };
        if let Some(init) = dir.map(|d| d.join("__init__.py")) {
          if deps.forward.contains_key(&init) {
            seen.extend(init.strip_prefix(&deps.root).ok().map(Path::to_path_buf));
          }
        }
      }
      // The dep graph keeps one edge per target file, so a later name of
      // the statement may have none of its own (aeroxy's patch in the #284
      // review). Then another name of the same `from` statement shows the
      // file: its edge goes to the module's own file, not to a submodule of
      // that name (`schemas` in `from app import models, schemas`). A name
      // with an edge of its own (`models` in `from app import models,
      // helper`, read through `app/models.py`) takes no other.
      if seen.is_empty() {
        edges()
          .filter(|e| {
            let (Some(name), Some(path)) = (&b.imported, &e.raw_path) else {
              return false;
            };
            b.module
              .strip_suffix(name.as_str())
              .and_then(|m| Some((m, path.strip_prefix(m)?)))
              .is_some_and(|(m, rest)| {
                !rest.contains('.')
                  && !names_submodule(&e.target, &deps.root, file, python_parent(m), rest)
              })
          })
          .filter_map(rel)
          .collect()
      } else {
        seen
      }
    }
    // TypeScript: the file the import names, and the files it leads to
    // through a barrel (`export * from './client'`). A named re-export
    // (`export { Client } from './client'`) is not followed: the dep graph
    // does not tell it from an import of the barrel's own.
    Some(b) if !external => {
      let rel = file.strip_prefix(&deps.root).unwrap_or(file);
      let name = b.imported.as_deref().unwrap_or(type_head(ty));
      let mut seen: Vec<PathBuf> = Vec::new();
      let mut todo: Vec<PathBuf> = import_targets(lang, rel, Some(&b.module), deps)
        .into_iter()
        .map(Path::to_path_buf)
        .collect();
      while let Some(f) = todo.pop() {
        let Ok(r) = f.strip_prefix(&deps.root).map(Path::to_path_buf) else {
          continue;
        };
        if seen.contains(&r) {
          continue;
        }
        seen.push(r);
        // The file's `export * from` lines, read from its raw imports: the
        // dep graph keeps one edge per target file, the first, which may
        // be an import of the file's own (`import { helper } from
        // './svc'`). A namespace line (`import * as ns`, `export * as
        // ns`) re-exports no name.
        let stars: Vec<&str> = deps
          .imports
          .get(&f)
          .into_iter()
          .flatten()
          .filter(|i| i.kind == ImportKind::StarFrom && !i.namespace)
          .filter_map(|i| i.raw_path.as_deref())
          .collect();
        // `export { Svc } from './real'` beside `export * from './other'`:
        // the named line wins, and it is not followed.
        named_re_export |= deps
          .imports
          .get(&f)
          .into_iter()
          .flatten()
          .any(|i| i.exports.iter().any(|e| e == name));
        todo.extend(
          deps
            .forward
            .get(&f)
            .into_iter()
            .flatten()
            .filter(|e| e.raw_path.as_deref().is_some_and(|p| stars.contains(&p)))
            .map(|e| e.target.clone()),
        );
      }
      seen
    }
    _ => Vec::new(),
  };
  TypeOrigin {
    origin,
    declared,
    unbound: binding.is_none(),
    seen_in,
    outside_glob: false,
    named_re_export,
    rust: None,
  }
}

enum Kind {
  /// The project types of that name, in the caller's language family.
  Project(Vec<Qn>),
  /// A type outside the project on evidence, by its key: an import that
  /// leads outside, or a name the language itself defines (`Vec`, `str`,
  /// `list`, `string`).
  Outside(String),
  /// A name the project does not declare, with no evidence that it is
  /// outside (a Python type variable, a DOM type), or one it
  /// declares as an alias: its methods are not known.
  Unknown,
  /// A project type of the name that the import does not show to be the
  /// type (a Rust glob from outside the project beside it, a TypeScript
  /// import the walk did not follow to the declaring file): the call is
  /// decided as without a receiver type, by main's rule, so no candidate
  /// is held back for a builtin method name.
  Undecided,
}

/// What the receiver's type `ty` is, after the import that renames it.
fn classify(
  lang: Option<Lang>,
  ty: &str,
  origin: &TypeOrigin,
  file: &str,
  tables: &TypeTables,
) -> Kind {
  // `db.Session()`, `new reg.Session()`: a dotted name whose head no import
  // binds is an attribute of a value, and its type would be a return or
  // field type, which the rule does not read.
  if origin.unbound && ty.contains('.') {
    return Kind::Unknown;
  }
  let name = origin.declared.as_deref().unwrap_or(ty);
  let key = type_key(lang, name);
  // Rust: a type a `use … as` renames from outside the project, or to a
  // wrapper (`use std::sync::Arc as Shared;`, then `x: Shared<Thing>`),
  // may pass its calls on to the type it holds, which the receiver's type
  // name no longer shows.
  if lang == Some(Lang::Rust)
    && origin.declared.is_some()
    && (origin.origin != Origin::Project
      || crate::adapters::rust::RUST_WRAPPERS.contains(&name.rsplit("::").next().unwrap_or(name)))
  {
    return Kind::Unknown;
  }
  if origin.origin == Origin::Outside {
    // A Rust `impl` block apart from a type beside a project type of the
    // name may be for either (`impl PathExt for Path` beside a project
    // `struct Path`), and one written with a path (`impl PathExt for
    // std::path::Path`, `impl_std::path::Path`) takes the type's key
    // itself. Its methods are then not known to be the project type's, nor
    // kept for the outside one ([`foreign_impls`]).
    if lang == Some(Lang::Rust) {
      let by_key = tables.type_by_name.get(&key);
      let apart = tables
        .type_by_name
        .contains_key(&type_key(lang, &format!("impl_{key}")));
      if (by_key.is_some() && apart)
        || by_key.is_some_and(|qns| {
          // The adapter gives an `impl` block the kind `class`, which no
          // other Rust type has (a struct in `mod impl_x` is a `struct`).
          qns.iter().any(|qn| {
            qn.0.contains("::impl_") && tables.types.get(qn).is_some_and(|m| m.kind == "class")
          })
        })
      {
        return Kind::Unknown;
      }
    }
    return Kind::Outside(key);
  }
  // An alias may name any type, and a project type of the same name does
  // not say which one is meant.
  if tables
    .alias_keys
    .contains(&(lang.map(lang_family), key.clone()))
  {
    return Kind::Unknown;
  }
  let mut types: Vec<Qn> = tables
    .type_by_name
    .get(&key)
    .into_iter()
    .flatten()
    .filter(|qn| can_reach(lang, qn))
    .cloned()
    .collect();
  if (origin.unbound || origin.outside_glob)
    && !types.is_empty()
    && !types.iter().any(|t| t.file() == file)
  {
    return if origin.unbound {
      Kind::Unknown
    } else {
      Kind::Undecided
    };
  }
  // Rust: a project type of the name is the type only in the file its path
  // leads to, and none is where the path leads to two bindings or out of
  // the project.
  if !types.is_empty() {
    match &origin.rust {
      // An `impl` of the name apart from the file, beside a namesake, may
      // be for either type (`use crate::c::T; impl T { … }`): the answer
      // stays by name.
      Some(Followed::File(f, _))
        if types.len() > 1
          && tables
            .type_by_name
            .get(&type_key(lang, &format!("impl_{key}")))
            .is_some_and(|qns| qns.iter().any(|qn| Path::new(qn.file()) != f)) => {}
      Some(Followed::File(f, _)) => {
        types.retain(|t| Path::new(t.file()) == f);
        if types.is_empty() {
          return Kind::Undecided;
        }
      }
      // No project type of the name is known to be the type, nor known
      // not to be (two bindings, a glob that leads nowhere the dep graph
      // shows, one from outside): the call is decided as without its
      // type, as on main, so a builtin method name keeps its caller.
      Some(Followed::Unknown) => return Kind::Undecided,
      // A path the dep graph does not show the end of (a sibling crate's
      // name, a re-export a macro writes) keeps the answer by name: as
      // `Unknown` it cost tokio's `JoinSet` and `ReadBuf` callers.
      _ => {}
    }
  }
  // Python: `from reexp import Parent`, where `reexp.py` binds `Parent`
  // to `Base`, is no project class `Parent` that another file declares.
  if origin.named_re_export && !types.is_empty() {
    return Kind::Undecided;
  }
  if !origin.seen_in.is_empty() && !types.is_empty() {
    let seen = |t: &Qn| t.file() == file || origin.seen_in.iter().any(|f| Path::new(t.file()) == f);
    if !types.iter().any(seen) {
      return if lang.map(lang_family) == Some(Lang::TypeScript) {
        Kind::Undecided
      } else {
        Kind::Unknown
      };
    }
    types.retain(seen);
  }
  if !types.is_empty() {
    return match origin.origin {
      Origin::Unsure => Kind::Unknown,
      _ => Kind::Project(types),
    };
  }
  // An external import with no project type of the name leads outside, as
  // far as the project can tell.
  if origin.origin == Origin::Unsure || builtin_type(lang, name, &key) {
    return Kind::Outside(key);
  }
  Kind::Unknown
}

/// Whether the language defines the type `name` (`key` once normalised):
/// a builtin or a type every file sees without an import. A type a file
/// imports by name
/// (`use std::collections::HashMap;`, `from typing import List`) is known
/// by its import instead. The root of each class hierarchy (`Object`,
/// `object`) is left out: a value of one
/// may hold any project type, so they name no type here. A listed type the
/// project extends or implements reaches the methods of those project
/// subtypes ([`descendants`]).
fn builtin_type(lang: Option<Lang>, name: &str, key: &str) -> bool {
  let list: &[&str] = match lang {
    Some(Lang::Rust) => RUST_BUILTIN_TYPES,
    Some(Lang::Python) => PYTHON_BUILTIN_TYPES,
    Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript) => TS_BUILTIN_TYPES,
    _ => &[],
  };
  list.contains(&name) || list.contains(&key)
}

/// Whether a type matches values by their shape, not by a declared base:
/// a TypeScript interface, or a Python `Protocol`. Any class may then be
/// one, so the type's own method decides nothing.
fn structural(qn: &Qn, tables: &TypeTables) -> bool {
  tables.types.get(qn).is_some_and(|m| {
    m.kind == "interface"
      || m
        .bases
        .iter()
        .any(|b| b == "Protocol" || b.ends_with(".Protocol") || b.starts_with("Protocol["))
  })
}

/// Whether a method is a TypeScript interface's signature, which has no
/// body: the value runs the method of a class instead, which may sit on a
/// level the walk reaches later (`A extends B implements Runner`, with
/// `run` in `B`'s base). A Python `Protocol`'s method is not one, as an
/// explicit subclass inherits its body.
fn signature(qn: &Qn, tables: &TypeTables) -> bool {
  qn.0
    .rsplit_once("::")
    .and_then(|(owner, _)| tables.types.get(owner))
    .is_some_and(|m| m.kind == "interface")
}

/// Whether a Rust type implements `Deref` or `DerefMut`: rustc then
/// reaches its target's methods by autoderef (`w.poke()` on a wrapper of
/// `Inner`), so a method the type lacks is still a real call.
fn derefs(lang: Option<Lang>, qn: &Qn, tables: &TypeTables) -> bool {
  lang == Some(Lang::Rust)
    && own_bases(lang, qn, tables)
      .any(|b| matches!(type_key(lang, b).as_str(), "Deref" | "DerefMut"))
}

/// The Rust `impl` blocks the project writes for a type outside it, which
/// sit apart from any type declaration under `impl_<Type>`: none when a
/// project type has the name, as then such a block is that type's.
fn foreign_impls(lang: Option<Lang>, key: &str, tables: &TypeTables) -> Vec<Qn> {
  if lang != Some(Lang::Rust) || tables.type_by_name.contains_key(key) {
    return Vec::new();
  }
  tables
    .type_by_name
    .get(&type_key(lang, &format!("impl_{key}")))
    .into_iter()
    .flatten()
    .filter(|qn| can_reach(lang, qn))
    .cloned()
    .collect()
}

/// The keys of the project types that extend or implement the type `key`,
/// directly or through one another: a Rust `impl Write for Sink`, a
/// Python `class AppError(Exception)`. `false` when the walk stopped at its
/// cap with subtypes left to visit: the set may then lack an override.
fn descendants(lang: Option<Lang>, key: &str, tables: &TypeTables) -> (HashSet<String>, bool) {
  descendants_within(lang, key, tables, WALK_CAP)
}

/// The types below `key`, worked out once per type: many calls ask for the
/// same one, as each `self.assertEqual()` of a test class does. `all` walks
/// past [`WALK_CAP`], where a missed subtype would drop a candidate.
fn subtypes_of(lang: Option<Lang>, key: &str, all: bool, tables: &TypeTables) -> Arc<Subtypes> {
  let id = (lang, key.to_string(), all);
  if let Some(found) = tables.subtypes.lock().unwrap().get(&id) {
    return found.clone();
  }
  let cap = if all { usize::MAX } else { WALK_CAP };
  let (named, whole) = descendants_within(lang, key, tables, cap);
  let (renamed, renamed_whole) = renamed_subtypes(lang, key, &named, tables);
  let found = Arc::new(Subtypes {
    named,
    whole,
    renamed,
    renamed_whole,
  });
  tables.subtypes.lock().unwrap().insert(id, found.clone());
  found
}

/// [`descendants`], over at most `cap` levels.
fn descendants_within(
  lang: Option<Lang>,
  key: &str,
  tables: &TypeTables,
  cap: usize,
) -> (HashSet<String>, bool) {
  let mut out: HashSet<String> = HashSet::new();
  let mut frontier = vec![key.to_string()];
  // A deep or cyclic hierarchy stops somewhere.
  for _ in 0..cap {
    let mut next = Vec::new();
    for k in &frontier {
      for qn in tables.implementors.get(k).into_iter().flatten() {
        if !can_reach(lang, qn) {
          continue;
        }
        let name = qn.name();
        let name = name.strip_prefix("impl_").unwrap_or(name);
        let sub = type_key(lang, name);
        if out.insert(sub.clone()) {
          next.push(sub);
        }
      }
    }
    if next.is_empty() {
      return (out, true);
    }
    frontier = next;
  }
  (out, false)
}

/// [`TypeTables::inherited`]: the keys of the project types in the
/// ancestry of `subtypes`, the project subtypes of the outside type `key`,
/// and whether the walk's cap cut it short. Built once per language and
/// type, and then read from the table.
fn inherited(lang: Option<Lang>, key: &str, below: &Subtypes, tables: &TypeTables) -> Inherited {
  let id = (lang, key.to_string());
  if let Some(found) = tables.inherited.lock().unwrap().get(&id) {
    return found.clone();
  }
  let qns: Vec<Qn> = below
    .named
    .union(&below.renamed)
    .flat_map(|k| tables.type_by_name.get(k).into_iter().flatten())
    .filter(|qn| can_reach(lang, qn))
    .cloned()
    .collect();
  let walked = ancestry(lang, &qns, tables);
  let (levels, _, _, cut) = &*walked;
  let found: Inherited = (Arc::new(levels.iter().flatten().cloned().collect()), *cut);
  tables.inherited.lock().unwrap().insert(id, found.clone());
  found
}

/// The keys of the project types that extend the type `key` or one of its
/// `subtypes` through a renamed import ([`TypeTables::renamed_bases`]),
/// with their own subtypes, and so on through each further renamed import
/// (`Mid(P)` after `Base as P`, then `Leaf(Q)` after `Mid as Q`): an
/// override there is one the subtypes miss. Only a call's `Exact` reads
/// them. `false` when a walk stopped at its cap, as for [`descendants`].
fn renamed_subtypes(
  lang: Option<Lang>,
  key: &str,
  subtypes: &HashSet<String>,
  tables: &TypeTables,
) -> (HashSet<String>, bool) {
  let mut out = HashSet::new();
  let mut whole = true;
  let mut todo: Vec<String> = std::iter::once(key.to_string())
    .chain(subtypes.iter().cloned())
    .collect();
  let mut visited: HashSet<String> = todo.iter().cloned().collect();
  while let Some(k) = todo.pop() {
    for qn in tables.renamed_bases.get(&k).into_iter().flatten() {
      if !can_reach(lang, qn) {
        continue;
      }
      let name = qn.name();
      let sub = type_key(lang, name.strip_prefix("impl_").unwrap_or(name));
      let (below, below_whole) = descendants(lang, &sub, tables);
      whole &= below_whole;
      for found in std::iter::once(sub).chain(below) {
        if visited.insert(found.clone()) {
          todo.push(found.clone());
        }
        out.insert(found);
      }
    }
  }
  (out, whole)
}

/// The type a method of a Rust `impl` block apart from its type sits in:
/// `Path` for `impl_Path::rel`.
fn impl_owner(qn: &Qn) -> Option<&str> {
  let parts: Vec<&str> = qn.0.split("::").skip(1).collect();
  let owner = *parts.get(parts.len().checked_sub(2)?)?;
  let owner = owner.strip_prefix("impl_")?;
  Some(owner.split('<').next().unwrap_or(owner))
}

/// The bases of a type as written, and in Rust those of the `impl` blocks
/// for it that sit apart from its declaration (`impl B for Foo {}` in
/// another file, `impl_Foo`).
fn own_bases<'t>(
  lang: Option<Lang>,
  qn: &'t Qn,
  tables: &'t TypeTables,
) -> impl Iterator<Item = &'t String> + 't {
  own_bases_by(lang, qn, tables).map(|(_, base)| base)
}

/// [`own_bases`], each with the type or `impl` block that names it.
fn own_bases_by<'t>(
  lang: Option<Lang>,
  qn: &'t Qn,
  tables: &'t TypeTables,
) -> impl Iterator<Item = (&'t Qn, &'t String)> + 't {
  let apart: &[Qn] = if qn_lang(qn) == Some(Lang::Rust) {
    tables
      .type_by_name
      .get(&type_key(lang, &format!("impl_{}", qn.name())))
      .map_or(&[], Vec::as_slice)
  } else {
    &[]
  };
  std::iter::once(qn)
    .chain(apart)
    .filter_map(|t| tables.types.get_key_value(t))
    .flat_map(|(t, m)| m.bases.iter().map(move |b| (t, b)))
}

/// How many levels [`ancestry`] and [`descendants`] walk: a deep or cyclic
/// hierarchy stops somewhere.
pub(crate) const WALK_CAP: usize = 16;

/// The type names of `types` and then of their ancestors, through
/// [`own_bases`], one level at a time, nearest first, each name once.
///
/// With them, how many of the first levels decide a method: a level past
/// one of these may not be the one the language reaches when it has a
/// method of the name. A base name that two project types share does not
/// say which one is meant, and Python follows its MRO, not the nearest
/// level, past a class with two bases (`C(A, B)` with `A(X)` reaches
/// `X.run` before `B.run`), as Scala does its linearization. That holds for any base, also one outside the
/// project or imported under another name, which may define the method
/// (`class MyView(LoginRequiredMixin, BaseView)`), except one that defines
/// no method a project calls ([`python_plain_base`]). Nor does a level past
/// a base written under the name an import gives it
/// ([`TypeTables::aliased_bases`]): `class Child(Parent)` after
/// `from base import Base as Parent` extends `Base`, whatever project type
/// is called `Parent`, and `Base` is where the walk goes, but another file
/// may have a `Base` too. Nor does a level past a base the tables cannot
/// follow ([`TypeTables::undecided_bases`]): `C1 extends Parent3` after
/// `import { Parent3 } from './reexp'`, which re-exports `Base` under that
/// name, extends `Base`, not an unrelated project class `Parent3`. The
/// walk still looks such a base up by its name, for what the levels keep
/// apart from the decision, and says it passed one: an ancestor it does
/// not know may have the method.
fn ancestry(lang: Option<Lang>, types: &[Qn], tables: &TypeTables) -> Arc<Ancestry> {
  let id = (lang, types.to_vec());
  if let Some(found) = tables.ancestries.lock().unwrap().get(&id) {
    return found.clone();
  }
  tables.walks.fetch_add(1, Ordering::Relaxed);
  let (levels, decided, open, cut, _) = ancestry_walk(lang, types, tables);
  let found = Arc::new((levels, decided, open, cut));
  tables.ancestries.lock().unwrap().insert(id, found.clone());
  found
}

/// [`ancestry`], with how many types it expanded.
fn ancestry_walk(
  lang: Option<Lang>,
  types: &[Qn],
  tables: &TypeTables,
) -> (Vec<HashSet<String>>, usize, bool, bool, usize) {
  let mut seen: HashSet<String> = HashSet::new();
  let mut levels = Vec::new();
  let mut frontier: Vec<Qn> = types.to_vec();
  let mut decided = WALK_CAP;
  let mut open = false;
  // A type reached again, through another path or level, adds no base and
  // decides nothing its first, shallowest visit did not: four bases per
  // class over the levels of the walk are 4^16 paths.
  let mut done: HashSet<Qn> = HashSet::new();
  let mut expanded = 0;
  for i in 0..WALK_CAP {
    let level: HashSet<String> = frontier
      .iter()
      .map(|qn| type_key(lang, qn.name()))
      .filter(|k| seen.insert(k.clone()))
      .collect();
    if level.is_empty() {
      break;
    }
    let mut next = Vec::new();
    for qn in &frontier {
      if !done.insert(qn.clone()) {
        continue;
      }
      expanded += 1;
      let mut shadowing_bases = 0;
      for (owner, base) in own_bases_by(lang, qn, tables) {
        shadowing_bases += usize::from(!python_plain_base(base));
        let of_type = (owner.clone(), type_key(lang, base));
        let renamed = tables.aliased_bases.get(&of_type);
        let key = renamed.filter(|k| !k.is_empty()).unwrap_or(&of_type.1);
        let found: Vec<&Qn> = tables
          .type_by_name
          .get(key)
          .into_iter()
          .flatten()
          .filter(|b| can_reach(lang, b))
          .collect();
        if found.len() > 1 || renamed.is_some() {
          decided = decided.min(i + 1);
        }
        if tables
          .undecided_bases
          .contains(&(owner.clone(), base.clone()))
        {
          decided = decided.min(i + 1);
          open = true;
        }
        next.extend(found.into_iter().cloned());
      }
      if matches!(lang, Some(Lang::Python | Lang::Scala)) && shadowing_bases > 1 {
        decided = decided.min(i + 1);
      }
    }
    levels.push(level);
    frontier = next;
  }
  let cut = walk_cut(lang, &levels, &frontier);
  (levels, decided, open, cut, expanded)
}

/// Whether an ancestry walk stopped at its cap with types left to visit:
/// `frontier` holds the bases of the last level, and one not yet seen is
/// an ancestor the walk did not reach.
fn walk_cut(lang: Option<Lang>, levels: &[HashSet<String>], frontier: &[Qn]) -> bool {
  levels.len() == WALK_CAP
    && frontier.iter().any(|qn| {
      let key = type_key(lang, qn.name());
      !levels.iter().any(|l| l.contains(&key))
    })
}

/// Python: whether the type `key` is a project type that a subtype of the
/// type `own` inherits from beside it, through a second base
/// (`C(Mixin, A)` under `A`). The MRO of such a subtype may reach its
/// method before the type's, so an `A` value that is a `C` may run
/// `Mixin.run`. `levels` is the type's own ancestry, and with the
/// `subtypes` it is left out. Always false for the other languages, which
/// have no MRO.
fn mro_beside(
  lang: Option<Lang>,
  key: &str,
  own: &str,
  levels: &[HashSet<String>],
  subtypes: &HashSet<String>,
  tables: &TypeTables,
) -> bool {
  lang == Some(Lang::Python)
    && key != own
    && !subtypes.contains(key)
    && !levels.iter().any(|l| l.contains(key))
    && subtypes.iter().any(|sub| {
      tables.mro_cut.contains(sub)
        || tables
          .mro_bases
          .get(sub)
          .is_some_and(|keys| keys.contains(key))
    })
}

/// [`TypeTables::undecided`]: the Python and TypeScript types with a base
/// the tables cannot follow to the type it names, and the subtypes of
/// each; with [`TypeTables::undecided_bases`], those bases. Such a type may be a subtype of any project type, so a method it
/// has may override the one a call on that type reaches. A base is one
/// when its name names no project type and no import renames it to one
/// (`renamed_bases`), and it is not known to come from outside the
/// project:
/// - a call or other expression (`Mix(Base)`);
/// - a name the file declares as a value (`Alias = Base`), also one an
///   import of the file binds as well (`from m import Other as Parent`,
///   then `Parent = Base`), or a TypeScript default import, both recorded
///   with no declared name (`TypeMeta::base_renames`);
/// - Python: a name, or a module-qualified name's module, that an import
///   of the file brings in from a project file (`from reexp import
///   Parent3`, `import reexp` then `reexp.Parent3`), or a name no import
///   binds in a file with a star import from a project file;
/// - TypeScript: a base whose first name an import of the file brings in
///   from a project file that does not declare a project type of the
///   base's name, whether or not one elsewhere has it
///   (`TypeMeta::base_imports`): the file may re-export another class
///   under the name.
///
/// A name an import brings in from outside the project (the dep graph
/// lists it as external, which a package of the project's own workspace
/// can be too) and a name nothing binds (a builtin) are outside. A subtype
/// of such a type is one too, when its file is the type's or imports it.
/// It reads only `types`, `implementors` and the dep graph, so the cold
/// build and the update build the same set.
fn undecided_types(tables: &TypeTables, deps: &DepGraph) -> (HashSet<Qn>, HashSet<(Qn, String)>) {
  let mut seeds: Vec<Qn> = Vec::new();
  let mut bases: HashSet<(Qn, String)> = HashSet::new();
  for (qn, meta) in tables.types {
    let lang = qn_lang(qn);
    if !matches!(
      lang,
      Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
    ) {
      continue;
    }
    let undecided = meta.bases.iter().filter(|base| {
      let written = base.split(['<', '[']).next().unwrap_or(base).trim();
      let unnamed = meta
        .base_renames
        .iter()
        .any(|(w, declared)| w == written && declared.is_empty());
      let key = type_key(lang, written);
      let renamed = tables
        .aliased_bases
        .contains_key(&(qn.clone(), key.clone()));
      let import = base_import(&meta.base_imports, written);
      let from = import_targets(lang, &meta.file, import, deps);
      let renaming = python_renaming(lang, &meta.file, &key, renamed, deps);
      // A name the file also binds as a value (`Parent = Base` beside
      // `from m import Other as Parent`) is bound twice: the import does
      // not say which value the base is.
      let to_project = renamed
        && !unnamed
        && if !renaming.is_empty() {
          // `from reexp import Parent3 as P`: the name it renames is a
          // project type only when `reexp.py` declares it, as for a name
          // no import renames ([`base_kind`]).
          renaming.iter().any(|(target, declared)| {
            tables
              .type_by_name
              .get(&type_key(lang, declared))
              .into_iter()
              .flatten()
              .any(|t| *target == deps.root.join(t.file()))
          })
        } else if from.is_empty() {
          tables
            .renamed_bases
            .iter()
            .any(|(k, qns)| qns.contains(qn) && tables.type_by_name.contains_key(k))
        } else {
          // `import { Parent3 as P } from './reexp'`: the name it renames
          // is a project type only when `reexp.ts` declares it.
          meta
            .base_renames
            .iter()
            .filter(|(w, declared)| w == written && !declared.is_empty())
            .filter_map(|(_, declared)| tables.type_by_name.get(&type_key(lang, declared)))
            .flatten()
            .any(|t| from.iter().any(|f| *f == deps.root.join(t.file())))
        };
      !to_project
        && base_kind(
          lang, &meta.file, written, import, unnamed, renamed, tables, deps,
        ) == BaseKind::Undecided
    });
    let before = bases.len();
    bases.extend(undecided.map(|base| (qn.clone(), base.clone())));
    if bases.len() > before {
      seeds.push(qn.clone());
    }
  }
  // A subtype names its base as its own file binds it: the base is the
  // undecided type only in that type's file or in a file that imports it.
  let sees = |sub: &Qn, base: &Qn| {
    sub.file() == base.file()
      || deps
        .forward
        .get(&deps.root.join(sub.file()))
        .is_some_and(|edges| {
          edges
            .iter()
            .any(|e| e.target == deps.root.join(base.file()))
        })
  };
  let mut out: HashSet<Qn> = seeds.iter().cloned().collect();
  let mut todo = seeds;
  while let Some(base) = todo.pop() {
    let lang = qn_lang(&base);
    for sub in tables
      .implementors
      .get(&type_key(lang, base.name()))
      .into_iter()
      .flatten()
    {
      if can_reach(lang, sub) && sees(sub, &base) && out.insert(sub.clone()) {
        todo.push(sub.clone());
      }
    }
  }
  (out, bases)
}

/// Python: for the base written `key` of a type in `file` that an import
/// of the file renames (`renamed`), the project file each such import is
/// from and the name it renames (`P` after `from reexp import Parent3 as
/// P`: `reexp.py` and `Parent3`). None for another language, or for an
/// import from outside the project.
fn python_renaming(
  lang: Option<Lang>,
  file: &Path,
  key: &str,
  renamed: bool,
  deps: &DepGraph,
) -> Vec<(PathBuf, String)> {
  if lang != Some(Lang::Python) || !renamed {
    return Vec::new();
  }
  let file = deps.root.join(file);
  let declared: Vec<&str> = deps
    .imports
    .get(&file)
    .into_iter()
    .flatten()
    .filter(|i| i.local_name.as_deref() == Some(key))
    .filter_map(|i| i.raw_path.as_deref())
    .map(|path| path.rsplit(['.', ':']).next().unwrap_or(path))
    .filter(|d| !d.is_empty() && *d != key)
    .collect();
  deps
    .forward
    .get(&file)
    .into_iter()
    .flatten()
    .filter(|e| e.local_name.as_deref() == Some(key))
    .flat_map(|e| declared.iter().map(|d| (e.target.clone(), d.to_string())))
    .collect()
}

/// Whether a Python import (`kind`, its `local` name and its `path`)
/// binds the name `head`: `from m import head`, `import m as head`, and
/// `import head`. `import head.sub` binds `head`, not `sub`.
fn python_binds(
  kind: ImportKind,
  local: &Option<String>,
  path: &Option<String>,
  head: &str,
) -> bool {
  if !kind.is_import() {
    return false;
  }
  match (local, path) {
    (Some(local), _) => local == head,
    (None, Some(path)) => match kind {
      ImportKind::StarFrom => false,
      ImportKind::From => path == head || path.rsplit('.').next() == Some(head),
      _ => path.split('.').next() == Some(head),
    },
    _ => false,
  }
}

/// What the tables know of a Python or TypeScript base; see
/// [`undecided_types`].
#[derive(PartialEq, Eq)]
enum BaseKind {
  /// It names a project type by its key.
  Project,
  /// The tables cannot follow it to a type.
  Undecided,
  /// It comes from outside the project, or nothing binds it (a builtin).
  Outside,
}

/// TypeScript: the project files the import of `module` in `file` leads
/// to (none for a package, or for another language).
fn import_targets<'a>(
  lang: Option<Lang>,
  file: &Path,
  module: Option<&str>,
  deps: &'a DepGraph,
) -> Vec<&'a Path> {
  let Some(module) = module else {
    return Vec::new();
  };
  if !matches!(lang, Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript)) {
    return Vec::new();
  }
  deps
    .forward
    .get(&deps.root.join(file))
    .map_or(&[][..], Vec::as_slice)
    .iter()
    .filter(|e| e.raw_path.as_deref() == Some(module))
    .map(|e| e.target.as_path())
    .collect()
}

/// The module of the import that binds the first name of the base
/// `written` (`TypeMeta::base_imports`).
fn base_import<'a>(imports: &'a [(String, String)], written: &str) -> Option<&'a str> {
  imports
    .iter()
    .find(|(w, _)| w == written)
    .map(|(_, module)| module.as_str())
}

/// The kind of the base `written` of a type in `file`: `import` the module
/// of the TypeScript import that binds its first name
/// (`TypeMeta::base_imports`), `unnamed` when the file records no declared
/// name for it (`TypeMeta::base_renames`), `renamed` when an import of the
/// file renames it.
#[allow(clippy::too_many_arguments)]
fn base_kind(
  lang: Option<Lang>,
  file: &Path,
  written: &str,
  import: Option<&str>,
  unnamed: bool,
  renamed: bool,
  tables: &TypeTables,
  deps: &DepGraph,
) -> BaseKind {
  if written.is_empty() || written.contains('(') || unnamed {
    return BaseKind::Undecided;
  }
  let python = lang == Some(Lang::Python);
  let key = type_key(lang, written);
  let rel = file;
  let file = deps.root.join(rel);
  let edges = deps.forward.get(&file).map_or(&[][..], Vec::as_slice);
  let imports = deps.imports.get(&file).map_or(&[][..], Vec::as_slice);
  let head = written.split('.').next().unwrap_or(written);
  let binds = |kind: ImportKind, local: &Option<String>, path: &Option<String>| {
    python_binds(kind, local, path, head)
  };
  // TypeScript: the project files the import that binds the base's first
  // name is from. A file may re-export a name under another
  // (`export { Base as Parent3 } from './base'`), directly or through
  // `export *`, and the tables do not follow a re-export: a base from such
  // a file is the project type of its name only when that file declares
  // it, and otherwise one the tables cannot follow. A base from a package,
  // or one no import binds, keeps the answer by its name.
  let from = import_targets(lang, rel, import, deps);
  if !renamed {
    if let Some(types) = tables.type_by_name.get(&key) {
      // A TypeScript base from a package is no project type of its name.
      if !python && import.is_some() && from.is_empty() {
        return BaseKind::Undecided;
      }
      // A TypeScript base no import binds is a name of the file itself or
      // a global (`extends Error`, a `declare const Base`): an ES module
      // sees another file's class only through an import.
      if import.is_none()
        && lang.map(lang_family) == Some(Lang::TypeScript)
        && !types.iter().any(|qn| Path::new(qn.file()) == rel)
      {
        return BaseKind::Undecided;
      }
      if !from.is_empty() {
        let declares = |qn: &Qn| {
          Path::new(qn.file()) == rel || from.iter().any(|t| *t == deps.root.join(qn.file()))
        };
        return if types.iter().any(declares) {
          BaseKind::Project
        } else {
          BaseKind::Undecided
        };
      }
      // In Python a project type of the name is the base only where the
      // file sees it: it declares it, or an import that binds the name (or
      // a star import) is from its file. `from reexp import Parent3`, which
      // `reexp.py` binds to `Base`, is no subtype of another file's
      // `class Parent3`.
      let sees = |qn: &Qn| {
        Path::new(qn.file()) == rel
          || edges.iter().any(|e| {
            e.target == deps.root.join(qn.file())
              && (e.kind == ImportKind::StarFrom || binds(e.kind, &e.local_name, &e.raw_path))
          })
      };
      if !python || types.iter().any(sees) {
        return BaseKind::Project;
      }
      if python_plain_base(written) || builtin_type(lang, written, &key) {
        return BaseKind::Outside;
      }
      return BaseKind::Undecided;
    }
  }
  if !from.is_empty() {
    return BaseKind::Undecided;
  }
  if !python || python_plain_base(written) || builtin_type(lang, written, &key) {
    return BaseKind::Outside;
  }
  // An import from a project file binds the name.
  if edges
    .iter()
    .any(|e| binds(e.kind, &e.local_name, &e.raw_path))
  {
    return BaseKind::Undecided;
  }
  // A name no import of the file binds: a star import's from a project
  // file, or a builtin.
  let star = !imports
    .iter()
    .any(|i| binds(i.kind, &i.local_name, &i.raw_path))
    && edges.iter().any(|e| e.kind == ImportKind::StarFrom);
  if star {
    BaseKind::Undecided
  } else {
    BaseKind::Outside
  }
}

/// [`TypeTables::local_below`] and [`TypeTables::local_any`]: the methods
/// of each class declared inside a function, under the key of each base
/// that names a project type (the class is a subtype of it), and under
/// any type for a base the tables cannot follow ([`base_kind`]). A base
/// from outside the project names no project type, so its methods
/// override none.
#[allow(clippy::type_complexity)]
fn local_classes(
  tables: &TypeTables,
  classes: &HashMap<Qn, Vec<crate::core::LocalClass>>,
  deps: &DepGraph,
) -> (
  HashMap<(Option<Lang>, String), HashSet<String>>,
  HashSet<(Option<Lang>, String)>,
) {
  let mut below: HashMap<(Option<Lang>, String), HashSet<String>> = HashMap::new();
  let mut any = HashSet::new();
  for (file, classes) in classes {
    let lang = qn_lang(file);
    let family = lang.map(lang_family);
    for class in classes {
      for base in &class.bases {
        let written = base.split(['<', '[']).next().unwrap_or(base).trim();
        match base_kind(
          lang,
          Path::new(file.file()),
          written,
          base_import(&class.base_imports, written),
          false,
          false,
          tables,
          deps,
        ) {
          BaseKind::Project => below
            .entry((family, type_key(lang, written)))
            .or_default()
            .extend(class.methods.iter().cloned()),
          BaseKind::Undecided => any.extend(class.methods.iter().map(|m| (family, m.clone()))),
          BaseKind::Outside => {}
        }
      }
    }
  }
  (below, any)
}

/// [`TypeTables::mro_bases`]: for each type key, the ancestry of each base
/// of the Python types of that key with two or more bases that are not
/// plain, and with [`TypeTables::mro_cut`] the keys where the walk's cap
/// cut such an ancestry short. It reads only `types` and `type_by_name`,
/// so the cold build and the update build the same map.
fn mro_bases(tables: &TypeTables) -> (HashMap<String, HashSet<String>>, HashSet<String>) {
  let lang = Some(Lang::Python);
  let mut out: HashMap<String, HashSet<String>> = HashMap::new();
  let mut cut: HashSet<String> = HashSet::new();
  let mut by_base: HashMap<String, (HashSet<String>, bool)> = HashMap::new();
  for (key, qns) in tables.type_by_name {
    for qn in qns {
      if !can_reach(lang, qn) {
        continue;
      }
      let bases: Vec<&String> = own_bases(lang, qn, tables)
        .filter(|b| !python_plain_base(b))
        .collect();
      if bases.len() < 2 {
        continue;
      }
      for base in bases {
        // The ancestry of a base depends only on its name, which many
        // classes share (`Codec` in the stdlib's `encodings`).
        let base_key = type_key(lang, base);
        let above = by_base.entry(base_key.clone()).or_insert_with(|| {
          let found: Vec<Qn> = tables
            .type_by_name
            .get(&base_key)
            .into_iter()
            .flatten()
            .filter(|b| can_reach(lang, b))
            .cloned()
            .collect();
          let walked = ancestry(lang, &found, tables);
          let (levels, _, _, cut) = &*walked;
          (levels.iter().flatten().cloned().collect(), *cut)
        });
        if above.1 {
          cut.insert(key.clone());
        }
        out
          .entry(key.clone())
          .or_default()
          .extend(above.0.iter().cloned());
      }
    }
  }
  (out, cut)
}

/// Whether a Python base defines no method that could come before another
/// base's in the MRO: `object`, `ABC`, `Generic[…]`, `Protocol[…]`, also
/// written through their module (`abc.ABC`, `typing.Generic[T]`).
fn python_plain_base(base: &str) -> bool {
  let name = base.split('[').next().unwrap_or(base).trim();
  let name = name.rsplit('.').next().unwrap_or(name);
  matches!(name, "object" | "ABC" | "Generic" | "Protocol")
}

/// The type a method sits in: the qn part before its name, with a Rust
/// `impl_` prefix (an `impl` in another file than its type) and generics
/// left out. `None` for a callable at module level.
pub(crate) fn owner_type(qn: &Qn) -> Option<&str> {
  let parts: Vec<&str> = qn.0.split("::").skip(1).collect();
  let owner = *parts.get(parts.len().checked_sub(2)?)?;
  let owner = owner.strip_prefix("impl_").unwrap_or(owner);
  Some(owner.split('<').next().unwrap_or(owner))
}

/// Whether `name` is a method of a builtin collection, string, option or
/// iterator type of `lang`.
pub(crate) fn builtin_method(lang: Option<Lang>, name: &str) -> bool {
  let list: &[&str] = match lang.map(lang_family) {
    Some(Lang::Rust) => RUST_BUILTIN_METHODS,
    Some(Lang::Python) => PYTHON_BUILTIN_METHODS,
    Some(Lang::TypeScript) => TS_BUILTIN_METHODS,
    _ => &[],
  };
  list.binary_search(&name).is_ok()
}

/// Methods of Rust's `Vec`, slices, `str`/`String`, `HashMap`/`HashSet`,
/// `Option`/`Result`, iterators and the universal std traits (`clone`,
/// `eq`, `fmt`). Not I/O (`read`, `write`, `flush`), not `Path` (`display`,
/// `parent`, `is_file`), not constructors (`new`, `default`, `from`): many
/// projects name their own methods so. Sorted, for `binary_search`.
const RUST_BUILTIN_METHODS: &[&str] = &[
  "all",
  "and_then",
  "any",
  "append",
  "as_bytes",
  "as_deref",
  "as_ref",
  "as_str",
  "bytes",
  "chain",
  "chars",
  "clear",
  "clone",
  "cloned",
  "cmp",
  "collect",
  "contains",
  "contains_key",
  "copied",
  "count",
  "dedup",
  "drain",
  "ends_with",
  "entry",
  "enumerate",
  "eq",
  "err",
  "expect",
  "extend",
  "filter",
  "find",
  "first",
  "fmt",
  "fold",
  "get",
  "get_mut",
  "hash",
  "insert",
  "into_iter",
  "is_empty",
  "is_none",
  "is_some",
  "iter",
  "iter_mut",
  "join",
  "keys",
  "last",
  "len",
  "lines",
  "map",
  "max",
  "min",
  "next",
  "ok",
  "ok_or",
  "parse",
  "pop",
  "position",
  "push",
  "push_str",
  "remove",
  "replace",
  "retain",
  "rev",
  "rsplit_once",
  "skip",
  "sort",
  "split",
  "split_once",
  "starts_with",
  "strip_prefix",
  "strip_suffix",
  "sum",
  "take",
  "to_lowercase",
  "to_owned",
  "to_string",
  "to_uppercase",
  "to_vec",
  "trim",
  "truncate",
  "unwrap",
  "unwrap_or",
  "values",
  "zip",
];

/// Methods of Python's `dict`, `list`, `set` and `str`. Not file methods
/// (`read`, `write`, `close`): many projects name their own methods so.
/// Sorted, for `binary_search`.
const PYTHON_BUILTIN_METHODS: &[&str] = &[
  "add",
  "append",
  "clear",
  "copy",
  "count",
  "decode",
  "difference",
  "discard",
  "encode",
  "endswith",
  "extend",
  "find",
  "format",
  "get",
  "index",
  "insert",
  "intersection",
  "issubset",
  "items",
  "join",
  "keys",
  "lower",
  "lstrip",
  "pop",
  "popitem",
  "remove",
  "replace",
  "reverse",
  "rstrip",
  "setdefault",
  "sort",
  "split",
  "startswith",
  "strip",
  "union",
  "update",
  "upper",
  "values",
];

/// Methods of JavaScript's `Array`, `Map`, `Set`, `String`, `Promise`,
/// `RegExp`, `Function` and `Object.prototype`. Sorted, for
/// `binary_search`.
const TS_BUILTIN_METHODS: &[&str] = &[
  "add",
  "apply",
  "at",
  "bind",
  "call",
  "catch",
  "charAt",
  "clear",
  "concat",
  "delete",
  "endsWith",
  "entries",
  "every",
  "exec",
  "fill",
  "filter",
  "finally",
  "find",
  "findIndex",
  "flat",
  "flatMap",
  "forEach",
  "get",
  "has",
  "hasOwnProperty",
  "includes",
  "indexOf",
  "join",
  "keys",
  "map",
  "match",
  "padStart",
  "pop",
  "push",
  "reduce",
  "replace",
  "reverse",
  "set",
  "shift",
  "slice",
  "some",
  "sort",
  "splice",
  "split",
  "startsWith",
  "substring",
  "test",
  "then",
  "toLowerCase",
  "toString",
  "toUpperCase",
  "trim",
  "unshift",
  "valueOf",
  "values",
];

/// Rust's primitives, slices (`[]`) and the prelude's types. Others come
/// through a `use` or a path (`std::collections::HashMap`).
const RUST_BUILTIN_TYPES: &[&str] = &[
  "[]", "Option", "Result", "String", "Vec", "bool", "char", "f32", "f64", "i128", "i16", "i32",
  "i64", "i8", "isize", "str", "u128", "u16", "u32", "u64", "u8", "usize",
];

/// Python's builtin types. `typing`'s come through an import.
const PYTHON_BUILTIN_TYPES: &[&str] = &[
  "bool",
  "bytearray",
  "bytes",
  "complex",
  "dict",
  "float",
  "frozenset",
  "int",
  "list",
  "set",
  "str",
  "tuple",
];

/// JavaScript's global objects and TypeScript's primitive types; the DOM's
/// are left out, as a project may declare them for another runtime.
const TS_BUILTIN_TYPES: &[&str] = &[
  "Array",
  "Boolean",
  "Date",
  "Error",
  "Function",
  "Map",
  "Number",
  "Promise",
  "ReadonlyArray",
  "RegExp",
  "Set",
  "String",
  "WeakMap",
  "WeakSet",
  "bigint",
  "boolean",
  "number",
  "string",
  "symbol",
];

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_lists_are_sorted_for_binary_search() {
    for list in [
      RUST_BUILTIN_METHODS,
      PYTHON_BUILTIN_METHODS,
      TS_BUILTIN_METHODS,
    ] {
      assert!(list.windows(2).all(|w| w[0] < w[1]), "{list:?}");
    }
  }

  #[test]
  fn a_method_s_owner_is_the_part_before_its_name() {
    assert_eq!(
      owner_type(&Qn::new("src/a.rs::Delta::is_empty")),
      Some("Delta")
    );
    assert_eq!(owner_type(&Qn::new("src/a.rs::impl_Sq::more")), Some("Sq"));
    assert_eq!(owner_type(&Qn::new("src/a.rs::read")), None);
  }

  /// `types` and `type_by_name` for `(qn, bases)` pairs.
  type Tables = (HashMap<Qn, TypeMeta>, HashMap<String, Vec<Qn>>);

  fn type_tables(decls: &[(&str, &[&str])]) -> Tables {
    let mut types = HashMap::new();
    let mut by_name: HashMap<String, Vec<Qn>> = HashMap::new();
    for (qn, bases) in decls {
      let qn = Qn::new(*qn);
      let meta = TypeMeta {
        kind: "class".to_string(),
        file: qn.file().into(),
        line: 1,
        bases: bases.iter().map(|b| b.to_string()).collect(),
        base_renames: Vec::new(),
        base_imports: Vec::new(),
        by_call: false,
        visible: crate::core::Visible::All,
        private_in: None,
        inner: false,
        companion: None,
        object: None,
        self_types: Vec::new(),
        twins: Vec::new(),
      };
      by_name
        .entry(type_key(qn_lang(&qn), qn.name()))
        .or_default()
        .push(qn.clone());
      types.insert(qn, meta);
    }
    (types, by_name)
  }

  fn with_tables<R>(t: &Tables, f: impl FnOnce(&TypeTables) -> R) -> R {
    let mut implementors: HashMap<String, Vec<Qn>> = HashMap::new();
    for (qn, meta) in &t.0 {
      for base in &meta.bases {
        let key = type_key(qn_lang(qn), base);
        implementors.entry(key).or_default().push(qn.clone());
      }
    }
    let tables = TypeTables {
      types: &t.0,
      type_by_name: &t.1,
      values: HashMap::new(),
      namespaces: &HashSet::new(),
      scala_packages: OnceLock::new(),
      implementors: &implementors,
      alias_keys: HashSet::new(),
      renamed_bases: HashMap::new(),
      aliased_bases: HashMap::new(),
      mro_bases: HashMap::new(),
      mro_cut: HashSet::new(),
      inherited: Mutex::default(),
      ancestries: Mutex::default(),
      subtypes: Mutex::default(),
      walks: AtomicUsize::new(0),
      undecided: HashSet::new(),
      undecided_bases: HashSet::new(),
      local_below: HashMap::new(),
      local_any: HashSet::new(),
    };
    f(&tables)
  }

  /// The walk of [`ancestry`] as it was before each type was expanded
  /// once: every path to a type expands it again.
  fn ancestry_per_path(lang: Option<Lang>, types: &[Qn], tables: &TypeTables) -> Ancestry {
    let mut seen: HashSet<String> = HashSet::new();
    let mut levels = Vec::new();
    let mut frontier: Vec<Qn> = types.to_vec();
    let mut decided = WALK_CAP;
    for i in 0..WALK_CAP {
      let level: HashSet<String> = frontier
        .iter()
        .map(|qn| type_key(lang, qn.name()))
        .filter(|k| seen.insert(k.clone()))
        .collect();
      if level.is_empty() {
        break;
      }
      let mut next = Vec::new();
      for qn in &frontier {
        let mut shadowing_bases = 0;
        for base in own_bases(lang, qn, tables) {
          shadowing_bases += usize::from(!python_plain_base(base));
          let found: Vec<&Qn> = tables
            .type_by_name
            .get(&type_key(lang, base))
            .into_iter()
            .flatten()
            .filter(|b| can_reach(lang, b))
            .collect();
          if found.len() > 1 {
            decided = decided.min(i + 1);
          }
          next.extend(found.into_iter().cloned());
        }
        if lang == Some(Lang::Python) && shadowing_bases > 1 {
          decided = decided.min(i + 1);
        }
      }
      levels.push(level);
      frontier = next;
    }
    let cut = walk_cut(lang, &levels, &frontier);
    (levels, decided, false, cut)
  }

  #[test]
  fn the_ancestry_walk_expands_each_type_once() {
    // Four bases per class over six levels: 25 types, and 4^6 paths to
    // each type of the last level.
    let names: Vec<(String, Vec<String>)> = (0..=6)
      .flat_map(|i| (0..4).map(move |j| (i, j)))
      .filter(|(i, j)| *i > 0 || *j == 0)
      .map(|(i, j)| {
        let bases = if i < 6 {
          (0..4).map(|k| format!("L{}_{k}", i + 1)).collect()
        } else {
          Vec::new()
        };
        (format!("l.py::L{i}_{j}"), bases)
      })
      .collect();
    let decls: Vec<(&str, Vec<&str>)> = names
      .iter()
      .map(|(qn, bases)| (qn.as_str(), bases.iter().map(String::as_str).collect()))
      .collect();
    let decls: Vec<(&str, &[&str])> = decls.iter().map(|(q, b)| (*q, b.as_slice())).collect();
    let t = type_tables(&decls);
    let lang = Some(Lang::Python);
    let start = [Qn::new("l.py::L0_0")];
    let (levels, decided, _, _, expanded) =
      with_tables(&t, |tables| ancestry_walk(lang, &start, tables));
    assert!(expanded <= t.0.len(), "{expanded} expansions");
    assert_eq!(levels.len(), 7);
    assert!(levels[1..].iter().all(|l| l.len() == 4));
    assert_eq!(decided, 1);
  }

  #[test]
  fn the_ancestry_of_a_type_set_is_walked_once() {
    // As in the stdlib's `encodings`: many classes of one name with two
    // bases (`StreamWriter(Codec, codecs.StreamWriter)`), and many classes
    // of the base's name (`Codec`).
    let mut names: Vec<(String, Vec<String>)> = (0..20)
      .map(|i| (format!("c{i}.py::Codec"), vec!["Root".to_string()]))
      .collect();
    names.push(("r.py::Root".to_string(), Vec::new()));
    names.push(("s.py::Stream".to_string(), vec!["Root".to_string()]));
    names.extend((0..40).map(|i| {
      (
        format!("w{i}.py::Writer"),
        vec!["Codec".to_string(), "Stream".to_string()],
      )
    }));
    let decls: Vec<(&str, Vec<&str>)> = names
      .iter()
      .map(|(qn, bases)| (qn.as_str(), bases.iter().map(String::as_str).collect()))
      .collect();
    let decls: Vec<(&str, &[&str])> = decls.iter().map(|(q, b)| (*q, b.as_slice())).collect();
    let t = type_tables(&decls);
    let lang = Some(Lang::Python);
    with_tables(&t, |tables| {
      let (mro, _) = mro_bases(tables);
      let above = &mro[&type_key(lang, "Writer")];
      assert!(
        ["Codec", "Stream", "Root"]
          .iter()
          .all(|k| above.contains(*k)),
        "{above:?}"
      );
      // One walk per base name, not one per class and base.
      assert_eq!(tables.walks.load(Ordering::Relaxed), 2);
      let start = [Qn::new("w0.py::Writer")];
      let first = ancestry(lang, &start, tables);
      assert_eq!(ancestry(lang, &start, tables), first);
      assert_eq!(tables.walks.load(Ordering::Relaxed), 3);
    });
  }

  #[test]
  fn a_type_has_the_subtypes_of_its_own_language() {
    let t = type_tables(&[
      ("m.py::Base", &[]),
      ("m.py::PySub", &["Base"]),
      ("m.ts::Base", &[]),
      ("m.ts::TsSub", &["Base"]),
    ]);
    with_tables(&t, |tables| {
      for (lang, sub) in [(Lang::Python, "PySub"), (Lang::TypeScript, "TsSub")] {
        let below = subtypes_of(Some(lang), "Base", false, tables);
        let want = HashSet::from([type_key(Some(lang), sub)]);
        assert_eq!(below.named, want, "{lang:?}");
      }
    });
  }

  #[test]
  fn a_capped_walk_below_a_type_does_not_answer_for_an_uncapped_one() {
    let names: Vec<(String, String)> = (1..=WALK_CAP + 2)
      .map(|i| (format!("m.py::C{i}"), format!("C{}", i - 1)))
      .collect();
    let bases: Vec<[&str; 1]> = names.iter().map(|(_, b)| [b.as_str()]).collect();
    let decls: Vec<(&str, &[&str])> = names
      .iter()
      .zip(&bases)
      .map(|((qn, _), b)| (qn.as_str(), b.as_slice()))
      .collect();
    let t = type_tables(&decls);
    let lang = Some(Lang::Python);
    with_tables(&t, |tables| {
      let capped = subtypes_of(lang, "C0", false, tables);
      assert_eq!((capped.named.len(), capped.whole), (WALK_CAP, false));
      let all = subtypes_of(lang, "C0", true, tables);
      assert_eq!((all.named.len(), all.whole), (WALK_CAP + 2, true));
    });
  }

  #[test]
  fn the_ancestry_walk_gives_the_levels_of_every_path() {
    // A diamond, a cycle, a base name two types share, a Python class
    // with two bases and a plain one, and the same in Rust.
    let shapes: &[&[(&str, &[&str])]] = &[
      &[
        ("a.py::D", &["B", "C"]),
        ("a.py::B", &["A"]),
        ("a.py::C", &["A"]),
        ("a.py::A", &[]),
      ],
      &[("a.py::X", &["Y"]), ("a.py::Y", &["X"])],
      &[
        ("a.py::S", &["T"]),
        ("a.py::T", &["U"]),
        ("b.py::T", &["V"]),
        ("a.py::U", &["W"]),
        ("a.py::V", &["W"]),
        ("a.py::W", &[]),
      ],
      &[
        ("a.py::M", &["object", "N"]),
        ("a.py::N", &["P", "Q"]),
        ("a.py::P", &["R"]),
        ("a.py::Q", &["R"]),
        ("a.py::R", &[]),
      ],
      &[
        ("a.rs::D", &["B", "C"]),
        ("a.rs::B", &["A"]),
        ("a.rs::C", &["A"]),
        ("a.rs::A", &["D"]),
      ],
    ];
    for shape in shapes {
      let t = type_tables(shape);
      let start = [Qn::new(shape[0].0)];
      let lang = qn_lang(&start[0]);
      let (now, before) = with_tables(&t, |tables| {
        (
          ancestry(lang, &start, tables),
          ancestry_per_path(lang, &start, tables),
        )
      });
      assert_eq!(*now, before, "{shape:?}");
    }
  }
}
