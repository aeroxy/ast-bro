//! What a call without a receiver, on `self` or on `super` reaches in its own file (#380,
//! #168).
//!
//! The scopes around the caller count from the inside out, and a class among them has what it
//! inherits in the file. Nothing here depends on another file, so the update keeps such a
//! match, and asks here whether an edge is one.

use crate::calls::graph::{type_key, CallEdge, CallKindCompat, CallableMeta, Qn, TypeMeta};
use crate::calls::receiver::{interfaces_have_bodies, TypeTables, WALK_CAP};
use crate::calls::resolve::{
  admits_by_method_rule, admits_on_object, bare_call_reaches_methods, is_on_base, qn_lang, scope_of,
};
use crate::core::{strip_type_arguments, ReceiverScope};
use crate::deps::resolver::Lang;
use std::collections::{HashMap, HashSet};

/// A call without a receiver, on `self` or on `super`.
pub(crate) struct OwnCall<'a> {
  pub lang: Option<Lang>,
  pub source: &'a Qn,
  pub name: &'a str,
  pub kind: CallKindCompat,
  pub receiver: Option<&'a str>,
  /// `CallEdge::through_path`, as `self::parse()` and `Self::parse()` are in Rust.
  pub through_path: bool,
  /// Whether `self` has a type, as where the function gives it another value it has none.
  pub is_typed: bool,
  /// The types whose members it sees before the scopes around it (`RawEdge::nesting`).
  pub nesting: &'a [String],
  /// `ReceiverScope::Header`.
  pub in_header: bool,
}

/// Which of the types that a class extends count for a call in it.
enum Bases {
  None,
  /// As far as the file has every one on the way, as one of another file can come before.
  Known,
  All,
}

impl<'a> OwnCall<'a> {
  pub(crate) fn of(e: &'a CallEdge, name: &'a str) -> Self {
    OwnCall {
      lang: Lang::from_path(&e.file),
      source: &e.source,
      name,
      kind: e.kind,
      receiver: e.receiver.as_deref(),
      through_path: e.through_path,
      is_typed: e.receiver_type.is_some(),
      nesting: &e.nesting,
      in_header: e.receiver_scope == ReceiverScope::Header,
    }
  }

  /// The function or method it reaches, of those the file defines (`is_defined`), or for `new
  /// Item()` the constructor. One in no scope around the call is it only as the file's one
  /// function of the name (`only`), which an import or a `use` can bring in.
  pub(crate) fn target<'q>(
    &self,
    types: &TypeTables,
    callable_meta: &HashMap<Qn, CallableMeta>,
    is_defined: impl Fn(&str) -> bool,
    only: impl Fn(Callable) -> Option<&'q Qn>,
  ) -> Option<Qn> {
    let of_module = self.receiver == Some("self") && self.through_path;
    let receiver = self.receiver.filter(|_| !of_module);
    let is_method = admits_on_object(self.lang, None, |_| false);
    // C++ builds an object by a plain call too: `Item(1)`.
    let builds = self.kind == CallKindCompat::Construct || self.lang == Some(Lang::Cpp);
    let builds = builds && receiver.is_none();
    let holds = |scope: &str| {
      let qn = Qn::new(format!("{scope}::{}", self.name));
      // No `hash` of a `namespace hash`.
      let is_type = || types.meta(&qn).is_some();
      let constructor = Qn::new(format!("{qn}::{}", self.name));
      if builds && is_defined(constructor.as_str()) && is_type() {
        return Some(constructor);
      }
      let meta = callable_meta.get(&qn);
      let is_one = is_defined(qn.as_str())
        && admits_by_method_rule(self.lang, receiver, meta)
        && (receiver.is_none() || is_method(&qn, meta));
      is_one.then_some(qn)
    };
    let has = |scope: &str| {
      // In C++ what an unnamed namespace has is in the scope around it too.
      let unnamed = || holds(&format!("{scope}::?"));
      let is_cpp = self.lang == Some(Lang::Cpp);
      holds(scope).or_else(|| is_cpp.then(unnamed).flatten())
    };
    if self.is_on_base() {
      let class = types.class_around(self.source)?;
      return self.known_member(class.as_str(), types, &has);
    }
    // What a C++ class only declares stands outside of it too: `void Env::close() { … }`.
    let outside = |class: &str| {
      let (class, mut around) = (Qn::new(class), class);
      let scopes = std::iter::from_fn(|| {
        (around, _) = around.rsplit_once("::")?;
        Some(Qn::new(format!("{around}::{}", self.name)))
      });
      let is_its = |qn: &Qn| {
        let meta = callable_meta.get(qn).filter(|_| is_defined(qn.as_str()));
        let mut classes = meta.iter().flat_map(|m| &m.classes);
        classes.any(|ty| type_in_file(qn, ty, types).as_ref() == Some(&class))
      };
      scopes.filter(|_| self.lang == Some(Lang::Cpp)).find(is_its)
    };
    let named = self.nesting.iter();
    for ty in named.filter_map(|ty| type_in_file(self.source, ty, types)) {
      let found = self.member(ty.as_str(), types, &|scope: &str| {
        outside(scope).or_else(|| has(scope))
      })?;
      if found.is_some() {
        return found;
      }
    }
    // `this` in `fun Foo.bar()` is no class around it, but it has the other extensions, and
    // in C++'s `int Foo::bar()` the other members.
    let is_extension = |qn: &Qn| {
      let meta = callable_meta.get(qn);
      meta.is_some_and(|m| m.extension || m.cpp_member)
    };
    let is_extended = !self.nesting.is_empty() || is_extension(self.source);
    let is_extended = receiver.is_some() && is_extended;
    let class = types.meta(self.source).filter(|_| receiver.is_some());
    let mut scope = match class {
      // `this` of what a class runs itself (`static { this.init(); }`).
      Some(_) => Some(self.source.as_str()),
      None => Some(scope_of(self.source, types, callable_meta)),
    };
    let header = scope.filter(|_| self.in_header);
    while let Some(here) = scope {
      let found = match self.bases(receiver) {
        _ if header == Some(here) => of_companion(&self.lineage(here, types), &has),
        Bases::None => has(here),
        Bases::Known => self.known_member(here, types, &has),
        Bases::All => self.member(here, types, &has)?,
      };
      let found = found.filter(|qn| !is_extended || is_extension(qn));
      if found.is_some() || receiver.is_some() && !is_extended {
        return found;
      }
      scope = here.rsplit_once("::").map(|(around, _)| around);
    }
    let constructor = only(Callable::Constructor).filter(|_| builds);
    let only = constructor.or_else(|| only(Callable::Function));
    only.filter(|_| receiver.is_none()).cloned()
  }

  /// Where `self` has a type, pass B finds what other files' types give it
  /// (`receiver::narrow`).
  fn bases(&self, receiver: Option<&str>) -> Bases {
    match (self.lang, receiver) {
      (lang, None) if bare_call_reaches_methods(lang) => Bases::All,
      (_, None) => Bases::None,
      (Some(Lang::Python), Some("cls")) => Bases::All,
      (Some(Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript), _) => {
        match self.is_typed {
          true => Bases::Known,
          false => Bases::None,
        }
      }
      (Some(Lang::Rust), _) if !self.through_path => Bases::None,
      _ => Bases::All,
    }
  }

  fn is_on_base(&self) -> bool {
    is_on_base(self.lang, self.receiver, self.source)
  }

  /// What the scope `class` has by `has`, itself or from a type of its file that it extends,
  /// and last from the companions of those in Kotlin. A class comes before an interface, and
  /// there is no answer where that may be one of another file.
  fn member(
    &self,
    class: &str,
    types: &TypeTables,
    has: &impl Fn(&str) -> Option<Qn>,
  ) -> Option<Option<Qn>> {
    let own = has(class);
    if own.is_some() {
      return Some(own);
    }
    let all = self.lineage(class, types);
    let is_interface = |ty: &&(Qn, &TypeMeta, bool)| ty.1.kind == "interface";
    let (interfaces, classes): (Vec<_>, Vec<_>) = all.iter().partition(is_interface);
    let found = classes.iter().find_map(|(class, ..)| has(class.as_str()));
    if found.is_some() {
      return Some(found);
    }
    let found = interfaces.iter().find_map(|(ty, ..)| has(ty.as_str()));
    if found.is_some() {
      let is_known = classes.iter().all(|(.., has_all)| *has_all);
      return is_known.then_some(found);
    }
    Some(of_companion(&all, has))
  }

  /// [`Self::member`] for [`Bases::Known`]. An interface has a method to call in few
  /// languages, and a call on `super` is none of the class itself.
  fn known_member(
    &self,
    class: &str,
    types: &TypeTables,
    has: &impl Fn(&str) -> Option<Qn>,
  ) -> Option<Qn> {
    let own = has(class).filter(|_| !self.is_on_base());
    if own.is_some() {
      return own;
    }
    let mut of_interface = None;
    for (qn, meta, has_all) in self.lineage(class, types) {
      let found = has(qn.as_str()).filter(|_| qn.as_str() != class);
      if meta.kind != "interface" && found.is_some() {
        return found;
      }
      if !has_all {
        return None;
      }
      of_interface = of_interface.or(found);
    }
    of_interface.filter(|_| interfaces_have_bodies(self.lang))
  }

  /// The type `class` and those of its file that it extends, in the order in which their
  /// methods count, each with whether the file has all of its bases. Of several bases the
  /// first one written comes before the others, and in Scala and Ruby the last one. What two
  /// of them extend comes after both.
  fn lineage<'t>(&self, class: &str, types: &'t TypeTables) -> Vec<(Qn, &'t TypeMeta, bool)> {
    // Each type behind the ones that it extends.
    let (mut order, mut seen) = (Vec::new(), HashSet::new());
    let (mut all_bases, mut is_shared) = (HashMap::new(), false);
    let mut rest = vec![(Qn::new(class), 0, None)];
    while let Some((class, depth, has_all)) = rest.pop() {
      let Some(meta) = types.meta(&class) else {
        continue;
      };
      if let Some(has_all) = has_all {
        order.push((class, meta, has_all));
        continue;
      }
      if depth == WALK_CAP || !seen.insert(class.clone()) {
        is_shared = true;
        continue;
      }
      // `self: Other =>` of a Scala trait is no base.
      let others = meta.self_types.iter().filter(|_| !self.is_on_base());
      let written: Vec<&String> = meta.bases.iter().chain(others).collect();
      let bases = written.iter();
      let bases = bases.filter_map(|base| type_in_file(&class, base, types));
      let bases: Vec<Qn> = bases.collect();
      let has_all = depth + 1 < WALK_CAP && bases.len() == written.len();
      all_bases.insert(class.clone(), bases.clone());
      rest.push((class, depth, Some(has_all)));
      let first = rest.len();
      rest.extend(bases.into_iter().map(|base| (base, depth + 1, None)));
      if matches!(self.lang, Some(Lang::Scala | Lang::Ruby)) {
        rest[first..].reverse();
      }
    }
    if is_shared && self.lang == Some(Lang::Python) {
      let classes: Vec<&Qn> = order.iter().map(|(class, ..)| class).collect();
      if let Some(names) = python_order(&classes, &all_bases) {
        order.sort_by_key(|(class, ..)| names.iter().position(|n| n == class));
        return order;
      }
    }
    order.reverse();
    order
  }
}

/// The order in which Python looks for a method (C3) from the last of `classes`, each of which
/// stands behind its `bases`: before these, and in the order in which each class names them.
fn python_order(classes: &[&Qn], bases: &HashMap<Qn, Vec<Qn>>) -> Option<Vec<Qn>> {
  let mut orders: HashMap<&Qn, Vec<&Qn>> = HashMap::new();
  for class in classes {
    let bases = &bases[*class];
    let of_base = |base| orders.get(base).cloned().unwrap_or_default();
    let mut rest: Vec<Vec<&Qn>> = bases.iter().map(of_base).collect();
    rest.push(bases.iter().collect());
    let mut order = vec![*class];
    loop {
      rest.retain(|list| !list.is_empty());
      if rest.is_empty() {
        break;
      }
      let is_free = |next: &&Qn| rest.iter().all(|list| !list[1..].contains(next));
      let next = rest.iter().map(|list| list[0]).find(is_free)?;
      for list in rest.iter_mut().filter(|list| list[0] == next) {
        list.remove(0);
      }
      order.push(next);
    }
    orders.insert(class, order);
  }
  let order = orders.remove(classes.last()?)?;
  Some(order.into_iter().cloned().collect())
}

/// What the Kotlin companion of one of the types `lineage` has.
fn of_companion(
  lineage: &[(Qn, &TypeMeta, bool)],
  has: &impl Fn(&str) -> Option<Qn>,
) -> Option<Qn> {
  lineage.iter().find_map(|(class, meta, _)| {
    let name = meta.companion.as_ref()?;
    has(&format!("{class}::{name}"))
  })
}

/// The type that `written` is for the type `from`, if its file has it: the nearest `Base`, or
/// `Outer::Base` for `Outer.Base`, in a scope around it, and for `::Base` or `\Base` the file's.
fn type_in_file(from: &Qn, written: &str, types: &TypeTables) -> Option<Qn> {
  let path = strip_type_arguments(written);
  let parts = path.split(['.', ':', '\\', '#']).map(str::trim);
  let mut parts: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
  parts.pop();
  let name = type_key(qn_lang(from), written);
  parts.push(&name);
  let path = parts.join("::");
  let is_rooted = written.starts_with(['\\', ':']);
  let mut scope = from.as_str();
  while let Some((around, _)) = scope.rsplit_once("::") {
    scope = around;
    if is_rooted && scope != from.file() {
      continue;
    }
    let unnamed = (qn_lang(from) == Some(Lang::Cpp)).then(|| format!("{scope}::?::{path}"));
    let found = std::iter::once(format!("{scope}::{path}")).chain(unnamed);
    let is_type = |found: &Qn| found != from && types.meta(found).is_some();
    if let Some(found) = found.map(Qn::new).find(is_type) {
      return Some(found);
    }
  }
  None
}

/// What a call in no scope of its name can be.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Callable {
  Function,
  Constructor,
}

/// The one of `callable` among `all`, the definitions of a name in a file, if it has one only.
pub(crate) fn only_one<'q>(
  all: impl IntoIterator<Item = &'q Qn>,
  callable: Callable,
  callable_meta: &HashMap<Qn, CallableMeta>,
) -> Option<&'q Qn> {
  let is_one = |q: &&Qn| match (callable, callable_meta.get(*q)) {
    (Callable::Function, None) => true,
    (Callable::Function, Some(m)) => m.kind == "function" && !m.cpp_member,
    (Callable::Constructor, meta) => meta.is_some_and(|m| m.kind == "ctor"),
  };
  let mut found = all.into_iter().filter(is_one);
  let first = found.next()?;
  found.all(|q| q == first).then_some(first)
}
