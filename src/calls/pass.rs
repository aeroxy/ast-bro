//! Phase-1 IR shared by `build` (producer) and `resolve` (consumer).
//!
//! Lives here rather than inside `build` so the two halves of the call-graph
//! pipeline can both depend on the IR without depending on each other —
//! `build` would otherwise import `resolve::run` while `resolve` imported
//! `build::FilePass`, forming an avoidable file-level cycle.

use crate::calls::graph::{
  CallEdge, CallKindCompat, CallTarget, CallableMeta, Candidates, Confidence, Qn, TypeMeta,
};
use crate::core::{ImportBinding, ObjectProperty, ReceiverScope};
use std::path::{Path, PathBuf};

/// Per-file output of phase 1: the file's qns, its imports, and its raw
/// (unresolved) call-edges. Phase 2 in `resolve.rs` joins these globally.
pub struct FilePass {
  pub file: PathBuf,
  /// All qns this file defines — top-level + nested. Order matters only
  /// for stable output; pass A consumes as a set.
  pub defined: Vec<Qn>,
  /// Per-callable file/line metadata for the qns in `defined`. Same
  /// length and order. Aggregated into `CallGraph::callable_meta`.
  pub callable_locations: Vec<CallableMeta>,
  /// `local_name → module spec` from `use`/`import`/`using` statements.
  pub imports: Vec<ImportBinding>,
  /// The Rust `use` bindings below the top of the file; see
  /// `ParseResult::inner_imports`.
  pub inner_imports: Vec<ImportBinding>,
  /// The properties of the file's module-level objects that hold a name;
  /// see `ObjectProperty`.
  pub object_properties: Vec<ObjectProperty>,
  /// One entry per call site in the file. `target` is `Bare` here; the
  /// resolver promotes it.
  pub raw_edges: Vec<RawEdge>,
  /// Type declarations — class/struct/interface/trait/enum/record. Carries
  /// `bases` so the implementors-reverse index can be built without a
  /// second walk. Independent of the call-edge pipeline.
  pub types: Vec<(Qn, TypeMeta)>,
  /// Namespace declarations (a Ruby `module`, a C++ `namespace`). With the
  /// types, they are the scopes a scope receiver can name.
  pub namespaces: Vec<Qn>,
  /// The callables, types and namespaces among these that are test code by
  /// their own marks; see `CallGraph::tests`.
  pub tests: Vec<Qn>,
  /// The Rust `mod x;` declarations among the namespaces; see
  /// `CallGraph::external_modules`.
  pub external_modules: Vec<Qn>,
  /// Fields, properties, variables and constants whose initializer or
  /// accessors call something (#181), with their location and kind. They are
  /// the source of those calls' edges, and found by name as one, but they are
  /// not in `defined`: no call binds to a field.
  pub members: Vec<(Qn, CallableMeta)>,
  /// The type aliases; see `CallGraph::type_aliases`.
  pub type_aliases: Vec<Qn>,
  /// See `CallGraph::values`.
  pub values: Vec<(Qn, bool, bool)>,
  /// See `CallGraph::local_classes`.
  pub local_classes: Vec<crate::core::LocalClass>,
  /// The module-level names of a Python `__init__.py`; see
  /// `CallGraph::package_names`.
  pub package_names: Vec<Qn>,
}

#[derive(Debug, Clone)]
pub struct RawEdge {
  pub source: Qn,
  pub bare_name: String,
  pub receiver: Option<String>,
  pub kind: CallKindCompat,
  pub line: u32,
  pub receiver_scope: ReceiverScope,
  pub imports: Vec<crate::core::Imported>,
  pub arity: Option<usize>,
  /// The scopes a `ReceiverScope::Lexical` receiver is looked up in,
  /// innermost first, where they are not the scopes enclosing `source`:
  /// inside Ruby's `class ::Top` in `module Outer`, `Top` and then
  /// `Outer`. For a call without a receiver or on `this`, the types of its file
  /// whose members it sees before those scopes: `Foo` in the Kotlin extension
  /// `fun Foo.bar()` (`ParseResult::self_types`). Empty otherwise.
  pub nesting: Vec<String>,
  /// The import binding pass A resolved the call through; see
  /// `CallEdge::import`.
  pub import: Option<Box<ImportBinding>>,
  /// See `CallEdge::object_receiver`; the resolver sets it.
  pub object_receiver: bool,
  /// See `CallEdge::receiver_import`; the resolver sets it.
  pub receiver_import: Option<Box<ImportBinding>>,
  /// `CallSite::path_root`, which the resolver replaces with the first
  /// segment of the module a `use` binding of it names; see
  /// `CallEdge::path_root`.
  pub path_root: Option<String>,
  /// See `CallEdge::module_ref`; the resolver sets it.
  pub module_ref: Option<Box<crate::calls::graph::ModuleRef>>,
  /// `CallSite::receiver_type`; see `CallEdge::receiver_type`.
  pub receiver_type: Option<String>,
  /// `CallSite::through_path`.
  pub through_path: bool,
  /// See `CallEdge::receiver_type_import`; the resolver sets it.
  pub receiver_type_import: Option<Box<ImportBinding>>,
  /// `CallSite::receiver_local`: the receiver is a value the caller binds,
  /// so it names no module. Without a receiver, the callee's name is, so it
  /// names no class in scope.
  pub receiver_local: bool,
  /// `CallSite::path_in_project`.
  pub path_in_project: bool,
}

pub fn qn_from(rel_file: &str, parents: &[String]) -> Qn {
  let scope = parents.join("::");
  if scope.is_empty() {
    Qn::new(rel_file.to_string())
  } else {
    Qn::new(format!("{}::{}", rel_file, scope))
  }
}

pub fn file_rel(root: &Path, file: &Path) -> String {
  file
    .strip_prefix(root)
    .unwrap_or(file)
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join("/")
}

pub(crate) fn raw_to_edge(
  raw: RawEdge,
  target: CallTarget,
  confidence: Confidence,
  file: PathBuf,
  candidates: Candidates,
) -> CallEdge {
  CallEdge {
    source: raw.source,
    target,
    kind: raw.kind,
    line: raw.line,
    file,
    confidence,
    receiver: raw.receiver,
    candidates,
    receiver_scope: raw.receiver_scope,
    imports: raw.imports,
    arity: raw.arity,
    nesting: raw.nesting,
    import: raw.import,
    object_receiver: raw.object_receiver,
    receiver_import: raw.receiver_import,
    path_root: raw.path_root,
    module_ref: raw.module_ref,
    receiver_type: raw.receiver_type,
    through_path: raw.through_path,
    receiver_type_import: raw.receiver_type_import,
    ruled_out_by_type: false,
    receiver_local: raw.receiver_local,
  }
}
