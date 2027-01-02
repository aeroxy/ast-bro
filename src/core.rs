use colored::Colorize;
use serde::{Deserialize, Serialize, Serializer};
use std::path::{Path, PathBuf};

// Stable JSON schema identifiers — bump on breaking changes.
pub const JSON_SCHEMA_MAP: &str = "ast-bro.map.v1";
/// `show` became a multi-file command (it accepts a file list, a directory,
/// or a glob), so its payload is a `files` array like `map`'s rather than a
/// single top-level `path` / `language` / `matches`. v1 was the single-file
/// shape; the bump is how a consumer tells which one it received.
pub const JSON_SCHEMA_SHOW: &str = "ast-bro.show.v2";
pub const JSON_SCHEMA_IMPLEMENTS: &str = "ast-bro.implements.v1";
pub const JSON_SCHEMA_SURFACE: &str = "ast-bro.surface.v1";
pub const JSON_SCHEMA_DEPS: &str = "ast-bro.deps.v1";
pub const JSON_SCHEMA_REVERSE_DEPS: &str = "ast-bro.reverse-deps.v1";
pub const JSON_SCHEMA_CYCLES: &str = "ast-bro.cycles.v1";
pub const JSON_SCHEMA_GRAPH: &str = "ast-bro.graph.v1";
pub const JSON_SCHEMA_DEPS_INDEX: &str = "ast-bro.deps-index.v1";
pub const JSON_SCHEMA_CALLERS: &str = "ast-bro.callers.v1";
pub const JSON_SCHEMA_CALLEES: &str = "ast-bro.callees.v1";
pub const JSON_SCHEMA_TRACE: &str = "ast-bro.trace.v1";
pub const JSON_SCHEMA_RUN: &str = "ast-bro.run.v1";
/// Unified on-disk cache holding both the file-level dep graph and (lazily)
/// the symbol-level call graph. Bumped from `ast-outline.graph-index.v1`
/// to `v2` after the per-file-invalidation work removed `skip_serializing_if`
/// from `DepEdge` and `CallEdge` Option/Vec fields — bincode uses positional
/// encoding so a skipped field corrupts everything that follows. v1 caches
/// were silently un-decodable (the loader returned `None` and rebuilt
/// every time, masking the bug). The v2 bump ensures upgrading users get
/// a clean rebuild rather than continuing to hit the silent fallback.
/// The `ast-bro.` name restarted at v1; v2 adds `CallEdge::receiver_scope`
/// and `CallGraph::namespaces`; v3 adds Elixir files, which a v2 cache
/// already fingerprints without holding their edges; v4 adds their call
/// sites, which a v3 cache holds empty; v5 adds `Arity::is_callback`; v6
/// keeps a bare call to its language family, and a v5 cache holds
/// cross-language `Exact` edges that an incremental update never revisits;
/// v7 adds the definitions in module-level blocks, from user `def…` macros
/// and in ExUnit tests, which a v6 cache leaves out of files that did not
/// change; v8 keys a module defined in a `describe` under its module, where
/// a v7 cache keeps it under the `describe`, and adds the definitions in a
/// block nested in a module-level block; v9 adds `CacheFile::version`,
/// which an older binary would read as the start of the graph; v10 adds
/// `DepGraph::imports`, so an incremental update can resolve unchanged
/// files again (#93); v11 adds `Imported::unless_listed` to the call
/// edges, for an Elixir `except:` re-import after an `only:` list, and
/// `CallEdge::nesting`, the scopes a Ruby constant is looked up in when
/// a class is named from the top (`class ::Top`); v12 adds
/// `CallEdge::import`, the binding a call resolved through, so an
/// incremental update resolves the import again when its target goes;
/// v13 adds `CallEdge::object_receiver` and `CallEdge::receiver_import`,
/// so the update drops free-function candidates of a call on an object as
/// a cold build does; v14 adds `CallGraph::tests`, the declarations that
/// are test code by their own marks, and `CallGraph::external_modules`, so
/// `--tests` can judge a caller its file's path does not give away (#186);
/// v15 adds `CallableMeta::file_local`, so no other file's call binds to a
/// C++ function with internal linkage (#172); v16 adds
/// `CallEdge::path_root`, `CallGraph::type_aliases` and
/// `TypeMeta::base_renames`, so an update
/// decides whether a Rust path starts in the project as a cold build does
/// (#145); v17 adds `CallableMeta::cpp_member` and
/// `CallableMeta::c_unreachable_external`, so a C call binds to no C++
/// function it cannot reach; v18 adds `CallEdge::receiver_type`,
/// `CallEdge::receiver_type_import`, `CallEdge::ruled_out_by_type` and
/// `CallEdge::through_path`, with `CallGraph::type_aliases` holding
/// TypeScript's aliases too, so an update decides a call on a value by its
/// receiver's type as a cold build does (#277), and `CallGraph::local_classes`,
/// so an update sees the classes declared inside a function as a cold build
/// does (#277), and `TypeMeta::base_imports` and
/// `LocalClass::base_imports`, so an update reads which file a TypeScript
/// base comes from as a cold build does (#277), `RawImport::namespace`, so an update tells a TypeScript
/// barrel's `export * from` from its `import * as` as a cold build does
/// (#277), and `CallEdge::module_ref`,
/// `ImportBinding::whole_module` and `CallGraph::package_names`, so an
/// update looks a call up again in the module its receiver names (#203,
/// #228). v19 writes each qn and each candidate list once and leaves out the
/// reverse index (`graph_cache::repeats`, #198). v20 adds
/// `RawImport::require` and `ImportBinding::require` so conditional package
/// exports distinguish `require()` from ESM `import` (#302).
/// It adds `TypeMeta::by_call`, `TypeMeta::visible`, `TypeMeta::companion`,
/// `TypeMeta::object`, `TypeMeta::self_types`, `TypeMeta::twins`,
/// `TypeMeta::inner`, `TypeMeta::private_in`, `CallableMeta::extension`,
/// `CallGraph::values`, `CallEdge::receiver_local`,
/// `ReceiverScope::Implicit`, `Own` and `Runtime`, `RawImport::scope`, `ImportKind::Exports` and
/// `ImportKind::Assigned`, so an update finds the type a plain call builds as a
/// cold build does (#324).
///
/// Since v9 the cache also stores the crate version, and another version's
/// cache is rebuilt (#81). So bump this only when the layout changes: an
/// extraction change reaches every file with the next release. Two builds
/// of one version share a cache; `--rebuild` covers that during review.
pub const JSON_SCHEMA_GRAPH_INDEX: &str = "ast-bro.graph-index.v20";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Copy, Default)]
pub enum DeclarationKind {
  #[default]
  Namespace,
  Class,
  Struct,
  Interface,
  Record,
  Enum,
  EnumMember,
  Method,
  Function,
  Constructor,
  Destructor,
  Property,
  Indexer,
  Field,
  Event,
  Delegate,
  Operator,
  Heading,
  CodeBlock,
  /// A markdown file's leading `---…---` YAML metadata block. Structure,
  /// not prose: for a task card or a Jekyll / Hugo / Astro / Obsidian page
  /// the frontmatter often *is* the file's whole content, and without a
  /// declaration for it such a file maps as empty.
  Frontmatter,
}

impl DeclarationKind {
  pub fn as_str(&self) -> &'static str {
    match self {
      Self::Namespace => "namespace",
      Self::Class => "class",
      Self::Struct => "struct",
      Self::Interface => "interface",
      Self::Record => "record",
      Self::Enum => "enum",
      Self::EnumMember => "enum_member",
      Self::Method => "method",
      Self::Function => "function",
      Self::Constructor => "ctor",
      Self::Destructor => "dtor",
      Self::Property => "property",
      Self::Indexer => "indexer",
      Self::Field => "field",
      Self::Event => "event",
      Self::Delegate => "delegate",
      Self::Operator => "operator",
      Self::Heading => "heading",
      Self::CodeBlock => "code_block",
      Self::Frontmatter => "frontmatter",
    }
  }
}

impl std::fmt::Display for DeclarationKind {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "{}", self.as_str())
  }
}

impl Serialize for DeclarationKind {
  fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_str(self.as_str())
  }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Declaration {
  pub kind: DeclarationKind,
  pub name: String,
  pub signature: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub bases: Vec<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub attrs: Vec<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub docs: Vec<String>,
  /// The documented block this declaration is a member of, when it is a
  /// member of one.
  ///
  /// See [`DeclarationGroup`].
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub group: Option<DeclarationGroup>,
  pub docs_inside: bool,
  pub visibility: String,
  pub start_line: usize,
  pub end_line: usize,
  pub start_byte: usize,
  pub end_byte: usize,
  pub doc_start_byte: usize,
  /// Source-true keyword the language uses for this declaration when
  /// it diverges from the canonical `kind` (e.g. Rust `trait` vs the
  /// canonical `interface`, Scala `case class`, Kotlin `data class`,
  /// C# `record`). Renderers prefer this over `kind.to_string()` when
  /// present. Adapters populate as needed; default `None` → no change.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub native_kind: Option<String>,
  /// Type/method modifiers worth surfacing in compact renderings:
  /// `async`, `static`, `abstract`, `override`, `unsafe`, `const`,
  /// `suspend`, `sealed`, `final`, `open`, `partial`, `inline`, …
  /// The renderer shows these as `[mod]` markers next to the symbol
  /// in digest output.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub modifiers: Vec<String>,
  /// True when the adapter saw a deprecation marker (`#[deprecated]`,
  /// `@Deprecated`, `@deprecated`, `[Obsolete]`). Renderers append a
  /// `[deprecated]` tag.
  #[serde(default, skip_serializing_if = "_is_false")]
  pub deprecated: bool,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub children: Vec<Declaration>,
  /// Raw call-sites that appear inside this declaration's body. Does not
  /// include nested-declaration bodies — those have their own `calls` lists.
  /// A callable that is no declaration of its own, such as an anonymous
  /// closure or lambda, or a C# local function, is part of the body it is
  /// written in, so its calls are listed here (#179). Adapters populate
  /// during their tree walk; left empty when the adapter doesn't yet
  /// implement call-site extraction.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub calls: Vec<CallSite>,
}

fn _is_false(b: &bool) -> bool {
  !*b
}

/// How many characters of a field's signature an outline shows behind the name, if its value
/// is long, and how many of the value at least, behind a long type.
const MAX_VALUE: usize = 80;
const MIN_VALUE: usize = 20;

impl Declaration {
  /// The value of a constant, a variable or a field, as its signature has it.
  pub(crate) fn value(&self) -> Option<&str> {
    let at = name_in(&self.signature, &self.name)?;
    let behind = &self.signature[at + self.name.len()..];
    let value = behind[_value_start(behind)?..].trim_start();
    value.strip_prefix('=').map(str::trim_start)
  }

  /// The signature as an outline shows it. The value of a constant, a variable
  /// or a field ends early where it is long: a table or a component is most of
  /// its file (#383).
  pub fn shown_signature(&self) -> String {
    use DeclarationKind::*;
    let sig = self.signature.as_str();
    let at = name_in(sig, &self.name);
    let (head, behind) = sig.split_at(at.map_or(0, |at| at + self.name.len()));
    let value = match self.kind {
      // `type Props = { … }` says what the type is.
      _ if sig[..at.unwrap_or(0)].split_whitespace().last() == Some("type") => None,
      // `ONE("a", 2)`: Scala's `Get(path: String = "/")` and Rust's `One(Method)` have types.
      EnumMember if behind.contains('"') && _has_values(behind) => Some(0),
      EnumMember | Field | Property | Indexer | Event => _value_start(behind),
      _ => None,
    };
    let Some(at) = value else {
      return sig.to_string();
    };
    let cut = (MAX_VALUE - 3).max(behind[..at].chars().count() + MIN_VALUE);
    let mut ends = behind.char_indices().skip(cut).map(|(end, _)| end);
    match (ends.next(), ends.nth(2)) {
      (Some(end), Some(_)) => format!("{head}{}...", &behind[..end]),
      _ => sig.to_string(),
    }
  }
}

/// Whether `behind` starts with arguments, and no parameters with a type.
fn _has_values(behind: &str) -> bool {
  let first = behind.strip_prefix('(').map(str::trim_start);
  first.is_some_and(|first| {
    let rest = first.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
    let rest = rest.trim_start();
    !rest.starts_with(':') || rest.starts_with("::")
  })
}

/// Where a declaration has its name: the last whole word of it before the parameters, the
/// generics, a type or a value begin (the second one of `Widget Widget(int n)`, the first
/// one of `def f(f)`), or else the first one.
pub(crate) fn name_in(sig: &str, name: &str) -> Option<usize> {
  if name.is_empty() {
    return None;
  }
  let is_word = |c: char| c.is_alphanumeric() || c == '_';
  let found = sig.match_indices(name).map(|(at, _)| at);
  let is_whole =
    |at: &usize| !sig[..*at].ends_with(is_word) && !sig[at + name.len()..].starts_with(is_word);
  let words: Vec<usize> = found.filter(is_whole).collect();
  let end = sig.find(['(', '<', '[', ':', '=', '{']);
  let mut before = words.iter().rev();
  let last = before.find(|at| *at + name.len() <= end.unwrap_or(sig.len()));
  last.or(words.first()).copied()
}

/// Where the value starts in what stands behind a name: at the `=`, at Kotlin's ` by `, or at
/// the `=>` of a C# property. The type before it can have such marks in brackets or quotes.
fn _value_start(behind: &str) -> Option<usize> {
  if behind.trim_start().starts_with("=>") {
    return Some(0);
  }
  // `[u8; 1 << 8]`
  let behind = behind.replace(" << ", "    ").replace(" >> ", "    ");
  let (mut depth, mut previous, mut quote) = (0usize, ' ', None);
  for (at, c) in behind.char_indices() {
    // `&'a str`, `Foo<'a, 'b>`, and no `Set<'read' | 'sorted by name'>`.
    let is_lifetime = || {
      let word = behind[at + 1..].trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
      let is_apart = word.is_empty() || word.starts_with([',', '>', ')', ']', '+', ';']);
      let is_word = word.len() < behind.len() - at - 1;
      previous == '&' || is_word && is_apart || behind[at..].starts_with("'static ")
    };
    match c {
      _ if quote.is_some() => {
        quote = quote.filter(|q| *q != c || previous == '\\');
        if c == '\\' && previous == '\\' {
          previous = ' ';
          continue;
        }
      }
      '"' | '`' => quote = Some(c),
      '\'' if !is_lifetime() => quote = Some(c),
      '(' | '[' | '{' | '<' => depth += 1,
      // No `->` and no `=>`.
      '>' if matches!(previous, '-' | '=') => {}
      ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
      '=' if depth == 0 && !behind[at..].starts_with("=>") => return Some(at),
      ' ' if depth == 0 && behind[at..].starts_with(" by ") => return Some(at),
      _ => {}
    }
    previous = c;
  }
  None
}

/// A documented declaration group, as seen from one of its members.
///
/// Go's `const ( … )`, `var ( … )` and `type ( … )` blocks take a comment
/// of their own, which `go doc` renders as the documentation of the whole
/// block — for a block of one name as much as for a block of six — and,
/// in a `type` block, also shows for a member with no comment of its own.
/// It is reported here rather than in any member's `docs`: a sentence
/// written about six constants is not the doc comment of the first one, and a
/// consumer that cannot tell the two apart reviews, rewrites, or diffs the
/// wrong symbol (issue #46). Every member of the block carries the same
/// group; a block with no comment of its own reports none.
///
/// The line range is the block's own, `const (` through `)`, and the
/// comment ends on the line above `start_line`. A block has no name, so
/// the range is also its identity: it is what tells two adjacent blocks
/// apart when their comments happen to read the same, which is why the
/// `--no-lines` projection leaves it in place.
#[derive(Debug, Clone, Serialize, Default)]
pub struct DeclarationGroup {
  pub docs: Vec<String>,
  pub start_line: usize,
  pub end_line: usize,
}

/// The declaration kinds whose children `--max-members` caps — the one
/// definition of "member" shared by the text renderer and the JSON filter,
/// so the two can't drift apart (PR #38 review).
fn _is_capped_type(kind: &DeclarationKind) -> bool {
  matches!(
    kind,
    DeclarationKind::Class
      | DeclarationKind::Struct
      | DeclarationKind::Interface
      | DeclarationKind::Record
      | DeclarationKind::Enum
  )
}

/// Whether a child declaration counts as a *member* for `--max-members`.
/// Nested types are structure, not members — the digest renderer lists
/// them as their own flattened entries (`_digest_members` skips them) —
/// and enum variants are the type's shape, not its API surface (the names
/// renderer never lists them at all). Neither is cut or counted by the
/// cap, in text and JSON alike, so `+N more` and `dropped_members` agree.
fn _counts_toward_member_cap(kind: &DeclarationKind) -> bool {
  !matches!(
    kind,
    DeclarationKind::Class
      | DeclarationKind::Struct
      | DeclarationKind::Interface
      | DeclarationKind::Record
      | DeclarationKind::Enum
      | DeclarationKind::Namespace
      | DeclarationKind::EnumMember
  )
}

/// One unresolved call-site as observed during AST walking. Resolution to
/// a project-qualified name happens later in `src/calls/resolve.rs`.
#[derive(Debug, Clone, Serialize, Default)]
pub struct CallSite {
  /// Bare callee name as written: `foo()` → "foo"; `obj.bar()` → "bar";
  /// `Foo::baz()` → "baz".
  pub name: String,
  /// Receiver expression text when the callee is method-like
  /// (`obj.bar()` → "obj"; `self.x()` → "self"; `Foo::baz()` → "Foo").
  /// `None` for free-function calls. Adapters pass it through
  /// [`bounded_receiver`].
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub receiver: Option<String>,
  /// 1-indexed line of the call site.
  pub line: u32,
  /// Call kind — distinguishes a regular call from `new T()`, macro, etc.
  #[serde(default, skip_serializing_if = "_call_kind_is_default")]
  pub kind: CallKind,
  /// Whether the receiver names a scope, and how to find it.
  #[serde(default, skip_serializing_if = "_receiver_scope_is_default")]
  pub receiver_scope: ReceiverScope,
  /// The modules whose functions a bare call may name, where the language
  /// scopes imports lexically (Elixir), with selectors such as `only:`
  /// applied. Empty where the file's imports decide. Resolver input only.
  #[serde(skip)]
  pub imports: Vec<Imported>,
  /// The argument count, where the language tells functions apart by it
  /// (Elixir). Resolver input only.
  #[serde(skip)]
  pub arity: Option<usize>,
  /// The first segment of a Rust path the call goes through, as written:
  /// `std` in `std::fs::read()`, `Vec` in `Vec::<u8>::new()`. `None` when
  /// the callee is no path, when the path starts at a keyword (`crate`,
  /// `self`, `super`, `Self`), at a generic parameter (`T::default()`), or
  /// at a qualified type (`<T as Trait>::f()`). A path that starts outside
  /// the project reaches no project function (#145). Resolver input only.
  #[serde(skip)]
  pub path_root: Option<String>,
  /// The type the syntax gives the receiver of a method call, by name:
  /// the declared type of a parameter or a local (`names: Vec<String>`,
  /// `x: Foo`), a construction assigned to a local (Rust's `Foo { .. }`,
  /// TypeScript's `new Foo()`, Python's `x = Foo()`), the enclosing type
  /// for `self` and `this`, and the declared type of a field that a class
  /// body in the same file gives (`self.b` with `b: Boxx`). The return
  /// type of a called function never counts (`Foo::new()`). `None` where
  /// the syntax states no type, and where the type is no plain name: a
  /// generic parameter, a wrapper that passes method calls on
  /// (`Box<Foo>`), a name bound twice in the function. Rust, Python and
  /// TypeScript record it; the other adapters leave it `None`. A value
  /// call reaches a method of that type or of its ancestors only (#277).
  /// Resolver input only.
  #[serde(skip)]
  pub receiver_type: Option<String>,
  /// The callee is written through a Rust path (`T::parse()`,
  /// `json::parse()`), so the call is on no value, though a one-segment
  /// path reads as a receiver. `path_root` is `None` for a path through a
  /// generic parameter or a keyword, which this still marks (#277).
  /// Resolver input only.
  #[serde(skip)]
  pub through_path: bool,
  /// Whether the function around the call binds the receiver's name
  /// itself: a parameter, a local, a loop, `with`, `catch` or `except`
  /// variable, a callback's parameter on the call's line. Such a value
  /// shadows a module binding of the same name (`import a`), so
  /// `a.helper()` is no call through the module. For a call without a
  /// receiver it is the callee's own name: `Tax(2)` in `def f(Tax)` builds no
  /// class `Tax` in scope (#324). Resolver input only.
  #[serde(skip)]
  pub receiver_local: bool,
  /// The callee is a Rust path whose first segment a `use` in an inline
  /// module around the call binds into the project (`b` after `use
  /// crate::a::b;` in `mod tests`). `path_root` is `None` for it, as for a
  /// path that starts at `crate`, but it is still a path call, which may
  /// name a module (`resolve::module_ref_of`). Resolver input only.
  #[serde(skip)]
  pub path_in_project: bool,
}

impl CallSite {
  /// The first name of the call as written: `Tax` of `Tax(1)`, `config` of
  /// `config.Item()`.
  pub fn first_name(&self) -> &str {
    let whole = self.receiver.as_deref().unwrap_or(&self.name);
    whole.split(['.', '?', '!']).next().unwrap_or(whole)
  }
}

/// Who sees a declaration, or the name that a Rust `use` binds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Visible {
  #[default]
  All,
  /// The type that holds it, and those that extend that: `protected`.
  Heirs,
  /// Its own crate.
  Crate,
  /// The module around its own, and every one below that: `pub(super)`.
  Parent,
  /// Its own module and those below it. In Kotlin a private declaration's
  /// file, in Scala its package.
  Own,
}

impl Visible {
  /// Of a visibility as an adapter or `surface::imports` gives it. A Rust
  /// `pub(in a::b)` counts as `Own`, as the path is not followed.
  pub fn of(visibility: &str) -> Self {
    let word: String = visibility.split_whitespace().collect();
    match word.as_str() {
      "private" | "pub(self)" | "pub(inself)" => Self::Own,
      "pub(super)" | "pub(insuper)" => Self::Parent,
      "pub(crate)" | "pub(incrate)" => Self::Crate,
      w if w.starts_with("pub(in") => Self::Own,
      w if w.starts_with("protected") => Self::Heirs,
      _ => Self::All,
    }
  }
}

/// A module named by an `import` in scope at a call site (Elixir).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
  pub module: String,
  /// `only: :functions` or `only: :macros`.
  pub only: ImportOnly,
  /// A condition the resolver checks, as only it knows which definitions
  /// are macros: the name comes in only if it is of a kind this list names
  /// nothing of in `module`. After `import M, only: [f: 1]`, a re-import
  /// `import M, except: [...]` brings in each kind the list did not name,
  /// whole, minus `except:`. Empty: no condition.
  ///
  /// Cached in `CallEdge::imports`, so no `skip_serializing_if` — see
  /// `DepEdge::local_name`.
  #[serde(default)]
  pub unless_listed: Vec<(String, usize)>,
}

/// The kinds of definition an `import` brings in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImportOnly {
  #[default]
  Any,
  Functions,
  Macros,
}

impl ImportOnly {
  pub fn admits(self, is_macro: bool) -> bool {
    match self {
      ImportOnly::Any => true,
      ImportOnly::Functions => !is_macro,
      ImportOnly::Macros => is_macro,
    }
  }
}

/// Whether a call's receiver names a scope — a module, class or namespace —
/// that the language makes clear is not a value. The resolver then looks
/// for the callee only in that scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReceiverScope {
  /// The receiver may be an object, or there is none.
  #[default]
  None,
  /// A path looked up from the caller's scope outward: a Ruby CamelCase
  /// constant (`Foo::Bar.baz()`).
  Lexical,
  /// A full path from the top level: Ruby's `::Foo.baz()`.
  Absolute,
  /// What is written around the call may change what it means. A Kotlin lambda
  /// or extension function can give it a receiver (`with(foo) { Tax() }`,
  /// `fun Foo.bar() = Tax()`), and a Scala star import in the body or the class
  /// another `Tax` (`{ import q._; Tax(1) }`), as can a Rust glob of an enum.
  Implicit,
  /// There is none, and the call stands in the header of a class, which sees no method of
  /// it, but those of a Kotlin companion: `own()` in `class Box(x: Int = own()) : Base(own())`.
  Header,
  /// There is none, and the callee is a value that the code around the call binds
  /// itself, such as the parameter `cb` in `function f(cb) { cb(); }`. No function of
  /// that name is meant (#166). Nor is one where the receiver is the `this` of an
  /// object's method, `{ run() { this.stop(); } }`.
  Own,
  /// The receiver is a global of the runtime that nothing around the call binds:
  /// `JSON.parse()` in TypeScript and JavaScript. No method of the project is
  /// meant (#148).
  Runtime,
}

impl ReceiverScope {
  /// Whether the receiver is the path of a scope.
  pub fn is_path(self) -> bool {
    matches!(self, Self::Lexical | Self::Absolute)
  }
}

fn _receiver_scope_is_default(s: &ReceiverScope) -> bool {
  !s.is_path()
}

/// The longest receiver a call site keeps whole; a longer one is cut to
/// about this, under 300 bytes, since each cut moves out to the edge of
/// the name it falls in while that stays near the cap. Every call in a chain
/// `b.step().step()…` has the whole chain before it as its receiver, so a
/// chain of D links held about D²/2 links of text in the parse, the call
/// graph and `graph.bin`: 168 MB for a 35 KB Java file (#165).
const MAX_RECEIVER_BYTES: usize = 256;
/// What a longer receiver keeps of its start and end. The resolver reads a
/// receiver's first name (`receiver_head`), its last segment
/// (`receiver_tail`) and whether it is a path, all of which sit in these.
const RECEIVER_HEAD_BYTES: usize = 160;
const RECEIVER_TAIL_BYTES: usize = 64;

/// `receiver` cut to about [`MAX_RECEIVER_BYTES`]: past it, its first and
/// last bytes around an ellipsis. Each cut moves out to the edge of the
/// name it falls in, so the first name and the last segment stay whole,
/// unless the name is long enough to carry the cut past the cap. A path
/// (`Foo::Bar`, `MyApp.Repo`) is cut like any receiver: a chain written
/// without parentheses (`a.b.c` in Ruby) is a path that grows with the
/// chain, and a scope path anyone writes is far shorter than the cap.
pub fn bounded_receiver(receiver: Option<String>) -> Option<String> {
  let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
  receiver.map(|r| {
    if r.len() <= MAX_RECEIVER_BYTES {
      return r;
    }
    let mut head = RECEIVER_HEAD_BYTES;
    while !r.is_char_boundary(head) {
      head += 1;
    }
    let rest_of_name: usize = r[head..]
      .chars()
      .take_while(|&c| is_name(c))
      .map(char::len_utf8)
      .sum();
    if head + rest_of_name <= MAX_RECEIVER_BYTES - RECEIVER_TAIL_BYTES {
      head += rest_of_name;
    }
    let mut tail = r.len() - RECEIVER_TAIL_BYTES;
    while !r.is_char_boundary(tail) {
      tail -= 1;
    }
    let start_of_name: usize = r[..tail]
      .chars()
      .rev()
      .take_while(|&c| is_name(c))
      .map(char::len_utf8)
      .sum();
    if r.len() - (tail - start_of_name) <= MAX_RECEIVER_BYTES - RECEIVER_HEAD_BYTES {
      tail -= start_of_name;
      // And the separator before that name, so splitting the cut receiver
      // at its last separator still gives its last segment.
      if r[..tail].ends_with("::") {
        tail -= 2;
      } else if r[..tail].ends_with(['.', ':', '\\']) {
        tail -= 1;
      }
    }
    if tail <= head {
      return r;
    }
    format!("{}…{}", &r[..head], &r[tail..])
  })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallKind {
  #[default]
  Call,
  /// `new Foo()`, struct literal, Python class call, etc.
  Construct,
  /// Rust `macro!()`, C/C++ macro invocation.
  Macro,
  /// `super.foo()`, Rust `super::foo()`.
  Super,
}

impl CallKind {
  pub fn as_str(&self) -> &'static str {
    match self {
      Self::Call => "call",
      Self::Construct => "construct",
      Self::Macro => "macro",
      Self::Super => "super",
    }
  }
}

impl Serialize for CallKind {
  fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_str(self.as_str())
  }
}

fn _call_kind_is_default(k: &CallKind) -> bool {
  matches!(k, CallKind::Call)
}

/// One `import` / `use` / `using` binding from a source file. Populated by
/// adapters; consumed by the call-graph resolver in pass A and useful as
/// extra signal for downstream consumers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ImportBinding {
  /// Local name visible in this file: `Foo`, `bar`, `pd` (in
  /// `import pandas as pd`).
  pub local: String,
  /// Module specifier as written: `crate::net::Bar`, `numpy.linalg`,
  /// `./helpers`, `com.foo.Bar`.
  pub module: String,
  /// The name the module declares, when the binding is one of its
  /// declarations: `real` in `use a::real as alias`,
  /// `import { real as alias }` and `from a import real as alias`. `None`
  /// when the binding is a whole module or a default export
  /// (`import * as ns`, `import pandas as pd`, `import Foo from`,
  /// `import { default as Foo }`), which has no declared name to look up.
  pub imported: Option<String>,
  /// 1-indexed line of the import statement.
  pub line: u32,
  /// Whether the binding names a whole module, as the syntax says:
  /// `import utils` and `import pkg.utils as u` (Python),
  /// `import * as ns` and `const ns = require("./x")` (TS/JS), and
  /// `use a::b::{self}` (Rust). `false` for a default import, for
  /// Python's `import pkg.utils`, which binds `pkg` and not `utils`, and
  /// where the syntax does not say (`from pkg import a`, Rust `use a::b`).
  #[serde(default)]
  pub whole_module: bool,
  /// TypeScript/JavaScript: `true` for CommonJS `require('...')` bindings so
  /// package `"exports"` evaluation selects `"require"` rather than `"import"`.
  #[serde(default)]
  pub require: bool,
}

impl Declaration {
  pub fn lines_suffix(&self) -> String {
    if self.start_line == 0 {
      String::new()
    } else if self.start_line == self.end_line {
      format!("  L{}", self.start_line)
        .truecolor(150, 150, 150)
        .to_string()
    } else {
      format!("  L{}-{}", self.start_line, self.end_line)
        .truecolor(150, 150, 150)
        .to_string()
    }
  }
}

#[derive(Debug, Serialize)]
pub struct ParseResult {
  #[serde(serialize_with = "_serialize_path")]
  pub path: PathBuf,
  pub language: &'static str,
  #[serde(skip)]
  pub source: Vec<u8>,
  pub line_count: usize,
  pub error_count: usize,
  pub declarations: Vec<Declaration>,
  /// Local-binding → module map for this file, populated by adapters from
  /// `use` / `import` / `using` statements. Consumed by the call-graph
  /// resolver in pass A.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub imports: Vec<ImportBinding>,
  /// The properties of this file's module-level objects that hold a name;
  /// see `ObjectProperty`. Resolver input only.
  #[serde(skip)]
  pub object_properties: Vec<ObjectProperty>,
  /// Python and TypeScript: the classes with a base declared inside a
  /// function, which the declarations do not hold; see `LocalClass`.
  /// Resolver input only.
  #[serde(skip)]
  pub local_classes: Vec<LocalClass>,
  /// Rust `use` bindings below the top of the file (in a function body or
  /// an inline `mod`), which `imports` leaves out. Resolver input only:
  /// see `binding_lookups`.
  #[serde(skip)]
  pub inner_imports: Vec<ImportBinding>,
  /// What the self type of a Scala type names, by the byte the type starts at:
  /// `B` and `C` for `trait A { self: B with C => … }`. In Kotlin `Foo`, by where
  /// each extension starts (`fun Foo.bar()`), and in C++ `Cart` for the method
  /// `int Cart::total() { … }` and `CartTest` for `TEST_F(CartTest, Adds) { … }`.
  /// In the order of the source. Resolver input only.
  #[serde(skip)]
  pub self_types: Vec<(usize, Vec<String>)>,
  /// The calls that stand in no declaration: in a statement at the top of the
  /// file, and so in a whole `describe("…", () => { … })` (#345). Resolver input
  /// only.
  #[serde(skip)]
  pub calls: Vec<CallSite>,
}

/// A class with a base declared inside a function (Python and
/// TypeScript), with its bases as written and its methods' names. The
/// declarations hold no such class, so a call on a project type would not
/// see that one of its methods may override the method the call reaches.
/// A base written `""` is a name the function itself binds (a parameter,
/// a local, an import inside it), which no table follows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct LocalClass {
  pub bases: Vec<String>,
  pub methods: Vec<String>,
  /// TypeScript: the bases whose first name an import of the file binds,
  /// with its module (`TypeMeta::base_imports`).
  #[serde(default)]
  pub base_imports: Vec<(String, String)>,
}

/// A property of a module-level `const` object literal whose value is a
/// name: `const api = { fetchUser, get: load }` holds `fetchUser` under
/// `fetchUser` and `load` under `get`, so `api.get()` calls `load`. Only a
/// property no later member of the literal can replace is one: a spread or
/// a computed key may replace any property before it (TypeScript and
/// JavaScript).
///
/// One without an `object` is a function that the module keeps to itself: it
/// neither exports the `value` nor hands it on in a statement at its top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectProperty {
  pub object: String,
  pub property: String,
  pub value: String,
}

#[derive(Debug, Clone)]
pub struct MapOptions {
  pub include_private: bool,
  pub include_fields: bool,
  pub include_docs: bool,
  pub include_attributes: bool,
  pub include_line_numbers: bool,
  pub max_doc_lines: usize,
  /// Cap members per type in JSON digest output (mirrors DigestOptions::max_members_per_type).
  pub max_members: Option<usize>,
}

impl Default for MapOptions {
  fn default() -> Self {
    Self {
      include_private: true,
      include_fields: true,
      include_docs: true,
      include_attributes: true,
      include_line_numbers: true,
      max_doc_lines: crate::defaults::MAX_DOC_LINES,
      max_members: None,
    }
  }
}

#[derive(Debug, Clone)]
pub struct DigestOptions {
  pub include_private: bool,
  pub include_fields: bool,
  pub include_attributes: bool,
  pub include_line_numbers: bool,
  pub max_members_per_type: usize,
  pub max_heading_depth: usize,
}

impl Default for DigestOptions {
  fn default() -> Self {
    Self {
      include_private: false,
      include_fields: false,
      include_attributes: true,
      include_line_numbers: true,
      max_members_per_type: crate::defaults::MAX_MEMBERS,
      max_heading_depth: crate::defaults::MAX_HEADING_DEPTH,
    }
  }
}

// --- Marker post-processing ---
//
// Each adapter emits a Declaration with the basics (kind, signature,
// attrs, docs, visibility). The richer presentation fields —
// `native_kind`, `modifiers`, `deprecated` — are derived from those
// basics in one centralised pass keyed off the language string. That
// keeps adapters dumb and fast (one tree walk only) and lets us add a
// new marker by editing one file.

/// Doc comments with their line endings made `\n`: a CRLF file kept a `\r`
/// on every doc line, so saving with CRLF read as a changed doc comment on
/// every documented declaration in `diff` and `review`, and the `\r` reached
/// `--json` (#189). A line's trailing `\r` goes, a `\r\n` inside a block
/// comment becomes `\n`, and so does a lone `\r`.
pub fn normalize_doc_line_endings(decls: &mut [Declaration]) {
  fn normalize(doc: &mut String) {
    if doc.contains('\r') {
      let mut text = doc.replace("\r\n", "\n");
      while text.ends_with('\r') {
        text.pop();
      }
      *doc = text.replace('\r', "\n");
    }
  }
  let mut stack: Vec<&mut Declaration> = decls.iter_mut().collect();
  while let Some(decl) = stack.pop() {
    decl.docs.iter_mut().for_each(normalize);
    if let Some(group) = &mut decl.group {
      group.docs.iter_mut().for_each(normalize);
    }
    stack.extend(decl.children.iter_mut());
  }
}

/// Walk every declaration tree and fill in `native_kind`, `modifiers`,
/// and `deprecated` based on the language conventions. Idempotent —
/// values an adapter already set are preserved.
pub fn populate_markers(decls: &mut [Declaration], language: &str) {
  for d in decls.iter_mut() {
    _populate_one(d, language);
    if !d.children.is_empty() {
      populate_markers(&mut d.children, language);
    }
  }
}

fn _populate_one(d: &mut Declaration, lang: &str) {
  if d.native_kind.is_none() {
    d.native_kind = _native_kind(d, lang);
  }
  if d.modifiers.is_empty() {
    d.modifiers = _modifiers(d, lang);
  }
  if !d.deprecated {
    d.deprecated = _deprecated(d, lang);
  }
}

fn _native_kind(d: &Declaration, lang: &str) -> Option<String> {
  let sig = d.signature.as_str();
  // Skip the visibility prefix when looking for a leading keyword.
  let starts_with_kw = |kw: &str| -> bool {
    sig
      .split_whitespace()
      .find(|t| !matches!(*t, "pub" | "private" | "public" | "internal" | "protected"))
      .map(|t| t == kw)
      .unwrap_or(false)
  };
  let contains_kw_pair = |first: &str, second: &str| -> bool {
    let toks: Vec<&str> = sig.split_whitespace().collect();
    toks.windows(2).any(|w| w[0] == first && w[1] == second)
  };

  match lang {
    "rust" => {
      if matches!(d.kind, DeclarationKind::Interface) && starts_with_kw("trait") {
        Some("trait".to_string())
      } else {
        None
      }
    }
    "scala" => {
      if contains_kw_pair("case", "class") {
        Some("case class".to_string())
      } else if contains_kw_pair("case", "object") {
        Some("case object".to_string())
      } else if starts_with_kw("object") {
        Some("object".to_string())
      } else if d.kind == DeclarationKind::Interface {
        // `sealed trait` too.
        Some("trait".to_string())
      } else {
        None
      }
    }
    "kotlin" => {
      if contains_kw_pair("data", "class") {
        Some("data class".to_string())
      } else if contains_kw_pair("enum", "class") {
        Some("enum class".to_string())
      } else if contains_kw_pair("sealed", "class") {
        Some("sealed class".to_string())
      } else if contains_kw_pair("companion", "object") {
        Some("companion object".to_string())
      } else if starts_with_kw("object") {
        Some("object".to_string())
      } else {
        None
      }
    }
    "java" => {
      if starts_with_kw("record") {
        Some("record".to_string())
      } else if starts_with_kw("enum") {
        Some("enum".to_string())
      } else if starts_with_kw("interface") {
        Some("interface".to_string())
      } else {
        None
      }
    }
    "csharp" => {
      if contains_kw_pair("record", "struct") {
        Some("record struct".to_string())
      } else if starts_with_kw("record") {
        Some("record".to_string())
      } else {
        None
      }
    }
    _ => None,
  }
}

fn _modifiers(d: &Declaration, lang: &str) -> Vec<String> {
  let want: &[&str] = match lang {
    "rust" => &["async", "unsafe", "const", "extern"],
    "python" => &["async"],
    "typescript" => &["async", "static", "abstract", "readonly", "override"],
    "java" => &[
      "static",
      "abstract",
      "final",
      "synchronized",
      "default",
      "native",
    ],
    "kotlin" => &[
      "suspend", "open", "inner", "value", "inline", "infix", "tailrec", "operator", "abstract",
      "override", "sealed", "final",
    ],
    "scala" => &[
      "sealed", "final", "abstract", "implicit", "inline", "lazy", "override",
    ],
    "csharp" => &[
      "partial", "sealed", "static", "abstract", "virtual", "override", "async",
    ],
    _ => &[],
  };
  if want.is_empty() {
    return Vec::new();
  }
  // Stop scanning once we hit the actual declaration keyword — anything
  // beyond is the name/parameter list, not a modifier.
  let stop_words: &[&str] = match lang {
    "rust" => &["fn", "trait", "struct", "enum", "impl", "type", "mod"],
    "python" => &["def", "class"],
    "typescript" => &[
      "function",
      "class",
      "interface",
      "enum",
      "type",
      "const",
      "let",
      "var",
    ],
    "java" => &["class", "interface", "enum", "record", "void"],
    "kotlin" => &["fun", "class", "interface", "object", "enum", "val", "var"],
    "scala" => &["def", "class", "trait", "object", "val", "var", "type"],
    "csharp" => &["class", "interface", "struct", "record", "enum", "void"],
    _ => &[],
  };

  let mut out = Vec::new();
  for tok in d.signature.split_whitespace() {
    if stop_words.contains(&tok) {
      break;
    }
    if want.contains(&tok) {
      out.push(tok.to_string());
    }
  }

  // Python decorators land in `attrs`, not the signature line.
  if lang == "python" {
    for a in &d.attrs {
      let trimmed = a.trim_start_matches('@');
      let name = trimmed.split('(').next().unwrap_or(trimmed).trim();
      match name {
        "classmethod" => out.push("classmethod".to_string()),
        "staticmethod" => out.push("static".to_string()),
        "abstractmethod" => out.push("abstract".to_string()),
        "property" => out.push("property".to_string()),
        _ => {}
      }
    }
  }

  out
}

fn _deprecated(d: &Declaration, lang: &str) -> bool {
  let attr_has = |needle: &str| d.attrs.iter().any(|a| a.contains(needle));
  let doc_has = |needle: &str| {
    d.docs
      .iter()
      .chain(d.group.iter().flat_map(|g| &g.docs))
      .any(|x| x.contains(needle))
  };
  match lang {
    "rust" => attr_has("#[deprecated") || attr_has("#[ deprecated"),
    "python" => {
      attr_has("@deprecated") || attr_has("@typing.deprecated") || attr_has("@warnings.deprecated")
    }
    "typescript" => doc_has("@deprecated") || attr_has("@deprecated"),
    "java" | "kotlin" => attr_has("@Deprecated"),
    "scala" => attr_has("@deprecated"),
    "csharp" => attr_has("[Obsolete") || attr_has("[ Obsolete"),
    // Go convention: a `Deprecated:` paragraph in the doc comment.
    // A group's comment deprecates every member of the group, so
    // `doc_has` reads the group's docs alongside the declaration's.
    "go" => doc_has("Deprecated:"),
    _ => false,
  }
}

// --- Renderers ---

/// Generate a dynamic legend based on what token types are actually
/// present in the digest output. Avoids showing tokens that never appear.
fn _generate_digest_legend(results: &[ParseResult]) -> String {
  let mut has_callable = false;
  let mut has_overloads = false;
  let mut has_modifiers = false;
  let mut has_deprecated = false;

  for r in results {
    _scan_siblings_for_legend(
      &r.declarations,
      &mut has_callable,
      &mut has_overloads,
      &mut has_modifiers,
      &mut has_deprecated,
    );
  }

  let mut entries: Vec<&'static str> = Vec::new();
  if has_callable {
    entries.push("name() = callable");
  }
  if has_overloads {
    entries.push("[N×] = N overloads");
  }
  if has_modifiers {
    entries.push("[m] = modifier");
  }
  if has_deprecated {
    entries.push("[deprecated] = deprecated");
  }

  if entries.is_empty() {
    return String::new();
  }

  format!("# legend: {}\n", entries.join(" · "))
}

/// Walk a list of sibling declarations looking for legend-relevant signals.
/// `has_overloads` mirrors `_collapse_overloads`'s actual collapse rule
/// (adjacent same-kind same-name callables in source order) rather than
/// scanning the rendered name for `[N×]` — the legend runs on the raw IR
/// before `_collapse_overloads` rewrites any names, so a substring check
/// would never match.
fn _scan_siblings_for_legend(
  siblings: &[Declaration],
  has_callable: &mut bool,
  has_overloads: &mut bool,
  has_modifiers: &mut bool,
  has_deprecated: &mut bool,
) {
  use DeclarationKind::*;
  if !*has_overloads {
    for w in siblings.windows(2) {
      if w[0].kind == w[1].kind
        && w[0].name == w[1].name
        && matches!(
          w[0].kind,
          Method | Function | Constructor | Destructor | Operator
        )
      {
        *has_overloads = true;
        break;
      }
    }
  }
  for d in siblings {
    if !*has_callable
      && matches!(
        d.kind,
        Method | Function | Constructor | Destructor | Operator
      )
    {
      *has_callable = true;
    }
    if !*has_modifiers && !d.modifiers.is_empty() {
      *has_modifiers = true;
    }
    if !*has_deprecated && d.deprecated {
      *has_deprecated = true;
    }
    _scan_siblings_for_legend(
      &d.children,
      has_callable,
      has_overloads,
      has_modifiers,
      has_deprecated,
    );
  }
}

/// Map a line count to a coarse size bucket. Lets agents pick whether
/// to read the file in full or just the digest.
fn _size_label(line_count: usize) -> &'static str {
  match line_count {
    0..=50 => "tiny",
    51..=200 => "small",
    201..=600 => "medium",
    601..=1500 => "large",
    _ => "xlarge",
  }
}

pub fn render_map(result: &ParseResult, opts: &MapOptions) -> String {
  render_map_units(result, opts)
    .iter()
    .map(|u| u.text.as_str())
    .collect::<Vec<_>>()
    .join("\n")
}

/// What a map is assembled from: one piece of text plus the structure that text
/// does not carry.
///
/// [`render_map`] joins the text and drops the rest, which is all a reader needs.
/// A caller that has to *shorten* a map needs the rest: which declaration a piece
/// renders, and which declaration encloses it. Rendered text answers neither
/// question. Indentation looks like an answer and is not one — a doc comment
/// keeps the indentation it had in the source, so its continuation lines land at
/// arbitrary columns, and a separator has no indentation at all.
#[derive(Debug, Clone)]
pub struct MapUnit {
  /// The text [`render_map`] writes for this piece.
  pub text: String,
  /// What this piece is, and for a declaration, which one.
  pub kind: MapUnitKind,
  /// The declaration this piece nests under, `None` at the top level.
  pub parent: Option<usize>,
}

/// What a [`MapUnit`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapUnitKind {
  /// The file header or a parse warning: not a declaration, and a map missing
  /// one reads as a map of a different file.
  Preamble,
  /// One declaration together with its doc comment, and for the first
  /// rendered member of a declaration group, the group's comment.
  ///
  /// `id` numbers the declaration in pre-order over the whole tree, counting
  /// the declarations [`MapOptions`] filtered out as well, so the number means
  /// the same thing in every render of one file and two renders can be matched
  /// against each other.
  Declaration { id: usize },
  /// A `... +N more member(s)` marker: a statement about the enclosing type
  /// rather than a declaration of its own.
  MoreMembers,
  /// The blank line between items, which carries no structure.
  Separator,
}

impl MapUnit {
  fn preamble(text: String) -> Self {
    Self {
      text,
      kind: MapUnitKind::Preamble,
      parent: None,
    }
  }

  fn separator() -> Self {
    Self {
      text: String::new(),
      kind: MapUnitKind::Separator,
      parent: None,
    }
  }
}

/// The map as the units it is assembled from, rather than as one string.
pub fn render_map_units(result: &ParseResult, opts: &MapOptions) -> Vec<MapUnit> {
  let mut units = vec![MapUnit::preamble(_format_file_header(
    &format!("# {}", result.path.display()),
    result,
  ))];
  if let Some(warn) = _format_error_warning(result) {
    units.push(MapUnit::preamble(warn));
  }
  let mut next_id = 0usize;
  let mut prev_group = None;
  for decl in &result.declarations {
    let mut group_docs = Vec::new();
    if _map_eligible(decl, opts) {
      _close_group_gap(decl, prev_group, opts, &mut units);
      _push_group_docs(decl, prev_group, opts, "", &mut group_docs);
      prev_group = _group_id(decl);
    }
    _render_decl(decl, opts, 0, None, group_docs, &mut next_id, &mut units);
  }
  units
}

/// Which group a declaration belongs to, for the renderer's "same group as
/// the one before it?" question.
///
/// The block's start line, not its prose: two adjacent blocks can carry
/// the same comment verbatim, and a boilerplate banner or a
/// `// Deprecated: …` line over each of them is the case where they do.
fn _group_id(decl: &Declaration) -> Option<usize> {
  decl.group.as_ref().map(|g| g.start_line)
}

/// Members of one block render as one block.
///
/// A type pushes a blank line after itself, which for a `type ( … )`
/// group would separate every member after the first from the `[group]`
/// line documenting it, so this closes the gap. A member set off by a
/// blank line reads as an undocumented declaration of its own, which is
/// the misreading the marker exists to prevent.
///
/// Gated on the same option as [`_push_group_docs`], since the two are one
/// feature: with no `[group]` line on screen there is nothing for the
/// closed gap to attach a member to, and closing it anyway would tell the
/// reader by spacing alone which block carries the comment they asked to
/// hide.
fn _close_group_gap(
  decl: &Declaration,
  prev: Option<usize>,
  opts: &MapOptions,
  out: &mut Vec<MapUnit>,
) {
  if !opts.include_docs || prev.is_none() || _group_id(decl) != prev {
    return;
  }
  if out.last().is_some_and(|u| u.kind == MapUnitKind::Separator) {
    out.pop();
  }
}

/// Appends a declaration group's shared documentation to `out`, the lines
/// rendered above the first member of the group that renders, once per group.
///
/// The lines carry a `[group]` marker because printing them bare is the bug
/// they exist to fix: a comment written about a whole `const ( … )` block,
/// set directly above the block's first member, reads exactly like that
/// member's own doc comment (issue #46). `prev` identifies the previous
/// rendered sibling's group, which is how a group prints once rather than
/// once per member — and how the run ends when a declaration outside the
/// group follows.
///
/// Every physical line gets the marker, because the reader is told to
/// classify lines by it: one `/* … */` comment is a single `docs` entry
/// spanning several lines, and an unmarked continuation of it reads as the
/// following symbol's own documentation.
fn _push_group_docs(
  decl: &Declaration,
  prev: Option<usize>,
  opts: &MapOptions,
  prefix: &str,
  out: &mut Vec<String>,
) {
  let Some(group) = &decl.group else { return };
  if !opts.include_docs || _group_id(decl) == prev {
    return;
  }
  for d in _clip_docs(&group.docs, opts.max_doc_lines) {
    for line in d.trim_end_matches(&['\r', '\n'][..]).split('\n') {
      out.push(format!(
        "{}{} {}",
        prefix,
        "[group]".dimmed(),
        line.trim_end_matches('\r')
      ));
    }
  }
}
fn _format_file_header(prefix: &str, result: &ParseResult) -> String {
  let counts = _collect_counts(&result.declarations);
  // Lead with size bucket + raw counts. Char count is intentionally
  // raw rather than a token estimate — tokenizers vary, and a single
  // chars/4 number printed authoritatively would mislead. Agents that
  // care can divide by their tokenizer's empirical ratio.
  let mut parts = vec![
    format!("[{}]", _size_label(result.line_count)),
    format!("{} lines", result.line_count),
    format!("{} chars", result.source.len()),
  ];

  if result.language == "markdown" {
    // Frontmatter first: it leads the file and leads the outline, so the
    // header should read in the same order the body does.
    let order = [
      ("frontmatter", "frontmatter"),
      ("headings", "headings"),
      ("code_blocks", "code blocks"),
    ];
    for (key, label) in order {
      let n = counts.get(key).copied().unwrap_or(0);
      if n > 0 {
        parts.push(format!("{} {}", n, label));
      }
    }
  } else {
    let order = [
      ("types", "types"),
      ("methods", "methods"),
      ("fields", "fields"),
    ];
    for (key, label) in order {
      let n = counts.get(key).copied().unwrap_or(0);
      if n > 0 {
        parts.push(format!("{} {}", n, label));
      }
    }
  }
  format!("{} ({})", prefix.blue().bold(), parts.join(", ").dimmed())
}

fn _format_error_warning(result: &ParseResult) -> Option<String> {
  if result.error_count == 0 {
    return None;
  }
  let plural = if result.error_count != 1 { "s" } else { "" };
  Some(
    format!(
      "# WARNING: {} parse error{} — output may be incomplete",
      result.error_count, plural
    )
    .red()
    .to_string(),
  )
}

fn _collect_counts(decls: &[Declaration]) -> std::collections::HashMap<&'static str, usize> {
  use DeclarationKind::*;
  let mut out = std::collections::HashMap::new();
  out.insert("types", 0);
  out.insert("methods", 0);
  out.insert("fields", 0);
  out.insert("headings", 0);
  out.insert("code_blocks", 0);
  out.insert("frontmatter", 0);

  let mut stack: Vec<&Declaration> = decls.iter().collect();
  while let Some(d) = stack.pop() {
    let k = &d.kind;
    match k {
      Class | Struct | Interface | Record | Enum => *out.get_mut("types").unwrap() += 1,
      Method | Function | Constructor | Destructor | Operator => {
        *out.get_mut("methods").unwrap() += 1
      }
      Field | Property | Event | Indexer => *out.get_mut("fields").unwrap() += 1,
      Heading => *out.get_mut("headings").unwrap() += 1,
      CodeBlock => *out.get_mut("code_blocks").unwrap() += 1,
      Frontmatter => *out.get_mut("frontmatter").unwrap() += 1,
      _ => {}
    }
    for child in &d.children {
      stack.push(child);
    }
  }
  out
}

fn _render_decl(
  decl: &Declaration,
  opts: &MapOptions,
  indent: usize,
  parent: Option<usize>,
  group_docs: Vec<String>,
  next_id: &mut usize,
  out: &mut Vec<MapUnit>,
) {
  use DeclarationKind::*;

  let push_docs = |prefix: &str, lines_out: &mut Vec<String>| {
    for d in _clip_docs(&decl.docs, opts.max_doc_lines) {
      lines_out.push(format!(
        "{}{}",
        prefix,
        d.trim_end_matches(&['\r', '\n'][..])
      ));
    }
  };

  let id = *next_id;
  *next_id += 1;

  if !_map_eligible(decl, opts) {
    // Number the subtree anyway: a declaration's number has to name the same
    // declaration whatever the options dropped, or two renders of one file
    // cannot be matched against each other.
    *next_id += _decl_count(decl);
    return;
  }

  let prefix = "    ".repeat(indent);

  // The declaration and its doc comment go out as one unit, so a consumer that
  // drops the declaration cannot leave the comment behind to read as
  // documentation of whatever follows it. The group's comment rides in the
  // same unit, for the same reason.
  let mut unit: Vec<String> = group_docs;
  if opts.include_docs && !decl.docs.is_empty() && !decl.docs_inside {
    push_docs(&prefix, &mut unit);
  }

  let attrs_prefix = if opts.include_attributes && !decl.attrs.is_empty() {
    format!("{} ", decl.attrs.join(" "))
  } else {
    String::new()
  };

  let suffix = if opts.include_line_numbers {
    decl.lines_suffix()
  } else {
    String::new()
  };

  if decl.kind == Namespace {
    unit.push(format!(
      "{}namespace {}",
      prefix,
      decl.name.magenta().bold()
    ));
  } else {
    let signature = decl.shown_signature();
    unit.push(format!("{prefix}{attrs_prefix}{signature}{suffix}"));
  }

  if opts.include_docs && !decl.docs.is_empty() && decl.docs_inside {
    let inner_prefix = "    ".repeat(indent + 1);
    push_docs(&inner_prefix, &mut unit);
  }
  out.push(MapUnit {
    text: unit.join("\n"),
    kind: MapUnitKind::Declaration { id },
    parent,
  });

  // `--max-members` caps how many members a type renders; the remainder
  // is reported, never silently dropped (issues #37 / #32).
  let cap = if _is_capped_type(&decl.kind) {
    opts.max_members.unwrap_or(usize::MAX)
  } else {
    usize::MAX
  };
  let visible = |d: &Declaration| _map_eligible(d, opts);
  let mut shown = 0usize;
  let mut hidden = 0usize;
  let child_prefix = "    ".repeat(indent + 1);
  let mut prev_group = None;
  for child in &decl.children {
    if visible(child) && _counts_toward_member_cap(&child.kind) {
      if shown >= cap {
        hidden += 1;
        *next_id += 1 + _decl_count(child);
        continue;
      }
      shown += 1;
    }
    let mut group_docs = Vec::new();
    if visible(child) {
      _close_group_gap(child, prev_group, opts, out);
      _push_group_docs(child, prev_group, opts, &child_prefix, &mut group_docs);
      prev_group = _group_id(child);
    }
    _render_decl(child, opts, indent + 1, Some(id), group_docs, next_id, out);
  }
  if hidden > 0 {
    out.push(MapUnit {
      text: format!(
        "{}    ... +{} more member(s) (raise --max-members)",
        prefix, hidden
      )
      .dimmed()
      .to_string(),
      kind: MapUnitKind::MoreMembers,
      parent: Some(id),
    });
  }

  if indent == 0
    || matches!(
      decl.kind,
      Class | Struct | Interface | Record | Enum | Namespace
    )
  {
    out.push(MapUnit::separator());
  }
}

/// Declarations under `decl`, `decl` itself excluded.
fn _decl_count(decl: &Declaration) -> usize {
  decl.children.iter().map(|c| 1 + _decl_count(c)).sum()
}

fn _clip_docs(docs: &[String], limit: usize) -> Vec<String> {
  if docs.len() <= limit {
    docs.to_vec()
  } else {
    let mut clipped = docs[..limit].to_vec();
    // A block comment is one entry.
    let hidden = docs[limit..]
      .iter()
      .map(|d| d.trim_end().lines().count().max(1));
    clipped.push(format!("... {} more line(s)", hidden.sum::<usize>()));
    clipped
  }
}

pub fn render_digest(
  results: &[ParseResult],
  opts: &DigestOptions,
  root: Option<&std::path::Path>,
) -> String {
  if results.is_empty() {
    return "# no files\n".to_string();
  }

  let default_root = results[0].path.parent().unwrap_or(std::path::Path::new(""));
  let root = root.unwrap_or(default_root);

  let mut grouped: std::collections::BTreeMap<&std::path::Path, Vec<&ParseResult>> =
    std::collections::BTreeMap::new();
  for r in results {
    let parent = r.path.parent().unwrap_or(std::path::Path::new(""));
    grouped.entry(parent).or_default().push(r);
  }

  // Check if all files failed to parse — surface a batch warning.
  let all_failed = !results.is_empty() && results.iter().all(|r| r.error_count > 0);
  let batch_warning = if all_failed {
    Some(format!(
      "# BATCH WARNING: All {} files failed to parse — output may be incomplete",
      results.len()
    ))
  } else {
    None
  };

  // Top-of-output legend so an agent reading the digest cold knows
  // what the compact tokens mean.
  let legend = _generate_digest_legend(results);
  let mut lines = if legend.is_empty() {
    vec![]
  } else {
    vec![legend.dimmed().to_string()]
  };

  // Batch warning comes after legend but before content.
  if let Some(warn) = batch_warning {
    lines.push(warn.red().to_string());
  }
  for (dir, res) in grouped {
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    lines.push(format!("{}/", rel.display().to_string().cyan().bold()));
    for r in res {
      lines.extend(_digest_one(r, opts));
    }
    lines.push(String::new());
  }

  let mut out = lines.join("\n");
  out = out.trim_end().to_string();
  out.push('\n');
  out
}

fn _digest_one(result: &ParseResult, opts: &DigestOptions) -> Vec<String> {
  let name = result
    .path
    .file_name()
    .unwrap_or_default()
    .to_string_lossy();
  let mut lines = vec![_format_file_header(&format!("  {}", name), result)];
  if let Some(warn) = _format_error_warning(result) {
    lines.push(format!("  {}", warn));
  }

  if result.language == "markdown" {
    let toc = _digest_markdown(&result.declarations, opts, 4, 1);
    if toc.is_empty() {
      if let Some(last) = lines.last_mut() {
        last.push_str("  # empty");
      }
      return lines;
    }
    lines.extend(toc);
    return lines;
  }

  let types = _flatten_types(&result.declarations, "", result.language, opts);
  let free_functions = _flatten_free_functions(&result.declarations, opts);

  if types.is_empty() && free_functions.is_empty() {
    if let Some(last) = lines.last_mut() {
      last.push_str("  # no declarations");
    }
    return lines;
  }

  for t in types {
    let mut header = String::from("    ");
    // Inline attrs (e.g. `#[derive(Debug)]`, `@dataclass`) before the
    // kind keyword. The adapter populated `attrs` already; we just
    // surface a short joined form (skip overly long attr lists).
    let attrs_inline = if opts.include_attributes {
      _format_inline_attrs(&t.attrs)
    } else {
      String::new()
    };
    if !attrs_inline.is_empty() {
      header.push_str(&attrs_inline);
      header.push(' ');
    }
    // Prefer `native_kind` (`trait`, `case class`, `data class`, …)
    // when the adapter set it; fall back to the canonical kind.
    let kind_str = t.native_kind.as_deref().unwrap_or(t.kind.as_str());
    // Modifiers (abstract / sealed / final / partial / …) — but skip
    // ones the native_kind already names, so we don't render
    // "sealed sealed class" for `sealed class Foo`.
    for m in &t.modifiers {
      if !kind_str.split_whitespace().any(|w| w == m) {
        header.push_str(&format!("{} ", m.dimmed()));
      }
    }
    header.push_str(&kind_str.italic().to_string());
    header.push(' ');
    header.push_str(&t.name.green().bold().to_string());
    if !t.bases.is_empty() {
      header.push_str(" : ");
      header.push_str(&t.bases.join(", "));
    }
    if t.deprecated {
      header.push_str(&format!(" {}", "[deprecated]".red()));
    }
    if opts.include_line_numbers {
      header.push_str(&t.lines_suffix());
    }
    lines.push(header);

    let members = _digest_members(&t, opts);
    if !members.is_empty() {
      // Cap the *raw* member list, then collapse survivors for
      // display — so the "+N more" count and the JSON payload's
      // `dropped_members` count the same declarations even when
      // overloads collapse into one token.
      let cap = std::cmp::min(members.len(), opts.max_members_per_type);
      let dropped = members.len() - cap;
      let collapsed = _collapse_overloads(members[..cap].iter().map(|d| (*d).clone()).collect());
      let tokens: Vec<String> = collapsed.iter().map(_format_member_token).collect();
      lines.extend(_wrap_tokens(&tokens, 100, "      "));
      if dropped > 0 {
        lines.push(format!("      ... +{} more", dropped).dimmed().to_string());
      }
    }
  }

  if !free_functions.is_empty() {
    // Free functions are not members of a type, so `--max-members`
    // does not apply — matching the JSON payload, which never caps
    // them. Capping here without a marker was silent truncation.
    let collapsed = _collapse_overloads(free_functions.iter().map(|d| (*d).clone()).collect());
    let tokens: Vec<String> = collapsed.iter().map(_format_member_token).collect();
    lines.extend(_wrap_tokens(&tokens, 100, "    "));
  }

  lines
}

/// Render a single member as a compact token for the digest list.
fn _format_member_token(m: &Declaration) -> String {
  let mut s = String::new();
  for mod_ in &m.modifiers {
    s.push_str(&format!("[{}] ", mod_.dimmed()));
  }
  let is_callable = matches!(
    m.kind,
    DeclarationKind::Method
      | DeclarationKind::Function
      | DeclarationKind::Constructor
      | DeclarationKind::Destructor
      | DeclarationKind::Operator
  );
  if is_callable {
    // Display name might already carry an overload-count suffix
    // ("foo [3×]") that `_collapse_overloads` attached — keep it
    // outside the parens.
    if let Some((base, suffix)) = m.name.rsplit_once(' ') {
      if suffix.starts_with('[') {
        s.push_str(&format!("{}() {}", base.yellow(), suffix.dimmed()));
      } else {
        s.push_str(&format!("{}()", m.name.yellow()));
      }
    } else {
      s.push_str(&format!("{}()", m.name.yellow()));
    }
  } else {
    s.push_str(&format!(
      "{} [{}]",
      m.name.yellow(),
      m.kind.as_str().dimmed()
    ));
  }
  if m.deprecated {
    s.push_str(&format!(" {}", "[deprecated]".red()));
  }
  s
}

/// Collapse adjacent same-name callables into one token with a `[N×]`
/// suffix. Saves a noisy line on overload-heavy languages (Java/C# in
/// particular). Operates on owned `Declaration`s so the renderer can
/// rewrite the `name`.
///
/// A Python property's `@size.setter`, `@size.deleter`, or `@size.getter`
/// right after the `size` property folds into it with no count, carrying
/// `[deprecated]` over if the accessor has it: the accessors belong to one
/// property. Other same-name members that are not callable, such as C#
/// delegates `H` and `H<T>` or a property beside its explicit interface
/// implementation, stay separate.
fn _collapse_overloads(members: Vec<Declaration>) -> Vec<Declaration> {
  let mut out: Vec<Declaration> = Vec::with_capacity(members.len());
  for m in members {
    let is_callable = matches!(
      m.kind,
      DeclarationKind::Method
        | DeclarationKind::Function
        | DeclarationKind::Constructor
        | DeclarationKind::Destructor
        | DeclarationKind::Operator
    );
    let is_accessor = m.kind == DeclarationKind::Property
      && m
        .attrs
        .iter()
        .any(|a| crate::adapters::python::accessor_target(a) == Some(m.name.as_str()));
    if is_accessor {
      if let Some(prev) = out.last_mut() {
        if prev.kind == m.kind && prev.name == m.name {
          prev.deprecated |= m.deprecated;
          continue;
        }
      }
    } else if is_callable {
      if let Some(prev) = out.last_mut() {
        if prev.kind == m.kind {
          let prev_base = prev
            .name
            .rsplit_once(' ')
            .filter(|(_, s)| s.starts_with('['))
            .map(|(b, _)| b)
            .unwrap_or(prev.name.as_str());
          if prev_base == m.name {
            let count = prev
              .name
              .rsplit_once(' ')
              .and_then(|(_, s)| {
                s.strip_prefix('[')
                  .and_then(|s| s.strip_suffix("×]"))
                  .and_then(|s| s.parse::<usize>().ok())
              })
              .unwrap_or(1)
              + 1;
            prev.name = format!("{} [{}×]", prev_base, count);
            continue;
          }
        }
      }
    }
    out.push(m);
  }
  out
}

/// Pick a small subset of attrs worth showing inline before the kind
/// keyword. We surface short attrs (under 40 chars combined) to avoid
/// noise. Long ones (full `#[derive(Debug, Clone, PartialEq, Eq, …)]`)
/// stay in the outline-only attrs prefix.
fn _format_inline_attrs(attrs: &[String]) -> String {
  if attrs.is_empty() {
    return String::new();
  }
  let joined = attrs.join(" ");
  if joined.len() > 40 {
    // Fall back to a short marker so the reader knows attrs exist
    // without flooding the line.
    return format!(
      "[{}attr{}]",
      attrs.len(),
      if attrs.len() == 1 { "" } else { "s" }
    )
    .dimmed()
    .to_string();
  }
  joined.dimmed().to_string()
}

/// The qualified path of `d` under `parents` when its language does not
/// name it `parents` + `d.name`: a declaration written in one scope that
/// defines a name in another — Ruby's `class ::Top`, Elixir's
/// `defmodule Elixir.Top` or a `defimpl` inside a module. `None`: the usual
/// path. Every reader that builds a qualified name from the nesting asks
/// this first — `digest`, `show`, and the call graph — so the declaration
/// can stay where `map` outlines it. Each rule sits beside its adapter.
pub(crate) fn qualified_path(
  language: &str,
  parents: &[String],
  d: &Declaration,
) -> Option<Vec<String>> {
  match language {
    "elixir" => crate::adapters::elixir::qualified_path(parents, d),
    "go" => crate::adapters::go::qualified_path(parents, d),
    "ruby" => crate::adapters::ruby::qualified_path(parents, d),
    _ => None,
  }
}

fn _flatten_types(
  decls: &[Declaration],
  prefix: &str,
  language: &str,
  opts: &DigestOptions,
) -> Vec<Declaration> {
  use DeclarationKind::*;
  let mut out = Vec::new();
  for d in decls {
    if d.kind == Namespace {
      // Private namespaces (Rust `mod tests`, private inline mods)
      // are dropped subtree-and-all under the public-only view, the
      // same way the JSON filter treats them.
      if d.visibility == "private" && !opts.include_private {
        continue;
      }
      let parents: Vec<String> = prefix
        .strip_suffix('.')
        .map(|p| vec![p.to_string()])
        .unwrap_or_default();
      let new_prefix = if let Some(path) = qualified_path(language, &parents, d) {
        format!("{}.", path.join("."))
      } else {
        // PHP digest v1 retains the source spelling of a braced namespace.
        let name = if language == "php" {
          d.name.clone()
        } else {
          dotted(&d.name)
        };
        format!("{prefix}{name}.")
      };
      out.extend(_flatten_types(&d.children, &new_prefix, language, opts));
    } else if matches!(d.kind, Class | Struct | Interface | Record | Enum) {
      if d.visibility == "private" && !opts.include_private {
        continue;
      }
      let mut qualified = d.clone();
      let parents: Vec<String> = prefix
        .strip_suffix('.')
        .map(|p| vec![p.to_string()])
        .unwrap_or_default();
      if let Some(path) = qualified_path(language, &parents, d) {
        qualified.name = path.join(".");
      } else if !prefix.is_empty() {
        qualified.name = format!("{}{}", prefix, d.name);
      }
      let new_prefix = format!("{}.", qualified.name);
      out.push(qualified);
      out.extend(_flatten_types(&d.children, &new_prefix, language, opts));
    }
  }
  out
}

fn _flatten_free_functions<'a>(
  decls: &'a [Declaration],
  opts: &DigestOptions,
) -> Vec<&'a Declaration> {
  use DeclarationKind::*;
  let mut out = Vec::new();
  for d in decls {
    if d.kind == Namespace {
      // Same private-namespace gate as `_flatten_types`: a private
      // `mod` hides its subtree from the public-only view.
      if d.visibility == "private" && !opts.include_private {
        continue;
      }
      out.extend(_flatten_free_functions(&d.children, opts));
    } else if matches!(d.kind, Class | Struct | Interface | Record | Enum) {
      continue;
    } else {
      if !_member_visible(d, opts.include_fields, opts.include_private) {
        continue;
      }
      out.push(d);
    }
  }
  out
}

fn _digest_members<'a>(type_decl: &'a Declaration, opts: &DigestOptions) -> Vec<&'a Declaration> {
  let mut members = Vec::new();
  for c in &type_decl.children {
    // Nested types and enum variants via the shared predicate: neither
    // is a member for display or capping purposes (types render as
    // their own flattened entries; variants are never listed here).
    if !_counts_toward_member_cap(&c.kind) {
      continue;
    }
    if !_member_visible(c, opts.include_fields, opts.include_private) {
      continue;
    }
    members.push(c);
  }
  members
}

fn _wrap_tokens(tokens: &[String], width: usize, indent: &str) -> Vec<String> {
  if tokens.is_empty() {
    return Vec::new();
  }
  let mut out = Vec::new();
  let mut cur = indent.to_string();
  for tok in tokens {
    let piece = if cur == indent {
      tok.clone()
    } else {
      format!("  {}", tok)
    };
    if cur.len() + piece.len() > width && cur != indent {
      out.push(cur);
      cur = format!("{}{}", indent, tok);
    } else {
      cur.push_str(&piece);
    }
  }
  if cur != indent {
    out.push(cur);
  }
  out
}

#[derive(Debug, Serialize)]
pub struct SymbolMatch {
  pub qualified_name: String,
  pub kind: String,
  pub start_line: usize,
  pub end_line: usize,
  pub source: String,
  #[serde(skip)]
  pub(crate) exact: bool,
  /// See [`crate::adapters::cpp::is_prototype`].
  #[serde(skip)]
  pub(crate) is_prototype: bool,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub ancestor_signatures: Vec<String>,
}

/// Splits a namespace path on dotted, C++, and PHP separators.
pub fn qualified_segments(name: &str) -> impl Iterator<Item = &str> {
  name.split("::").flat_map(|s| s.split(['.', '\\']))
}

/// Spells a qualified namespace path with dots. See [`qualified_segments`].
pub fn dotted(name: &str) -> String {
  if is_free_text(name) {
    return name.to_string();
  }
  qualified_segments(name).collect::<Vec<_>>().join(".")
}

/// Whether a namespace's name is a label, as the `describe "f(a \\ b)"` of
/// ExUnit gives one, and no path.
fn is_free_text(name: &str) -> bool {
  name.contains(' ')
}

/// Returns the declaration path shared by symbol lookup, suggestions, and
/// revision history.
pub(crate) fn declaration_trail(
  language: &str,
  parents: &[String],
  d: &Declaration,
) -> Vec<String> {
  if let Some(path) = qualified_path(language, parents, d) {
    return path
      .iter()
      .flat_map(|p| p.split('.').filter(|s| !s.is_empty()))
      .map(str::to_string)
      .collect();
  }

  let mut trail = parents.to_vec();
  match d.kind {
    DeclarationKind::Namespace if !is_free_text(&d.name) => trail.extend(
      qualified_segments(&d.name)
        .filter(|s| !s.is_empty())
        .map(str::to_string),
    ),
    DeclarationKind::Heading if !d.name.is_empty() => trail.push(d.name.clone()),
    _ => {
      // Dotted names such as SQL's schema-qualified tables or Elixir modules
      // provide several segments. An operator made of dots (`..`) still
      // occupies one segment.
      trail.extend(
        d.name
          .split('.')
          .filter(|s| !s.is_empty())
          .map(str::to_string),
      );
      if trail.len() == parents.len() && !d.name.is_empty() {
        trail.push(d.name.clone());
      }
    }
  }
  trail
}

enum SymbolQuery<'a> {
  Markdown { name: &'a str, parts: Vec<&'a str> },
  Code { name: &'a str, anchored: bool },
}

impl<'a> SymbolQuery<'a> {
  fn new(language: &str, name: &'a str) -> Self {
    if language == "markdown" {
      return Self::Markdown {
        name,
        parts: name.split('.').collect(),
      };
    }

    let anchored = match language {
      "cpp" => name.strip_prefix("::"),
      "php" => name.strip_prefix('\\'),
      _ => None,
    };
    Self::Code {
      name: anchored.unwrap_or(name),
      anchored: anchored.is_some(),
    }
  }

  fn matches(&self, trail: &[String], kind: &DeclarationKind) -> bool {
    match self {
      Self::Markdown { parts, .. } => {
        markdown_trail_matches(trail, parts, *kind == DeclarationKind::Heading)
      }
      Self::Code { name, anchored } => exact_trail_suffix(trail, name, *anchored, true),
    }
  }

  fn exact(&self, trail: &[String]) -> bool {
    match self {
      Self::Markdown { name, .. } => exact_trail_suffix(trail, name, false, false),
      Self::Code { .. } => true,
    }
  }
}

fn exact_trail_suffix(trail: &[String], mut name: &str, anchored: bool, native: bool) -> bool {
  for (index, segment) in trail.iter().enumerate().rev() {
    let Some(prefix) = name.strip_suffix(segment) else {
      return false;
    };
    if prefix.is_empty() {
      return !anchored || index == 0;
    }
    let remaining = if native {
      prefix
        .strip_suffix("::")
        .or_else(|| prefix.strip_suffix(['.', '\\']))
    } else {
      prefix.strip_suffix('.')
    };
    let Some(prefix) = remaining else {
      return false;
    };
    name = prefix;
  }
  false
}

/// Match dotted query parts against the end of a Markdown declaration trail.
fn markdown_trail_matches(trail: &[String], parts: &[&str], substring: bool) -> bool {
  // `memo[i][j]`: do `parts[..j]` match the end of `trail[..i]`? Memoized
  // because under substring matching a dotted segment can take several
  // groupings of the parts, and retrying them blindly grows combinatorially.
  fn go(
    trail: &[String],
    parts: &[&str],
    i: usize,
    j: usize,
    substring: bool,
    memo: &mut [Vec<Option<bool>>],
  ) -> bool {
    if j == 0 {
      return true;
    }
    if i == 0 {
      return false;
    }
    if let Some(known) = memo[i][j] {
      return known;
    }
    let segment = &trail[i - 1];
    let mut found = false;
    for taken in 1..=j {
      if taken > 1 && !segment.contains('.') {
        break;
      }
      let joined = parts[j - taken..j].join(".");
      let hit = if substring {
        segment.to_lowercase().contains(&joined.to_lowercase())
      } else {
        *segment == joined
      };
      if hit && go(trail, parts, i - 1, j - taken, substring, memo) {
        found = true;
        break;
      }
    }
    memo[i][j] = Some(found);
    found
  }
  // The declaration itself (the trail's last segment) must take the last
  // part, so the walk starts aligned at both ends.
  if trail.is_empty() {
    return parts.is_empty();
  }
  let mut memo = vec![vec![None; parts.len() + 1]; trail.len() + 1];
  go(trail, parts, trail.len(), parts.len(), substring, &mut memo)
}

pub fn find_symbols(result: &ParseResult, symbol: &str) -> Vec<SymbolMatch> {
  let query = SymbolQuery::new(result.language, symbol);
  let mut matches = Vec::new();
  _search_walk(
    &result.declarations,
    &result.source,
    result.language,
    Vec::new(),
    Vec::new(),
    &query,
    &mut matches,
  );
  matches
}

fn _search_walk(
  decls: &[Declaration],
  src: &[u8],
  language: &str,
  trail: Vec<String>,
  ancestors: Vec<&Declaration>,
  query: &SymbolQuery<'_>,
  out: &mut Vec<SymbolMatch>,
) {
  for d in decls {
    let new_trail = declaration_trail(language, &trail, d);
    if !d.name.is_empty() && query.matches(&new_trail, &d.kind) {
      let start = if d.doc_start_byte > 0 {
        std::cmp::max(d.doc_start_byte, d.start_byte)
      } else {
        d.start_byte
      };
      let end = d.end_byte;
      let source = String::from_utf8_lossy(&src[start..end]).to_string();

      out.push(SymbolMatch {
        qualified_name: new_trail.join("."),
        kind: d.kind.to_string(),
        start_line: d.start_line,
        end_line: d.end_line,
        source,
        exact: query.exact(&new_trail),
        is_prototype: crate::adapters::cpp::is_prototype(d),
        ancestor_signatures: ancestors.iter().map(|a| a.signature.clone()).collect(),
      });
    }

    if !d.children.is_empty() {
      let mut new_ancestors = ancestors.clone();
      new_ancestors.push(d);
      _search_walk(
        &d.children,
        src,
        language,
        new_trail,
        new_ancestors,
        query,
        out,
      );
    }
  }
}

/// Every code declaration's trail in `result`, as [`find_symbols`] matches
/// it: the names a rejected `show` query could have meant (#297). Markdown
/// is left out, since its headings already match loosely and `frontmatter`
/// and code blocks are names no one mistypes.
pub fn symbol_trails(result: &ParseResult) -> Vec<Vec<String>> {
  symbol_trails_where(result, |_| true)
}

/// [`symbol_trails`] for the declarations `keep` accepts.
fn symbol_trails_where(
  result: &ParseResult,
  keep: impl Fn(&Declaration) -> bool,
) -> Vec<Vec<String>> {
  fn walk(
    language: &str,
    decls: &[Declaration],
    trail: &[String],
    keep: &dyn Fn(&Declaration) -> bool,
    out: &mut Vec<Vec<String>>,
  ) {
    for d in decls {
      let child = declaration_trail(language, trail, d);
      if !d.name.is_empty() && d.kind != DeclarationKind::Heading && keep(d) {
        out.push(child.clone());
      }
      walk(language, &d.children, &child, keep, out);
    }
  }
  let mut out = Vec::new();
  if result.language != "markdown" {
    walk(result.language, &result.declarations, &[], &keep, &mut out);
  }
  out
}

/// Whether any *type* declaration in `results` matches `target` — the gate
/// that distinguishes "this type has no implementations" (a real answer)
/// from "no such type anywhere" (a rejected query, issue #36). Shared by
/// the CLI and MCP `implements` surfaces so the two cannot drift. Only
/// type-shaped kinds count as proof: a function named `helper` must not
/// validate `implements helper` — and a C# `delegate` is a declared type,
/// so a 0-match answer on one is legitimate.
pub fn implements_target_exists(results: &[ParseResult], target: &str) -> bool {
  results.iter().any(|r| {
    find_symbols(r, target)
      .iter()
      .any(|m| is_implementable(&m.kind))
  })
}

/// The kinds `implements` takes as a type.
fn is_implementable(kind: &str) -> bool {
  matches!(
    kind,
    "class" | "struct" | "interface" | "record" | "enum" | "delegate"
  )
}

/// The types `target` could have meant when `implements` finds none (#297).
pub fn implements_near_misses(
  results: &[ParseResult],
  target: &str,
) -> crate::near_miss::Suggestions {
  let trails: Vec<Vec<String>> = results
    .iter()
    .flat_map(|r| symbol_trails_where(r, |d| is_implementable(&d.kind.to_string())))
    .collect();
  crate::near_miss::suggest(target, &trails)
}

#[derive(Clone, Serialize)]
pub struct ImplMatch {
  pub path: String,
  pub start_line: usize,
  pub kind: String,
  pub name: String,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub via: Vec<String>,
}

pub fn find_implementations(
  results: &[ParseResult],
  type_name: &str,
  transitive: bool,
) -> Vec<ImplMatch> {
  let target = normalize_type_name(type_name);
  let mut all_types: Vec<(&std::path::Path, &Declaration)> = Vec::new();
  for r in results {
    _collect_candidate_types(&r.declarations, &r.path, &mut all_types);
  }

  let mut direct = Vec::new();
  for (path, d) in &all_types {
    for b in &d.bases {
      if normalize_type_name(b) == target {
        direct.push(_impl_match(path, d, Vec::new()));
        break;
      }
    }
  }

  if !transitive {
    return direct;
  }

  let mut out = direct.clone();
  let mut seen: std::collections::HashSet<(String, usize)> = std::collections::HashSet::new();
  for m in &direct {
    seen.insert((m.path.clone(), m.start_line));
  }

  // Nothing extends an enum, nor a struct in Rust: what extends a type of that
  // name is another's.
  let has_heirs = |m: &ImplMatch| match m.kind.as_str() {
    "enum" => false,
    "struct" => !m.path.ends_with(".rs"),
    _ => true,
  };
  let mut frontier: Vec<_> = direct.into_iter().filter(has_heirs).collect();
  while !frontier.is_empty() {
    let mut next_frontier = Vec::new();
    for parent in frontier {
      let parent_name = normalize_type_name(&parent.name);
      for (path, d) in &all_types {
        let key = (path.to_string_lossy().to_string(), d.start_line);
        if seen.contains(&key) {
          continue;
        }
        for b in &d.bases {
          if normalize_type_name(b) == parent_name {
            let mut chain = parent.via.clone();
            chain.push(parent.name.clone());
            let m = _impl_match(path, d, chain);
            seen.insert(key.clone());
            out.push(_impl_match(path, d, m.via.clone()));
            next_frontier.extend(Some(m).filter(has_heirs));
            break;
          }
        }
      }
    }
    frontier = next_frontier;
  }
  out
}

fn _collect_candidate_types<'a>(
  decls: &'a [Declaration],
  path: &'a std::path::Path,
  out: &mut Vec<(&'a std::path::Path, &'a Declaration)>,
) {
  use DeclarationKind::*;
  for d in decls {
    if matches!(d.kind, Class | Struct | Interface | Record | Enum) {
      out.push((path, d));
    }
    if !d.children.is_empty() {
      _collect_candidate_types(&d.children, path, out);
    }
  }
}

fn _impl_match(path: &std::path::Path, d: &Declaration, via: Vec<String>) -> ImplMatch {
  ImplMatch {
    path: path.to_string_lossy().to_string(),
    start_line: d.start_line,
    kind: d.kind.to_string(),
    name: d.name.clone(),
    via,
  }
}

/// The bare name a type reference names, which is what `implements` and the
/// call graph match a base by: generic arguments dropped wherever they appear,
/// then the last `.`, `::`, `\` or `#` segment. `Outer<String>.Inner` is `Inner`,
/// `Box<int>::type` is `type`, `\Ns\Root` is `Root` and `Map<K, List<V>>` is
/// `Map` (#212). Cutting at the first `<` instead kept the outer type and lost
/// the segment that names the base, so the base matched the wrong type.
pub(crate) fn normalize_type_name(name: &str) -> String {
  let flat = strip_type_arguments(name);
  let flat = flat.trim();
  let start = [
    flat.rfind('.').map(|i| i + 1),
    flat.rfind("::").map(|i| i + 2),
    flat.rfind('\\').map(|i| i + 1),
    flat.rfind('#').map(|i| i + 1),
  ]
  .into_iter()
  .flatten()
  .max()
  .unwrap_or(0);
  flat[start..].trim().to_string()
}

/// `Outer.Base` of `Outer<() -> Unit>.Base`.
pub(crate) fn strip_type_arguments(name: &str) -> String {
  let mut flat = String::with_capacity(name.len());
  // Inside the arguments, a `>` that ends an arrow (`fn() -> u32`, `Int =>
  // Int`) closes nothing, and neither does a comparison in parentheses, which
  // is how C++ writes one there (`Base<(N > 3)>`), nor anything in a quoted
  // literal (`Box<'('>`, TypeScript's ``Box<`a>b`>``). A `'` opens a character
  // literal only where one follows (`'x'`, `'\''`); otherwise it is a Rust
  // lifetime (`Ref<'a>`), which closes nothing.
  let chars: Vec<char> = name.trim().chars().collect();
  let mut depth = 0usize;
  let mut parens = 0usize;
  let mut prev = ' ';
  let mut i = 0usize;
  while i < chars.len() {
    let c = chars[i];
    let literal = depth > 0
      && match c {
        '"' | '`' => true,
        '\'' => chars.get(i + 1) == Some(&'\\') || chars.get(i + 2) == Some(&'\''),
        _ => false,
      };
    if literal {
      // Skip to the closing quote, past any escaped character.
      i += 1;
      while i < chars.len() && chars[i] != c {
        i += if chars[i] == '\\' { 2 } else { 1 };
      }
      i += 1;
      prev = c;
      continue;
    }
    match c {
      '(' if depth > 0 => parens += 1,
      ')' if depth > 0 => parens = parens.saturating_sub(1),
      '<' | '[' if parens == 0 => depth += 1,
      '>' if parens == 0 && prev != '-' && prev != '=' => depth = depth.saturating_sub(1),
      ']' if parens == 0 => depth = depth.saturating_sub(1),
      _ if depth == 0 => flat.push(c),
      _ => {}
    }
    prev = c;
    i += 1;
  }
  flat
}

fn _digest_markdown(
  decls: &[Declaration],
  opts: &DigestOptions,
  indent: usize,
  depth: usize,
) -> Vec<String> {
  let mut out = Vec::new();
  let pad = " ".repeat(indent);
  // Past `max_heading_depth` levels the headings stop nesting: they are
  // flattened at the last indent, not dropped. Dropping them left text and
  // `--json` disagreeing on which headings the file has, with no `+N more`
  // to say so (#78).
  let child_indent = if depth < opts.max_heading_depth {
    indent + 2
  } else {
    indent
  };
  for d in decls {
    if matches!(d.kind, DeclarationKind::Heading) {
      out.push(format!("{}{}{}", pad, d.signature, d.lines_suffix()));
      out.extend(_digest_markdown(&d.children, opts, child_indent, depth + 1));
    } else if matches!(d.kind, DeclarationKind::CodeBlock)
      && _member_visible(d, opts.include_fields, opts.include_private)
    {
      out.push(format!("{}{}{}", pad, d.signature, d.lines_suffix()));
    } else if matches!(d.kind, DeclarationKind::Frontmatter) {
      // Unconditional: for a file that is *only* frontmatter, dropping
      // this line under a preset would render the file as empty, which
      // is the miss this declaration exists to fix.
      out.push(format!("{}{}{}", pad, d.signature, d.lines_suffix()));
    }
  }
  out
}

fn _serialize_path<S: Serializer>(p: &Path, ser: S) -> Result<S::Ok, S::Error> {
  ser.serialize_str(&p.to_string_lossy())
}

// ---------------------------------------------------------------------------
// JSON rendering
//
// JSON is another view over the same Declaration graph that powers the
// terminal formatters.  The schema is versioned via the JSON_SCHEMA_*
// constants; bump those on breaking changes.
// ---------------------------------------------------------------------------

/// Respect MapOptions when serialising the declaration tree. `dropped`
/// accumulates how many members `max_members` cut, so the JSON output can
/// say a cap was hit instead of silently truncating (issue #32). With
/// `include_docs` off, doc comments are shed from the payload too — they
/// are routinely a third of its weight (issue #37).
fn _filter_decls(
  decls: &[Declaration],
  opts: &MapOptions,
  dropped: &mut usize,
) -> Vec<Declaration> {
  decls
    .iter()
    .filter(|d| _map_eligible(d, opts))
    .map(|d| _filter_one(d, opts, dropped))
    .collect()
}

/// Project one (already-eligible) declaration through MapOptions. Same
/// member definition as both text renderers: the cap applies to *type*
/// members only, and nested types neither consume nor count toward it
/// (`_counts_toward_member_cap`). A child cut by the cap is not recursed
/// into, so its subtree contributes nothing to `dropped` — keeping JSON
/// `dropped_members` equal to the sum of the text renderers' `+N more`
/// lines even when a capped type is itself cut by an ancestor's cap.
fn _filter_one(d: &Declaration, opts: &MapOptions, dropped: &mut usize) -> Declaration {
  let cap = if _is_capped_type(&d.kind) {
    opts.max_members.unwrap_or(usize::MAX)
  } else {
    usize::MAX
  };
  let mut members_kept = 0usize;
  let mut children = Vec::new();
  for c in d.children.iter().filter(|c| _map_eligible(c, opts)) {
    if _counts_toward_member_cap(&c.kind) {
      if members_kept >= cap {
        *dropped += 1;
        continue;
      }
      members_kept += 1;
    }
    children.push(_filter_one(c, opts, dropped));
  }
  let mut clone = d.clone();
  clone.signature = d.shown_signature();
  if !opts.include_docs {
    clone.docs = Vec::new();
    clone.group = None;
  }
  clone.children = children;
  clone
}

/// Whether a member survives the visibility projection.
///
/// The single place that decides what `--no-fields` and `--no-private` mean,
/// for the text renderers at every `--detail` level and for the JSON filter.
/// It takes the two flags as plain booleans rather than an options struct, so
/// `MapOptions` and `DigestOptions`, which carry the same pair separately,
/// cannot answer differently.
fn _member_visible(d: &Declaration, include_fields: bool, include_private: bool) -> bool {
  use DeclarationKind::*;
  // A property, an event, and an indexer are fields as far as this
  // projection is concerned: each is state on the type rather than
  // behaviour, which is what a caller passing `--no-fields` is asking to
  // drop. `Indexer` is the kind `csharp.rs` maps `indexer_declaration` to.
  // A markdown code block sits in the same slot under a heading: the digest
  // preset has always hidden it, and `--include-fields` brings it back.
  if matches!(d.kind, Field | Property | Event | Indexer | CodeBlock) && !include_fields {
    return false;
  }
  if d.visibility == "private" && !include_private {
    return false;
  }
  // Markdown headings and fenced blocks are the *structure* of a
  // markdown file (their `docs` are empty), not doc comments —
  // `--no-docs` strips documentation fields via the JSON projection but
  // must not delete the declarations themselves; the text renderer
  // never did.
  true
}

/// Whether a declaration survives the MapOptions projection — the one
/// predicate shared by the text renderer (both its early-return and its
/// member-cap counting) and the JSON filter, so the two cannot drift.
fn _map_eligible(d: &Declaration, opts: &MapOptions) -> bool {
  _member_visible(d, opts.include_fields, opts.include_private)
}

#[derive(Serialize)]
struct JsonMapDoc<'a> {
  schema: &'static str,
  files: Vec<JsonFile<'a>>,
}

#[derive(Serialize)]
struct JsonFile<'a> {
  path: &'a str,
  language: &'static str,
  line_count: usize,
  error_count: usize,
  #[serde(skip_serializing_if = "Option::is_none")]
  warning: Option<&'static str>,
  /// Present (true) when `--max-members` cut members out of
  /// `declarations` — a capped payload must be distinguishable from a
  /// complete one (issue #32).
  #[serde(skip_serializing_if = "_is_false")]
  truncated: bool,
  /// How many members the cap dropped (0 when not truncated).
  #[serde(skip_serializing_if = "_is_zero")]
  dropped_members: usize,
  declarations: Vec<Declaration>,
}

fn _is_zero(n: &usize) -> bool {
  *n == 0
}

#[derive(Serialize)]
struct JsonImplementsDoc<'a> {
  schema: &'static str,
  target: &'a str,
  transitive: bool,
  matches: &'a [ImplMatch],
}

/// Render `map` (or `map --json`) — one entry per file.
pub fn render_json_map(results: &[ParseResult], opts: &MapOptions, pretty: bool) -> String {
  let mut paths: Vec<String> = results
    .iter()
    .map(|r| r.path.to_string_lossy().into_owned())
    .collect();

  let files: Vec<JsonFile> = results
    .iter()
    .zip(paths.iter_mut())
    .map(|(r, path)| {
      let mut dropped = 0usize;
      let declarations = _filter_decls(&r.declarations, opts, &mut dropped);
      JsonFile {
        path,
        language: r.language,
        line_count: r.line_count,
        error_count: r.error_count,
        warning: if r.error_count > 0 {
          Some("output may be incomplete")
        } else {
          None
        },
        truncated: dropped > 0,
        dropped_members: dropped,
        declarations,
      }
    })
    .collect();

  let doc = JsonMapDoc {
    schema: JSON_SCHEMA_MAP,
    files,
  };

  // Projection flags apply to the JSON payload exactly as they apply to
  // text (issue #39): a caller that passes `--no-docs` has said it does
  // not want the field. Omission is opt-in per call — with no projection
  // flags the payload is serialized directly and stays byte-identical.
  let strip_docs = !opts.include_docs;
  let strip_lines = !opts.include_line_numbers;
  let strip_attrs = !opts.include_attributes;
  if !(strip_docs || strip_lines || strip_attrs) {
    return _to_json(&doc, pretty);
  }
  // Same failure envelope as the unprojected `_to_json` path: a
  // serialization error must not degrade into a schema-less
  // `{"projected": ...}` stub that reads as a valid (empty) answer.
  let mut val = match serde_json::to_value(&doc) {
    Ok(v) => v,
    Err(e) => return format!("{{\"error\":\"{}\"}}", e),
  };
  if let Some(files) = val.get_mut("files").and_then(|f| f.as_array_mut()) {
    for file in files {
      if let Some(decls) = file.get_mut("declarations") {
        _strip_projected_keys(decls, strip_docs, strip_lines, strip_attrs);
      }
    }
  }
  // Say which keys are gone. A projection is not always something the
  // caller asked for directly — `digest --json` inherits `--detail names`
  // from its preset and sheds `docs` with it — so a consumer that indexes
  // `docs` needs a field to guard on rather than an absence to guess at
  // (PR #38 review). Present only when something *was* stripped, which
  // keeps the unprojected payload byte-identical.
  val["projected"] = serde_json::json!({
      "docs": !strip_docs,
      "line_numbers": !strip_lines,
      "attributes": !strip_attrs,
  });
  if pretty {
    serde_json::to_string_pretty(&val)
  } else {
    serde_json::to_string(&val)
  }
  .unwrap_or_else(|e| format!("{{\"error\":\"{}\"}}", e))
}

/// Remove the keys a projection flag opted out of, recursively through
/// `children`. `doc_start_byte` rides with either group — it is a doc
/// artifact *and* a byte offset — so either `--no-docs` or `--no-lines`
/// drops it.
fn _strip_projected_keys(decls: &mut serde_json::Value, docs: bool, lines: bool, attrs: bool) {
  let Some(arr) = decls.as_array_mut() else {
    return;
  };
  for d in arr {
    let Some(map) = d.as_object_mut() else {
      continue;
    };
    if docs {
      map.remove("docs");
      map.remove("docs_inside");
      map.remove("doc_start_byte");
      // A group is reported only when it carries documentation, so
      // under `--no-docs` there is nothing left in it to report.
      map.remove("group");
    }
    if lines {
      map.remove("start_line");
      map.remove("end_line");
      map.remove("start_byte");
      map.remove("end_byte");
      map.remove("doc_start_byte");
      // A group's range stays: it is that block's identity, not a
      // line number the caller opted out of reading.
    }
    if attrs {
      map.remove("attrs");
    }
    if let Some(children) = map.get_mut("children") {
      _strip_projected_keys(children, docs, lines, attrs);
    }
  }
}

/// Render `implements --json`.
pub fn render_json_implements(
  target: &str,
  matches: &[ImplMatch],
  transitive: bool,
  pretty: bool,
) -> String {
  let doc = JsonImplementsDoc {
    schema: JSON_SCHEMA_IMPLEMENTS,
    target,
    transitive,
    matches,
  };
  _to_json(&doc, pretty)
}

fn _to_json<T: Serialize>(value: &T, pretty: bool) -> String {
  if pretty {
    serde_json::to_string_pretty(value)
  } else {
    serde_json::to_string(value)
  }
  .unwrap_or_else(|e| format!("{{\"error\":\"{}\"}}", e))
}

#[cfg(test)]
mod bounded_receiver_tests {

  use super::bounded_receiver;

  #[test]
  fn a_short_receiver_is_kept_whole() {
    let r = "self.inner.client".to_string();
    assert_eq!(bounded_receiver(Some(r.clone())), Some(r));
    assert_eq!(bounded_receiver(None), None);
  }

  #[test]
  fn a_long_receiver_keeps_its_first_name_and_last_segment() {
    let r = format!("client{}.last", ".step()".repeat(100));
    let b = bounded_receiver(Some(r.clone())).unwrap();
    assert!(b.len() < 260, "{} bytes", b.len());
    assert!(b.starts_with("client.step()"), "{b}");
    assert!(b.ends_with(".step().last"), "{b}");
  }

  #[test]
  fn the_cut_falls_on_character_boundaries() {
    // Three-byte characters, none of them a name's, straddle both cuts.
    let r = "→".repeat(150);
    let b = bounded_receiver(Some(r)).unwrap();
    assert!(b.contains('…'), "{b}");
    assert!(b.starts_with('→') && b.ends_with('→'), "{b}");
  }

  #[test]
  fn a_long_path_is_cut_like_any_receiver() {
    // Every call in a Ruby chain written without parentheses has a path
    // for its receiver, as long as the chain before it (#165).
    let r = "Segment::".repeat(40) + "Last";
    let b = bounded_receiver(Some(r)).unwrap();
    assert!(b.len() < 300, "{} bytes", b.len());
    assert!(b.starts_with("Segment::Segment") && b.contains('…'), "{b}");
    assert!(b.ends_with("::Segment::Last"), "{b}");
  }

  #[test]
  fn a_name_too_long_for_the_cap_is_cut_inside() {
    let r = "x".repeat(5000) + ".step()" + &"y".repeat(5000);
    let b = bounded_receiver(Some(r)).unwrap();
    assert!(b.len() < 300, "{} bytes", b.len());
    assert!(
      b.starts_with('x') && b.ends_with('y') && b.contains('…'),
      "{b}"
    );
  }

  #[test]
  fn a_name_across_a_cut_is_kept_whole() {
    let first = "x".repeat(170);
    let last = "y".repeat(80);
    let r = format!("{first}{}.{last}", ".step()".repeat(60));
    let b = bounded_receiver(Some(r)).unwrap();
    assert!(b.contains('…'), "{b}");
    assert!(b.starts_with(&first), "{b}");
    assert!(b.ends_with(&format!(".{last}")), "{b}");
  }
}

#[cfg(test)]
mod normalize_type_name_tests {
  #[test]
  fn a_type_name_is_its_last_segment_past_every_generic_argument() {
    for (written, bare) in [
      ("LanguageAdapter", "LanguageAdapter"),
      ("crate::base::LanguageAdapter", "LanguageAdapter"),
      ("LanguageAdapter<T>", "LanguageAdapter"),
      ("Map<K, List<V>>", "Map"),
      ("Outer<String>.Inner", "Inner"),
      ("Box<int>::type", "type"),
      ("typing.List[int]", "List"),
      ("Box<`a>b`>", "Box"),
      ("Outer[Int]#Inner", "Inner"),
      ("\\Ns\\Root", "Root"),
      ("namespace\\Other", "Other"),
      ("  ns::Shape  ", "Shape"),
      // An arrow's `>` closes no argument list, nor does a comparison in
      // parentheses.
      ("Base<fn() -> u32>", "Base"),
      ("Handler[Int => String]", "Handler"),
      ("Box<(N > 3)>::type", "type"),
      ("Box<(a < b)>::type", "type"),
      // Nor does a bracket or a parenthesis in a quoted literal.
      ("Box<'('>::type", "type"),
      ("Box<'>'>::type", "type"),
      ("Tag<\"a>(b\">::type", "type"),
      ("Tag<'\\''>::type", "type"),
      // A Rust lifetime opens no literal.
      ("Ref<'a>::Target", "Target"),
      ("Pair<'a, 'b, T>", "Pair"),
    ] {
      assert_eq!(super::normalize_type_name(written), bare, "{written}");
    }
  }
}
