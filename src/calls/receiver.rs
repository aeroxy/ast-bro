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

use crate::calls::graph::{type_key, CallableMeta, Qn, TypeMeta};
use crate::calls::resolve::{
  lang_family, names_an_external_import, path_outside, path_root_through, qn_lang, receiver_head,
  Scopes,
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
  /// For the C# extension methods (`CallableMeta::extension`).
  callables: &'a HashMap<Qn, CallableMeta>,
  /// The project types that name a type among their bases, by its key
  /// (`CallGraph::implementors`).
  implementors: &'a HashMap<String, Vec<Qn>>,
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
    callables: &'a HashMap<Qn, CallableMeta>,
    implementors: &'a HashMap<String, Vec<Qn>>,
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
      callables,
      implementors,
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
  /// A call through a Rust path (`CallEdge::path_root`,
  /// `CallEdge::through_path`: `json::parse()`, `T::parse()`): no call on
  /// a value, though its one-segment receiver reads as one.
  pub path: bool,
  /// Where the import of the receiver's type leads, and the name it
  /// renames; see [`type_origin`].
  pub type_origin: TypeOrigin,
}

/// Where the import of a receiver's type leads.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Origin {
  /// No import outside the project names the type.
  #[default]
  Project,
  /// The type comes from outside the project: a Rust path or `use` that
  /// starts outside it (`std::io::Error`), a Go package outside the module
  /// (`bytes.Buffer`).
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
  /// `from a import Config as Cfg` or `import demo.a.Config as Cfg`.
  pub declared: Option<String>,
}

/// Narrow the candidates of `call` by its receiver; see the module docs.
pub(crate) fn narrow(call: &Call, cands: Vec<Qn>, tables: &TypeTables) -> Narrowed {
  // A call left with no candidates is still decided by its type, so
  // `callers` reads whether the type ruled the name out
  // (`CallEdge::ruled_out_by_type`).
  if call.path || !(call.on_value || call.on_self) {
    return Narrowed::Unchanged(cands);
  }
  let lang = call.lang;
  if let Some(ty) = call.receiver_type {
    match classify(lang, ty, &call.type_origin, tables) {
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
        if !kept.is_empty() {
          let exact = type_qns.len() == 1 && kept.len() == 1 && exempt.is_empty();
          kept.extend(exempt);
          return Narrowed::Typed { cands: kept, exact };
        }
        // No method of the type or of an ancestor has the name. A trait or
        // interface the call graph does not list among its bases may still
        // give it one (a derived trait, a trait implemented in a file the
        // type's bases do not reach, a blanket `impl`), but another class
        // does not, unless the type passes calls on to one.
        if !passes_calls_on(lang, &type_qns, tables) {
          let mut kept: Vec<Qn> = typed
            .into_iter()
            .filter(|qn| !of_another_class(lang, qn, tables))
            .collect();
          kept.extend(exempt);
          return Narrowed::Typed {
            cands: kept,
            exact: false,
          };
        }
      }
      Kind::Outside(key) => {
        // What the project adds to a type outside it: an extension function,
        // in Rust the methods of an `impl` for it (`impl_Path`) and of the
        // traits such an `impl` names (`impl PathExt for Path`), and the
        // methods of the project types that extend or implement it (a
        // `dyn Write` may be a project `Sink`).
        let impls = foreign_impls(lang, &key, tables);
        let levels = ancestry(lang, &impls, tables);
        let subtypes = descendants(lang, &key, tables);
        let cands = cands
          .into_iter()
          .filter(|qn| {
            exempt(lang, qn, tables)
              || (!impls.is_empty()
                && impl_owner(qn).map(|o| type_key(lang, o)) == Some(key.clone()))
              || owner_type(qn).is_some_and(|o| {
                let o = type_key(lang, o);
                subtypes.contains(&o) || levels.iter().skip(1).any(|l| l.contains(&o))
              })
          })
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
/// name (`binding`, `CallEdge::receiver_type_import`), and the name the
/// import renames. `std::io::Error`, or `Error` after `use std::io::Error;`,
/// is no project `Error`, and a Rust path starts outside the project as
/// `resolve::path_outside` decides; a Go package outside the module is
/// outside too, and so is a Ruby constant path whose first name no project
/// scope has (`ActiveSupport::MessageVerifier`). In the other languages the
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
    let declared = from_binding();
    if binding.is_none() && !ty.contains("::") {
      // A plain name with no `use`: a project type or not, by its name.
      return TypeOrigin::default();
    }
    let head = type_head(ty);
    if matches!(head, "crate" | "self" | "super" | "Self") {
      return TypeOrigin::default();
    }
    let root = path_root_through(Some(head.to_string()), |n| binding.filter(|b| b.local == n));
    let origin = if path_outside(root.as_deref(), scopes) {
      Origin::Outside
    } else {
      Origin::Project
    };
    return TypeOrigin { origin, declared };
  }
  if lang == Some(Lang::Ruby) {
    let origin = if ty.contains("::") && !scopes.declares(lang, type_head(ty)) {
      Origin::Outside
    } else {
      Origin::Project
    };
    return TypeOrigin {
      origin,
      declared: None,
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
  let (external, declared) = match name {
    Some(name) => {
      let external = deps.external.get(file);
      let import = deps.imports.get(file).and_then(|imports| {
        imports.iter().find(|i| {
          let spec = i.raw_path.as_deref().unwrap_or(&i.spec);
          match i.local_name.as_deref() {
            Some(alias) => alias == name,
            None => spec.rsplit(['/', '.', '\\']).next() == Some(name),
          }
        })
      });
      match import {
        None => (false, None),
        Some(i) => {
          let spec = i.raw_path.as_deref().unwrap_or(&i.spec);
          // A Go alias names a package, not a type.
          let declared = i
            .local_name
            .as_ref()
            .filter(|_| lang != Some(Lang::Go))
            .and_then(|_| spec.rsplit(['/', '.', '\\']).next())
            .and_then(renamed);
          (
            external.is_some_and(|ext| ext.iter().any(|x| x == spec)),
            declared,
          )
        }
      }
    }
    None => (
      binding.is_some_and(|b| names_an_external_import(deps, file, b)),
      from_binding(),
    ),
  };
  let origin = match (external, lang) {
    (false, _) => Origin::Project,
    (true, Some(Lang::Go)) => Origin::Outside,
    (true, _) => Origin::Unsure,
  };
  TypeOrigin { origin, declared }
}

enum Kind {
  /// The project types of that name, in the caller's language family.
  Project(Vec<Qn>),
  /// A type outside the project on evidence, by its key: an import that
  /// leads outside, or a name the language itself defines (`Vec`, `str`,
  /// `list`, `string`).
  Outside(String),
  /// A name the project does not declare, with no evidence that it is
  /// outside (a Python type variable, a DOM type, a C++ `using`), or one it
  /// declares as an alias: its methods are not known.
  Unknown,
}

/// What the receiver's type `ty` is, after the import that renames it.
fn classify(lang: Option<Lang>, ty: &str, origin: &TypeOrigin, tables: &TypeTables) -> Kind {
  let name = origin.declared.as_deref().unwrap_or(ty);
  let key = type_key(lang, name);
  if origin.origin == Origin::Outside {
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
  let types: Vec<Qn> = tables
    .type_by_name
    .get(&key)
    .into_iter()
    .flatten()
    .filter(|qn| same_family(lang, qn))
    .cloned()
    .collect();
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
/// a builtin or a type every file sees without an import, or one written
/// through the standard library's namespace (`std::vector`,
/// `System.String`, `java.util.List`). A type a file imports by name
/// (`use std::collections::HashMap;`, `from typing import List`) is known
/// by its import instead. The root of each class hierarchy (`Object`,
/// `Any`, `object`) and Go's `error` and `any` are left out: a value of one
/// may hold any project type, so they name no type here. A listed type the
/// project extends or implements reaches the methods of those project
/// subtypes ([`descendants`]).
fn builtin_type(lang: Option<Lang>, name: &str, key: &str) -> bool {
  let list: &[&str] = match lang {
    Some(Lang::Rust) => RUST_BUILTIN_TYPES,
    Some(Lang::Python) => PYTHON_BUILTIN_TYPES,
    Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript) => TS_BUILTIN_TYPES,
    Some(Lang::Java) => JAVA_BUILTIN_TYPES,
    Some(Lang::Kotlin) => KOTLIN_BUILTIN_TYPES,
    Some(Lang::Scala) => SCALA_BUILTIN_TYPES,
    Some(Lang::CSharp) => CSHARP_BUILTIN_TYPES,
    Some(Lang::Go) => GO_BUILTIN_TYPES,
    Some(Lang::Php) => PHP_BUILTIN_TYPES,
    Some(Lang::Ruby) => RUBY_BUILTIN_TYPES,
    _ => &[],
  };
  let by_namespace = match lang {
    Some(Lang::Cpp) => name.starts_with("std::"),
    Some(Lang::CSharp) => name.starts_with("System."),
    Some(Lang::Java | Lang::Kotlin | Lang::Scala) => {
      name.starts_with("java.") || name.starts_with("kotlin.") || name.starts_with("scala.")
    }
    _ => false,
  };
  by_namespace || list.contains(&name) || list.contains(&key)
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
    .filter(|qn| same_family(lang, qn))
    .cloned()
    .collect()
}

/// The keys of the project types that extend or implement the type `key`,
/// directly or through one another: a Rust `impl Write for Sink`, a Java
/// `class AppError extends Exception`.
fn descendants(lang: Option<Lang>, key: &str, tables: &TypeTables) -> HashSet<String> {
  let mut out: HashSet<String> = HashSet::new();
  let mut frontier = vec![key.to_string()];
  // A deep or cyclic hierarchy stops somewhere.
  for _ in 0..16 {
    let mut next = Vec::new();
    for k in &frontier {
      for qn in tables.implementors.get(k).into_iter().flatten() {
        if !same_family(lang, qn) {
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
      break;
    }
    frontier = next;
  }
  out
}

/// The type a method of a Rust `impl` block apart from its type sits in:
/// `Path` for `impl_Path::rel`.
fn impl_owner(qn: &Qn) -> Option<&str> {
  let parts: Vec<&str> = qn.0.split("::").skip(1).collect();
  let owner = *parts.get(parts.len().checked_sub(2)?)?;
  let owner = owner.strip_prefix("impl_")?;
  Some(owner.split('<').next().unwrap_or(owner))
}

/// Whether a method sits in a concrete project type: a class or struct,
/// not a trait, interface or module, which any type may take its methods
/// from. A Rust `impl` for a type outside the project, or a blanket one
/// (`impl<T: Shape> Describe for T`), names no project type and stays.
fn of_another_class(lang: Option<Lang>, qn: &Qn, tables: &TypeTables) -> bool {
  let Some(owner) = owner_type(qn) else {
    return false;
  };
  let types: Vec<&Qn> = tables
    .type_by_name
    .get(&type_key(lang, owner))
    .into_iter()
    .flatten()
    .filter(|t| same_family(lang, t))
    .collect();
  !types.is_empty()
    && types.iter().all(|t| {
      tables.types.get(*t).is_none_or(|m| {
        !matches!(
          m.kind.as_str(),
          "trait" | "interface" | "protocol" | "module" | "mixin"
        )
      })
    })
}

/// Whether a value of the project type may reach a method of a class that
/// is not its ancestor. A Rust type that implements `Deref` takes the
/// methods of its target too, which rustc reaches by autoderef
/// (`w.poke()` on a wrapper of `Inner`). PHP records no bases, so a PHP
/// class with none may still inherit the method.
fn passes_calls_on(lang: Option<Lang>, type_qns: &[Qn], tables: &TypeTables) -> bool {
  match lang {
    Some(Lang::Rust) => type_qns.iter().any(|qn| {
      own_bases(lang, qn, tables)
        .any(|b| matches!(type_key(lang, b).as_str(), "Deref" | "DerefMut"))
    }),
    Some(Lang::Php) => type_qns
      .iter()
      .all(|qn| tables.types.get(qn).is_none_or(|m| m.bases.is_empty())),
    _ => false,
  }
}

/// The bases of a type as written, and in Rust those of the `impl` blocks
/// for it that sit apart from its declaration (`impl B for Foo {}` in
/// another file, `impl_Foo`).
fn own_bases<'t>(
  lang: Option<Lang>,
  qn: &'t Qn,
  tables: &'t TypeTables,
) -> impl Iterator<Item = &'t String> + 't {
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
    .filter_map(|t| tables.types.get(t))
    .flat_map(|m| m.bases.iter())
}

fn same_family(lang: Option<Lang>, qn: &Qn) -> bool {
  match (lang, qn_lang(qn)) {
    (Some(a), Some(b)) => lang_family(a) == lang_family(b),
    _ => true,
  }
}

/// The type names of `types` and then of their ancestors, through
/// [`own_bases`], one level at a time, nearest first, each name once.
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
      for base in own_bases(lang, qn, tables) {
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
/// qn does not name; so is a C# extension method (`this string s`), which
/// sits in a static class of its own. The receiver rule leaves it as it is.
fn exempt(lang: Option<Lang>, qn: &Qn, tables: &TypeTables) -> bool {
  let kotlin = matches!(lang, Some(Lang::Kotlin | Lang::Scala))
    && matches!(qn_lang(qn), Some(Lang::Kotlin | Lang::Scala))
    && owner_type(qn).is_none_or(|o| !tables.type_by_name.contains_key(&type_key(lang, o)));
  kotlin || (lang == Some(Lang::CSharp) && tables.callables.get(qn).is_some_and(|m| m.extension))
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
  "object",
  "string",
  "symbol",
];

/// `java.lang`'s common classes, which no file imports.
const JAVA_BUILTIN_TYPES: &[&str] = &[
  "Boolean",
  "Byte",
  "CharSequence",
  "Character",
  "Class",
  "Double",
  "Enum",
  "Exception",
  "Float",
  "Integer",
  "Iterable",
  "Long",
  "Number",
  "RuntimeException",
  "Short",
  "String",
  "StringBuilder",
  "Thread",
  "Throwable",
];

/// The types of `kotlin` and `kotlin.collections`, which no file imports.
const KOTLIN_BUILTIN_TYPES: &[&str] = &[
  "Array",
  "Boolean",
  "Byte",
  "Char",
  "Collection",
  "Double",
  "Float",
  "Int",
  "Iterable",
  "List",
  "Long",
  "Map",
  "MutableList",
  "MutableMap",
  "MutableSet",
  "Pair",
  "Sequence",
  "Set",
  "Short",
  "String",
  "StringBuilder",
  "Throwable",
];

/// The types of `scala` and `scala.Predef`, which no file imports.
const SCALA_BUILTIN_TYPES: &[&str] = &[
  "Array", "Boolean", "Double", "Either", "Int", "Iterator", "List", "Long", "Map", "Option",
  "Seq", "Set", "String", "Vector",
];

/// C#'s keyword types and the `System` and `System.Collections.Generic`
/// types a `using` brings in: a `using` names a namespace, not a type, so
/// it gives no evidence of its own.
const CSHARP_BUILTIN_TYPES: &[&str] = &[
  "Dictionary",
  "HashSet",
  "ICollection",
  "IDictionary",
  "IEnumerable",
  "IList",
  "List",
  "String",
  "Task",
  "bool",
  "byte",
  "char",
  "decimal",
  "double",
  "float",
  "int",
  "long",
  "string",
];

/// Go's predeclared types, slices (`[]`) and maps.
const GO_BUILTIN_TYPES: &[&str] = &[
  "[]",
  "bool",
  "byte",
  "complex128",
  "complex64",
  "float32",
  "float64",
  "int",
  "int16",
  "int32",
  "int64",
  "int8",
  "map",
  "rune",
  "string",
  "uint",
  "uint16",
  "uint32",
  "uint64",
  "uint8",
  "uintptr",
];

/// PHP's builtin classes and interfaces of the global namespace.
const PHP_BUILTIN_TYPES: &[&str] = &[
  "ArrayIterator",
  "ArrayObject",
  "Closure",
  "DateTime",
  "DateTimeImmutable",
  "DateTimeInterface",
  "Exception",
  "Generator",
  "SplObjectStorage",
  "Throwable",
  "stdClass",
];

/// Ruby's core classes.
const RUBY_BUILTIN_TYPES: &[&str] = &[
  "Array", "Hash", "Integer", "Mutex", "Proc", "Queue", "Range", "Set", "String", "Struct",
  "Symbol", "Thread", "Time",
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
