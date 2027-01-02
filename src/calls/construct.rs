//! The types a plain call builds.
//!
//! `new Tax(2)` says that it builds a `Tax`, and the adapters record it as a
//! construction. Python, Kotlin and Scala write `Tax(2)`, and so does Rust
//! for a tuple struct. Passes A and B look such a name up among the
//! functions, so a class had a caller only where an import named it: one
//! built in the file that declares it had none (#324), and neither had any
//! Kotlin or Scala class (#285).
//!
//! This asks what the nearest scope that has the name holds under it, by the
//! scopes of each language:
//!
//! - **Python**: a class at the top of the caller's file. A class in the body
//!   of another is no name its methods see.
//! - **Rust**: a type of the caller's module, or of a module around it, which
//!   `use super::*` brings into `mod tests`.
//! - **Kotlin and Scala** ([`Place`]): what the types around the caller hold,
//!   inherit and have in their companions, an explicit import, the caller's
//!   package, a star import. `Request.Builder()` is looked up by its first
//!   name, then inside it.
//! - **`Self` and `cls`**: the type around the method.
//!
//! In Python and Rust an import can name a module that only passes the type
//! on (`from pkg import Tax`, where `pkg/__init__.py` imports it), and a star
//! import names none. [`Reexports`] follows both to the declaration.
//!
//! Where that is a type the call can build, it is the target, `Exact`. Where
//! it is anything else, a function, an object, a name from outside, the call
//! stays unresolved, and so it does where nothing is found: a type is never
//! guessed from its name alone. `callers` lists such a call as one that may
//! build the type.

use crate::calls::candidates::Cand;
use crate::calls::graph::{
  CallEdge, CallKindCompat, CallTarget, CallableMeta, Candidates, Confidence, Qn, TypeMeta,
};
use crate::calls::pass::file_rel;
use crate::calls::receiver::{rust_follow, Followed, RustFollowCtx, TypeTables};
use crate::calls::resolve::{can_reach, python_import_parent, resolve_ctx, scope_of, Scopes};
use crate::core::{ImportBinding, Visible};
use crate::deps::extract::{RawImport, UseScope};
use crate::deps::graph::ImportKind;
use crate::deps::resolver::{resolve as resolve_spec, Lang};
use crate::deps::DepGraph;
use crate::test_marks::TestMarks;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// A call or a literal that may build a type, as a raw edge and a graph edge
/// both hold it.
pub(crate) struct Built<'a> {
  pub lang: Option<Lang>,
  pub source: &'a Qn,
  pub receiver: Option<&'a str>,
  pub name: &'a str,
  pub kind: CallKindCompat,
  pub line: u32,
  /// `ReceiverScope::Implicit`.
  pub implicit: bool,
  /// `ReceiverScope::Header`.
  pub in_header: bool,
}

/// The receiver of a call as [`Built`] has it: `self::Tax(1)` is `Tax(1)`.
pub(crate) fn scope_written(receiver: Option<&str>, through_path: bool) -> Option<&str> {
  receiver.filter(|r| !(through_path && *r == "self"))
}

/// Whether a call or a literal of `kind` can build the type `meta`: a Rust
/// literal any struct, a call only a type that takes one, a macro none.
fn can_build(kind: CallKindCompat, meta: &TypeMeta) -> bool {
  match kind {
    CallKindCompat::Construct => true,
    CallKindCompat::Call => meta.by_call,
    _ => false,
  }
}

/// [`can_build`] of the type `qn`.
pub(crate) fn can_build_as(kind: CallKindCompat, qn: &Qn, types: &TypeTables) -> bool {
  types.meta(qn).is_none_or(|meta| can_build(kind, meta))
}

/// Whether the call is a Rust struct literal, which no function builds.
pub(crate) fn is_literal(lang: Option<Lang>, kind: CallKindCompat, receiver: Option<&str>) -> bool {
  lang == Some(Lang::Rust) && kind == CallKindCompat::Construct && receiver.is_none()
}

/// A lookup's answer, as an edge holds it.
pub(crate) type Answer = (CallTarget, Confidence, Candidates);

pub(crate) fn exactly(qn: Qn) -> Answer {
  (
    CallTarget::Resolved(qn),
    Confidence::Exact,
    Candidates::default(),
  )
}

/// The type around the method that writes `Self { .. }`, `Self(..)` or
/// Python's `cls(..)`, which the adapter notes as a construction where `cls`
/// is that type. An `impl` in another file than its type is a type of its own
/// in the graph (`impl_Tax`, a `class`), which is not the one it builds.
pub(crate) fn own_type(b: &Built, types: &TypeTables) -> Option<Qn> {
  let (own, is_impl) = match b.lang {
    Some(Lang::Rust) => (b.name == "Self", "class"),
    Some(Lang::Python) => (b.name == "cls" && b.kind == CallKindCompat::Construct, ""),
    _ => return None,
  };
  let source = b.source.as_str();
  let (owner, _) = source
    .rsplit_once("::")
    .filter(|_| own && b.receiver.is_none())?;
  let owner = Qn::new(owner);
  let meta = types.meta(&owner)?;
  (meta.kind != is_impl).then_some(owner)
}

/// The name `Self` stands for in an `impl` of another file's type: `Tax` in
/// `impl Tax<T>`. One that writes a path (`impl crate::a::Tax`) has no name the
/// file's lookups could take.
pub(crate) fn self_name(source: &Qn) -> Option<&str> {
  let (owner, _) = source.as_str().rsplit_once("::")?;
  let name = owner.rsplit("::").next()?.strip_prefix("impl_")?;
  name.split('<').next()
}

/// What a module holds under a name.
#[derive(Clone)]
enum Held {
  Type(Qn),
  /// A function, a name from outside the project, or one that can't be told.
  Other,
  Nothing,
}

/// What the modules on the way to a name hold, by module and name.
type Seen = HashMap<(PathBuf, String), Held>;

/// Follows a name that a Python or Rust import brings in from a module that
/// does not declare it: a re-export, or a star import.
pub(crate) struct Reexports<'a> {
  pub root: &'a Path,
  pub deps: &'a DepGraph,
  pub scopes: &'a Scopes,
  pub types: &'a TypeTables<'a>,
  pub callable_meta: &'a HashMap<Qn, CallableMeta>,
  pub rust: RustFollowCtx<'a>,
}

impl Reexports<'_> {
  /// The type that `binding`, an import of `file`, leads a call of `kind` to.
  /// The update resolves the import again, so the type may have another name.
  pub(crate) fn of_binding(
    &self,
    binding: &ImportBinding,
    lang: Lang,
    file: &Path,
    kind: CallKindCompat,
  ) -> Option<Qn> {
    match lang {
      Lang::Python => match self.python(file, &binding.local, &mut Seen::new()) {
        Held::Type(qn) => Some(qn),
        _ => None,
      },
      Lang::Rust => self.rust_path(&binding.module, file, kind),
      _ => None,
    }
  }

  /// The type the Rust path `path`, written in `file`, leads to.
  fn rust_path(&self, path: &str, file: &Path, kind: CallKindCompat) -> Option<Qn> {
    let called = kind == CallKindCompat::Call;
    match rust_follow(path, called, file, self.deps, self.scopes, &self.rust) {
      Followed::File(rel, name) => {
        let rel = rel.to_string_lossy().replace('\\', "/");
        let qn = Qn::new(format!("{rel}::{name}"));
        let built = self.types.meta(&qn).is_some_and(|m| can_build(kind, m));
        built.then_some(qn)
      }
      _ => None,
    }
  }

  /// What the Python module `module` holds as `name`. What is asked again on the way is
  /// `seen`, and nothing where the imports go in a circle.
  fn python(&self, module: &Path, name: &str, seen: &mut Seen) -> Held {
    let asked = (module.to_path_buf(), name.to_string());
    if let Some(known) = seen.get(&asked) {
      return known.clone();
    }
    seen.insert(asked.clone(), Held::Nothing);
    let held = self.last_python_binding(module, name, seen);
    seen.insert(asked, held.clone());
    held
  }

  /// What the last statement of the Python module `module` that binds `name` gives it.
  fn last_python_binding(&self, module: &Path, name: &str, seen: &mut Seen) -> Held {
    let qn = Qn::new(format!("{}::{name}", file_rel(self.root, module)));
    // Not a variable, which is there as the caller of what its value calls.
    let function = self.callable_meta.get(&qn).filter(|f| f.kind != "field");
    let function = function.map(|f| f.line);
    let imports = self.deps.imports.get(module);
    let imports = imports.map_or(&[][..], Vec::as_slice);
    // Where the module declares the class, more than once in `if` and `else`.
    let classes = self.types.meta(&qn).into_iter();
    let classes: HashSet<u32> = classes
      .flat_map(|t| t.twins.iter().chain([&t.line]))
      .copied()
      .collect();
    let is_class = |i: &&RawImport| {
      let is_name = i.kind == ImportKind::Assigned && i.local_name.as_deref() == Some(name);
      is_name && classes.contains(&i.line)
    };
    // Those of them in a block (`if fast:`), which is sure only where nothing
    // else has the name.
    let in_block: HashMap<u32, UseScope> = imports
      .iter()
      .filter(is_class)
      .map(|i| (i.line, i.scope))
      .collect();
    // What only a run of the module as a script has is none of another file's.
    let is_of_module = |line: &u32| in_block.get(line) != Some(&UseScope::Script);
    let class = classes.iter().copied().filter(is_of_module).max();
    let (line, mut own) = match class > function {
      true => (class, Held::Type(qn)),
      false if function.is_some() => (function, Held::Other),
      false => (None, Held::Nothing),
    };
    let is_sure = class <= function || !line.is_some_and(|line| in_block.contains_key(&line));
    let imports = imports.iter().filter(|i| !is_class(i));
    let imports = imports.filter(|i| i.scope.is_of_module() && i.scope != UseScope::Script);
    let imports = imports.map(|i| (i.scope.gives_way(), i.line, Some(i)));
    let mut bindings: Vec<_> = imports
      .chain(line.map(|line| (false, line, None)))
      .collect();
    // The last one of a line, too.
    bindings.reverse();
    bindings.sort_by_key(|(gives_way, line, _)| (*gives_way, std::cmp::Reverse(*line)));
    // What a branch of an `if` binds is sure only where nothing else does.
    let mut maybe = None;
    for (.., import) in bindings {
      // Python comes to the branch, and never to this one.
      if maybe.is_some() && import.is_some_and(|i| i.scope == UseScope::Skipped) {
        continue;
      }
      let held = match import {
        None => std::mem::replace(&mut own, Held::Nothing),
        Some(i) => match i.kind {
          ImportKind::Exports => Held::Nothing,
          ImportKind::StarFrom => match self.python_module(&i.spec, module) {
            Some(m) => self.passed_on(&m, name, seen),
            // One from outside the project may bring the name in.
            None => Held::Other,
          },
          _ => self.by_python_import(i, module, name, seen),
        },
      };
      match (&maybe, &held) {
        (_, Held::Nothing) => continue,
        (Some(Held::Type(known)), Held::Type(qn)) if known == qn => {}
        (Some(_), _) => return Held::Other,
        _ => {}
      }
      if import.map_or(is_sure, |i| i.scope != UseScope::Branch) {
        return held;
      }
      maybe = Some(held);
    }
    maybe.unwrap_or(Held::Nothing)
  }

  /// What the statement `i` of `module`, an import or an assignment, binds as
  /// `name`.
  fn by_python_import(&self, i: &RawImport, module: &Path, name: &str, seen: &mut Seen) -> Held {
    let path = i.raw_path.as_deref().unwrap_or(&i.spec);
    let imported = path.rsplit('.').next().unwrap_or(path);
    let bound = match i.kind {
      ImportKind::From | ImportKind::Assigned => imported,
      // `import a.b` binds `a`.
      _ => path.split('.').next().unwrap_or(path),
    };
    if i.local_name.as_deref().unwrap_or(bound) != name {
      return Held::Nothing;
    }
    let from = python_import_parent(&i.spec, imported)
      .filter(|_| i.kind == ImportKind::From)
      .and_then(|parent| self.python_module(&parent, module));
    match from.map(|m| self.python(&m, imported, seen)) {
      Some(Held::Type(qn)) => Held::Type(qn),
      _ => Held::Other,
    }
  }

  /// What a star import of `module` brings in as `name`.
  fn passed_on(&self, module: &Path, name: &str, seen: &mut Seen) -> Held {
    match self.exports(module, name, &mut HashSet::new()) {
      Some(true) => self.python(module, name, seen),
      Some(false) => Held::Nothing,
      None => match self.python(module, name, seen) {
        Held::Nothing => Held::Nothing,
        _ => Held::Other,
      },
    }
  }

  /// Whether a star import of `module` passes on `name`: what `__all__` lists,
  /// else each name without an underscore. `None` where the list takes running
  /// the code to read, and the part that does not lacks the name.
  fn exports(&self, module: &Path, name: &str, seen: &mut HashSet<PathBuf>) -> Option<bool> {
    let imports = self.deps.imports.get(module).map_or(&[][..], Vec::as_slice);
    let Some(all) = imports.iter().find(|i| i.kind == ImportKind::Exports) else {
      return Some(!name.starts_with('_'));
    };
    let lists = |name: &str| all.exports.iter().any(|n| n == name);
    if lists(name) || !lists("*") {
      return (!lists("?")).then(|| lists(name));
    }
    // `from .low import __all__ as low_all`, for `__all__ = low_all + [...]`.
    let lists = imports.iter().filter(|i| i.kind == ImportKind::From);
    let lists = lists.filter_map(|i| python_import_parent(&i.spec, "__all__"));
    let mut modules = lists.filter_map(|spec| self.python_module(&spec, module));
    let listed =
      modules.any(|m| seen.insert(m.clone()) && self.exports(&m, name, seen) == Some(true));
    listed.then_some(true)
  }

  fn python_module(&self, spec: &str, from: &Path) -> Option<PathBuf> {
    let ctx = resolve_ctx(from, Lang::Python, self.rust.aliases, self.root);
    resolve_spec(spec, &ctx, self.rust.idx)
  }
}

/// Whether a call can build a type that no binding of its file names, which
/// the update looks up again: see [`Lookup::unbound`].
pub(crate) fn may_be_unbound(lang: Option<Lang>, receiver: Option<&str>) -> bool {
  let star = matches!(lang, Some(Lang::Python | Lang::Rust)) && receiver.is_none();
  has_qualified_names(lang) || star
}

/// Whether `lang` finds the type a call builds by its qualified name; see
/// [`Place`].
pub(crate) fn has_qualified_names(lang: Option<Lang>) -> bool {
  matches!(lang, Some(Lang::Kotlin | Lang::Scala))
}

/// The lookups for the calls of one file. Each asks the same of a whole
/// project, for a few names that come up again and again, so the answers are
/// kept.
pub(crate) struct Lookup<'a> {
  reexports: &'a Reexports<'a>,
  marks: &'a TestMarks<'a>,
  file: PathBuf,
  lang: Option<Lang>,
  is_test: OnceCell<bool>,
  modules: RefCell<HashMap<(String, CallKindCompat), Option<Qn>>>,
  answers: RefCell<HashMap<Asked, Option<Answer>>>,
  /// See [`Place::paths`].
  paths: RefCell<HashMap<FilePackages, Rc<Vec<String>>>>,
  bodies: RefCell<Known<Body>>,
  supertypes: RefCell<Known<Vec<&'a Qn>>>,
  /// What is being looked up, the types looked up on the way, and whether one of
  /// these led back to one of the first.
  pending: RefCell<Vec<(Scope, Part)>>,
  on_the_way: RefCell<Vec<Scope>>,
  led_back: Cell<bool>,
}

/// What was found for each type. `true`: looking it up led in a circle, so it is the
/// answer for this type alone; see [`Lookup::known`].
type Known<T> = HashMap<(Scope, bool), Rc<T>>;

/// What is looked up of a type.
#[derive(Clone, Copy, PartialEq)]
enum Part {
  Body,
  Supertypes,
}

/// A file, and the packages that it opens.
type FilePackages = (String, Vec<String>);

/// What an answer depends on in one file: the types and the packages around the
/// call, the name as written, and whether it may have an implicit receiver.
type Asked = (Vec<Scope>, Vec<String>, String, bool);

impl<'a> Lookup<'a> {
  pub(crate) fn new(reexports: &'a Reexports<'a>, marks: &'a TestMarks<'a>, file: PathBuf) -> Self {
    Lookup {
      reexports,
      marks,
      lang: Lang::from_path(&file),
      file,
      is_test: OnceCell::new(),
      modules: RefCell::default(),
      answers: RefCell::default(),
      paths: RefCell::default(),
      bodies: RefCell::default(),
      supertypes: RefCell::default(),
      pending: RefCell::default(),
      on_the_way: RefCell::default(),
      led_back: Cell::default(),
    }
  }

  pub(crate) fn can_build(&self, qn: &Qn, kind: CallKindCompat) -> bool {
    can_build_as(kind, qn, self.reexports.types)
  }

  /// The type of the caller's own file that a Python or Rust call builds, for a
  /// call whose name nothing nearer binds (`CallSite::receiver_local`).
  pub(crate) fn in_file(&self, b: &Built) -> Option<Qn> {
    let types = self.reexports.types;
    // Most calls name no type at all.
    if b.receiver.is_some() || types.named(b.name).is_empty() {
      return None;
    }
    if self.may_be_variant(b) {
      return None;
    }
    if b.lang == Some(Lang::Python) {
      let found = self.in_python_module(&self.file, b.name)?;
      return (found.file() == b.source.file()).then_some(found);
    }
    let mut scope = b.source.as_str().rsplit_once("::");
    while let Some((around, _)) = scope.filter(|_| b.lang == Some(Lang::Rust)) {
      let qn = Qn::new(format!("{around}::{}", b.name));
      if let Some(meta) = types.meta(&qn) {
        return can_build(b.kind, meta).then_some(qn);
      }
      scope = around.rsplit_once("::");
    }
    None
  }

  /// Whether a Rust call or literal may name a variant that a glob in the
  /// function's body brings in (`use Token::*; Ident(1)`). Which enum that is, and
  /// what variants it has, is not looked up.
  fn may_be_variant(&self, b: &Built) -> bool {
    b.lang == Some(Lang::Rust) && b.implicit
  }

  /// The type that `name`, called through the Python module `module`, builds.
  /// A class renamed on the way (`from .low import Low as High`) has another
  /// name than the call, which an update could not find again from the class.
  pub(crate) fn in_python_module(&self, module: &Path, name: &str) -> Option<Qn> {
    let asked = (
      format!("{}::{name}", module.display()),
      CallKindCompat::Call,
    );
    self.once(asked, || {
      match self.reexports.python(module, name, &mut Seen::new()) {
        Held::Type(qn) if qn.name() == name => Some(qn),
        _ => None,
      }
    })
  }

  /// The type the Rust path `path` leads a call of `kind` to, under the name
  /// the path ends in.
  pub(crate) fn at_rust_path(&self, path: &str, kind: CallKindCompat) -> Option<Qn> {
    self.once((path.to_string(), kind), || {
      let found = self.reexports.rust_path(path, &self.file, kind)?;
      (path.rsplit("::").next() == Some(found.name())).then_some(found)
    })
  }

  fn once(&self, asked: (String, CallKindCompat), find: impl FnOnce() -> Option<Qn>) -> Option<Qn> {
    if let Some(found) = self.modules.borrow().get(&asked) {
      return found.clone();
    }
    let found = find();
    self.modules.borrow_mut().insert(asked, found.clone());
    found
  }

  /// The target of a call that builds a type which no binding of its file
  /// names: a Kotlin or Scala class in scope, a Python or Rust type that a
  /// star import brings in. `functions` are the project's of the call's name.
  /// A Rust call in an inline module (`in_inline_module`) sees that module's
  /// imports, not the file's.
  pub(crate) fn unbound(
    &self,
    b: &Built,
    functions: &[Cand],
    in_inline_module: impl FnOnce() -> bool,
  ) -> Option<Answer> {
    let types = self.reexports.types;
    // Most calls name no type at all.
    let can = |qn: &Qn| types.meta(qn).is_some_and(|m| can_build(b.kind, m));
    if !types.named(b.name).iter().any(can) {
      return None;
    }
    if !has_qualified_names(b.lang) {
      return self.starred(b, functions, in_inline_module).map(exactly);
    }
    if b.kind != CallKindCompat::Call {
      return None;
    }
    let mut scope = scope_of(b.source, types, self.reexports.callable_meta);
    if b.in_header && b.lang == Some(Lang::Scala) {
      // It sees nothing of the body.
      scope = scope.rsplit_once("::").map_or("", |(around, _)| around);
    }
    let mut place = Place::new(self, b.source.file(), scope, b.line, Some(functions));
    place.implicit = b.implicit;
    let path = match b.receiver {
      Some(receiver) => format!("{receiver}.{}", b.name),
      None => b.name.to_string(),
    };
    let asked = (
      place.types.clone(),
      place.packages.clone(),
      path,
      b.implicit,
    );
    if let Some(known) = self.answers.borrow().get(&asked) {
      return known.clone();
    }
    let found = place.find(&asked.2);
    let found = found.and_then(|found| answer(b.name, found, types));
    self.answers.borrow_mut().insert(asked, found.clone());
    found
  }

  fn starred(
    &self,
    b: &Built,
    functions: &[Cand],
    in_inline_module: impl FnOnce() -> bool,
  ) -> Option<Qn> {
    let star = |i: &RawImport| is_star(i) && i.scope.is_of_module();
    if b.receiver.is_some() || !self.imports_of(b.source.file()).iter().any(star) {
      return None;
    }
    // A function of the name may come through another glob.
    let function = || b.kind == CallKindCompat::Call && functions.iter().any(|f| f.lang == b.lang);
    match self.lang? {
      Lang::Python => self.in_python_module(&self.file, b.name),
      Lang::Rust if !self.may_be_variant(b) && !in_inline_module() && !function() => {
        self.at_rust_path(&format!("self::{}", b.name), b.kind)
      }
      _ => None,
    }
  }

  /// The imports of the repo-relative `file`.
  fn imports_of(&self, file: &str) -> &'a [RawImport] {
    let deps = self.reexports.deps;
    let imports = deps.imports.get(&self.reexports.root.join(file));
    imports.map_or(&[][..], Vec::as_slice)
  }

  /// Production code does not see test code (`resolve::drop_test_only`).
  fn is_hidden(&self, qn: &Qn) -> bool {
    let caller = || PathBuf::from(file_rel(self.reexports.root, &self.file));
    self.marks.is_test_file(Path::new(qn.file()))
      && !*self
        .is_test
        .get_or_init(|| self.marks.is_test_file(&caller()))
  }

  /// The project's types that the Kotlin, Scala or Java type `of` extends, the
  /// nearest first, each once. Each base is a name too, looked up from where it
  /// is written.
  fn supertypes(&self, of: &Scope) -> Rc<Vec<&'a Qn>> {
    if let Some(known) = self.known(&self.supertypes, of) {
      return known;
    }
    let Some(meta) = self.reexports.types.meta(&of.qn) else {
      return Rc::default();
    };
    if !self.begin(of, Part::Supertypes) {
      return Rc::default();
    }
    let bases = match (&meta.object, of.object) {
      (Some(o), Some(true)) => &o.bases,
      (Some(o), _) => &o.class_bases,
      (None, _) => &meta.bases,
    };
    let mut all = self.with_supertypes(of, meta.line, bases);
    let mut seen = HashSet::from([&of.qn]);
    all.retain(|qn| seen.insert(*qn));
    let all = Rc::new(all);
    let key = (of.clone(), self.end(of));
    self.supertypes.borrow_mut().insert(key, all.clone());
    all
  }

  /// What `all` has for `of`. In a circle some type is looked up without all that it
  /// has, so what was found that way is looked up again on the way to another type. An
  /// answer then never depends on the calls before it.
  fn known<T>(&self, all: &RefCell<Known<T>>, of: &Scope) -> Option<Rc<T>> {
    let is_first = self.pending.borrow().is_empty();
    let all = all.borrow();
    let alone = || all.get(&(of.clone(), true)).filter(|_| is_first);
    all.get(&(of.clone(), false)).or_else(alone).cloned()
  }

  /// Notes that `part` of the type `of` is being looked up. `false`: it is already, as
  /// two types can name each other (`class A : A.B()`).
  fn begin(&self, of: &Scope, part: Part) -> bool {
    let asked = (of.clone(), part);
    if self.pending.borrow().contains(&asked) {
      self.led_back.set(true);
      return false;
    }
    self.pending.borrow_mut().push(asked);
    true
  }

  /// Ends the last lookup, that of the type `of`, and says whether it led back.
  fn end(&self, of: &Scope) -> bool {
    self.pending.borrow_mut().pop();
    if !self.pending.borrow().is_empty() {
      self.on_the_way.borrow_mut().push(of.clone());
      return false;
    }
    let on_the_way = self.on_the_way.take();
    let led_back = self.led_back.take();
    if led_back {
      let is_whole = |(of, alone): &(Scope, bool)| *alone || !on_the_way.contains(of);
      self.supertypes.borrow_mut().retain(|k, _| is_whole(k));
      self.bodies.borrow_mut().retain(|k, _| is_whole(k));
    }
    led_back
  }

  /// The project's types that `names` mean where the type `of` is declared, at
  /// `line`, followed by what they extend.
  fn with_supertypes(&self, of: &Scope, line: u32, names: &[String]) -> Vec<&'a Qn> {
    if names.is_empty() {
      return Vec::new();
    }
    let (scope, _) = of.qn.as_str().rsplit_once("::").unwrap_or_default();
    let place = Place::new(self, of.qn.file(), scope, line, None);
    let named = names.iter().filter_map(|n| place.find(&as_path(n)));
    let mut all: Vec<&Qn> = named.flat_map(|(found, _)| found).collect();
    for base in all.clone() {
      all.extend(self.supertypes(&self.as_base(base)).iter());
    }
    all
  }

  /// `qn` as what another type extends: never a Scala object.
  fn as_base(&self, qn: &Qn) -> Scope {
    Scope {
      qn: qn.clone(),
      object: is_scala(qn).then_some(false),
    }
  }

  fn body(&self, of: &Scope) -> Rc<Body> {
    if let Some(known) = self.known(&self.bodies, of) {
      return known;
    }
    let is_first = self.begin(of, Part::Body);
    let types = self.reexports.types;
    let mut supertypes = self.supertypes(of).to_vec();
    // `trait A { self: B with C => … }` sees what `C` has, then what `B` has. What
    // it extends comes first, unless `B` or `C` has that too. To find the `B` of `trait
    // A { self: A#B => … }`, the self type is left out.
    let meta = types.meta(&of.qn).filter(|_| of.object != Some(true));
    if let Some(meta) = meta.filter(|_| is_first) {
      let each = meta.self_types.chunks(1).rev();
      let named = each.flat_map(|t| self.with_supertypes(of, meta.line, t));
      let named: Vec<&Qn> = named.collect();
      supertypes.retain(|qn| !named.contains(qn));
      supertypes.extend(named);
    }
    let supertypes = || supertypes.iter().map(|qn| self.as_base(qn));
    let mut members = vec![of.clone()];
    members.extend(supertypes());
    let mut classes = vec![(of.clone(), false)];
    let companion = |s: &Scope| {
      let name = types.meta(&s.qn)?.companion.as_deref()?;
      let qn = Qn::new(format!("{}::{name}", s.qn));
      Some(Scope { qn, object: None })
    };
    classes.extend(companion(of).map(|c| (c, false)));
    // A Kotlin or Java interface passes on no class, and not its companion.
    let is_interface = |s: &Scope| types.meta(&s.qn).is_some_and(|m| m.kind == "interface");
    let passes_on = |s: &Scope| s.object.is_some() || !is_interface(s);
    classes.extend(supertypes().filter(passes_on).map(|s| (s, true)));
    let mut with_companion = members.clone();
    with_companion.retain(|s| s == of || passes_on(s));
    let mut companions = Vec::new();
    for c in with_companion.iter().filter_map(companion) {
      let above = self.supertypes(&c);
      companions.push(c);
      companions.extend(above.iter().map(|qn| self.as_base(qn)));
    }
    members.extend(companions.iter().cloned());
    let body = Rc::new(Body {
      members,
      classes,
      companions,
    });
    let led_back = is_first && self.end(of);
    if !is_first {
      self.on_the_way.borrow_mut().push(of.clone());
    }
    let key = (of.clone(), led_back);
    self.bodies.borrow_mut().insert(key, body.clone());
    body
  }
}

/// The answer for a call of `name` that means the types `found`. Several can
/// share a qualified name (Kotlin's `expect class` and its `actual` ones): the
/// call then stays unresolved, with them as its candidates.
fn answer(
  name: &str,
  (mut found, confidence): (Vec<&Qn>, Confidence),
  types: &TypeTables,
) -> Option<Answer> {
  found.sort();
  found.dedup();
  if !found
    .iter()
    .all(|qn| types.meta(qn).is_some_and(|m| m.by_call))
  {
    return None;
  }
  match found.as_slice() {
    [] => None,
    [one] => Some((
      CallTarget::Resolved((*one).clone()),
      confidence,
      Candidates::default(),
    )),
    _ => Some((
      CallTarget::Bare(name.to_string()),
      Confidence::Ambiguous,
      found.into_iter().cloned().collect(),
    )),
  }
}

/// A type as the place of its members.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
  qn: Qn,
  /// Scala: whether its `object` is meant, or the `class` beside it, which has
  /// the same qn (`ObjectSide`). `None` in Kotlin and Java.
  object: Option<bool>,
}

impl Scope {
  /// The type declared as `qn` in here, by the lines of its declarations. None
  /// of them, but not `None`, is one that no call builds.
  fn declared<'a>(&self, qn: &Qn, types: &'a TypeTables<'a>) -> Holds<'a> {
    let (qn, meta) = types.entry(qn)?;
    let Some(object) = self.object else {
      return Some(vec![qn]);
    };
    let lines = types.meta(&self.qn)?.object.as_ref().map(|o| o.lines);
    let here = |line: u32| lines.is_some_and(|(from, to)| (from..=to).contains(&line)) == object;
    match here(meta.line) {
      true => Some(vec![qn]),
      false => meta.twins.iter().any(|l| here(*l)).then(Vec::new),
    }
  }

  fn holds(&self, name: &str) -> Qn {
    Qn::new(format!("{}::{name}", self.qn))
  }
}

/// The places whose members a type's body sees by their short names, the
/// nearest first. The first is the type itself.
struct Body {
  /// Those it sees the functions and the values of: what it extends, and in
  /// Kotlin the companions of all these, with what they extend.
  members: Vec<Scope>,
  /// Those it sees the classes of, and whether it inherits them.
  classes: Vec<(Scope, bool)>,
  /// The companions among `members`, with what they extend.
  companions: Vec<Scope>,
}

/// What a scope holds under a name: its types, or none of them where
/// something else has the name. `None` is a scope without it.
type Holds<'a> = Option<Vec<&'a Qn>>;

/// What a name is looked up for.
#[derive(Clone, Copy, PartialEq)]
enum Want {
  /// A type: a base, or the start of a path in Kotlin and of Scala's `Outer#Inner`.
  Type,
  /// The start of a Scala path, which no `trait` or `class` is by itself.
  Path,
  /// What a call of the name calls.
  Call,
  /// Only an object to call, as a Scala `case class` has one.
  Object,
}

impl Want {
  fn is_called(self) -> bool {
    matches!(self, Self::Call | Self::Object)
  }
}

/// Where a type is looked into from.
#[derive(Clone, Copy, PartialEq)]
enum View {
  /// Its own body, where there is an instance of it, or none (a companion).
  Body { instance: bool },
  /// Elsewhere, as `Type.name`.
  Path,
}

/// The files of a package to look in.
#[derive(Clone, Copy, PartialEq)]
enum Files {
  All,
  Own,
  Others,
}

/// Where a Kotlin or Scala name is looked up from: a call, or a type whose
/// bases are.
struct Place<'l, 'a> {
  lookup: &'l Lookup<'a>,
  tables: &'a TypeTables<'a>,
  scala: bool,
  file: &'l str,
  imports: &'a [RawImport],
  /// The types around it, innermost first.
  types: Vec<Scope>,
  /// The packages whose members the file sees, innermost first.
  packages: Vec<String>,
  /// The project's functions of the name a call has, which take it from a type
  /// of that name. None where the name is a type's for sure.
  functions: Option<&'l [Cand<'l>]>,
  /// `Built::implicit`.
  implicit: bool,
}

impl<'l, 'a> Place<'l, 'a> {
  /// The place at `line` of `file`, in `scope`.
  fn new(
    lookup: &'l Lookup<'a>,
    file: &'l str,
    scope: &str,
    line: u32,
    functions: Option<&'l [Cand<'l>]>,
  ) -> Self {
    let tables = lookup.reexports.types;
    let scala = Lang::from_path(Path::new(file)) == Some(Lang::Scala);
    let imports = lookup.imports_of(file);
    let (mut types, mut packages) = (Vec::new(), Vec::new());
    let mut scope = scope;
    while let Some((outer, _)) = scope.rsplit_once("::") {
      let qn = Qn::new(scope);
      let object = tables.meta(&qn).map(|m| m.object.as_deref());
      match object {
        Some(object) => {
          // `package object data` stands for the package `data`.
          packages.extend(object.filter(|o| o.package).map(|_| qualified(&qn)));
          let here = |(from, to): (u32, u32)| (from..=to).contains(&line);
          let object = scala.then(|| object.is_some_and(|o| here(o.lines)));
          types.push(Scope { qn, object });
        }
        None => packages.push(qualified(&qn)),
      }
      scope = outer;
    }
    let outer_lines = imports
      .iter()
      .rev()
      .filter(|i| i.kind == ImportKind::Package);
    packages.extend(outer_lines.filter_map(|i| i.raw_path.clone()));
    // A file without a `package` line is in the one with no name.
    if packages.is_empty() {
      packages.push(String::new());
    }
    Place {
      lookup,
      tables,
      scala,
      file,
      imports,
      types,
      packages,
      functions,
      implicit: false,
    }
  }

  /// The types that `path` means, by the nearest scope that has its first
  /// name. In Scala `Tax(1)` builds a plain `class Tax` only where no scope has
  /// an object of the name, also none further out.
  fn find(&self, path: &str) -> Option<(Vec<&'a Qn>, Confidence)> {
    self.object_first(split_first(path).1, |want| self.look_up(path, want))
  }

  /// `find` for a name in a path, which `rest` follows.
  fn object_first<T>(&self, rest: Option<&str>, find: impl Fn(Want) -> Option<T>) -> Option<T> {
    let wants: &[Want] = match (self.functions.is_some(), rest) {
      (_, Some(rest)) if self.scala && !rest.starts_with('#') => &[Want::Path],
      (true, None) if self.scala => &[Want::Object, Want::Call],
      (true, None) => &[Want::Call],
      _ => &[Want::Type],
    };
    wants.iter().find_map(|want| find(*want))
  }

  fn look_up(&self, path: &str, want: Want) -> Option<(Vec<&'a Qn>, Confidence)> {
    let (head, rest) = split_first(path);
    let receives = want == Want::Call && !self.scala;
    if !self.scala && self.may_be_received(head, want) {
      return None;
    }
    // A value in lowercase is not in the graph, and one may stand nearer than the
    // object that `config.Item()` is found in.
    let confidence = match rest.is_some() && !head.starts_with(char::is_uppercase) {
      true => Confidence::Inferred,
      false => Confidence::Exact,
    };
    let sure = |held| Some((self.inside(held, rest), confidence));
    // The receiver of a lambda may have an `inner class` of the name.
    let of_receiver = |held: &[&Qn]| {
      let mut named = self.tables.named(head).iter();
      let other = |qn: &Qn| self.is_inner(qn) && !held.contains(&qn) && self.sees(qn);
      receives && self.implicit && named.any(other)
    };
    // An `inner class` takes an instance of the class around it, which a class
    // in there has only when it is `inner` itself.
    let mut has_instance = true;
    // scalac passes over a `package object` here, for what its package has.
    let mut types = self.types.iter().filter(|t| !self.is_package(&t.qn));
    let held = types.find_map(|t| {
      let instance = has_instance;
      has_instance &= self.is_inner(&t.qn);
      self.in_body(t, head, want, View::Body { instance })
    });
    let other = of_receiver(held.as_deref().unwrap_or_default());
    match held {
      Some(held) if other => return Some((self.inside(held, rest), Confidence::Inferred)),
      Some(held) => return sure(held),
      None if other => return None,
      None => {}
    }
    // An import that binds the name decides alone, and so does one that leads
    // outside the project.
    let paths = self.paths();
    let imports = || self.imports.iter().zip(paths.iter());
    let explicit = || merge(imports().filter_map(|(i, path)| self.by_import(i, path, head, want)));
    // `p.Fee()` is what the package `p` has, and not only its `package object`.
    let is_type = |held: &Vec<&Qn>| rest.is_none() || !held.iter().any(|qn| self.is_package(qn));
    let packages = |files| {
      let mut packages = self.packages.iter();
      packages.find_map(|p| {
        let inherited = || {
          self
            .in_object(p, head, want)
            .filter(|_| files != Files::Own)
        };
        let held = self.in_scope(p, head, want, files);
        held.filter(is_type).or_else(inherited)
      })
    };
    let stars = || imports().filter(|(i, _)| is_star(i));
    let starred = || merge(stars().filter_map(|(i, path)| self.by_star(i, path, head, want)));
    // In Scala the file's own packages come before its imports, and their
    // other files after them.
    let held = match self.scala {
      true => packages(Files::Own).or_else(explicit),
      false => explicit().or_else(|| packages(Files::All)),
    };
    if let Some(held) = held {
      return sure(held);
    }
    // A star import nearer to the call comes before these, and it may bring
    // the name in from outside the project.
    let under = |star: bool| match self.scala && star {
      true => Confidence::Inferred,
      false => confidence,
    };
    if let Some(held) = starred() {
      return Some((self.inside(held, rest), under(self.implicit)));
    }
    if let Some(held) = packages(Files::Others).filter(|_| self.scala) {
      let star = self.implicit || stars().next().is_some();
      return Some((self.inside(held, rest), under(star)));
    }
    // `okhttp3.Request()`: the path can start at a package. It can start at a
    // value too (`config.Item()`), which a project function of the called name
    // speaks for. A Java constructor is called on none.
    let meta = self.lookup.reexports.callable_meta;
    let is_constructor = |f: &Qn| meta.get(f).is_some_and(|m| m.kind == "ctor");
    if self.is_function(|f| !is_constructor(f)) {
      return None;
    }
    let (roots, path) = self.roots(path);
    let found = roots.iter().find_map(|root| {
      path.match_indices('.').find_map(|(dot, _)| {
        let (head, rest) = split_first(&path[dot + 1..]);
        let package = join(root, &path[..dot]);
        let held = self.object_first(rest, |want| self.in_package(&package, head, want))?;
        // The members of `package object data` are those of the package.
        let is_type = !held.iter().any(|qn| self.is_package(qn));
        is_type.then(|| self.inside(held, rest))
      })
    });
    Some((found?, Confidence::Inferred))
  }

  /// Whether a Kotlin call of `name`, or a path that starts with it, may be one on
  /// a receiver that is not written, which comes before every class. A lambda or an
  /// extension function has one of a type that is not known, which may have a
  /// method or a property of the name, and any object may have an extension.
  fn may_be_received(&self, name: &str, want: Want) -> bool {
    let meta = self.lookup.reexports.callable_meta;
    let has = |f: &Qn| {
      let of_receiver = |m: &CallableMeta| {
        let method = self.implicit && m.kind == "method";
        method || m.extension && self.reaches(f)
      };
      meta.get(f).is_some_and(of_receiver)
    };
    let is_called = want == Want::Call && (self.implicit || !self.types.is_empty());
    let value = || self.implicit && self.is_value(name, want, |v| self.is_in_type(v));
    is_called && self.is_function(has) || value()
  }

  /// Whether the function `f` is seen here by its name: one of the types around,
  /// of the package, or imported.
  fn reaches(&self, f: &Qn) -> bool {
    let path = qualified(f);
    let package = path.rsplit_once('.').map_or("", |(p, _)| p);
    let imports = |i: &RawImport| match is_star(i) {
      true => i.raw_path.as_deref() == Some(package),
      false => bound_by(i) == Some((&*path, f.name())),
    };
    let has = |t: &Scope| {
      let body = self.lookup.body(t);
      body.members.iter().any(|s| s.holds(f.name()) == *f)
    };
    self.packages.iter().any(|p| p == package)
      || self.imports.iter().any(imports)
      || self.types.iter().any(has)
  }

  /// What `of` holds under `name`.
  fn in_body(&self, of: &Scope, name: &str, want: Want, view: View) -> Holds<'a> {
    let body = self.lookup.body(of);
    let is_member = |qn: &Qn| body.members.iter().any(|s| s.holds(name) == *qn);
    let called = want.is_called();
    if called && self.is_function(is_member) || self.is_value(name, want, is_member) {
      return Some(Vec::new());
    }
    // `Child.Item()` is no way to write `Base.Item()`, and `Box.Item()` none
    // to write `Box.Companion.Item()`; in Scala an object has what it extends.
    let classes = match view != View::Path || self.scala {
      true => &body.classes[..],
      false => &body.classes[..1],
    };
    let held = |classes: &[(Scope, bool)]| {
      let mut held = classes.iter().filter_map(|(scope, inherited)| {
        let held = scope.declared(&scope.holds(name), self.tables)?;
        // No type passes on a private one, and an `inner class` takes an instance.
        let instance = view == View::Body { instance: true };
        let no_way =
          |qn: &Qn| *inherited && self.is_private(qn) || called && !instance && self.is_inner(qn);
        let seen = |qn: &&Qn| self.sees(qn) && !no_way(qn);
        held.iter().all(seen).then_some(held)
      });
      let fits = |held: &Vec<&Qn>, is: fn(&Self, &Qn) -> bool| {
        held.is_empty() || held.iter().any(|qn| is(self, qn))
      };
      match want {
        Want::Object => held.find(|held| fits(held, Self::has_object)),
        Want::Path => held.find(|held| fits(held, Self::is_object)),
        _ => held.next(),
      }
    };
    // An `inner class` of what a companion extends takes the companion, as a
    // function of it does, and comes before a nested class that the type inherits.
    let by_companion = || {
      let mut inner = self
        .tables
        .named(name)
        .iter()
        .filter(|qn| self.is_inner(qn) && self.sees(qn));
      let taken = |qn: &Qn| body.companions.iter().any(|s| s.holds(name) == *qn);
      (called && view != View::Path && inner.any(taken)).then(Vec::new)
    };
    let (own, inherited) = classes.split_at(classes.partition_point(|(_, inherited)| !inherited));
    let found = held(own).or_else(by_companion);
    found.or_else(|| held(inherited))
  }

  /// What the package or the type `scope`, a qualified name, holds.
  fn in_scope(&self, scope: &str, name: &str, want: Want, files: Files) -> Holds<'a> {
    let path = join(scope, name);
    let own = |qn: &Qn| qn.file() == self.file;
    let meant = |qn: &Qn| {
      let here = files == Files::All || (files == Files::Own) == own(qn);
      here && is_qualified(qn, &path)
    };
    // Kotlin has no value beside a class of its name, unless they are of two
    // platforms: an `actual typealias` and an `actual class`.
    let value = self.is_value(name, want, meant);
    if want.is_called() && self.is_function(meant) || self.scala && value {
      return Some(Vec::new());
    }
    // No path to an `inner class` has the instance that it takes.
    let builds = |qn: &Qn| match want {
      Want::Type => true,
      Want::Path => self.is_object(qn),
      Want::Call => !self.is_inner(qn),
      Want::Object => self.has_object(qn),
    };
    let named = self.tables.named(name).iter();
    let named = named.filter(|qn| qn.name() == name && meant(qn));
    let named = named.filter(|qn| self.sees(qn) && builds(qn));
    merge(named.filter_map(|qn| self.outside(qn))).or_else(|| value.then(Vec::new))
  }

  /// What the Scala object `path` holds, also by what it extends. That of a
  /// `package object` is its package's.
  fn in_object(&self, path: &str, name: &str, want: Want) -> Holds<'a> {
    let named = self.tables.named(last(path)).iter();
    let mut objects = named.filter(|qn| is_scala(qn) && is_qualified(qn, path));
    objects.find_map(|qn| {
      let (qn, object) = (qn.clone(), Some(true));
      self.in_body(&Scope { qn, object }, name, want, View::Path)
    })
  }

  /// The type `qn` as `scope.name` from outside the scope: one that a Scala
  /// class holds, and not the object beside it, can't be named so.
  fn outside(&self, qn: &Qn) -> Holds<'a> {
    let (owner, _) = qn.as_str().rsplit_once("::")?;
    let owner = Scope {
      qn: Qn::new(owner),
      object: is_scala(qn).then_some(true),
    };
    match self.tables.meta(&owner.qn) {
      Some(_) => owner.declared(qn, self.tables),
      None => Some(vec![self.tables.entry(qn)?.0]),
    }
  }

  /// What `rest`, the names after the first, leads to inside `held`.
  fn inside(&self, held: Vec<&'a Qn>, rest: Option<&str>) -> Vec<&'a Qn> {
    let Some(rest) = rest else {
      return held;
    };
    // `Outer#Inner` is in the class, `Outer.Inner` in the object.
    let in_class = rest.starts_with('#');
    let (name, rest) = split_first(rest.trim_start_matches('#'));
    let held = held.iter().filter_map(|qn| {
      let of = Scope {
        qn: (*qn).clone(),
        object: is_scala(qn).then_some(!in_class),
      };
      self.object_first(rest, |want| self.in_body(&of, name, want, View::Path))
    });
    self.inside(merge(held).unwrap_or_default(), rest)
  }

  /// The packages that `path`, written in an import or a call, can start in,
  /// and the path from there. In Scala it starts at a name that a package of
  /// the file declares, if there is one.
  fn roots<'p>(&self, path: &'p str) -> (Vec<&str>, &'p str) {
    if let Some(path) = path.strip_prefix("_root_.") {
      return (vec![""], path);
    }
    let packages = self.packages.iter().map(String::as_str);
    let packages = packages.filter(|p| self.scala && !p.is_empty());
    (packages.chain([""]).collect(), path)
  }

  /// Whether `qn` is a Scala `package object`.
  fn is_package(&self, qn: &Qn) -> bool {
    let object = self.tables.meta(qn).and_then(|m| m.object.as_deref());
    object.is_some_and(|o| o.package)
  }

  /// What an import of `name` from `path` brings in.
  fn at_path(&self, path: &str, name: &str, want: Want) -> Holds<'a> {
    let (roots, path) = self.roots(path);
    roots.iter().find_map(|root| {
      let scope = &join(root, path);
      let mut named = self.tables.named(last(scope)).iter();
      if named.any(|qn| is_qualified(qn, scope) && self.is_package(qn)) {
        return self.in_package(scope, name, want);
      }
      let held = self.in_object(scope, name, want);
      held.or_else(|| self.in_scope(scope, name, want, Files::All))
    })
  }

  /// What the Scala package `path`, which has a `package object`, holds. What is
  /// in the package comes before what that object inherits.
  fn in_package(&self, path: &str, name: &str, want: Want) -> Holds<'a> {
    let held = self.in_scope(path, name, want, Files::All);
    held.or_else(|| self.in_object(path, name, want))
  }

  /// The path of each of the file's imports. In Scala it can start at a name that
  /// an import above it brings in (`import cats.data` or `import cats._`, and then
  /// `import data.Chain`).
  fn paths(&self) -> Rc<Vec<String>> {
    let asked = (self.file.to_string(), self.packages.clone());
    if let Some(known) = self.lookup.paths.borrow().get(&asked) {
      return known.clone();
    }
    // The imports stand outside of every type.
    let top = Place {
      types: Vec::new(),
      packages: self.packages.clone(),
      ..*self
    };
    let mut paths: Vec<String> = Vec::new();
    for i in self.imports {
      let path = i.raw_path.as_deref().unwrap_or_default();
      let (head, rest) = split_first(path);
      let above = if self.scala { paths.len() } else { 0 };
      let above = || self.imports[..above].iter().zip(&paths).rev();
      // A name imported by itself comes before what a star import brings in.
      let named = above().find(|(o, _)| bound_by(o).is_some_and(|(_, local)| local == head));
      let brings =
        |o: &RawImport, from: &str| is_star(o) && !top.hides(o, head) && top.brings(from, head);
      let star = || above().find(|(o, from)| brings(o, from));
      let start = named.map(|(_, from)| from.clone());
      let start = start.or_else(|| star().map(|(_, from)| join(from, head)));
      paths.push(match start {
        Some(start) => join(&start, rest.unwrap_or_default()),
        None => path.to_string(),
      });
    }
    let paths = Rc::new(paths);
    self.lookup.paths.borrow_mut().insert(asked, paths.clone());
    paths
  }

  /// Whether a star import of `from`, as an import writes it, brings in something
  /// called `name` that a path can start at: a package, an object or a value. An
  /// object may also inherit one, and a value have one, which is found nowhere then.
  fn brings(&self, from: &str, name: &str) -> bool {
    let (roots, from) = self.roots(from);
    let object = |qn: &Qn| self.tables.meta(qn).and_then(|m| m.object.as_deref());
    let objects = self.tables.named(name).iter();
    let objects = objects.filter(|qn| self.is_object(qn) && self.sees(qn));
    let values = |name: &str| {
      let values = self.tables.values(name).iter().map(|(qn, ..)| qn);
      values.filter(|qn| is_scala(qn) && !self.lookup.is_hidden(qn))
    };
    let starts: Vec<&Qn> = objects.chain(values(name)).collect();
    roots.iter().any(|root| {
      let from = join(root, from);
      let path = join(&from, name);
      let has_more = || {
        let mut named = self.tables.named(last(&from)).iter();
        let extends = |qn: &Qn| object(qn).is_some_and(|o| !o.bases.is_empty());
        named.any(|qn| is_qualified(qn, &from) && extends(qn))
          || values(last(&from)).any(|qn| is_qualified(qn, &from))
      };
      let mut packages = self.tables.scala_package(&path).iter();
      packages.any(|qn| !self.lookup.is_hidden(qn))
        || starts.iter().any(|qn| is_qualified(qn, &path))
        || starts.iter().any(|qn| self.is_in_type(qn)) && has_more()
    })
  }

  /// Whether `qn` is declared in a type.
  fn is_in_type(&self, qn: &Qn) -> bool {
    let owner = qn.as_str().rsplit_once("::").map(|(o, _)| Qn::new(o));
    owner.is_some_and(|o| self.tables.meta(&o).is_some())
  }

  /// Whether the star import `i` leaves out `name`, as `import a.{Tax => _, _}`
  /// does, and a rename too.
  fn hides(&self, i: &RawImport, name: &str) -> bool {
    let hides = |o: &RawImport| {
      let (path, hidden) = bound_by(o)?.0.rsplit_once('.')?;
      let braces = o.line == i.line && Some(path) == i.raw_path.as_deref();
      Some(braces && o.local_name.is_some() && hidden == name)
    };
    self.imports.iter().any(|o| hides(o) == Some(true))
  }

  /// What the import `i` of `raw` brings in as `name`; `None` if it binds another
  /// one.
  fn by_import(&self, i: &RawImport, raw: &str, name: &str, want: Want) -> Holds<'a> {
    let (_, local) = bound_by(i)?;
    if local != name {
      return None;
    }
    // A renamed type has another name than the call, which an update could not
    // find again from the type.
    if i.local_name.is_some() && want.is_called() {
      return Some(Vec::new());
    }
    let (path, name) = raw.rsplit_once('.').unwrap_or(("", raw));
    // That of an `inner class`, or of a Scala class without an object, can bring
    // in nothing to call.
    let type_of_name = || self.at_path(path, name, Want::Type);
    let only_type = || type_of_name().is_some_and(|held| !held.is_empty());
    match self.at_path(path, name, want) {
      None if want != Want::Type && only_type() => None,
      held => Some(held.unwrap_or_default()),
    }
  }

  fn by_star(&self, i: &RawImport, path: &str, name: &str, want: Want) -> Holds<'a> {
    match self.hides(i, name) {
      true => None,
      false => self.at_path(path, name, want),
    }
  }

  /// Whether a function of the name called is the one `is` asks for. Another file does
  /// not see a private one of Kotlin.
  fn is_function(&self, is: impl Fn(&Qn) -> bool) -> bool {
    let meta = self.lookup.reexports.callable_meta;
    let is_seen = |f: &Qn| f.file() == self.file || !meta.get(f).is_some_and(|m| m.file_local);
    let mut functions = self.functions.into_iter().flatten().map(|f| f.qn);
    functions
      .any(|f| is(f) && is_seen(f) && can_reach(Some(Lang::Kotlin), f) && !self.lookup.is_hidden(f))
  }

  /// Whether a value called `name` that takes what is wanted is the one `is` asks
  /// for.
  fn is_value(&self, name: &str, want: Want, is: impl Fn(&Qn) -> bool) -> bool {
    let mut values = self.tables.values(name).iter();
    let meant = |(qn, takes_calls, private): &&(Qn, bool, bool)| {
      let is_seen = can_reach(Some(Lang::Kotlin), qn) && (qn.file() == self.file || !private);
      *takes_calls == want.is_called() && is_seen && is(qn) && !self.lookup.is_hidden(qn)
    };
    self.functions.is_some() && values.any(meant)
  }

  /// Whether a Scala path can start at `qn`: an object or what has one beside it,
  /// an enum, a type of Java or Kotlin.
  fn is_object(&self, qn: &Qn) -> bool {
    let is_enum = || self.tables.meta(qn).is_some_and(|m| m.kind == "enum");
    !is_scala(qn) || self.has_object(qn) || is_enum()
  }

  /// Whether a Scala type has an object of its name to call.
  fn has_object(&self, qn: &Qn) -> bool {
    let meta = self.tables.meta(qn);
    meta.is_some_and(|m| m.kind == "case class" || m.object.is_some())
  }

  fn is_inner(&self, qn: &Qn) -> bool {
    self.tables.meta(qn).is_some_and(|m| m.inner)
  }

  /// Whether `qn` is private to what holds it, which a Scala `private[p]` is
  /// not.
  fn is_private(&self, qn: &Qn) -> bool {
    let meta = self.tables.meta(qn);
    meta.is_some_and(|m| m.visible == Visible::Own && m.private_in.is_none())
  }

  /// Whether the type `qn` can be seen from here at all. A private one can in
  /// the type that holds it, a Kotlin companion's also in its class, and a
  /// protected one in what extends that type as well. At the top of a file, a
  /// private one can from that file, in Scala from its package. A Scala
  /// `private[p]` can in the innermost `p` around it.
  fn sees(&self, qn: &Qn) -> bool {
    let (owner, _) = qn.as_str().rsplit_once("::").unwrap_or_default();
    let owner = Qn::new(owner);
    let holds = |t: &Scope| {
      let companion = self.tables.meta(&t.qn).and_then(|m| m.companion.as_deref());
      t.qn == owner || companion.is_some_and(|c| t.holds(c) == owner)
    };
    let is_in = |name: &str| {
      let path = qualified(&owner);
      let mut around = std::iter::successors(Some(&*path), |p| Some(p.rsplit_once('.')?.0));
      let around = around.find(|p| last(p) == name);
      let here = self.types.first().map(|t| qualified(&t.qn));
      let here = here.as_ref().unwrap_or(&self.packages[0]);
      let below = around.and_then(|p| here.strip_prefix(p));
      below.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    // Also by its self type.
    let extends = |t: &Scope| {
      let body = self.lookup.body(t);
      body.classes.iter().any(|(s, _)| holds(s))
    };
    let meta = self.tables.meta(qn);
    let visible = meta.map_or(Visible::All, |m| m.visible);
    let from_here = || match meta.and_then(|m| m.private_in.as_deref()) {
      Some(name) if is_in(name) => true,
      Some(_) if visible != Visible::Heirs => false,
      _ if self.tables.meta(&owner).is_some() => {
        let heir = |t: &Scope| visible == Visible::Heirs && extends(t);
        self.types.iter().any(|t| holds(t) || heir(t))
      }
      _ if is_scala(qn) => self.packages.contains(&qualified(&owner)),
      _ => qn.file() == self.file,
    };
    can_reach(Some(Lang::Kotlin), qn)
      && !self.lookup.is_hidden(qn)
      && (visible == Visible::All || from_here())
  }
}

/// The types that imports of one kind bring in, or none where one of them
/// brings in something else.
fn merge<'a>(held: impl Iterator<Item = Vec<&'a Qn>>) -> Holds<'a> {
  let held: Vec<_> = held.collect();
  match held.iter().any(Vec::is_empty) {
    _ if held.is_empty() => None,
    true => Some(Vec::new()),
    false => Some(held.concat()),
  }
}

fn is_star(i: &RawImport) -> bool {
  matches!(i.kind, ImportKind::Glob | ImportKind::StarFrom)
}

/// The path that the Kotlin or Scala import `i` names and the name it binds.
fn bound_by(i: &RawImport) -> Option<(&str, &str)> {
  let raw = i
    .raw_path
    .as_deref()
    .filter(|_| !is_star(i) && i.kind.is_import())?;
  Some((raw, i.local_name.as_deref().unwrap_or(last(raw))))
}

fn is_scala(qn: &Qn) -> bool {
  Lang::from_path(Path::new(qn.file())) == Some(Lang::Scala)
}

/// A base as written, without its type and value arguments and what follows
/// them: `a.Outer#Inner` of `a.Outer[T]#Inner(1)`.
fn as_path(base: &str) -> String {
  let (mut path, mut depth) = (String::new(), 0);
  for c in base.chars() {
    match c {
      '<' | '[' => depth += 1,
      '>' | ']' => depth -= 1,
      _ if depth > 0 => {}
      '(' | ' ' => break,
      c => path.push(c),
    }
  }
  path
}

/// The first name of a path and the rest, which keeps a `#` in front.
fn split_first(path: &str) -> (&str, Option<&str>) {
  match path.find(['.', '#']) {
    Some(end) => (&path[..end], Some(path[end..].trim_start_matches('.'))),
    None => (path, None),
  }
}

/// The last name of a path.
fn last(path: &str) -> &str {
  path.rsplit('.').next().unwrap_or(path)
}

/// What of `qn` is under its file: `a.b::Box::Deep`.
fn in_its_file(qn: &Qn) -> &str {
  qn.as_str().split_once("::").map_or("", |(_, rest)| rest)
}

/// The qualified name of `qn`, without its file: `a.b.Box.Deep`.
fn qualified(qn: &Qn) -> String {
  in_its_file(qn).replace("::", ".")
}

/// Whether `name` is the qualified name of `qn`.
fn is_qualified(qn: &Qn, name: &str) -> bool {
  let parts = in_its_file(qn).split("::").flat_map(|s| s.split('.'));
  parts.eq(name.split('.'))
}

fn join(scope: &str, path: &str) -> String {
  match (scope, path) {
    ("", p) => p.to_string(),
    (s, "") => s.to_string(),
    (s, p) => format!("{s}.{p}"),
  }
}

/// Whether an import of its file says that `e`, which has no target, is no
/// call of the type `t`: `Path(".")` after `from pathlib import Path` builds no
/// project `Path`.
pub(crate) fn is_ruled_out(e: &CallEdge, t: &Qn, deps: &DepGraph) -> bool {
  let file = deps.root.join(&e.file);
  let binding = e.import.as_deref().or(e.receiver_import.as_deref());
  if let Some(binding) = binding {
    return crate::calls::resolve::names_an_external_import(deps, &file, binding);
  }
  // A name that the function binds is none of the file's imports.
  let lang = Lang::from_path(&file);
  if !has_qualified_names(lang) || e.receiver_local {
    return false;
  }
  let path = e.receiver.iter().map(String::as_str).chain([t.name()]);
  let path = path.collect::<Vec<_>>().join(".");
  let (head, rest) = split_first(&path);
  let is = qualified(t);
  let imports = deps.imports.get(&file).into_iter().flatten();
  let mut named = imports
    .filter_map(bound_by)
    .filter(|(_, local)| *local == head)
    .map(|(raw, _)| {
      let path = join(raw.trim_start_matches("_root_."), rest.unwrap_or(""));
      // A Scala path can start in the file's package.
      let relative = lang == Some(Lang::Scala) && is.ends_with(&format!(".{path}"));
      is == path || relative
    })
    .peekable();
  named.peek().is_some() && !named.any(|is_it| is_it)
}
