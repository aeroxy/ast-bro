//! `CallGraph` — symbol-level call graph living inside the unified cache.
//!
//! Contrast with `DepGraph` (file-level): nodes here are *qualified names*
//! (`<repo-relative-path>::<NestedScope>::<name>`), not files. Edges carry
//! confidence so consumers can filter out fuzzy matches in CI gates.

use crate::calls::resolve::qn_lang;
use crate::core::{CallKind, ImportOnly, Imported, ReceiverScope, JSON_SCHEMA_GRAPH_INDEX};
use crate::deps::resolver::Lang;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Project-unique identifier for a callable. Format:
///   `<repo-relative-posix-path>::<NestedScope>::<name>`
/// e.g. `src/auth/login.rs::AuthService::authenticate`.
/// Module-scope free functions: `src/util.py::helper`.
#[derive(Debug, Clone, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub struct Qn(pub Arc<str>);

impl Qn {
  pub fn new<S: Into<Arc<str>>>(s: S) -> Self {
    Self(s.into())
  }
  pub fn as_str(&self) -> &str {
    &self.0
  }
  /// Repo-relative file path component (everything before the first `::`).
  pub fn file(&self) -> &str {
    match self.0.find("::") {
      Some(i) => &self.0[..i],
      None => &self.0,
    }
  }
  /// Terminal symbol name (everything after the last `::`).
  pub fn name(&self) -> &str {
    match self.0.rfind("::") {
      Some(i) => &self.0[i + 2..],
      None => &self.0,
    }
  }
}

/// So a set or map of qns can be asked by text.
impl std::borrow::Borrow<str> for Qn {
  fn borrow(&self) -> &str {
    &self.0
  }
}

impl std::fmt::Display for Qn {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.0)
  }
}

/// Ordered strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Confidence {
  /// Resolved via single same-file or single-import match — high trust.
  Exact,
  /// Disambiguated via dep-graph filtering — likely-but-not-certain.
  Inferred,
  /// Multiple candidates, no disambiguation possible. Kept for grep-like
  /// fallback; off by default in `callers --include-ambiguous`.
  Ambiguous,
}

impl Confidence {
  pub fn as_str(&self) -> &'static str {
    match self {
      Self::Exact => "Exact",
      Self::Inferred => "Inferred",
      Self::Ambiguous => "Ambiguous",
    }
  }
}

/// The functions an unresolved call may reach. Calls of one name often
/// share a list, so cloning one copies no names.
#[derive(Clone, Default)]
pub struct Candidates(Option<Arc<[Qn]>>);

impl Candidates {
  /// The list itself, `None` when there are none.
  pub(crate) fn shared(&self) -> Option<&Arc<[Qn]>> {
    self.0.as_ref()
  }
  pub fn clear(&mut self) {
    self.0 = None;
  }
}

impl std::ops::Deref for Candidates {
  type Target = [Qn];
  fn deref(&self) -> &[Qn] {
    self.0.as_deref().unwrap_or_default()
  }
}

impl FromIterator<Qn> for Candidates {
  fn from_iter<I: IntoIterator<Item = Qn>>(qns: I) -> Self {
    let list: Arc<[Qn]> = qns.into_iter().collect();
    Self((!list.is_empty()).then_some(list))
  }
}

impl From<Vec<Qn>> for Candidates {
  fn from(qns: Vec<Qn>) -> Self {
    qns.into_iter().collect()
  }
}

impl std::fmt::Debug for Candidates {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    (**self).fmt(f)
  }
}

/// Resolved or unresolved callee. `Bare` survives when the resolver couldn't
/// pick a single project-internal qn; `External` means we resolved the
/// import to something outside the project (third-party crate, stdlib).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CallTarget {
  Resolved(Qn),
  External(String),
  Bare(String),
}

impl CallTarget {
  pub fn display(&self) -> String {
    match self {
      Self::Resolved(qn) => qn.to_string(),
      Self::External(s) => format!("[external] {}", s),
      Self::Bare(s) => format!("[unresolved] {}", s),
    }
  }

  /// Bare callee identifier — the qn's terminal name when resolved, or
  /// the raw string for External/Bare. Used by the incremental updater
  /// to demote a stale Resolved edge back to Bare without losing the
  /// originally observed callee text.
  pub fn name_or_raw(&self) -> String {
    match self {
      Self::Resolved(qn) => qn.name().to_string(),
      Self::External(s) | Self::Bare(s) => s.clone(),
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallEdge {
  pub source: Qn,
  pub target: CallTarget,
  pub kind: CallKindCompat,
  pub line: u32,
  /// Repo-relative source file path for fast filtering / display.
  pub file: PathBuf,
  pub confidence: Confidence,
  /// Receiver as written at the call site (`obj` for `obj.method()`,
  /// `Foo` for `Foo::bar()` or `Foo.bar()` — i.e. the unit-struct value
  /// case). Lets `callers <Type>` find usages where the type appears as
  /// a receiver but no construction syntax was used.
  ///
  /// No `skip_serializing_if` — see `DepEdge::local_name` for the
  /// bincode positional-encoding rationale. Skipping a field corrupts
  /// the entire cache round-trip silently.
  #[serde(default)]
  pub receiver: Option<String>,
  /// All candidates considered when `Confidence::Ambiguous`. Empty
  /// otherwise. Same no-skip rule as `receiver`.
  #[serde(default)]
  pub candidates: Candidates,
  /// Whether the receiver names a scope (`CallSite::receiver_scope`), so
  /// the incremental update re-resolves the edge by the cold build's rule.
  /// Same no-skip rule as `receiver`.
  #[serde(default)]
  pub receiver_scope: ReceiverScope,
  /// `CallSite::imports`, so the incremental update re-resolves a bare
  /// Elixir call as the cold build does. Same no-skip rule as `receiver`.
  #[serde(default)]
  pub imports: Vec<Imported>,
  /// `CallSite::arity`. Same no-skip rule as `receiver`.
  #[serde(default)]
  pub arity: Option<usize>,
  /// `RawEdge::nesting`, so the incremental update looks a lexical
  /// receiver up in the same scopes. Same no-skip rule as `receiver`.
  #[serde(default)]
  pub nesting: Vec<String>,
  /// The import binding pass A looked the call up by (`real as alias`
  /// from `./a`), whether or not `./a` is a project file. The incremental
  /// update resolves the import again rather than by the target's name:
  /// with `./a` gone the call is to `alias`, not to some other `real`, and
  /// once `./a` is back the call is to its `real` again, although the
  /// caller is not extracted again. Same no-skip rule as `receiver`.
  #[serde(default)]
  pub import: Option<Box<crate::core::ImportBinding>>,
  /// Whether the call is on an object: a receiver that is not a scope
  /// keyword, not a path, and not a name the file imports. Such a call
  /// goes to a method, so passes B and C drop the free functions among its
  /// candidates (see `resolve::drop_free_functions`). The cold build sets
  /// it from the file's import bindings, so the incremental update needs
  /// no imports of a file it does not extract again. An alias without a
  /// binding (Go's `import x "…/util"`) depends on the dep graph, so both
  /// read it from the current graph when they drop the candidates, and so
  /// is a binding whose module is not a project file (`receiver_import`).
  /// Same no-skip rule as `receiver`.
  #[serde(default)]
  pub object_receiver: bool,
  /// The import binding a receiver's head names, when the call would be on
  /// an object but for that name (`client` in `client.get()` after
  /// `from vendor import client`). Whether its module is external depends
  /// on the project, so the cold build and the update both look it up in
  /// the current dep graph when they drop the candidates (see
  /// `resolve::on_object`). Same no-skip rule as `receiver`.
  #[serde(default)]
  pub receiver_import: Option<Box<crate::core::ImportBinding>>,
  /// Where a Rust path the call goes through starts, once a `use` binding
  /// of its first segment is followed: `std` for `std::fs::read()`,
  /// `ignore` for `WalkBuilder::new()` after `use ignore::WalkBuilder;`.
  /// `None` when the callee is no path, or the path starts at a keyword,
  /// directly or through its binding (`use crate::a::Config;`). A path
  /// that starts at no name the project declares reaches no project
  /// function, so the call is `External` (see `resolve::path_outside`,
  /// #145). The project can gain or lose that name without an edit to the
  /// caller, so the update decides it again. Same no-skip rule as
  /// `receiver`.
  #[serde(default)]
  pub path_root: Option<String>,
  /// The module the receiver names, when pass A looked the call's name up
  /// there (#203, #228): `util` after `use super::util;`, `crate::engine`,
  /// `utils` after `import utils`. The cold build sets it when pass A's
  /// same-file match fails, and also on a Rust path it makes `External`,
  /// which a later update can bring back into the project. The module can
  /// gain or lose the name, or move to another file, with no edit to the
  /// caller, so the update looks the name up again. Same no-skip rule as
  /// `receiver`.
  #[serde(default)]
  pub module_ref: Option<Box<ModuleRef>>,
  /// `CallSite::receiver_type`: the type the syntax gives the receiver
  /// (`Vec` for `names.is_empty()` with `names: Vec<String>`). A call on a
  /// value or on `self` reaches a method of that type or of its ancestors
  /// only, and a type the project does not declare reaches no project
  /// method (`calls::receiver`, #277). The update decides it again, as the
  /// type, its bases and its methods can come and go. Same no-skip rule as
  /// `receiver`.
  #[serde(default)]
  pub receiver_type: Option<String>,
  /// The import binding of the receiver type's first name (`Error` after
  /// `use std::io::Error;`, `Node` after `import { Node } from "lexical"`).
  /// A type imported from outside the project is no project type of its
  /// name, and whether the module is outside can change with the project,
  /// so the update decides it again from the binding
  /// (`receiver::type_origin`). Same no-skip rule as `receiver`.
  #[serde(default)]
  pub receiver_type_import: Option<Box<crate::core::ImportBinding>>,
  /// `CallSite::through_path`: the callee is a Rust path (`T::parse()`),
  /// not a method of a value, so the receiver rule leaves it alone even
  /// where `path_root` is unset (`calls::receiver`, #277). Same no-skip
  /// rule as `receiver`.
  #[serde(default)]
  pub through_path: bool,
  /// The receiver's type ruled out every project method of the call's name
  /// (`receiver::Narrowed::Typed` with none left), so `callers` does not
  /// list the call among the unresolved sites that may reach one:
  /// `names.is_empty()` on a `Vec` is no possible caller of a project
  /// `is_empty`. Set where the edge is resolved, cold or in the update, so
  /// the listing reads the decision the resolver made. Same no-skip rule
  /// as `receiver`.
  #[serde(default)]
  pub ruled_out_by_type: bool,
  /// `CallSite::receiver_local`: the caller binds the receiver's name, or
  /// the callee's when there is no receiver, itself. Such a callee is no type
  /// in scope, which the update looks up again (`calls::construct`). Same
  /// no-skip rule as `receiver`.
  #[serde(default)]
  pub receiver_local: bool,
}

/// How a call's receiver names a module (`CallEdge::module_ref`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ModuleRef {
  /// A Rust path from the module of the caller's file. A `use` binding of
  /// the receiver's first segment is replaced by the binding's path, and
  /// the inline modules around the caller are written out:
  /// `super::util` for `util::helper()` after `use super::util;`,
  /// `self::b` for `super::helper()` in `mod tests` of `b`. `bare` says
  /// that the path starts at a name, not at `crate`, `self` or `super`
  /// (`engine::compute()`, `mycli::run()`): the lookup decides then whether
  /// the name is the crate's own name or a child module, as the package
  /// name can change with no edit to the caller.
  RustPath { path: String, bare: bool },
  /// An import binding of a whole module (`import utils`,
  /// `import * as a from "./a"`), or Python's `from pkg import a`, where
  /// `a` may be a module or a value.
  Binding(crate::core::ImportBinding),
}

// `CallEdge::target.name_or_raw()` is the only consumer surface — kept on
// `CallTarget` itself so the incremental updater can reach it without
// unwrapping the variant. No `target_name_or_bare()` shortcut: it would
// just re-export an existing one-line method.

/// Serializable mirror of `crate::core::CallKind`. We keep this separate to
/// avoid putting `Deserialize` on the public IR type and to keep the cache
/// schema stable when the IR enum grows new variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallKindCompat {
  Call,
  Construct,
  Macro,
  Super,
  Implement,
}

impl From<CallKind> for CallKindCompat {
  fn from(k: CallKind) -> Self {
    match k {
      CallKind::Call => Self::Call,
      CallKind::Construct => Self::Construct,
      CallKind::Macro => Self::Macro,
      CallKind::Super => Self::Super,
    }
  }
}

impl CallKindCompat {
  pub fn as_str(&self) -> &'static str {
    match self {
      Self::Call => "call",
      Self::Construct => "construct",
      Self::Macro => "macro",
      Self::Super => "super",
      Self::Implement => "implement",
    }
  }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphStats {
  pub function_count: usize,
  pub edge_count: usize,
  pub resolved_edge_count: usize,
  pub external_edge_count: usize,
  pub ambiguous_edge_count: usize,
  pub type_count: usize,
  pub build_ms: u64,
}

/// Per-callable file/line metadata. Cheaper than re-parsing on every
/// query and lets us hand consumers an accurate jump-to-source location
/// even for methods with no outgoing edges (trait sigs, abstract decls).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallableMeta {
  pub file: PathBuf,
  pub line: u32,
  /// `function` / `method` / `ctor` / `dtor` / `operator`
  /// — lifted from `Declaration::kind.as_str()` at build time.
  pub kind: String,
  /// The argument counts each definition accepts, where the language
  /// tells functions apart by it (Elixir). Empty elsewhere.
  #[serde(default)]
  pub arities: Vec<Arity>,
  /// No call by its name alone reaches it from another file: a C++ free
  /// function declared `static` or in an unnamed namespace, which has
  /// internal linkage (#172), a private function of Kotlin or Java, one that a
  /// TypeScript or JavaScript module does not export (#166), and one that a
  /// `.d.ts` does.
  #[serde(default)]
  pub file_local: bool,
  /// A Kotlin extension (`fun Foo.bar()`), which a `Foo` calls without naming
  /// itself.
  #[serde(default)]
  pub extension: bool,
  /// An out-of-line C++ member/qualified definition (`void Clock::tick() {}`)
  /// emitted as `kind == "function"` in the IR, unreachable from bare C calls.
  #[serde(default)]
  pub cpp_member: bool,
  /// The classes whose members these definitions are, as written: `Clock`. A class that
  /// declares the method (`void tick();`) has one of that name too.
  #[serde(default)]
  pub classes: Vec<String>,
  /// Unreachable from a bare C call in another file: true when every
  /// definition of this qn is `file_local`, `cpp_member`, or a non-`extern "C"`
  /// C++ function inside a namespace. Tracked separately so merging a `static`
  /// free function with an out-of-line C++ member stays unreachable from C,
  /// while merging a `static` free function with an external free function
  /// stays reachable.
  #[serde(default)]
  pub c_unreachable_external: bool,
}

/// The argument counts one definition accepts, `min..=max`, and whether an
/// `import` brings it in: not if private, and per `only:` if a macro.
/// A `@callback` only declares the function for other modules to define,
/// so it takes no call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arity {
  pub min: usize,
  pub max: usize,
  pub is_private: bool,
  pub is_macro: bool,
  pub is_callback: bool,
}

impl CallableMeta {
  /// Whether a definition takes a call with `arity` arguments. `outside`
  /// is a call from outside its module, through an `import` of those
  /// kinds or a module receiver (`ImportOnly::Any`), which a private
  /// definition does not take. A callable whose arities are unknown takes
  /// any call.
  pub(crate) fn accepts(&self, arity: Option<usize>, outside: Option<ImportOnly>) -> bool {
    self.arities.is_empty()
      || self.arities.iter().any(|a| {
        !a.is_callback
          && arity.is_none_or(|n| (a.min..=a.max).contains(&n))
          && outside.is_none_or(|only| !a.is_private && only.admits(a.is_macro))
      })
  }
}

/// Record `meta` for `qn`. Elixir's `f/1` and `f/2` share a qn, so the
/// arities of each definition add up, and so do C++ overloads: a qn is
/// file-local only when every definition under it is.
pub(crate) fn add_callable(
  callable_meta: &mut HashMap<Qn, CallableMeta>,
  qn: &Qn,
  meta: &CallableMeta,
) {
  let mut meta = meta.clone();
  if let Some(old) = callable_meta.get(qn) {
    meta.arities.extend(&old.arities);
    meta.file_local &= old.file_local;
    meta.extension |= old.extension;
    meta.cpp_member &= old.cpp_member;
    let more = old.classes.iter().filter(|c| !meta.classes.contains(c));
    let more: Vec<_> = more.cloned().collect();
    meta.classes.extend(more);
    meta.c_unreachable_external &= old.c_unreachable_external;
  }
  callable_meta.insert(qn.clone(), meta);
}

/// Per-type metadata captured during the build walk. Lets `callers <Type>`
/// surface implementations and constructions even though types aren't
/// callable nodes in the call graph proper.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeMeta {
  /// Source-declaration kind: "class", "struct", "interface", "enum",
  /// "record", or "trait" (Rust). Lifted from `Declaration::native_kind`
  /// when present, else from `DeclarationKind`.
  pub kind: String,
  /// Repo-relative file path (for display + filtering).
  pub file: PathBuf,
  /// 1-indexed line of the type declaration.
  pub line: u32,
  /// Bases as written at the source — `Vec<String>` of the parent type
  /// names. Used to invert into "what implements this type".
  pub bases: Vec<String>,
  /// The Rust bases a `use … as` of the type's inline module or of the
  /// file renames, each with the path it renames: `("StdError",
  /// "std::error::Error")` for `impl StdError for MyErr` after
  /// `use std::error::Error as StdError;`, and the TypeScript bases an
  /// import names under another name, each with the name it renames:
  /// `("Parent", "Base")` after `import { Base as Parent } from './base'`,
  /// `("Parent", "")` after the default import `import Parent from
  /// './base'`. `resolve::scope_paths` reads the Rust ones and
  /// `receiver::renamed_bases` the TypeScript ones; "what implements this
  /// type" keeps the bases as written.
  pub base_renames: Vec<(String, String)>,
  /// The TypeScript bases whose first name an import of the file binds,
  /// each with the module the import names as written: `("Parent3",
  /// "./reexp")` after `import { Parent3 } from './reexp'`.
  /// The dep graph keeps no imported names for TypeScript, so
  /// `receiver::base_kind` reads here which file the base comes from.
  #[serde(default)]
  pub base_imports: Vec<(String, String)>,
  /// A plain call of the type's name builds it: a Python class, a Kotlin or
  /// Scala class that can be built, a Rust tuple struct, and a Java class
  /// with no constructor of its own, for a call from Kotlin or Scala. Read by
  /// `calls::construct`.
  #[serde(default)]
  pub by_call: bool,
  /// Who sees it, which `calls::construct` reads for Rust, Kotlin and Scala.
  #[serde(default)]
  pub visible: crate::core::Visible,
  /// The package or the type that a Scala `private[data]` or `protected[data]`
  /// names, which sees it with all in there.
  #[serde(default)]
  pub private_in: Option<String>,
  /// The name of a Kotlin class's `companion object`, whose members the class
  /// sees.
  #[serde(default)]
  pub companion: Option<String>,
  /// The `object` of a Scala type.
  #[serde(default)]
  pub object: Option<Box<ObjectSide>>,
  /// A Kotlin `inner class`, which takes an instance of the class around it.
  #[serde(default)]
  pub inner: bool,
  /// What the self type of a Scala type names: `B` and `C` in
  /// `trait A { self: B with C => … }`.
  #[serde(default)]
  pub self_types: Vec<String>,
  /// Where else a Scala or Python type's qn is declared, beside `line`: a `class
  /// Left` in `class Ior` and an `object Left` in `object Ior` are one qn, and so
  /// are a Python class in an `if` and one in its `else`.
  #[serde(default)]
  pub twins: Vec<u32>,
}

/// What sets a Scala `object` apart from the `class` or `trait` beside it,
/// which has the same qn: neither sees what the other holds or extends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectSide {
  /// Its first and last line.
  pub lines: (u32, u32),
  /// `package object`, whose members are the package's.
  pub package: bool,
  pub bases: Vec<String>,
  /// What the `class` extends.
  pub class_bases: Vec<String>,
}

/// [`CallGraph::reverse`]. A copy starts without it: a graph is copied to be
/// changed.
#[derive(Debug, Default)]
struct Reverse(OnceLock<HashMap<Qn, Vec<(Qn, usize)>>>);

impl Clone for Reverse {
  fn clone(&self) -> Self {
    Self::default()
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallGraph {
  /// Schema-version stamp; rides on top of `JSON_SCHEMA_GRAPH_INDEX` so a
  /// breaking change to `CallEdge` shape forces a unified-cache rebuild.
  pub schema: String,
  /// All edges keyed by source qn. Empty `Vec` means "function exists but
  /// has no calls" — preserved so `callees` of a leaf returns gracefully.
  pub forward: HashMap<Qn, Vec<CallEdge>>,
  /// Inverted adjacency: target qn → the edges pointing to it, each as its
  /// source and its place among the source's edges. Derived from `forward`,
  /// so it is built on first use and not cached on disk; read it through
  /// [`CallGraph::callers_of`].
  #[serde(skip)]
  reverse: Reverse,
  /// Bare-name → list of qns map. The global symbol table from pass B,
  /// kept around for re-resolution after future per-file invalidation
  /// (not used in v1's full-rebuild model).
  pub symbol_table: HashMap<String, Vec<Qn>>,
  /// Per-callable file/line metadata, keyed by qn. Lets `callees <Type>`
  /// (and any other consumer) print the right source location for
  /// methods that have no outgoing edges (e.g. Rust trait method
  /// signatures with no default body).
  #[serde(default)]
  pub callable_meta: HashMap<Qn, CallableMeta>,
  /// Per-type metadata, keyed by qn. Powers the type-aware path of
  /// `callers <Type>`: implementations come from the bases-reverse index,
  /// constructions come from `forward` edges with `kind == Construct` and
  /// from any other edge that resolves to the type (`Foo()` in Python).
  #[serde(default)]
  pub types: HashMap<Qn, TypeMeta>,
  /// Namespace declarations. With `types`, they are the scopes a scope
  /// receiver can name (`resolve::scope_paths`).
  #[serde(default)]
  pub namespaces: HashSet<Qn>,
  /// Callables, types and namespaces that are test code by their own marks
  /// rather than their file's path: a `#[test]` function, an `@Test`
  /// method, anything inside a `#[cfg(test)]` or `tests` module
  /// (`changes::compare::marks_test`, the rule `diff` sorts by). Read
  /// through `test_marks::TestMarks`.
  #[serde(default)]
  pub tests: HashSet<Qn>,
  /// Rust `mod x;` declarations: the namespaces that load their module from
  /// another file, as an inline `mod x { … }` does not.
  #[serde(default)]
  pub external_modules: HashSet<Qn>,
  /// Type aliases: Rust's `type X = …;` and TypeScript's `type X = …`, and
  /// Rust's `macro_rules!` names, which the adapter also emits as
  /// `Delegate`, the alias of each Rust `extern crate self as …;`, and the
  /// alias of each module-level Rust `use … as X;` that a glob `use` may
  /// bring in (`build::renaming_uses`). A Rust path that starts at one
  /// starts in the project (`resolve::path_outside`), as one that starts at
  /// a type or a module does. A receiver of such a type has no type whose
  /// methods are known (`calls::receiver`).
  #[serde(default)]
  pub type_aliases: HashSet<Qn>,
  /// What takes its name from a type of that name (`calls::construct`): in Kotlin
  /// and Scala the properties, aliases and enum entries with a capitalised name,
  /// in Rust the constants, statics and aliases at the top of a file. With `true`
  /// it takes a call (`Tax(1)`), with `false` what else starts with the name, a
  /// path (`Tax.Rate()`) or a Rust literal. Most take both. The last is `true` for
  /// a private one of Kotlin, which no other file sees. In TypeScript and JavaScript
  /// the variables at the top of a module: what is imported from there by such a name
  /// is no function of another module.
  #[serde(default)]
  pub values: HashSet<(Qn, bool, bool)>,
  /// Python and TypeScript: by file, the classes with a base declared
  /// inside a function, which `types` does not hold (`LocalClass`). A
  /// method of one may override the one a call on its base reaches
  /// (`calls::receiver`).
  #[serde(default)]
  pub local_classes: HashMap<Qn, Vec<crate::core::LocalClass>>,
  /// The names a Python package's `__init__.py` binds at module level, also
  /// inside `if`, `try`, `for` and `with` (`adapters::python::module_names`):
  /// imports, assignments, `def` and `class`, and `*` for a star import.
  /// Python takes such an attribute of the package before its submodule, so
  /// `from pkg import a` names no module `pkg/a.py` when `pkg/__init__.py`
  /// binds `a` (`resolve::module_call`).
  #[serde(default)]
  pub package_names: HashSet<Qn>,
  /// Bare type-name → list of type qns. Lets `resolve_target_qns` find
  /// `LanguageAdapter` even though traits aren't in `symbol_table`.
  #[serde(default)]
  pub type_by_name: HashMap<String, Vec<Qn>>,
  /// Bare base-name → list of type qns that have it in their `bases`.
  /// O(1) "what implements this type" lookup.
  #[serde(default)]
  pub implementors: HashMap<String, Vec<Qn>>,
  pub root: PathBuf,
  pub built_at: SystemTime,
  pub stats: GraphStats,
}

impl CallGraph {
  pub fn empty(root: PathBuf) -> Self {
    Self {
      schema: JSON_SCHEMA_GRAPH_INDEX.to_string(),
      forward: HashMap::new(),
      reverse: Reverse::default(),
      symbol_table: HashMap::new(),
      callable_meta: HashMap::new(),
      types: HashMap::new(),
      namespaces: HashSet::new(),
      tests: HashSet::new(),
      external_modules: HashSet::new(),
      type_aliases: HashSet::new(),
      values: HashSet::new(),
      local_classes: HashMap::new(),
      package_names: HashSet::new(),
      type_by_name: HashMap::new(),
      implementors: HashMap::new(),
      root,
      built_at: SystemTime::now(),
      stats: GraphStats::default(),
    }
  }

  /// The types that name `type_qn` among their bases.
  pub fn implementors_of<'a>(&'a self, type_qn: &'a Qn) -> Option<impl Iterator<Item = &'a Qn>> {
    let kind = self.types.get(type_qn).map_or("", |m| m.kind.as_str());
    let impls = self.implementors.get(&type_key_of(type_qn, kind))?;
    Some(impls.iter().filter(|qn| same_type_space(qn, type_qn)))
  }

  /// The edges that resolve to `target`, by caller and line.
  pub fn callers_of(&self, target: &Qn) -> impl Iterator<Item = &CallEdge> {
    let at = self.reverse().get(target).into_iter().flatten();
    at.map(|(source, i)| &self.forward[source][*i])
  }

  /// Every qn an edge resolves to.
  pub fn called(&self) -> impl Iterator<Item = &Qn> {
    self.reverse().keys()
  }

  fn reverse(&self) -> &HashMap<Qn, Vec<(Qn, usize)>> {
    self.reverse.0.get_or_init(|| {
      let mut rev: HashMap<Qn, Vec<(Qn, usize)>> = HashMap::new();
      for (source, edges) in &self.forward {
        for (i, e) in edges.iter().enumerate() {
          if let CallTarget::Resolved(qn) = &e.target {
            rev.entry(qn.clone()).or_default().push((source.clone(), i));
          }
        }
      }
      let line = |(source, i): &(Qn, usize)| self.forward[source][*i].line;
      for v in rev.values_mut() {
        v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| line(a).cmp(&line(b))));
      }
      rev
    })
  }

  /// Drop what was derived from `forward`, after a change to it.
  pub fn forward_changed(&mut self) {
    self.reverse = Reverse::default();
  }
}

/// Whether a type of one qn may implement or extend the other's: the two are
/// in one language family, as a bare call and its target must be (#96). A
/// TypeScript class extending `Base` from a package met a Python `Base`
/// that shares its key, and each listed the other (#176). Elixir keys a
/// module by its full name and the rest by the last segment, and is a
/// family of its own. A language not known on either side rules nothing
/// out.
pub(crate) fn same_type_space(a: &Qn, b: &Qn) -> bool {
  match (qn_lang(a), qn_lang(b)) {
    (Some(x), Some(y)) => {
      crate::calls::resolve::lang_family(x) == crate::calls::resolve::lang_family(y)
    }
    _ => true,
  }
}

/// The key the type `type_qn`, of kind `kind`, is indexed by. An Elixir
/// module's is its full name, which a nested `defmodule` spreads over its qn
/// segments (`shop.ex::Shop::Pricing` is `Shop.Pricing`); a `defimpl` names
/// itself in full (`Inspect.Shop.Pricing`) wherever it is.
pub(crate) fn type_key_of(type_qn: &Qn, kind: &str) -> String {
  let lang = qn_lang(type_qn);
  if lang == Some(Lang::Elixir) && kind != "impl" {
    return type_qn.0.split("::").skip(1).collect::<Vec<_>>().join(".");
  }
  type_key(lang, type_qn.name())
}

/// The key a type and a base are indexed by in `type_by_name` and
/// `implementors`: [`crate::core::normalize_type_name`], the same rule
/// `implements` matches by, so `crate::base::LanguageAdapter`,
/// `LanguageAdapter<T>`, and `LanguageAdapter` share one, and
/// `Outer<String>.Inner` is `Inner`. An Elixir module keeps its full name:
/// its bases are written in full once aliases are expanded, and `Shop.Repo`
/// is not `Ecto.Repo`.
pub(crate) fn type_key(lang: Option<Lang>, name: &str) -> String {
  if lang == Some(Lang::Elixir) {
    return name.trim().to_string();
  }
  crate::core::normalize_type_name(name)
}
