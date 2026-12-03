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

use crate::calls::graph::{type_key, CallEdge, Qn, TypeMeta};
use crate::calls::resolve::{
  lang_family, names_an_external_import, path_outside, path_root_through, qn_lang, receiver_head,
  receiver_is_scope_shifting, receiver_is_self_like, Scopes,
};
use crate::core::ImportBinding;
use crate::deps::resolver::Lang;
use crate::deps::DepGraph;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The project's types, for the receiver rule.
pub struct TypeTables<'a> {
  types: &'a HashMap<Qn, TypeMeta>,
  type_by_name: &'a HashMap<String, Vec<Qn>>,
  /// The keys of the type aliases and the other declarations that name a
  /// type by another (`CallGraph::type_aliases`), with their language
  /// family.
  alias_keys: HashSet<(Option<Lang>, String)>,
}

impl<'a> TypeTables<'a> {
  pub fn new(
    types: &'a HashMap<Qn, TypeMeta>,
    type_by_name: &'a HashMap<String, Vec<Qn>>,
    aliases: &HashSet<Qn>,
  ) -> Self {
    let alias_keys = aliases
      .iter()
      .map(|qn| {
        let lang = qn_lang(qn);
        (lang.map(lang_family), type_key(lang, qn.name()))
      })
      .collect();
    Self {
      types,
      type_by_name,
      alias_keys,
    }
  }
}

/// What a call's receiver decides about its candidates.
pub(crate) enum Narrowed {
  /// No rule applies: the candidates as they were.
  Unchanged(Vec<Qn>),
  /// The receiver's type decided: the methods of that type or of its
  /// nearest ancestor that has one. `exact` when the type's name names one
  /// project type and one method is left, which makes the call `Exact`.
  Typed { cands: Vec<Qn>, exact: bool },
  /// A builtin method name on a value of unknown type: pass C must not
  /// make one survivor `Inferred`.
  Hold(Vec<Qn>),
}

/// The facts of a call that [`narrow`] reads.
pub(crate) struct Call<'a> {
  pub lang: Option<Lang>,
  pub name: &'a str,
  pub receiver: Option<&'a str>,
  pub receiver_type: Option<&'a str>,
  /// A call on an object (`CallEdge::object_receiver`), not through an
  /// import binding.
  pub on_value: bool,
  /// A call on `self`, `this` or `$this`.
  pub on_self: bool,
  /// A call through a Rust path that starts in the project
  /// (`CallEdge::path_root`, `json::parse()`): no call on a value, though
  /// its one-segment receiver reads as one.
  pub path: bool,
  /// Where the import of the receiver's type leads; see [`type_origin`].
  pub type_origin: Origin,
}

/// Where the import of a receiver's type leads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
  /// No import outside the project names the type.
  Project,
  /// The type comes from outside the project: a Rust path or `use` that
  /// starts outside it (`std::io::Error`), a Go package outside the module
  /// (`bytes.Buffer`).
  Outside,
  /// The dep graph lists the import as external, which a package of the
  /// project's own workspace can be too (`@excalidraw/element`): no type.
  Unsure,
}

/// Narrow the candidates of `call` by its receiver; see the module docs.
pub(crate) fn narrow(call: &Call, cands: Vec<Qn>, tables: &TypeTables) -> Narrowed {
  if cands.is_empty() || call.path || !(call.on_value || call.on_self) {
    return Narrowed::Unchanged(cands);
  }
  let lang = call.lang;
  if let Some(ty) = call.receiver_type {
    let kind = match (call.type_origin, project_types(lang, ty, tables)) {
      (Origin::Outside, _) => Kind::Outside,
      (Origin::Unsure, Kind::Project(_)) => Kind::Unknown,
      (_, kind) => kind,
    };
    match kind {
      Kind::Project(type_qns) => {
        let (exempt, typed): (Vec<Qn>, Vec<Qn>) = cands
          .iter()
          .cloned()
          .partition(|qn| exempt(lang, qn, tables) || out_of_line(lang, qn, tables));
        let levels = ancestry(lang, &type_qns, tables);
        let mut kept = Vec::new();
        for level in &levels {
          kept = typed
            .iter()
            .filter(|qn| owner_type(qn).is_some_and(|o| level.contains(&type_key(lang, o))))
            .cloned()
            .collect();
          if !kept.is_empty() {
            break;
          }
        }
        // A type with no base the call graph knows of may still inherit the
        // method: PHP records no bases, and no language records a mixin or
        // a derived trait. Only a type whose bases are known rules the
        // other candidates out.
        let bases_known = type_qns
          .iter()
          .any(|qn| tables.types.get(qn).is_some_and(|m| !m.bases.is_empty()));
        if !kept.is_empty() || !exempt.is_empty() || bases_known {
          let exact = type_qns.len() == 1 && kept.len() == 1 && exempt.is_empty();
          kept.extend(exempt);
          return Narrowed::Typed { cands: kept, exact };
        }
      }
      Kind::Outside => {
        let cands = cands
          .into_iter()
          .filter(|qn| exempt(lang, qn, tables))
          .collect();
        return Narrowed::Typed {
          cands,
          exact: false,
        };
      }
      Kind::Unknown => {}
    }
  }
  if call.on_value && !call.path && builtin_method(lang, call.name) {
    // A receiver that names the candidate's own type is a call through it
    // (`Boxx.get()`), not on a value of unknown type.
    let head = call.receiver.map(receiver_head).unwrap_or_default();
    if !cands.iter().any(|qn| owner_type(qn) == Some(head)) {
      return Narrowed::Hold(cands);
    }
  }
  Narrowed::Unchanged(cands)
}

/// Whether the receiver's type decided the candidates of `e`, so a call
/// left with none is no evidence about a method of its name: `callers`
/// does not list `names.is_empty()` on a `Vec` as a possible caller of a
/// project `is_empty`.
pub(crate) fn decided_by_type(e: &CallEdge, tables: &TypeTables) -> bool {
  let Some(ty) = e.receiver_type.as_deref() else {
    return false;
  };
  let recv = e.receiver.as_deref();
  let on_value = e.object_receiver && e.receiver_import.is_none();
  let on_self = recv.is_some() && receiver_is_self_like(recv) && !receiver_is_scope_shifting(recv);
  let lang = Lang::from_path(&e.file);
  (on_value || on_self)
    && e.path_root.is_none()
    && !matches!(project_types(lang, ty, tables), Kind::Unknown)
}

/// The first name of a receiver type as written: `std` in
/// `std::io::Error`, `pkg` in Go's `pkg.T`, `Node` in `Node`.
pub(crate) fn type_head(ty: &str) -> &str {
  ty.split("::")
    .next()
    .unwrap_or(ty)
    .split('.')
    .next()
    .unwrap_or(ty)
}

/// Where the import of a receiver's type leads, by the import of its first
/// name (`binding`, `CallEdge::receiver_type_import`). `std::io::Error`, or
/// `Error` after `use std::io::Error;`, is no project `Error`, and a Rust
/// path starts outside the project as `resolve::path_outside` decides; a Go
/// package outside the module is outside too. In the other languages the
/// dep graph lists an import of the project's own workspace package as
/// external as well (`import { Scene } from "@excalidraw/element"`), so an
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
) -> Origin {
  let Some(ty) = ty else {
    return Origin::Project;
  };
  if lang == Some(Lang::Rust) {
    if binding.is_none() && !ty.contains("::") {
      // A plain name with no `use`: a project type or not, by its name.
      return Origin::Project;
    }
    let head = type_head(ty);
    if matches!(head, "crate" | "self" | "super" | "Self") {
      return Origin::Project;
    }
    let root = path_root_through(Some(head.to_string()), |n| binding.filter(|b| b.local == n));
    return if path_outside(root.as_deref(), scopes) {
      Origin::Outside
    } else {
      Origin::Project
    };
  }
  // Go names a type through its package (`pkg.T`), and Java, Kotlin,
  // Scala and PHP import a type by its full name (`import java.util.Date`,
  // `use Psr\Http\Message\ServerRequestInterface`). Their adapters record
  // no binding, so the import is found in the dep graph by its alias or the
  // last segment of its path.
  let name = match lang {
    Some(Lang::Go) if ty.contains('.') => Some(type_head(ty)),
    Some(Lang::Java | Lang::Kotlin | Lang::Scala | Lang::Php) => Some(ty),
    _ => None,
  };
  let external = match name {
    Some(name) => {
      let external = deps.external.get(file);
      deps.imports.get(file).is_some_and(|imports| {
        imports.iter().any(|i| {
          let spec = i.raw_path.as_deref().unwrap_or(&i.spec);
          let named = match i.local_name.as_deref() {
            Some(alias) => alias == name,
            None => spec.rsplit(['/', '.', '\\']).next() == Some(name),
          };
          named && external.is_some_and(|ext| ext.iter().any(|x| x == spec))
        })
      })
    }
    None => binding.is_some_and(|b| names_an_external_import(deps, file, b)),
  };
  match (external, lang) {
    (false, _) => Origin::Project,
    (true, Some(Lang::Go)) => Origin::Outside,
    (true, _) => Origin::Unsure,
  }
}

enum Kind {
  /// The project types of that name, in the caller's language family.
  Project(Vec<Qn>),
  /// A type the project does not declare (`Vec`, `str`, `List`).
  Outside,
  /// A name the project declares as an alias: its methods are not known.
  Unknown,
}

fn project_types(lang: Option<Lang>, ty: &str, tables: &TypeTables) -> Kind {
  let key = type_key(lang, ty);
  // An alias may name any type, and a project type of the same name does
  // not say which one is meant.
  if tables
    .alias_keys
    .contains(&(lang.map(lang_family), key.clone()))
  {
    return Kind::Unknown;
  }
  let types: Vec<Qn> = tables
    .type_by_name
    .get(&key)
    .into_iter()
    .flatten()
    .filter(|qn| same_family(lang, qn))
    .cloned()
    .collect();
  if !types.is_empty() {
    return Kind::Project(types);
  }
  // C++ declares types the call graph does not see (a `using` or `typedef`
  // alias, a class behind a macro, a header the walk leaves out), so only a
  // type written in `std::` is known to be outside the project.
  if lang == Some(Lang::Cpp) && !ty.starts_with("std::") {
    return Kind::Unknown;
  }
  Kind::Outside
}

fn same_family(lang: Option<Lang>, qn: &Qn) -> bool {
  match (lang, qn_lang(qn)) {
    (Some(a), Some(b)) => lang_family(a) == lang_family(b),
    _ => true,
  }
}

/// The type names of `types` and then of their ancestors, one level at a
/// time, nearest first, each name once.
fn ancestry(lang: Option<Lang>, types: &[Qn], tables: &TypeTables) -> Vec<HashSet<String>> {
  let mut seen: HashSet<String> = HashSet::new();
  let mut levels = Vec::new();
  let mut frontier: Vec<Qn> = types.to_vec();
  // A deep or cyclic hierarchy stops somewhere.
  for _ in 0..16 {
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
      for base in tables.types.get(qn).map_or(&[][..], |m| m.bases.as_slice()) {
        for b in tables
          .type_by_name
          .get(&type_key(lang, base))
          .into_iter()
          .flatten()
        {
          if same_family(lang, b) {
            next.push(b.clone());
          }
        }
      }
    }
    levels.push(level);
    frontier = next;
  }
  levels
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

/// A Kotlin or Scala free function, at file level or in its package, is an
/// extension function, called on a value of the type it extends, which its
/// qn does not name: the receiver rule leaves it as it is.
fn exempt(lang: Option<Lang>, qn: &Qn, tables: &TypeTables) -> bool {
  matches!(lang, Some(Lang::Kotlin | Lang::Scala))
    && matches!(qn_lang(qn), Some(Lang::Kotlin | Lang::Scala))
    && owner_type(qn).is_none_or(|o| !tables.type_by_name.contains_key(&type_key(lang, o)))
}

/// A C++ method defined outside its class (`int Box::size() {}`) is a
/// function in the IR, at file level or in the namespace it is written in,
/// and a Go method in another file than its type sits at package level:
/// neither qn names the type. A receiver of a project type leaves such a
/// candidate as it is, and one of a type outside the project reaches none.
fn out_of_line(lang: Option<Lang>, qn: &Qn, tables: &TypeTables) -> bool {
  matches!(lang, Some(Lang::Cpp | Lang::Go))
    && qn_lang(qn) == lang
    && owner_type(qn).is_none_or(|o| !tables.type_by_name.contains_key(&type_key(lang, o)))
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
}
