use crate::core::{CallKind, CallSite, Declaration, DeclarationKind, ParseResult, ReceiverScope};
use ast_grep_core::{Doc, Node};
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::Path;
use std::rc::Rc;

pub trait LanguageAdapter {
  fn language_name(&self) -> &'static str;

  /// Parses the file content, using an initial root Node parsed by ast_grep
  fn parse<'a, D: Doc>(&self, path: &Path, source: &[u8], root: Node<'a, D>) -> ParseResult;
}

/// The parse errors of a tree. Only the parts that hold one are visited,
/// which in most files is none. A lone skipped token is an `ERROR` node that
/// `has_error` is false for, so the node itself is asked first.
pub fn count_parse_errors(root: tree_sitter::Node) -> usize {
  let mut total = 0;
  let mut cursor = root.walk();
  let mut stack = vec![root];
  while let Some(n) = stack.pop() {
    total += usize::from(n.is_error() || n.is_missing());
    if n.has_error() {
      stack.extend(n.children(&mut cursor));
    }
  }
  total
}

/// Visit `root` and every node below it in source order, entering a node's
/// children only when `visit` returns `true`. It keeps its own stack rather
/// than recursing: the call-site walks used one call frame per syntax level,
/// and a few thousand nested calls or chained `+` in one expression
/// overflowed a walker thread's 2 MiB stack and aborted the process (#161).
/// Asking a node for its children allocates, so a leaf is not asked.
pub fn walk_preorder<'r, D: Doc>(root: &Node<'r, D>, mut visit: impl FnMut(&Node<'r, D>) -> bool) {
  let mut stack = vec![root.clone()];
  while let Some(node) = stack.pop() {
    if visit(&node) && !node.is_leaf() {
      let first = stack.len();
      stack.extend(node.children());
      stack[first..].reverse();
    }
  }
}

/// The types the syntax gives the names a function binds, for
/// `CallSite::receiver_type` (#277). A name is keyed as a call's receiver
/// is written (`x`, `self`, `this.b`). A name bound twice in one scope,
/// with another type or with none, has no type: a reassignment may hold
/// anything. A closure's parameters bind in the closure's lines only, so
/// `|a, b|` in a sort does not hide the type of a parameter `a` from the
/// calls around it; a call on a line that both see has no type.
#[derive(Default)]
pub struct ReceiverTypes {
  outer: HashMap<String, Option<String>>,
  /// What closures bind, by name: the type, and the closure's lines.
  scoped: HashMap<String, Vec<(Option<String>, Lines)>>,
}

/// The lines of a node, from 1.
type Lines = RangeInclusive<u32>;

fn lines_of<D: Doc>(node: &Node<'_, D>) -> Lines {
  // An indented Scala block reaches to the next token.
  let text = node.text();
  let blank = text[text.trim_end().len()..].matches('\n').count();
  let last = node.end_pos().line() - blank;
  node.start_pos().line() as u32 + 1..=last as u32 + 1
}

impl ReceiverTypes {
  /// Record that `name` is bound in the function, of type `ty` when the
  /// syntax states one: a parameter, a local, a field (`self.f`) or the
  /// enclosing type (`this`). A name bound twice with another type, or
  /// with none, has none.
  pub fn bind(&mut self, name: &str, ty: Option<String>) {
    use std::collections::hash_map::Entry;
    match self.outer.entry(name.to_string()) {
      Entry::Vacant(v) => {
        v.insert(ty);
      }
      Entry::Occupied(mut o) => {
        if *o.get() != ty {
          o.insert(None);
        }
      }
    }
  }

  /// Record that a closure written over `node`'s lines binds `name`.
  pub fn bind_in<D: Doc>(&mut self, node: &Node<'_, D>, name: &str, ty: Option<String>) {
    self.bind_on(lines_of(node), name, ty);
  }

  fn bind_on(&mut self, lines: Lines, name: &str, ty: Option<String>) {
    let bound = self.scoped.entry(name.to_string()).or_default();
    bound.push((ty, lines));
  }

  /// Take in what the function `node`, nested in this one, binds. Its names are
  /// its own, on its lines.
  pub fn nest<D: Doc>(&mut self, node: &Node<'_, D>, inner: ReceiverTypes) {
    for (name, ty) in inner.outer {
      self.bind_in(node, &name, ty);
    }
    for (name, mut bound) in inner.scoped {
      self.scoped.entry(name).or_default().append(&mut bound);
    }
  }

  /// Forget each type whose first name (`mod` of `mod.Foo`) is one of `names`:
  /// what a function declares in its own body (a class written in a test). The
  /// call graph does not hold it, so a receiver of one would read as a type
  /// outside the project.
  pub fn forget_heads(&mut self, names: &[String]) {
    let names: std::collections::HashSet<&str> = names.iter().map(String::as_str).collect();
    let is_one = |t: &str| names.contains(t.split('.').next().unwrap_or(t));
    let scoped = self.scoped.values_mut().flatten().map(|(ty, _)| ty);
    for ty in self.outer.values_mut().chain(scoped) {
      if ty.as_deref().is_some_and(is_one) {
        *ty = None;
      }
    }
  }

  /// The names bound in the function's own scope.
  pub fn names(&self) -> impl Iterator<Item = &str> {
    self.outer.keys().map(String::as_str)
  }

  /// The names bound in the function's own scope and in its closures (a
  /// callback's parameters).
  pub fn all_names(&self) -> impl Iterator<Item = &str> {
    self.names().chain(self.scoped.keys().map(String::as_str))
  }

  /// The type of `name` in the function's own scope, when exactly one
  /// type is known for it.
  pub fn get(&self, name: &str) -> Option<&str> {
    self.outer.get(name).and_then(|t| t.as_deref())
  }

  /// What the closures on `line` bind as `name`, with the lines of each.
  fn covering(&self, name: &str, line: u32) -> impl Iterator<Item = &(Option<String>, Lines)> {
    let bound = self.scoped.get(name).into_iter().flatten();
    bound.filter(move |(_, lines)| lines.contains(&line))
  }

  /// The type of `name` on `line`: that of the innermost closure around it which
  /// binds the name, else the function's. On the first and the last line of one
  /// a call can stand outside of it, so the types have to agree there. The field
  /// of an object (`self.f`) has its type only where no closure further in binds
  /// the object again.
  fn get_at(&self, name: &str, line: u32) -> Option<&str> {
    let width = |lines: &Lines| lines.end() - lines.start();
    let (mut around, mut within, mut at_edge) = (None, u32::MAX, None);
    for (ty, lines) in self.covering(name, line) {
      if [*lines.start(), *lines.end()].contains(&line) {
        let ty = ty.as_deref()?;
        if at_edge.is_some_and(|other| other != ty) {
          return None;
        }
        at_edge = Some(ty);
      } else if width(lines) <= within {
        (around, within) = (Some(ty.as_deref()), width(lines));
      }
    }
    let object = name.split_once('.').map(|(object, _)| object);
    let is_again = |object| self.covering(object, line).any(|(_, l)| width(l) < within);
    if at_edge.is_none() && object.is_some_and(is_again) {
      return None;
    }
    let of_function = || self.outer.contains_key(name).then(|| self.get(name));
    match (around.or_else(of_function), at_edge) {
      (Some(around), Some(at_edge)) => around.filter(|ty| *ty == at_edge),
      (around, at_edge) => around.flatten().or(at_edge),
    }
  }

  /// Whether the function binds `name` on `line`, with a type or not.
  fn binds_at(&self, name: &str, line: u32) -> bool {
    self.outer.contains_key(name) || self.covering(name, line).next().is_some()
  }

  /// Fill `receiver_type` of each call whose receiver is a name with a
  /// known type, and `receiver_local` of each call whose receiver is a name
  /// the function binds, or whose callee is when it has no receiver. A path
  /// (`json::parse()`, `T::parse()`) is no value, whatever a local is
  /// called, so it takes no type. The `self` of `self::parse()` is a module.
  pub fn fill<'c>(&self, calls: impl IntoIterator<Item = &'c mut CallSite>) {
    for cs in calls {
      let head = cs.receiver.as_deref().unwrap_or(&cs.name);
      let is_module = cs.through_path && head == "self";
      cs.receiver_local |= !is_module && self.binds_at(head, cs.line);
      if !cs.through_path {
        cs.receiver_type = cs
          .receiver
          .as_deref()
          .and_then(|r| self.get_at(r, cs.line))
          .map(str::to_string);
      }
    }
  }
}

/// What a name stands for where a call uses it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bound {
  /// A value, whatever function of the project has its name.
  Value,
  /// A function or a class that is declared around the call, which the graph does not
  /// hold.
  Inner,
  /// A declaration of the file or what an import gave, which the resolver looks up.
  Open,
  /// A whole module that an import gave, which the resolver looks up, and its parts too.
  Module,
}

/// What the top of a file binds.
pub type FileNames = Rc<HashMap<String, Bound>>;

/// What the code around a call binds itself, by name: where each binding holds, the
/// innermost last. Asked in the order of the source.
#[derive(Default)]
pub struct OwnNames {
  file: FileNames,
  bound: HashMap<String, Vec<(Bytes, Bound)>>,
  /// The functions around, the innermost last.
  functions: Vec<Bytes>,
}

type Bytes = std::ops::Range<usize>;

impl OwnNames {
  pub fn of_file(file: FileNames) -> Self {
    OwnNames {
      file,
      ..Self::default()
    }
  }

  /// Notes that `name` is bound in the bytes `holds`.
  pub fn bind(&mut self, name: &str, holds: Bytes, bound: Bound) {
    let all = self.bound.entry(name.to_string()).or_default();
    all.push((holds, bound));
  }

  /// Notes that an assignment at the byte `at` gives another value to `name`, where
  /// anything here binds it.
  pub fn assign(&mut self, name: &str, at: usize, bound: Bound) {
    if self.at(name, at).is_none() {
      return;
    }
    match self.bound.get_mut(name).and_then(|all| all.last_mut()) {
      Some((_, last)) => *last = bound,
      None => self.bind(name, 0..usize::MAX, bound),
    }
  }

  /// Notes that a function has the bytes `holds`.
  pub fn enter_function(&mut self, holds: Bytes) {
    self.functions.push(holds);
  }

  /// The innermost function around the byte `at`, or everything.
  pub fn function_at(&mut self, at: usize) -> Bytes {
    while self.functions.last().is_some_and(|f| f.end <= at) {
      self.functions.pop();
    }
    self.functions.last().cloned().unwrap_or(0..usize::MAX)
  }

  /// What `name` stands for at the byte `at`, if anything here binds it.
  pub fn at(&mut self, name: &str, at: usize) -> Option<Bound> {
    let here = self.bound.get_mut(name).and_then(|all| {
      while all.last().is_some_and(|(holds, _)| holds.end <= at) {
        all.pop();
      }
      all.last().map(|(_, bound)| *bound)
    });
    here.or_else(|| self.file.get(name).copied())
  }

  /// The call `cs`, which starts at the byte `at`, with [`ReceiverScope::Own`] where it
  /// calls a value of these, and `None` where it calls a function or a class that the
  /// graph does not hold.
  pub fn mark(&mut self, mut cs: CallSite, at: usize) -> Option<CallSite> {
    let bound = match cs.receiver {
      None => self.at(&cs.name, at),
      Some(_) => None,
    };
    if bound == Some(Bound::Value) {
      cs.receiver_scope = ReceiverScope::Own;
    }
    (bound != Some(Bound::Inner)).then_some(cs)
  }

  /// What holds in all of the bytes `file`, for [`OwnNames::of_file`].
  pub fn into_file(self, file: Bytes) -> FileNames {
    let holds_all =
      |(holds, _): &&(Bytes, Bound)| holds.start <= file.start && file.end <= holds.end;
    let last = |(name, all): (String, Vec<(Bytes, Bound)>)| {
      let bound = all.iter().rev().find(holds_all)?.1;
      Some((name, bound))
    };
    Rc::new(self.bound.into_iter().filter_map(last).collect())
  }
}

/// Notes the calls of what the function around them is `given`, its parameters by name
/// ([`ReceiverScope::Own`]).
pub fn mark_given(calls: &mut [CallSite], given: &HashSet<String>) {
  for cs in calls {
    if cs.receiver.is_none() && cs.kind == CallKind::Call && given.contains(&cs.name) {
      cs.receiver_scope = ReceiverScope::Own;
    }
  }
}

/// Notes the calls in the header of a class ([`ReceiverScope::Header`]).
pub fn mark_header(calls: &mut [CallSite]) {
  let is_plain = |cs: &CallSite| cs.receiver.is_none() && cs.receiver_scope == ReceiverScope::None;
  for cs in calls.iter_mut().filter(|cs| is_plain(cs)) {
    cs.receiver_scope = ReceiverScope::Header;
  }
}

/// Notes on each call whether the function itself binds the first name of it
/// (`CallSite::receiver_local`): `Tax` of `Tax(1)`, `config` of
/// `config.Item()`. `bound` are the names it binds, with `*` for a star import.
pub fn mark_own_names(calls: &mut [CallSite], bound: &HashSet<String>) {
  for cs in calls {
    cs.receiver_local |= bound.contains(cs.first_name());
    if bound.contains("*") && cs.receiver_scope == ReceiverScope::None {
      cs.receiver_scope = ReceiverScope::Implicit;
    }
  }
}

/// The calls in the statements of the file `root` that stand in none of its
/// declarations `declared` (#345), as `read` finds them in each.
pub fn loose_calls<'a, D: Doc>(
  root: &Node<'a, D>,
  declared: &[Declaration],
  read: impl Fn(&Node<'a, D>, &mut Vec<CallSite>),
) -> Vec<CallSite> {
  let mut out = Vec::new();
  for part in loose(root, declared) {
    let mut calls = Vec::new();
    read(&part, &mut calls);
    // What the parser could not read can give a whole head as a name. Kotlin has names with
    // blanks in backticks.
    calls.retain(|c| c.name.starts_with('`') || !c.name.contains(char::is_whitespace));
    out.append(&mut calls);
  }
  out
}

/// The outermost nodes in `root`, a file or the body of a type, that hold none of its
/// declarations `declared` and stand in none.
pub fn loose<'a, D: Doc>(root: &Node<'a, D>, declared: &[Declaration]) -> Vec<Node<'a, D>> {
  // What stands in a package beside its declarations is the file's. A Ruby module
  // runs its own.
  fn ranges_of(declared: &[Declaration], out: &mut Vec<(usize, usize)>) {
    for d in declared {
      let is_package = d.kind == DeclarationKind::Namespace;
      match is_package && d.native_kind.as_deref() != Some("module") {
        true => ranges_of(&d.children, out),
        false => out.push((d.start_byte, d.end_byte)),
      }
    }
  }
  let mut ranges = Vec::new();
  ranges_of(declared, &mut ranges);
  ranges.sort_unstable();
  let push_parts = |node: &Node<'a, D>, stack: &mut Vec<Node<'a, D>>| {
    let parts = children_through_conditionals(node).into_iter().rev();
    stack.extend(parts.filter(|c| !c.kind().contains("comment")));
  };
  let mut out = Vec::new();
  let mut stack = Vec::new();
  push_parts(root, &mut stack);
  while let Some(node) = stack.pop() {
    let (start, end) = (node.range().start, node.range().end);
    let after = ranges.partition_point(|r| r.0 <= start);
    let is_declared = ranges[..after].last().is_some_and(|r| end <= r.1);
    let next = ranges.partition_point(|r| r.0 < start);
    let holds_one = ranges.get(next).is_some_and(|r| r.1 <= end);
    if is_declared {
      continue;
    }
    match holds_one {
      true => push_parts(&node, &mut stack),
      false => out.push(node),
    }
  }
  out
}

/// What of the callable `node` makes calls: its `body`, and before it the
/// children of the kind `outside`, which hold the defaults of its parameters
/// (#333) or what a constructor gives to its base. All of `node` where it has no
/// body.
pub fn calling_parts<'a, D: Doc>(
  node: &Node<'a, D>,
  body: Option<Node<'a, D>>,
  outside: &str,
) -> Vec<Node<'a, D>> {
  let Some(body) = body else {
    return vec![node.clone()];
  };
  let outside = node.children().filter(|c| c.kind() == outside);
  outside.chain([body]).collect()
}

/// The functions and classes a body declares that are around the node its walk
/// is at, innermost last. None is a declaration of its own, so their calls are
/// the body's. What they bind is theirs: names, and the object that is `this`.
#[derive(Default)]
pub struct Around {
  scopes: Vec<Scope>,
  names: ReceiverTypes,
  /// The parameters that a call can mean; see [`mark_given`].
  given: ReceiverTypes,
}

struct Scope {
  end: usize,
  lines: Lines,
  object: Option<Object>,
}

/// An object as the methods of a local class see it: what they call it, and the
/// names of all its methods.
pub type Object = (&'static str, Rc<HashSet<String>>);

impl Around {
  /// The walk has come to `node`: it has left each scope that ends before it.
  pub fn reach<D: Doc>(&mut self, node: &Node<'_, D>) {
    let at = node.range().start;
    while self.scopes.last().is_some_and(|s| s.end <= at) {
      self.scopes.pop();
    }
  }

  /// The walk goes into `node`, which has an `object` of its own unless it is a
  /// function that sees the one around it.
  pub fn enter<D: Doc>(&mut self, node: &Node<'_, D>, object: Option<Object>) {
    self.scopes.push(Scope {
      end: node.range().end,
      lines: lines_of(node),
      object,
    });
  }

  /// Whether the walk is in an object that is not the body's.
  pub fn is_in_object(&self) -> bool {
    self.scopes.iter().any(|s| s.object.is_some())
  }

  /// `name` is bound in the scope the walk is in.
  pub fn bind(&mut self, name: &str) {
    match self.scopes.last() {
      Some(scope) => self.names.bind_on(scope.lines.clone(), name, None),
      None => self.names.bind(name, None),
    }
  }

  /// The function the walk is in is given `name`.
  pub fn give(&mut self, name: &str) {
    if let Some(scope) = self.scopes.last() {
      self.given.bind_on(scope.lines.clone(), name, None);
    }
  }

  /// The call `cs` of the scope the walk is in, as one of the declaration
  /// around the body. There `this` is another object, so the receiver becomes
  /// `(this)`, and `super` of a local class `(super)`. A call of a method that a local class has itself stays within
  /// the body, and is none to record. `bare` says that a call without a
  /// receiver can be one of a method.
  pub fn settle(&self, mut cs: CallSite, bare: bool) -> Option<CallSite> {
    let mut objects = self.scopes.iter().rev().filter_map(|s| s.object.as_ref());
    let has = |(_, methods): &Object| methods.contains(&cs.name);
    match cs.receiver.as_deref() {
      None if bare && cs.kind == CallKind::Call && objects.any(has) => return None,
      None => {}
      Some("super") if objects.next().is_some() => cs.receiver = Some("(super)".to_string()),
      Some(receiver) => match objects.find(|(name, _)| *name == receiver) {
        Some(object) if has(object) => return None,
        Some((name, _)) => cs.receiver = Some(format!("({name})")),
        None => {}
      },
    }
    Some(cs)
  }

  /// Notes on each call whether its first name is bound around it, as
  /// [`mark_own_names`] and [`mark_given`] do.
  pub fn mark(&self, calls: &mut [CallSite]) {
    for cs in calls {
      let is_plain = cs.receiver.is_none() && cs.kind == CallKind::Call;
      if is_plain && self.given.binds_at(&cs.name, cs.line) {
        cs.receiver_scope = ReceiverScope::Own;
        continue;
      }
      cs.receiver_local |= self.names.binds_at(cs.first_name(), cs.line);
      if self.names.binds_at("*", cs.line) {
        cs.receiver_scope = ReceiverScope::Implicit;
      }
    }
  }
}

/// Visits a C-family body in preorder, applying literal preprocessor rules.
///
/// An arm with a literal zero or `false` condition is skipped. A literal C#
/// `true` condition excludes the following alternatives.
pub fn walk_preorder_built<'r, D: Doc>(
  root: &Node<'r, D>,
  mut visit: impl FnMut(&Node<'r, D>) -> bool,
) {
  let mut stack = vec![root.clone()];
  while let Some(node) = stack.pop() {
    if is_switched_off(&node) {
      stack.extend(node.field("alternative"));
    } else if visit(&node) && !node.is_leaf() {
      let first = stack.len();
      if let Some(alternative) = unreachable_alternative(&node) {
        stack.extend(
          node
            .children()
            .filter(|child| child.node_id() != alternative.node_id()),
        );
      } else {
        stack.extend(node.children());
      }
      stack[first..].reverse();
    }
  }
}

/// Whether `node` is an `#if` or `#elif` whose condition is a constant false:
/// `0` in any spelling an integer literal allows (`0L`, `0x0`, `(0)`), or
/// `false`. That is the idiom for code switched off, never built; a condition
/// that names a macro may hold either way, and is read as live.
pub fn is_switched_off<'r, D: Doc>(node: &Node<'r, D>) -> bool {
  if !matches!(node.kind().as_ref(), "preproc_if" | "preproc_elif") {
    return false;
  }
  let Some(condition) = node.field("condition") else {
    return false;
  };
  let text = condition.text();
  let mut t = text.trim();
  while let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
    t = inner.trim();
  }
  if t == "false" {
    return true;
  }
  let digits = t.trim_end_matches(['u', 'U', 'l', 'L']);
  let digits = ["0x", "0X", "0b", "0B"]
    .iter()
    .find_map(|prefix| digits.strip_prefix(prefix))
    .unwrap_or(digits);
  // A leading digit makes it a number: `'0'` is a character constant, and
  // not zero. After it, `'` is a digit separator (`0'0`).
  digits.starts_with('0') && digits.chars().all(|c| c == '0' || c == '\'')
}

fn unreachable_alternative<'r, D: Doc>(node: &Node<'r, D>) -> Option<Node<'r, D>> {
  let alternative = node.field("alternative")?;
  (matches!(node.kind().as_ref(), "preproc_if" | "preproc_elif")
    && has_literal_true_condition(node))
  .then_some(alternative)
}

fn has_literal_true_condition<D: Doc>(node: &Node<'_, D>) -> bool {
  let Some(mut condition) = node.field("condition") else {
    return false;
  };
  while condition.kind() == "parenthesized_expression" {
    let Some(inner) = condition
      .children()
      .find(|c| c.is_named() && c.kind() != "comment")
    else {
      return false;
    };
    condition = inner;
  }
  condition.kind() == "boolean_literal" && condition.text() == "true"
}

/// The named children of `node`, with the contents of each preprocessor
/// conditional (`#if`, `#ifdef`, `#elif`, `#else`) in its place (#182).
///
/// C-family grammars nest everything between `#if` and `#endif` under the
/// directive, so a walk over direct children loses an include-guarded header
/// whole, every `#ifdef _WIN32` branch and a C# member under `#if DEBUG`.
/// Every branch is read, since which one is built is not known, except one
/// switched off with `#if 0` (`#if false` in C#), the idiom for code that is
/// not built at all ([`is_switched_off`]). A literal C# `true` also excludes
/// the following alternatives. The directive's own condition or macro name
/// is not returned. An `#elif` chain nests each branch inside the one before, so
/// they are unwrapped on a stack of their own rather than by recursion
/// (#161).
pub fn children_through_conditionals<'r, D: Doc>(node: &Node<'r, D>) -> Vec<Node<'r, D>> {
  let mut out = Vec::new();
  let mut stack: Vec<Node<'r, D>> = node.children().collect();
  stack.reverse();
  while let Some(n) = stack.pop() {
    let kind = n.kind();
    if !matches!(
      kind.as_ref(),
      "preproc_if" | "preproc_elif" | "preproc_ifdef" | "preproc_elifdef" | "preproc_else"
    ) {
      if n.is_named() {
        out.push(n);
      }
      continue;
    }
    let first = stack.len();
    if is_switched_off(&n) {
      stack.extend(n.field("alternative"));
    } else {
      let own: Vec<_> = n
        .field("condition")
        .into_iter()
        .chain(n.field("name"))
        .chain(unreachable_alternative(&n))
        .map(|c| c.range())
        .collect();
      stack.extend(n.children().filter(|c| !own.contains(&c.range())));
    }
    stack[first..].reverse();
  }
  out
}

/// How many siblings [`walk_back`] steps back over with `prev` before it reads
/// the rest of the run forward.
const STEP_BACK_LIMIT: usize = 16;

/// Gives `decl` the doc comments right above `node`: of the comments there, with no blank
/// line, no statement and no `#if` among them or below, the ones whose text `is_doc` takes.
/// One behind other code is none of them, as in `int a; /// …`.
pub fn document<'r, D: Doc>(
  decl: &mut Declaration,
  node: &Node<'r, D>,
  src: &[u8],
  is_doc: impl Fn(&str) -> bool,
) {
  let is_comment = |kind: &str| kind.ends_with("comment");
  let is_blank = |line: &[u8]| {
    let line = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line);
    line.trim_ascii().is_empty()
  };
  // What the parser does not see, as `REGISTER(x);` in C.
  let is_apart = |line: &&[u8]| {
    let line = line.trim_ascii();
    is_blank(line) || line.starts_with(b"#") || line.ends_with(b";")
  };
  let mut docs = Vec::new();
  let mut below = node.range().start;
  // Kotlin's parser takes a comment below the last import into that import.
  let ends_in_one = src[..below].trim_ascii_end().ends_with(b"*/");
  let mut inside = node.prev().filter(|_| ends_in_one);
  while let Some(n) = inside.take_if(|n| !is_comment(&n.kind())) {
    let last = n.children().last();
    inside = last;
  }
  let mut take = |comment: &Node<'r, D>| {
    let range = comment.range();
    let mut before = src[..range.start].rsplit(|b| *b == b'\n');
    let lines: Vec<&[u8]> = src[range.end..below].split(|b| *b == b'\n').collect();
    // Between the comment's own line and the one below.
    let between = lines.get(1..lines.len() - 1).unwrap_or_default();
    // `/** … */ REGISTER(x);`
    let is_of_other = lines[0].trim_ascii().ends_with(b";");
    let is_near =
      !is_of_other && before.next().is_some_and(is_blank) && !between.iter().any(is_apart);
    if is_near {
      below = range.start;
      docs.push((range.start, comment.text().to_string()));
    }
    is_near
  };
  match &inside {
    Some(comment) if take(comment) => walk_back(comment, is_comment, &mut take),
    Some(_) => None,
    None => walk_back(node, is_comment, &mut take),
  };
  docs.retain(|(_, text)| is_doc(text));
  if let Some((start, _)) = docs.last() {
    decl.doc_start_byte = *start;
    decl.docs = docs.into_iter().rev().map(|(_, text)| text).collect();
  }
}

/// Whether the comment `text` is one of the kind `/** … */`, and no `/*** … ***/`.
pub fn is_block_doc(text: &str) -> bool {
  let rest = text.strip_prefix("/**");
  rest.is_some_and(|rest| !rest.starts_with(['*', '/', '<']))
}

/// Hand `step` the siblings before `node`, nearest first, for as long as
/// `kind_ok` accepts each one's kind and `step` returns `true`: the walk that
/// collects a doc comment or a run of attributes above a declaration. Returns
/// the sibling the walk stopped at, `None` when it ran out of siblings.
///
/// tree-sitter's `prev_sibling` scans the parent's children from the first
/// on every call. That is cheap where a long list is a balanced tree, as a
/// list of declarations is, but comments are extras, and a run of them is one
/// flat list: stepping back through n comments cost n², 0.75 s for 6,600
/// lines of `//` above one function (#196). So past `STEP_BACK_LIMIT` steps,
/// the rest of the run is read forward ([`run_through`]).
pub fn walk_back<'r, D: Doc>(
  node: &Node<'r, D>,
  kind_ok: impl Fn(&str) -> bool,
  mut step: impl FnMut(&Node<'r, D>) -> bool,
) -> Option<Node<'r, D>> {
  let mut sib = node.prev();
  for _ in 0..STEP_BACK_LIMIT {
    let s = sib?;
    if !kind_ok(s.kind().as_ref()) || !step(&s) {
      return Some(s);
    }
    sib = s.prev();
  }
  let s = sib?;
  let (before, run) = run_through(&s, &kind_ok);
  for r in run.into_iter().rev() {
    if !step(&r) {
      return Some(r);
    }
  }
  before
}

/// One parent's children as [`run_through`] last listed them, by node id and
/// kind, with the parent they belong to. A container's declarations are
/// walked one after another, so listing the parent once makes each long run
/// cost its own length, where listing it per run cost every sibling before
/// it, once per run.
struct Siblings {
  /// The tree's root, the parent's id and its byte range.
  key: (usize, usize, std::ops::Range<usize>),
  children: Vec<(usize, Box<str>)>,
  position: std::collections::HashMap<usize, usize>,
}

thread_local! {
  static SIBLINGS: std::cell::RefCell<Option<Siblings>> = const { std::cell::RefCell::new(None) };
}

/// `node` and the siblings right before it whose kind `kind_ok` accepts, in
/// source order, with the sibling before them; the run is empty when
/// `kind_ok` rejects `node` itself, and `node` is then the sibling before it.
///
/// The bounds come from the listing of the parent's children, and the nodes
/// from one forward walk over them. Every node is checked against the
/// listing, so one left over from another tree can only send the walk to
/// [`run_through_slowly`].
fn run_through<'r, D: Doc>(
  node: &Node<'r, D>,
  kind_ok: &impl Fn(&str) -> bool,
) -> (Option<Node<'r, D>>, Vec<Node<'r, D>>) {
  let Some(parent) = node.parent() else {
    return (None, Vec::new());
  };
  let key = (
    node.root() as *const _ as usize,
    parent.node_id(),
    parent.range(),
  );
  // The run is `first..=at`; `first - 1`, when there is one, ends it.
  let listed = SIBLINGS.with(|cell| {
    let mut cell = cell.borrow_mut();
    if cell.as_ref().is_none_or(|c| c.key != key) {
      let children: Vec<(usize, Box<str>)> = parent
        .children()
        .map(|c| (c.node_id(), c.kind().as_ref().into()))
        .collect();
      let position = children
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
      *cell = Some(Siblings {
        key,
        children,
        position,
      });
    }
    let c = cell.as_ref()?;
    let at = *c.position.get(&node.node_id())?;
    let mut first = at + 1;
    while first > 0 && kind_ok(&c.children[first - 1].1) {
      first -= 1;
    }
    let from = first.saturating_sub(1);
    Some((first, at, from, c.children[from..=at].to_vec()))
  });
  let Some((first, at, from, listed)) = listed else {
    return run_through_slowly(node, kind_ok);
  };
  let Some(start) = parent.child(from) else {
    return run_through_slowly(node, kind_ok);
  };
  let nodes: Vec<Node<'r, D>> = std::iter::once(start.clone())
    .chain(start.next_all())
    .take(at - from + 1)
    .collect();
  let matches = nodes.len() == listed.len()
    && nodes
      .iter()
      .zip(&listed)
      .all(|(n, (id, kind))| n.node_id() == *id && n.kind().as_ref() == kind.as_ref());
  if !matches {
    return run_through_slowly(node, kind_ok);
  }
  let mut nodes = nodes;
  let run = nodes.split_off(first - from);
  (nodes.pop(), run)
}

/// [`run_through`] in one forward pass over the parent's children, without
/// the listing.
fn run_through_slowly<'r, D: Doc>(
  node: &Node<'r, D>,
  kind_ok: &impl Fn(&str) -> bool,
) -> (Option<Node<'r, D>>, Vec<Node<'r, D>>) {
  let mut before = None;
  let mut run = Vec::new();
  let Some(parent) = node.parent() else {
    return (before, run);
  };
  let id = node.node_id();
  for child in parent.children() {
    let last = child.node_id() == id;
    if kind_ok(child.kind().as_ref()) {
      run.push(child);
    } else {
      run.clear();
      before = Some(child);
    }
    if last {
      return (before, run);
    }
  }
  (None, Vec::new())
}

pub fn field_text<'a, D: Doc>(node: &Node<'a, D>, field_name: &str) -> Option<String> {
  node.field(field_name).map(|n| n.text().into_owned())
}

/// The text of `range` in `src` without the comments in it, which are nodes below `node`: a
/// signature as it reads to the compiler (#384).
pub(crate) fn without_comments<D: Doc>(
  node: &Node<'_, D>,
  range: std::ops::Range<usize>,
  src: &[u8],
) -> String {
  _cut_comments(node, range.start, &src[range])
}

/// `node` on one line, without the comments in it.
pub(crate) fn code_text<D: Doc>(node: &Node<'_, D>) -> String {
  let text = _cut_comments(node, node.range().start, node.text().as_bytes());
  collapse_ws(&text)
}

/// `text`, which the file has at the byte `first`, without the comments in it.
fn _cut_comments<D: Doc>(node: &Node<'_, D>, first: usize, text: &[u8]) -> String {
  let (mut out, mut at, end) = (Vec::with_capacity(text.len()), first, first + text.len());
  let part = |from: usize, to: usize| &text[from - first..to - first];
  // Of a name, which can have letters of any script.
  let is_word = |b: Option<&u8>| {
    b.is_some_and(|b| b.is_ascii_alphanumeric() || !b.is_ascii() || matches!(b, b'_' | b'$'))
  };
  walk_preorder(node, |n| {
    let here = n.range();
    if here.start >= end || here.end <= at {
      return false;
    }
    if !n.kind().ends_with("comment") || here.start < at {
      return true;
    }
    out.extend_from_slice(part(at, here.start));
    at = here.end.min(end);
    // `f(/* first */ a: i32 /* second */, b: i32)`, with a blank on one side only.
    let (kept, rest) = (out.trim_ascii_end().len(), part(at, end));
    let next = rest.trim_ascii_start();
    let is_in_blanks = kept < out.len() && next.len() < rest.len();
    out.truncate(kept);
    at += rest.len() - next.len();
    let parts_words = is_word(out.last()) && is_word(next.first());
    if is_in_blanks || parts_words || next.is_empty() {
      out.push(b' ');
    }
    false
  });
  out.extend_from_slice(part(at, end));
  String::from_utf8_lossy(&out).into_owned()
}

pub fn collapse_ws(text: &str) -> String {
  text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
  /// A lone skipped token is an error node in a part without the error flag.
  #[test]
  fn parse_errors_count_a_lone_skipped_token() {
    use ast_grep_language::SupportLang;
    let count = |lang, src: &str| {
      let ast = crate::parse::ast_grep(lang, src).unwrap();
      super::count_parse_errors(ast.root().get_inner_node())
    };
    assert_eq!(count(SupportLang::Python, "x = 1\n"), 0);
    assert_eq!(count(SupportLang::Python, "\u{20ac} = 2\n"), 2);
    assert_eq!(count(SupportLang::TypeScript, "function f( {\n"), 1);
  }
}
