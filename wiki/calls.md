# Call graph

Three subcommands — `callers`, `callees`, and `trace` — and a per-repo persistent call-graph cache that rides inside the same on-disk file as the dep graph. This page documents the internal architecture. See the README for the user-facing surface. The file-level import graph that the call-graph resolver leans on for disambiguation is covered in [deps.md](deps.md). For what gets walked see [file-filtering.md](file-filtering.md).

## What it answers

`callers` and `callees` are kind-aware. The same target string returns different results depending on whether the resolved symbol is a callable or a type:

| Target kind | `callers X` | `callees X` |
|---|---|---|
| function / method / constructor | call sites where `X` is invoked (in-edges) | call sites inside `X`'s body (out-edges) |
| class / struct / trait / interface / enum / record | downstream uses — implementors + constructions, including unit-struct receiver patterns (`Foo()`, `Foo::new()`, `Foo {}`, `new Foo()`). A construction resolved to a type counts for that type only, not for another of its name; an unresolved one, or one resolved to a constructor, matches by name (an unresolved Go literal only its candidate types). The type's qn is then the target of a call edge. For a Go or Elixir literal it stays a type, and a target names it as a function only where a function shares the qn (PHP `function Foo` beside `class Foo`); for other languages it is also matched as a function, which is how `context`, `trace` and `--depth` reach a tuple-struct call or an import-bound construction. `callers` counts such a construction once, among the type's constructions: the function side's depth-1 row for the same call site is left out and its deeper rows stay (#252) | upstream dependencies — ancestor types and the methods they declare, walked transitively via `--depth N` |

Both directions are inverses on their respective graphs. Diamond inheritance is handled. Ambiguous callers and unresolved/external callees are shown by default; `--hide-ambiguous` (callers) and `--hide-external` (callees) drop them. `callers` additionally scans for bare edges that *name* the target but were never attributed to a node (`traverse::unattributed_callers`) and lists them as possible callers — without this, a chain like `connection.getCtx().getPrefs().forDate()` whose receiver can't be typed would make `callers forDate` read `0` with nothing to suggest otherwise (issue #31).

That section is only as good as the name it keys on, so three things bound it (all in `traverse.rs` / `render.rs`):

- **Receiver check** — a receiver naming a *project type* other than the target's own enclosing type drops the edge. This is pass A's rule applied one layer later; receivers that are locals, parameters, or external types are kept, because rejecting on an untypeable name would drop the real `connection.close()` sites along with the noise. An Elixir module receiver is compared as the full module name (`MyApp.Repo`), since Elixir types are keyed by it; its last segment alone would match no type and keep the edge.
- **Discrimination gate** — `name_declarers` counts how many project symbols declare the target's terminal name. Past `render::MAX_DECLARERS_TO_LIST` (3) the rows are withheld in favour of a one-line count that states the reason, because the sites are then evidence about every declarer equally: `callers CliError.new` in this repo would otherwise print a sample of the 1020 `Vec::new()` / `String::new()` call sites, and `callers PgConnection.close` on pgjdbc a sample of 1124 (39 symbols declare `close`). JSON carries `unattributed_declarers` and `unattributed_suppressed` so a consumer can't read the total as a caller count either.
- **Own sample cap, strongest first** — the section takes `min(--limit, 25)` rows rather than whatever budget the resolved hits left over (a badly-resolved target would otherwise earn *more* screen), ordered by ambiguity breadth ascending, and each row shows the receiver as written (`recv=os`) — the one triage signal available without type inference. A receiver over 256 bytes is kept as about its first 160 and last 64 around an ellipsis (`core::bounded_receiver`): every call in a chain `b.step().step()…` holds the chain before it, so whole receivers cost the square of the chain's length in memory and in `graph.bin` (#165). The resolver reads only a receiver's first name, last segment and whether it is a path, so each cut moves out to the edge of the name it falls in, unless the name is long enough to carry the cut past the cap, and keeps the separator before the last segment. A path (`Foo::Bar`, `MyApp.Repo`) is cut like any receiver: a chain written without parentheses (`a.b.c` in Ruby) is a path that grows with the chain, 3,000 links of it wrote a 25 MB `graph.bin` from a 17 KB file, while a scope path anyone writes is far below the cap, so only a scope lookup over 256 bytes is lost.

The remaining work for the fully-resolved case is recording declared types of locals and parameters during the adapter walk (`ResultSet rs = …`, `void f(PgConnection c)`), which is a field, not type inference.

Symbol forms accepted by both subcommands:

```
ast-bro callers TakeDamage
ast-bro callers Player.TakeDamage
ast-bro callers src/Player.cs:TakeDamage
ast-bro callers --file src/Player.cs --symbol TakeDamage
```

The first three are positional; the flag form exists for clients that prefer to avoid string-splitting on `:` / `.`.

### A name several definitions share

A target can match more than one symbol: two functions named `parse` in different files, or PHP's `function Foo` beside `class Foo`. Both commands then answer one section per definition (#192). `cli::run_callers` and `cli::run_callees` collect a `render::DefinitionRows` for each callable definition, the renderers print `## N caller(s) of <qn>:` above each one's rows, and the top header names the target as typed and adds `across N definitions`. Type definitions keep their implementation, construction and ancestor sections. `callees` used to merge every definition's edges under a header naming the first, which filed a callee under a function that never calls it.

`--limit` stays one budget across all the sections, through `traverse::share_budget`. For `callers` it goes to production rows first, in section order, then to test rows (#191). `callees` has no test split and fills its sections in order. Either way, the rows that survive a cap are the ones that did when the definitions shared one list.

A callable match that stands for a type is not a definition of its own. A TS `new Foo()` or a Rust tuple-struct call targets the type's qn, so a plain class matches on the function side too; `cli_helpers::stands_for_type` (a type's qn with no function declared under it) folds that match into the type's entry, and only a real function sharing the qn, PHP's, counts apart. In an answer about several definitions the type sections name their type by qn, and a type with nothing to list still gets a line.

The JSON stays `ast-bro.callers.v1` / `ast-bro.callees.v1`: when more than one symbol matched, each row in `matches` gains `definition` and the payload gains `definitions`, each entry a `qn`, a `kind` (`callable` or `type`) and a `total`. A depth-2 row's `target` (callers) or `source` (callees) is the function in between, so `definition` is the one field that says which match it leads to. A target that matched one symbol carries neither field, and `callees`' top-level `target` stays the first match, as it always was. The MCP tools go through the same collection, `cli::collect_callers` / `cli::collect_callees`, and the same renderers, so a type target answers on MCP exactly as on the CLI and a target that matches nothing is an `isError` rejection there (#97).

## Pipeline

```
build_call_graph(root, deps):
  par_iter(files):                          # rayon
    pass = extract_file(file, lang)         # adapter walks tree-sitter tree:
                                            #   Declaration::calls   (raw CallSites)
                                            #   ParseResult::imports (ImportBindings)
    aggregate(pass) → Vec<FilePass>

  symbol_table = build_symbol_table(passes) # name → Vec<Qn> (terminal segment)

  for each raw edge:
    scope receiver:                         # `Foo::Bar.baz()`: only that
                                            #   scope's `baz`, else external
    pass A — same-file:                     # bare name → qn via local
                                            #   defined_names + ImportBindings,
                                            #   resolved through suffix index
    pass B — global symbol table:           # single-match promotion among
                                            #   the caller's language family;
                                            #   receiver-bearing calls deferred
                                            #   to pass C (avoids
                                            #   `builder.hidden()` false hits
                                            #   on global homonyms)
    pass C — dep-graph disambiguation:      # filter ambiguous candidates
                                            #   by the caller's transitive
                                            #   forward-dep closure

  → CallGraph {
       forward, callable_meta, types,
       symbol_table, type_by_name,
       implementors, stats,
     }

callers <Sym>:                              # kind-aware:
  if callable: reverse traversal of `forward`
               + unattributed bare edges naming <Sym>
  if type:     implementors ∪ constructions

callees <Sym>:                              # kind-aware:
  if callable: forward traversal of `forward`
  if type:     ancestor walk on `types[*].bases`, depth-limited
```

## Tracing call paths (`trace`)

`trace <FROM> <TO>` answers "how does `<from>` reach `<to>`?" — the chain of
calls between two symbols, with each hop's source body inlined so a flow
question (request→handler, update→render) is answered in **one** call instead
of the agent manually chaining `callees`.

- **Search**: a multi-source / multi-target BFS over `forward` (the callees
  direction), following only `Resolved` edges, from any qn matching `<from>`
  to any qn matching `<to>`. Returns the shortest path; `--depth N` caps the
  hop count (default 12). Targets are suffix-matched exactly like `callers`
  (`run`, `Type.method`, `src/f.rs:name`).
- **Bodies inlined**: each node on the path is rendered with its source,
  extracted via the same `core::find_symbols` path `show` uses (parsed files
  are cached, so a path through one file parses it once). Output is
  size-capped — `MAX_BODY_CHARS` per symbol, `MAX_TOTAL_CHARS` total — beyond
  which remaining hops are listed header-only.
- **Graceful failure**: when no static path exists — the chain broke at a
  dynamic-dispatch / framework boundary (a callback, trait object, or route
  handler ast-bro's precise resolver won't invent an edge for) — the response
  still inlines both endpoints plus the target file's sibling callables, so
  the agent has somewhere to look. A found path and a resolved-but-no-path are
  both exit 0 (the output is the answer); only an unresolved `<from>` / `<to>`
  is exit 2.
- **JSON** (`--json`): `ast-bro.trace.v1` — `{from, to, found, frontier_truncated,
  hop_count, hops: [{qn, file, line, kind, via, via_line, confidence, body}]}`, or
  `{found: false, frontier_truncated, endpoints, siblings}` on the no-path branch.
- **`found: false` is two findings, not one.** The BFS stops either because it
  exhausted the reachable graph or because it hit `--depth` (default 12) with
  callees still to follow, and only the first justifies blaming dynamic
  dispatch. `frontier_truncated` separates them: the text output says "no
  static call path found within `--depth N`" and names the flag to raise, and
  the JSON field is present on both branches so a consumer reads one thing
  either way. Only an edge into a node the search never visited counts —
  unresolved and external callees are where the static graph ends, so raising
  `--depth` would not walk through them (issue #32).

Lives in `src/calls/trace.rs` — a thin layer over the same `CallGraph.forward`
map `callees` walks; it needs no new IR or cache state.

## Module layout

```
src/calls/
├── mod.rs          orchestrator: build_call_graph(root, &DepGraph) -> CallGraph
├── pass.rs         shared phase-1 IR: FilePass, RawEdge, qn_from, raw_to_edge,
│                   file_rel  (lifted out of build.rs to break the
│                   build ↔ resolve cycle — `ast-bro cycles src/calls/`
│                   was flagging it)
├── build.rs        per-file extraction + FilePass aggregation
├── elixir.rs       Elixir calls without a module receiver, by module
├── go.rs           Go composite literals and calls without a receiver, resolved by package
├── resolve.rs      three-pass resolver:
│                     run = build_symbol_table → run_with_table
│                   + resolve_scoped for scope receivers
│                   (the split lets the incremental updater resolve a
│                   partial pass set against a precomputed global table)
├── graph.rs        Qn, CallEdge, CallTarget, Confidence, CallableMeta,
│                   TypeMeta, CallGraph, GraphStats
├── traverse.rs     forward / reverse BFS
├── trace.rs        shortest-path BFS between two symbols, bodies inlined
├── render.rs       text + JSON renderers (palette matches core/surface)
├── cli.rs          run_callers / run_callees / run_trace + type-aware paths
├── cli_helpers.rs  kind-aware target resolution (Callable vs Type)
└── mcp.rs          MCP server wrappers
```

## IR additions

Three new types in `src/core.rs` plus two new fields on the existing `Declaration` and `ParseResult`:

```rust
pub struct Declaration {
    // ... 18 existing fields ...
    pub calls: Vec<CallSite>,           // direct body only — nested decls own theirs
}

pub struct ParseResult {
    // ... 6 existing fields ...
    pub imports: Vec<ImportBinding>,    // local-name → module spec
}

pub struct CallSite {
    pub name: String,                   // bare name as written: `foo`, `bar`, `baz`
    pub receiver: Option<String>,       // `obj` for `obj.bar()`, `Foo` for `Foo::baz()`
    pub line: u32,
    pub kind: CallKind,
    pub receiver_scope: ReceiverScope,  // receiver is a module/class, not a value
    pub path_root: Option<String>,      // Rust: `std` in `std::fs::read()`
    pub receiver_type: Option<String>,  // the type the syntax gives the receiver (#277)
    pub through_path: bool,             // the callee is a Rust path: no call on a value (#277)
}

pub enum CallKind { Call, Construct, Macro, Super }

pub enum ReceiverScope { None, Lexical, Absolute }

pub struct ImportBinding {
    pub local: String,
    pub module: String,
    pub line: u32,
}
```

`Declaration::calls` is attached to the enclosing declaration so the source/caller relationship is implicit (the caller is the declaration that owns the list). This gives correct nesting semantics for free in languages where one function is defined inside another (Python closures, JS arrows, Rust nested fns).

**Initializer members.** A field, property, variable or constant carries calls too when code runs in it (#181): a Java or C# field's initializer, a Java enum constant's arguments and its class body's field initializers, a C# event's initializer, a C# property's initializer, arrow body or accessors, a Kotlin property's initializer and same-line accessors or a constructor `val`'s default, a Go package-level `var` (where a collection literal constructs each element type it elides once, however many elements it has: the Go standard library's symbol table in `x/tools` is one `var` of 17,968, which would bury the three functions that build the type), a Rust `const` or `static`, a Scala `val`. `build.rs` records such a member as the source of those edges and puts it in `callable_meta` under its own kind (`field`, `property`), so `callees`, `trace` and `context` find it by name and `impact` names a caller by its kind. It is never in `defined`, so pass A and the symbol table never offer it: no call binds to a field. That is also how `cli_helpers::is_member` tells one apart, and `callers` and `impact` leave members out of their targets (`resolve_call_targets`), where one would only be a definition with nothing to report. A Java field and method may share a name and so a qn: the method's metadata stays (`add_members` runs after the callables) and the field's calls join its edges. Not covered: TypeScript, JavaScript and Python class fields and module variables (#287); a C++ member initializer or namespace-level variable, a Ruby constant and an Elixir module attribute (#295); a Kotlin accessor written on its own line, which the bundled grammar does not attach to its property (#286), and one inside a local or anonymous object; a Kotlin class header's calls that no property owns, a plain constructor parameter's default and the superclass constructor's arguments (#289); a Kotlin `init` block and a secondary constructor (#294); a C# indexer, which the outline leaves out (#290); Java initializer blocks (`static { … }`), which have no name to be a member under. A field declaring several names (`int a = f(), b = g();`) is one declaration under the first, so every initializer's calls are `a`'s (#293).

A qn is the file plus the path of names the declaration is nested in. Where a language declares a name in one scope that belongs to another — Ruby's `class ::Top` inside a module, Elixir's `defmodule Elixir.Top`, `defmodule __MODULE__.Sub` or a `defimpl` inside a module, a Go method in another file of its type's package, which the adapter leaves at package level since it reads one file (`srv.Server.listen`, #183) — `core::qualified_path` gives the real path, from a rule beside the adapter. The call graph, `digest` and `show` all build names through it, so they agree, while `map` keeps outlining the source with each declaration where it is written. Rust's `impl crate::model::Cart` in another module and C++'s out-of-line `int outer::Inner::c()` have the same shape but are not covered yet: their adapters first need to keep the path the declaration names.

## Three-pass resolver

The single biggest source of grep noise is homonyms — `helper`, `init`, `parse`, `validate` exist in dozens of files. The three passes attack the problem in increasing order of cost. (Elixir names its call targets statically, so its edges skip them: a module receiver is a [scope receiver](#scope-receivers), and `elixir.rs` looks the other calls up by module. Its types and their bases are indexed by full module name, since `Shop.Repo` and `Ecto.Repo` are two modules; other languages index them by last segment, #77. A one-segment Elixir module and another language's type can share that key, so an Elixir type pairs only with Elixir code as an implementor, ancestor or construction. A Go composite literal skips the passes too: it names a type, never a function, and a getter often shares its type's name (`func (d *DB) Message() Message`), so `go.rs` resolves it by package instead — a bare `T` to the type its own package or a dot-imported one declares, `pkg.T` to the type in the directory the file imports as `pkg`, never an external `_test` package. One match is `Exact`; none or several leave it `Bare`, several as candidates, and so does one whose qn a method shares, which an edge would read as a call of the method (a method declared apart from its type used to take a package-level qn; since #183 it is named under its type). A Go call without a receiver skips them as well (#171): Go looks a bare name up in the caller's own package, its directory and package name, and then in the packages the file dot-imports, never through another import. The passes kept the candidates the caller's imports reach, which never include its own package's other files, so `Helper()` bound to an imported package's `Helper` and the builtin `min` to another package's `min`. `go.rs` keeps the functions declared in that scope, never a method, which Go calls through its receiver, and drops test code for a production caller as pass B does: one is `Exact`, none leaves the call `Bare` (a builtin, or code outside the project), several stay `Bare` with them as candidates. A call through a receiver still takes the passes, but pass B drops a candidate whose name Go leaves unexported (lower case) unless it is the caller's own package's: `w.flush()` is not an imported package's `Buf.flush`.)

### Pass A — same-file

For each `RawEdge` whose target is a bare name:

1. If the name is in the file's `defined_names` (collected from local `Declaration`s), promote to `Resolved(qn)` with `Confidence::Exact` — **but only when the receiver still points at the enclosing scope** (no receiver, or a self-like keyword: `self`/`Self`/`crate`/`super`/`this`/`$this` — PHP's `self::`/`static::`/`parent::` never reach the resolver as receivers; the adapter normalizes them to `None`, matching case-insensitively since PHP keywords are — `SELF::`/`Static::` too — and the bare words are deliberately absent from the list because `parent`/`static` are common user variable names). An explicit receiver (`connection.getCtx()`) means the target lives on another object, so a same-file homonym must not claim it (issue #31 — the mis-bind used to be tagged `Exact` and silently broke the rest of the chain). Two refinements:
   - Self-like binding prefers the sibling under the caller's own scope: `self.shared()` inside `Greeter::caller` binds `Greeter::shared`, not another same-file class's `shared`.
   - A type-qualified call on a local type (`Foo::bar()`, `Foo.bar()`) still binds `Exact`, but only to a local qn actually scoped as `::Foo::bar`. A receiver with a type (`CallEdge::receiver_type`) is a value, not the type, also where a parameter or local shadows a class of its name (`go(Service: Other)`, then `Service.work()`): pass A leaves it to the [receiver rules](#receiver-types), as the update does.
   - Rust self-relative prefixes each pick their own anchor, always by anchored equality: `self::P` starts at the caller's enclosing scope and walks up, each `super::` skips one more level first, and `crate::P` anchors at the crate root — which means the arm fires **only when the caller's file *is* `lib.rs` / `main.rs` / a `bin/` target** (`is_crate_root`). In any other file the caller's file segment is not the crate root, and anchoring there would bind `crate::inner::Foo::method()` to a same-file `mod inner` decoy while the real `crate::inner` lives in another file — i.e. the arm would fire exactly where it is wrong. Off the crate root the edge falls through to pass B/C. (Pass C can still pick a same-file decoy over the crate-root module when both are named alike; that is a resolver-level limitation, tagged `Inferred` rather than `Exact`, and wants real module-path resolution to fix.)
   - Everything else falls through to pass B/C, where the dep graph either confirms the relationship (`Inferred`) or the edge stays honestly `Ambiguous`.
2. Else if the name is in the file's `ParseResult::imports` **and the receiver is self-like** (the same gate — no receiver or a self/scope keyword), look up the module → file via the existing `src/deps/resolver/resolve.rs::resolve`. The name looked up there is the one the module declares, which `ImportBinding::imported` keeps: `real` in `use a::real as alias`, `import { real as alias }` and `from a import real as alias`, not the local `alias`. When that file declares the name, as a function or a type (a construction targets its type; a method is not something a module exports), promote to its qn with `Exact`. The declaration must sit at module level: `mod inner { fn real() }` is not the `real` that `use crate::a::real` names. A Rust path goes on into the file, so there the declaration's scope must be the tail of the path before the name (`use crate::a::inner::real` names `a.rs::inner::real`, not a `real` at the top of `a.rs`). A top-level declaration matches when the segment before the name is the file's module (`a` for `a.rs` and `a/mod.rs`), a path keyword, or any name for a crate root, or when the name is itself the file's module (`crate::deps::resolver::resolve` resolving to `resolve.rs`, whose `resolve` the parent re-exports); a nested module named as its file (`crate::a::a::real`) also passes, since the path alone does not say which `a` is the file. When it does not, because the file re-exports the name (`pub use`, a barrel) or the import is stale, the qn `<that file>::<name>` would name nothing, and `callers` of the real declaration would miss the call (#127). The edge then goes on to pass B/C under the declared name. An import of a file outside the project, a default import, and a whole-module import keep the local name. A quoted TS name (`import { "real" as alias }`) is the name it quotes. Every edge pass A looks up through an import keeps the binding (`CallEdge::import`) for the incremental update, an import of a file outside the project included: the update that adds the file finds it only through the binding, as the caller is not extracted again.

### Pass B — global symbol table

`symbol_table: HashMap<String, Vec<Qn>>` indexes every project declaration's terminal name. For each remaining bare edge, counting only the candidates its language can call (below):

- 0 candidates → leave `Bare`.
- 1 candidate → promote to `Resolved` with `Exact`.
- N candidates → defer to pass C.

**Language gate.** A candidate counts only if the caller's file can call into its language: TypeScript, TSX and JavaScript are one family, Java, Kotlin and Scala another, C and C++ a third, and every other language is on its own (`can_reach` in `src/calls/resolve.rs`). A Python call never reaches a Ruby method of the same name, however unique that name is in the project, and with no candidate left the edge stays `Bare`. Pass C sees only the candidates that passed, and the unresolved call sites `callers` lists under a target go through the same gate, as does the count of same-named declarers that decides whether to list them (issue #96). Foreign-function bindings do cross languages (a PyO3 function called from Python, JNI, a Node addon), and a call into one now stays `Bare` where a unique name used to bind it here. With fewer candidates, pass B also promotes calls that another language's homonym used to keep ambiguous, and when such a call has no receiver and its one candidate is a method of an unrelated class, the edge is wrong (#109), which the method gate below rules out in Python, TS/JS and Rust.

**Method gate.** In Python, TypeScript, JavaScript and Rust a call without a receiver never reaches a method, since a method is called through `self`, `this` or `Self::`. Passes A and B leave methods out of such a call's candidates, and so does the unresolved-call-site section of `callers` (`admits_by_method_rule`, #167, #109). Pass A's same-file lookup takes the sibling under the caller's scope only if it is no method, else the file's last definition of the name that is none, both looked up once per file (#197), so `set_exception(...)` inside the method `StreamReader.set_exception` reaches the function the file imports, not the method itself. Java, C#, Kotlin, Scala, C++ and Ruby keep every candidate, since a bare call there reaches the enclosing type's methods, and PHP does too, because its adapter writes `self::` as no receiver. Go resolves its bare calls by package (`calls/go.rs`).

**C calling C++.** A C call skips C++ functions declared in a namespace unless they are `extern "C"`, on the definition or on an earlier prototype in the same file (`CallableMeta::c_unreachable_external`); an `extern "C"` that is only in a header is not seen.

**Python builtins.** A Python call of a builtin's name (`open()`, `format()`, `filter()`) without a receiver that no import binds is the builtin (#166). Python looks a bare name up in the module, its imports and then the builtins, and pass A has tried the module's definitions and its module-level imports, so pass B keeps only same-file candidates for it (`drop_builtin_namesakes`) instead of promoting the project's one `open` in another module. A file with a star import (`from m import *`, an `ImportKind::StarFrom` in the dep graph, read only for such a call) keeps every candidate, since the star can bring the name in without a binding. Other names keep pass B's rule: an import inside a function or a `try` block records no binding, so a missing binding proves nothing for them, and a parameter's `callback()` still binds the project's one `callback`. The unresolved-call-site section of `callers` sees only the call graph, not the star imports, so it still lists such a call as a possible caller.

**Internal linkage.** A C++ free function declared `static`, or anything in an unnamed namespace, can be called from its own translation unit alone (#172). In a translation unit (`.cpp`, `.cc`, `.cxx`, `.c++`, `.cu`) the adapter marks it `private`, which a free function cannot otherwise be (`map --no-private` and `digest` leave it out); in a header it stays as it was, since every file that includes the header gets a copy it can call. A definition after a `static` prototype of the same function takes the prototype's linkage, as C++ gives it (`static int f(int);`, then `int f(int x) { … }`): the same full name, in a reopened namespace or as `int N::f(int x)` outside it, a template's as well, and the same parameter types, names, default values, whitespace and a `const` on the parameter itself aside, with an array parameter read as its pointer and `f(void)` as `f()`, so an overload `int f(double)` keeps its own. Each function a declaration declares counts (`static int f(int), g(int);`). Types are compared as spelled, so a typedef that respells one leaves the definition as it was, which is today's answer rather than a wrong one. The build records that as `CallableMeta::file_local` for a C++ function, never a method, whose `private` is access. Pass B drops a file-local candidate whose file is not the caller's (`drop_file_local`), before counting, so a call in `b.cpp` to a `log_it` it declares and a library defines is no longer `Exact` to `a.cpp`'s `static log_it`; the update's step 9 and the unresolved-call-site section of `callers` apply the same rule, and step 8 demotes an edge from another file into a function that has just become file-local. The other way round, a function that loses its internal linkage is a new candidate for every other file, so the update counts it among the names the changed files gained, and step 8's homonym check re-resolves the calls bound to another function of that name. A qn holds several C++ overloads, and it is file-local only when every one is. A `.cpp` that `#include`s another source file can call its `static` functions, which this leaves out.

**Receiver gate.** Receiver-bearing calls (`obj.bar()`, `self.x()`, `super::foo()`) are deliberately **not** promoted by pass B. With a global single-match it would be too easy for `obj.hidden()` against a generic builder pattern to claim a wildly unrelated `hidden` definition somewhere else in the project. Receiver-bearing edges always go through pass C, which can confirm the relationship via the dep graph. The exact suppression list (`self`, `Self`, `crate`, `super`, `this`, `$this` — see `receiver_is_self_like`) lives in `src/calls/resolve.rs`.

**Object receivers.** A call on an object goes to a method, so passes B and C drop the free functions (kind `function`) from its candidates: `seen.add(x)` on a `Set` is not a project function `add`, and `window.addEventListener(…)` is not a project function `addEventListener`, however few other candidates the dep graph leaves. A receiver is an object unless it is absent, a self or scope keyword, a path (`a::b`, `A\B`), or a name the file imports. That is an import binding, or a name an import gives without a binding when the import resolves to a project file: Go's alias `x` in `import x "…/util"`, or `pkg` in Python's `import pkg.sub`, whose binding records `sub`. An external package (`import e "errors"`, `import werkzeug.utils`) does not count, so `e.New()` takes no project `New`. Nor does a binding whose module the dep graph lists as external, whether it names a value or a module: `client` after `from vendor import client` or `import { client } from "vendor"`, and `requests` after `import requests`, cannot reach a project free function. A binding from a project module (`from api import client`) still counts, since `client` may be a module. These checks read the current dep graph when the candidates are dropped (`names_a_resolved_alias`, `on_object`), so the update sees an import whose package it adds. It also sees one that stops resolving: the update's validation of `Resolved` edges demotes a call on an object whose target the rule now drops (`pkg.sub.helper()` → `other.py::helper` through a re-export, after `pkg/sub.py` is deleted), and its bare-name re-resolution resolves the call again. A `Resolved` edge whose receiver names an import binding (`CallEdge::receiver_import`) is demoted on every update unless it is `Exact` (pass A's match in the caller's own file, such as `class Client(Client)`, which no import changes), since a module that is added or removed changes the candidates a cold build sees: `client.get()` → `Client::get` while `vendor` is external, but `Ambiguous` once `vendor.py` brings back `helpers.get`. A string literal is no path, whatever it holds: `"a::b".upper()` is a call on an object. Parentheses around a name do not change it: `(utils).run()` is `utils.run()`. A call through a property of a module-level `const` object literal that holds an imported name is a call to that import, not a call on an object (#147): with `const api = { fetchUser, get: load }`, `api.fetchUser()` and `api.get()` go through pass A's import block as `fetchUser()` and `load()` do, so the edge carries the binding (`CallEdge::import`) and the update resolves the import again. The TypeScript adapter records these properties (`ParseResult::object_properties`, never serialized), and only those no later member of the literal can replace: a later key of the same name replaces one, and a spread, a computed key or a key with an escape (`"\u0067et"` and the shorthand `\u0067et` are `get`) may replace any before it. A number key replaces no name key, and `__proto__: x` sets the prototype, so neither is a property here. A property whose value is no name (`n: () => 1`), a `let` object, and a property the literal does not name stay calls on an object. Not covered: a parameter or a local of the same name as the object (`function go(api) { api.fetchUser() }`) still reads as the module-level object, as a parameter named `fetchUser` still reads as the import in `fetchUser()`, and so does a `catch` or loop binding of that name; a property assigned after the declaration (`api.get = other`); a literal wrapped in `as const` or `satisfies`; a same-file function the object holds (`const api = { helper }`); an object nested in another (`api.users.get()`); a receiver in parentheses or with a non-null assertion (`(api).get()`, `api!.get()`); and an object imported from another file. When the import's module declares the name, the call is `Exact`, as `fetchUser()` is. Otherwise the call keeps its receiver and goes on to pass C under the import's name (`load`, not `get`), as a call with a receiver: a re-export gives `Inferred` where `fetchUser()` gives `Exact`, and an unresolved edge names the import, not the property. The held binding is the receiver's import (`CallEdge::receiver_import`), so an import from an external package (`import { get } from "axios"`) reaches no project `get`, as for `client.get()` after `from vendor import client`. The object is an object whatever it is called: same-file pass A does not apply, so `cls.get()` in a TypeScript class is no call to the class's own `fetchUser`; pass B does not promote a single match for `cls`, a self keyword elsewhere; and the object's name does not keep a project function of a module of that name (`const util = { fetch: get }` with `get` from "axios" takes no `util.ts::get`). An edge with both `import` and `receiver_import` is such a call, which no other call has, so the update applies the same rules (`through_held_import`). A free function also stays when the receiver's head names its module: a scope segment of its qn (Go's package `foo` in `foo.Run()`, also from a folder `go-foo`) or its file (`utils.helper()` for `utils.py`; the folder for `mod.rs`, `__init__.py` or `index.ts`). So `walk::reverse()` picks `walk.rs::reverse` out of two `reverse` functions. Kotlin and Scala extension functions are free functions called on an object, Elixir has no methods, and a C++ method defined outside its class (`void Redirector::Close() {}`) is a `function` in the IR, so those languages keep every candidate. The cold build stores the rest of the decision, from the import bindings, as `CallEdge::object_receiver`, and the binding a receiver names as `CallEdge::receiver_import`, whose module both look up in the current dep graph's external imports when they drop the candidates (`on_object`), since the update re-resolves edges of files it does not extract again and has no imports for them (`receiver_is_object_for`, `drop_free_functions`). When the dropped free function was the only other candidate, one unrelated method can be left; the [receiver rules](#receiver-types) decide what such a call may still reach (`iter.collect()` no longer becomes a call to a project `Facts::collect`).

### Pass C — dep-graph disambiguation

For each ambiguous edge with N candidates, load the dep half of the unified graph, compute the caller file's transitive forward-dep closure via `src/deps/traverse.rs::forward`, and filter the candidates to those whose file is in that closure. When the closure keeps none, a Go caller keeps the candidates its own package declares, the directory and package name (`calls::go::in_package_of`): Go sees a package's names in every one of its files without an import, as the closure holds the caller's own file, so `s.listen()` in `server.go` reaches `listen` in `server_ops.go` (#183). Only then, so a call the imports already answer (`lib.X.Read()` beside a `Read` of the caller's package) keeps its answer, and never for a receiver that names one of the file's imports, by its alias or by the package name its path ends in (`http.Get()` for `net/http`, `chi.NewRouter()` for `github.com/go-chi/chi/v5`, `yaml` for `gopkg.in/yaml.v3`; `calls::go::names_an_import`): that call is the imported package's, outside the project or not. The receiver's type is not known, as for every receiver call pass C answers: a call on a value of an outside type (`conn.Close()` on a `net.Conn`) binds to the package's `Close` when it declares just one, as it already did to one in the caller's own file.

- Exactly 1 survives → promote to `Resolved` with `Inferred`, except for a builtin method name on a value of unknown type, and a call on a value of a project type that has no method of the name and no Rust `Deref`, which stay `Ambiguous` (`Narrowed::Hold`, [receiver types](#receiver-types)).
- More than 1 → keep all in `CallEdge::candidates` and tag `Ambiguous`. The renderer surfaces the count and one canonical choice; ambiguous edges are shown by default (`--hide-ambiguous` drops them).

This mirrors `code-review-graph`'s `resolve_bare_call_targets` but uses the richer ast-bro dep graph instead of just IMPORTS_FROM edges.

### Scope receivers

An adapter sets `CallSite::receiver_scope` when its language makes clear that the receiver is a scope — a module, class or namespace — and not a value. Today that is Ruby's CamelCase constant paths, and Elixir's module receivers, which the adapter expands to the full module; a Ruby all-caps constant may hold a value (`DEFAULT_PARSER.parse`), so it is left out. Passes B and C match by name and ignore the receiver, so they used to bind `File.join()` to whatever project `join` the caller's file can reach. A scope-receiver edge therefore takes this rule instead of passes A and B, whether its scope is in the caller's file or another; pass C only narrows candidates that are already in the scope.

An `Absolute` receiver (`::File.join`) names its path from the top level. A `Lexical` one (`Shop::Pricing.price`) is looked up from the caller's scope outward, one `::` segment of the caller's qualified name at a time, as Ruby and C++ look up a name. Both kinds are matched against every scope that the caller's language declares (`resolve::scope_paths`): each type, each namespace (a Ruby `module`), and each declaration that encloses a callable. A Ruby `User` never binds to a TypeScript `User`. One dotted declaration is one scope: a declaration named `Shop.Cart` declares `Shop::Cart`, not `Shop`. Then:

- The scope defines one callable of that name → `Resolved`, `Exact`.
- It defines several (a scope reopened in several files) → pass C.
- It defines none (an inherited or generated method) → `Bare`.
- The caller's language declares no such scope → `External("File.join")`. These and the Rust paths below are the only edges the resolver marks external.
- Exception: a `Lexical` receiver whose scope is not found, while the caller's language declares a scope whose path ends with the receiver path (`Jekyll::Utils` for `Utils`) → `Bare`. Ruby also finds a constant through ancestors (`include Jekyll`), which this lookup does not walk, and the method may be inherited, so the scope need not define it.

Ruby and Elixir set a scope marker only on module receivers. Every other adapter sets `None`, so its calls stay name-matched. That includes Java-style `File.join()`, where the grammar cannot tell a type from a value.

The incremental update applies the same `resolve::resolve_scoped` to every scope-receiver edge, resolved and external ones included, because a later delta can define the scope or a nearer one.

### Rust paths outside the project

A Rust call through a path (`std::fs::read()`, `Vec::new()`, `log::info!()`) says where the callee lives, and passes B and C ignore it: they bound `Vec::new()` to the project's one `Config::new`, `Inferred` (#145). The Rust adapter records the path's first segment in `CallSite::path_root`. It records none for a path that starts at `crate`, `self`, `super` or `Self`, at a generic parameter of the function or of the `impl` or `trait` around it (`T::default()` may reach a project trait method), at an item declared inside the function body or the block of a `const` or `static` value (`enum Step` in it, which the IR does not hold), at a raw identifier (`r#type::work()`: an inline module spells it `r#type` and a file module `type`, so the call is decided as on main), or at a qualified type (`<T as Trait>::f()`). The resolver follows a `use` binding of that segment to the first segment of the binding's module (`WalkBuilder` after `use ignore::WalkBuilder;` starts at `ignore`; after `use crate::a::Config;` it starts at a keyword and records none), and stores the result in `CallEdge::path_root`. The adapter follows a `use` in the inline module the function is in the same way before the resolver sees the root (`_settle_path_roots`: `C::new()` after `use crate::Config as C;` in `mod client { … }` records none, `F::read()` after `use std::fs as F;` there starts at `std`). A root that a `use` in a function body binds (the function's own, or one around it) records none, so such a call is decided as on main. So does a root that only a `use` of a module around that inline module binds, the file's included: a `use` binds a name in its own module, so `Error::new()` in `mod inner` is not std's after `use std::io::Error;` in the `mod outer` around it, and `inner` may declare its own `Error`. A `use super::*;` in the inline module brings its parent's names in, so the parent's `use`s bind there too, less the names an item of the module declares: `PathBuf::from()` in `mod tests { use super::*; … }` after `use std::path::PathBuf;` at the top of the file starts at `std`, and in a module that also declares a `struct PathBuf` it is decided as on main. `extern crate serde as s;` is an import binding of `s` to `serde`, as `use serde as s;` is.

A path starts in the project when its first segment is one of `Scopes::rust_roots`: the library name (`[lib].name`, else the package name) in the root `Cargo.toml` and in the nearest `Cargo.toml` above each Rust file that declares something (`resolve::rust_crate_names`; a workspace member in `crates/core` can be named `foo-core`), the key of each `path` dependency in those and in every `Cargo.toml` above them up to the walk root (a facade crate whose `lib.rs` only re-exports, `kernel = { package = "foo-core", path = "../core" }`, or `kernel.workspace = true` with the workspace's `Cargo.toml` in a directory below the root), the module name and every directory name of each Rust file that declares something, each `mod`, each Rust type and trait, and each `type X = …;`, each alias of `extern crate self as …;`, which names the crate in every file of it, and each alias of a `use … as X;` at the top of a file or in an inline module whose path does not start at `std`, `core` or `alloc` (`CallGraph::type_aliases`). A glob `use` (`use crate::re::*;`) can bring such an alias into a module that does not bind it itself: `Settings::new()` there, after `pub use crate::cfg::Config as Settings;` in `re`, is decided as on main. The aliases come from the dependency graph's imports (`build::renaming_uses`), so the incremental update reads the same ones. The manifest readers parse each `Cargo.toml` with `toml_edit`, so a `[lib]` line in a description or a `path` in a comment is no key, and a manifest that is not valid TOML names no crate, as an unreadable one. An `impl` block names no type, since the project can implement its trait for `Vec`. `review` asks the same question with the same names (`resolve::path_roots`, #144), less the keys of `path` dependencies and the `CallGraph::type_aliases` names (`type X = …;`, `extern crate self as …;`), as on main. Its calls added and removed read the path as written and follow no `use` binding first: with `use std::io::Error as Config;` beside a project `Config`, an added `Config::new(..)` is listed as a project call, as on main, while the call graph has it `External`. Its "still called by a name that is gone" section follows the binding, through `CallEdge::path_root` (see [review.md](review.md)). Any other path makes the call `External("std::fs::read")`, `Exact`, before pass A. A path that starts in the project goes through passes A, B and C as before: this rule takes edges away, and it does not find the right file for a module path (#203, #228). `callers <Type>` also skips such a call: `std::io::Error::other()` neither constructs nor names a project `Error`, although its receiver ends in that name. It asks `path_outside` with the cold build's names, so it also skips a call `resolve_outside` leaves unresolved (`std::default::Default::default()` beside a project `struct Default`).

One exception: a path outside the project can name a trait of std or another crate (`Default::default()`, `From::from(x)`) that the project implements for its own types (`Scopes::rust_traits`, the bases of the project's Rust types, by name). Which impl such a call reaches only type inference can tell, and the call graph takes no type from the code around a call (the declared-types rule, #277): `let o: Opts = Default::default()` does not make it `Opts::default`. `resolve::resolve_outside` leaves the call `Bare`, `Ambiguous`, when a type that implements the trait declares a Rust method of its name, so `callers` lists it as an unresolved call site naming the target, a possible caller; else it is `External`. The trait is read from the receiver without its generic arguments (`From::<u8>::from(1)` is `From`) and, when the receiver is the alias of a `use … as` binding, by the name the binding renames (`D::default()` after `use std::default::Default as D;` is `Default`, `Text::from(k)` after `use std::string::String as Text;` is `String`; `resolve::outside_receiver`, from `CallEdge::receiver_import`, so the incremental update reads the same name). The impl side reads its trait the same way: `impl StdError for MyErr` after a top-level `use std::error::Error as StdError;` implements `std::error::Error`, so `std::io::Error::new(..)` still reaches no `MyErr::new`. A `use … as` in the impl's own inline module renames the same way and comes before the file's (`build::inline_module_renames`; it reads a `use` on a line of its own inside the module and outside every item of it, so a module written on one line keeps the file's renames) (`TypeMeta::base_renames`, recorded when the file is extracted, so the update reads the same name; `callers <Type>` keeps the bases as written). The target keeps the receiver as written. A std type named like such a trait is no trait call: with `impl std::error::Error for MyErr`, `std::io::Error::new(..)` reaches no `Config::new`, and no `MyErr::new` either. When the call and the impl both write a std path (`std`, `core` and `alloc` count as one root, so `core::fmt::Display` is `std::fmt::Display`), the impl counts only when the rest of the two paths is the same (`resolve::same_std_path`). A path through a `prelude` module (`std::prelude::v1::Default`, `std::io::prelude::Write`) re-exports another one, so with such a path on either side the impl still counts. A trait the impl names bare (`impl Error for MyErr` after `use std::error::Error;`) still counts for `std::io::Error`. A path through a type, not a trait the project implements (`std::cell::Cell::into_inner(c)`, `std::mem::take(s)`), reaches no project method, whatever the code around it expects. A type the project does not declare (`String`, `u8`, `Vec`) can still have a project `impl` (`impl From<Kind> for String`, under `impl_String`): the type the path names counts for it (`String::from(kind)`, `u8::from(k)`), and the project's method is a possible callee, which pass C decides, since std has methods of that name for the type too.

The rule reads the path text and the project's declarations only, never the dep graph, so a change to how `use` paths resolve to files does not move these edges.

The names are generous: a module anywhere in the project counts at the start of every path, although Rust looks a bare path up from the caller's module. `src/core.rs` makes `core::mem::swap()` start in the project. That keeps the old name match, which is the safe direction.

The incremental update decides every edge with a `path_root` again by the same rule: a delta can declare or remove the name a path starts at with no edit to the caller. An edge that starts in the project again goes through passes B and C; pass A reads only the caller's own file, which has not changed. That includes an edge `resolve_outside` bound to the project's `impl` for the type the path names (`impl_String::make` for `String::make()` until `pub type String = …;` arrives; `resolve::outside_impl_target`), not only an `External` one.

### Receiver types

Passes B and C match a call by its name. For a call on a value they kept any project method of that name whose file the caller's imports reach: `names.is_empty()` on a `Vec<String>` became a call to the project's `Delta::is_empty`, `Inferred`, and the edge came and went with imports that had nothing to do with the call (#277). Two rules in `calls/receiver.rs` narrow the candidates of a call on a value or on `self`/`this`, after the other drops of pass B and before its count. The cold build and the update both call `receiver::narrow`. Rust, Python and TypeScript record receiver types, and so does JavaScript, which the TypeScript adapter serves; the other languages record none, so only the builtin-name rule could apply to them, and they have no list.

**The rule: declared types only.** A receiver has a type only where the syntax states it. The return type of a called function never counts: `let o = Other::new()` gives `o` no type, as `new` may return `Result<Other, _>` or `Arc<Other>`, and neither does a Python, TypeScript or JavaScript call to a function with a declared return type. Flow does not count (a name bound twice in one scope with another type, or with none, has none), and generics do not (a generic parameter has no type). A follow-up for another language checks its adapter against this paragraph. Nor does the type the code around a call expects: a Rust trait call such as `Default::default()` stays a possible caller of the project's methods (see [Rust paths outside the project](#rust-paths-outside-the-project)).

**The receiver's type.** Each adapter records the type the syntax gives a receiver in `CallSite::receiver_type`, kept on the edge as `CallEdge::receiver_type`:

- a typed parameter or local (`names: Vec<String>`, `x: Foo`, `let b: Boxx = …`);
- a construction it sees assigned to a local: `Foo { .. }` in Rust, `new Foo()` in TypeScript, and `x = Foo()` in Python by the capitalised name, which a class call is (`Foo` is then read as below, so a capitalised name the project does not declare and no import brings in is of unknown type);
- the type around a method for `self` and `this`, but not in a Python `@staticmethod` or in a TypeScript or JavaScript plain `function` inside the method (an arrow keeps the method's `this`);
- a field whose type a type body in the same file declares (`self.b` in Rust and Python, `this.b` in TypeScript). In Rust it is the struct beside the `impl`, in the same module; a struct of the name in another module gives none.

A generic parameter (in Python also a PEP 695 one, `def f[T]`, `class C[T]`), a wrapper that passes method calls on (`Box<Foo>`, `Arc<Foo>`, `Optional[Foo]`), `any`, a union and a type declared inside the function have no type. A closure's parameters bind in the closure's lines only. A TypeScript `let` or `const` in an inner block gives no type where an outer scope binds the name too (a class declaration of that name counts), as after the block the name is the outer one, and so does any declaration in a nested function, a callback's `var x` included, as after the callback the name is the outer one. A TypeScript or JavaScript destructuring assignment (`[x] = xs`, `({ x } = o)`) and an augmented one (`x &&= y`, `x ??= y`, `x += y`) bind the name again, as `x = other` does; a name the target only reads (the object of `[a.b] = xs`, a default) keeps its type. A subscript write on `this` (`this['f'] = …`) binds the field again, and a key the syntax does not name binds every field again. A write `this.f = new Make()` in a method that binds `Make` anywhere (a parameter, a local, a nested function's parameter) gives the field no type. So does a `for … of` or `for … in` head that writes the field (`for (this.f of xs)`, `for ([this.f] of xs)`). A Python class attribute that the class body annotates and also assigns without the annotation has no type. A Python name bound again has no type wherever a target binds it: behind a `*`, in nested brackets or parentheses (`first, *x = items`, `with f() as (a, [b, *c])`), and as a capture of a `case` pattern (`case [p, *rest]`, `case {"k": v, **extra}`, `case Bar(y=a)`, `case Bar() as w`). In Python and TypeScript, a class name that the function binds again (`Make = factory`, a parameter, a local function, and in TypeScript and JavaScript a callback's parameter, `Make => new Make()`) constructs no known type (`Make()`, `new Make()`). A Rust path through a generic parameter (`I::Item`) has no type. Nor does a Rust type whose name a `use` of an inline module around the function binds: the resolver reads the file's `use`s, and a `use` binds a name in its own module, so `Alias` in `mod inner { use crate::Right as Alias; … }` is not the `Alias` of the file's `use`. A Rust path call (`json::parse()`, `T::parse()`) is no call on a value: the adapter marks it (`CallSite::through_path`, kept on the edge), it takes no receiver type, and neither rule applies to it, although `path_root` is unset for a path through a generic parameter. The resolver first follows the import of the type's first name to the name it renames (`Config` for `Cfg` after `use crate::a::Config as Cfg`, `from a import Config as Cfg`, `import type { Node as Mine }`), then reads that name in the caller's language family:

- A project type (`type_by_name`): the call is `Exact` when exactly one project type has the name, exactly one method of that type or of its nearest ancestor (through `TypeMeta::bases` and, in Rust, the bases of the type's `impl` blocks in other files, `impl_Foo`) has the name, and no project subtype overrides it. The nearest level is not always the one the language reaches, so a method above one of two classes makes no call `Exact`: a class with a base name that two project types share, as the name does not say which one is meant, and in Python a class with two bases, as Python follows its MRO (`C(A, B)` with `A(X)` reaches `X.run` before `B.run`). Any base counts, also one outside the project or imported under another name, which may define the method first (`class MyView(LoginRequiredMixin, BaseView)`), except one that defines no method a project calls (`object`, `ABC`, `Generic[…]`, `Protocol[…]`, `receiver::python_plain_base`); a method of such a class or below it still makes the call `Exact` (`receiver::ancestry`). Nor does a method above a base written under the name its file's import gives it, as the walk looks the base up by the name as written: `class Child(Parent)` after `from base import Base as Parent` (or Rust's `use … as`, or TypeScript's `import { Base as Parent }`, which the file pass records in `TypeMeta::base_renames` as the dep graph keeps no imported names for TypeScript) extends `Base`, not a project class `Parent` (`TypeTables::aliased_bases`); a method below such a base still makes the call `Exact`. Nor does a call whose walk of the subtypes stops at its cap of 16 levels with subtypes left to visit (`receiver::descendants`). Nor does a TypeScript interface's method found on the nearest level (`receiver::signature`): a signature has no body, so the value runs a class's method, which may sit on a level further up (`A extends B implements Runner`, with `run` in `B`'s base). A Python `Protocol`'s method is no such signature, as an explicit subclass inherits its body. Nor, in Python, does a call where a candidate's type sits beside the type in a subtype with two bases (`receiver::mro_beside`): for `C(Mixin, A)`, an `x: A` may be a `C`, whose MRO reaches `Mixin.run` before `A.run`. The other base's project ancestry counts, the type's own ancestry and its subtypes do not; Rust and TypeScript have no MRO and keep their answer. Nor does a call where a candidate's type, or one below it, extends the type or a subtype under the name its file's import gives it (`from base import Base as Parent`, then `class Child(Parent)`, or Rust's `use … as`), also through a chain of such imports (`class Leaf(Q)` after `from child import Child as Q`): `implementors` keys such a type by the name as written, so the walk of the subtypes misses its override (`TypeTables::renamed_bases`, from the imports the dep graph keeps per file, which the update reads as a cold build does; for TypeScript, whose imported names the dep graph does not keep, from `TypeMeta::base_renames`). A TypeScript default import (`import Parent from './base'`) does not say the name it renames, so a base under one decides no level above it, and its subtype is not found under the declared name. Nor, in Python and TypeScript, does a call where a candidate's type has a base the tables cannot follow to the type it names, or sits below such a type in its own file or a file that imports it (`receiver::undecided_types`, held by method: the type may be a subtype of any project type): a call or other expression (`Mix(Base)`, `namedtuple(...)`), a name the file declares as a value (`Alias = Base`, `const Parent = Base`, recorded in `TypeMeta::base_renames` with no declared name, as a default import is), a TypeScript default import, and, in Python, a name that names no project type and that an import of the file brings in from a project file (`from reexp import Parent3`, `reexp.Parent3` after `import reexp`, a chain of re-exports) or that no import binds in a file with a star import from a project file. A Python base named like a project type is that type only where the file sees it, that is, declares it or imports the name (or `*`) from its file: with `class Parent3` in an unrelated `other.py`, `from reexp import Parent3` is still such a base. So is `P` after `from reexp import Parent3 as P`: the name an import renames is a project type only when the file it imports from declares it. In TypeScript, a base whose first name an import of the file brings in from a project file (`TypeMeta::base_imports`, which the file pass records as the dep graph keeps no imported names for TypeScript) is the project type of its name (or of the name an `as` renames, `import { Parent3 as P }`) only when that file declares it, and otherwise such a base, as the file may re-export another class under the name, directly or through `export *` (`export { Base as Parent3 } from './base'`); a barrel that re-exports a class under its own name holds the same way. A name from outside the project, and a builtin, are not such a base. Nor does a method above such a base make a call on the type below it `Exact` (`TypeTables::undecided_bases`), as the walk looks the base up by its name: `C1 extends Parent3`, with `Parent3` re-exported as `Base`, extends `Base`, not an unrelated project class `Parent3`; and such a call keeps its candidates as they were, rather than holding them when the walk finds the name on no level or when the name is a builtin method's, as an ancestor the walk does not know may have it. Nor does a call whose name is a method of a class declared inside a function (`CallGraph::local_classes`, which the declarations do not hold): one whose base is the type or a subtype, or one the tables cannot follow, including a name the function itself binds (a parameter or a local; a class declared in the function stands for its own bases, and `from base import Base as Parent` there for `Base`) and one no such class or import binds when the function has a star import (`from reexp import *`), which may bind it. A project type that shares the name such a base is written under still takes the base as its own (`class Parent3` elsewhere), as `implementors` keys bases by name. Otherwise the candidates stay as they were, and pass C decides: a project type knows only its declared bases and subtypes, so it removes no candidate. A mixin's `self` may sit in a class with another base, a class may match a TS interface or a Python `Protocol` without naming it (`receiver::structural`: such a type makes no call `Exact`), and a class may pass calls on (`__getattr__`, a Rust `Deref`). When neither the type nor an ancestor has a method of the name, the call keeps its candidates but stays `Ambiguous` (`Narrowed::Hold`, as for a builtin name): none of them is the type's, so pass C binds none, and `callers` lists the call as a possible caller. A Rust type that implements `Deref` or `DerefMut` is the exception, as its target's method is a real call. A JavaScript class has no bases in the call graph (the adapter reads `extends` in TypeScript only), so its type knows neither ancestors nor subtypes: a call on `this` keeps its candidates, and so does a call on a constructed value whose class has no method of the name. Only a value's own method makes the call `Exact` (`new Child()` and `c.own()`).
- A type imported from outside the project, by the import of its first name (`CallEdge::receiver_type_import`, `receiver::type_origin`): a type outside the project, whatever project type shares its name. A Rust path or `use` that starts outside the project (`std::io::Error`, or `Error` after `use std::io::Error;`) counts. The resolver follows a `use` through the file's other `use` aliases before it stores the binding, so `Config` after `use crate::config as cfg; use cfg::Config;` is the project's (`resolve::use_through`). A Rust path that starts at a name that is both a dependency and a project module (`vendor::Opts` beside `mod vendor;`) gives no type where a project type has the name, as it may name either. In Python and TypeScript the dep graph also lists an import of the project's own workspace package as external (`import { Scene } from "@excalidraw/element"`), so there an external import leaves the type without one when a project type shares its name (`Node` after `import { Node } from "lexical"`). The update decides it again from the stored binding and the current dep graph.
- A type alias (`CallGraph::type_aliases`: Rust's and TypeScript's `type`): no type, since an alias may name any type.
- A name the language itself defines (`RUST_BUILTIN_TYPES`, `PYTHON_BUILTIN_TYPES`, `TS_BUILTIN_TYPES`: Rust's primitives and prelude types, Python's builtins, JavaScript's global objects; not the root of a class hierarchy, `Object` or `object`, which any project type may be), and a name an external import brings in that no project type has: a type outside the project. Such a call keeps only what the project adds to the type: in Rust the methods of an `impl` for the type (`impl_Path`) and of the traits that `impl` names (`p.dflt()` after `impl PathExt for Path`), and the methods of the project types that name the type among their bases, directly or through one another (`w.flush()` on a `dyn Write` may be a project `Sink`'s, through `CallGraph::implementors`), also under the name its file's import gives the type (`class Child(Parent)` after `from vendor import External as Parent`, `TypeTables::renamed_bases`). That walk has no cap of levels, as it only keeps candidates: a method eighteen levels below `list` stays a possible callee of `x.foo()` with `x: list` (`receiver::all_descendants`). In Python and TypeScript it also keeps the methods such a subtype inherits from its other bases (`x.foo()` with `x: External` may run `Mixin.foo` when the project has `class Child(Mixin, External)`); a Rust `dyn Write` has only `Write`'s methods, so Rust keeps its answer. Anything else stays `Bare` with no candidates. A Rust type outside the project has no type where the project also has a type of its name and an `impl` block apart from a type that may be for either (`impl PathExt for Path` beside a project `struct Path`), or an `impl` block written with a path, which takes the type's name (`impl PathExt for std::path::Path`): its methods are then known to be neither the project type's nor the outside one's, so the call keeps its candidates. This holds for every call on that type, as on main: beside `impl From<AppError> for std::io::Error`, `e.kind()` on a `std::io::Error` gives `Other::kind (Inferred)` when the caller's file imports the file of a project `Other`, and otherwise lists the call as an unresolved site of `Other::kind`.
- Any other name the project does not declare, with no evidence that it is outside (a Python type variable, a DOM type, a class behind a macro): no type, so the candidates stay as they were and the builtin-name rule applies.
- In Python and TypeScript, a name that no import brings in (`TypeOrigin::unbound`) is a global unless the caller's file declares it: no type, even where a project type elsewhere has the name (`n: Notification` is the DOM's). A type written through a module (`requests.Session`, `THREE.Scene`) keeps the module, and its import decides as for any other import.

**Builtin method names.** Where the syntax gives no type, a call on a value whose name is a method of the language's builtin collection, string, option or iterator types (`RUST_BUILTIN_METHODS`, `PYTHON_BUILTIN_METHODS`, `TS_BUILTIN_METHODS`: `is_empty`, `count`, `includes`) has a candidate outside the project as well. Pass C does not make one survivor `Inferred` (`disambiguate`'s `hold`): the call stays `Ambiguous` with its candidates, so `callers` still lists it among the unresolved call sites. A receiver that names the candidate's own type (`Store.get()`) is a call through the type and keeps its binding. The lists leave out I/O methods (`read`, `write`, `close`), `Path` methods (`display`, `parent`) and constructors (`new`, `default`, `from`), which many projects name their own methods.

`callers` does not list a call whose receiver's type ruled every method out among the unresolved call sites naming the target. The resolver records that decision on the edge (`CallEdge::ruled_out_by_type`), cold and in the update, so the listing reads it instead of deciding it again without the imports. It decides a call that an earlier drop left with no candidates too (`xs.weigh()` on a `Vec` beside a free function `weigh`).

The decision reads the type, its bases and its methods, which other files declare. The update's validation of `Resolved` edges (step 6 of [per-file invalidation](#per-file-invalidation)) therefore demotes every resolved edge with a receiver type, except pass A's match on `self` in the caller's own file, and its bare-name re-resolution (step 7) decides it again by the cold rules.

### Confidence

Every `CallEdge` carries one of:

| Tag | Meaning |
|---|---|
| `Exact` | Pass A, a scope receiver, single-candidate pass B promotion, or a receiver whose type names one project type with one method of the name. |
| `Inferred` | Pass C narrowed multiple candidates to one via dep closure. |
| `Ambiguous` | Pass C left more than one candidate. |

Renderers colour the tag (green / yellow / red) and downstream tooling can filter at the precision level it needs.

## Per-language extraction

Every adapter that emits `Declaration`s now also emits `Declaration::calls`. Each adapter ships an `_extract_call_sites` (or `_walk_calls_in_body`) helper, called from inside its existing function/method/constructor walker. The walker bails on nested type or callable declarations so each `Declaration` owns exactly the calls textually inside its own body. It goes *through* an anonymous closure written in a body (a Rust closure, a Java, Scala, C# or C++ lambda, a Kotlin lambda or anonymous `fun`, a Go function literal, a TypeScript arrow), and a C# local function: no adapter makes a declaration of one there, so its calls are the enclosing declaration's (#179, #130, #23), which is most of the call graph in iterator, stream and LINQ code. A TypeScript arrow that initializes a top-level variable is different: the variable is a declaration (`const handler = () => …`), and the arrow's calls are its own.

| Language | AST node kinds | `Construct` source | Notes |
|---|---|---|---|
| Rust       | `call_expression`, `macro_invocation`, `struct_expression` | struct literal | `super::` → `CallKind::Super`; the arguments of a standard expression macro (`format!`, `assert_eq!`, `vec!`, … in `EXPRESSION_MACROS`, and the first argument of `matches!`) are parsed again as an expression and walked, since the grammar leaves them a flat `token_tree` (#180), up to `MACRO_DEPTH` macros deep and within one parse deadline per file; a macro is standard only bare or through `std`/`core`/`alloc`, and not when the file defines a `macro_rules!` of that name; any other macro stays a call to the macro alone |
| Python     | `call` | class call (`Foo()`) | receiver from attribute access |
| TypeScript | `call_expression`, `new_expression` | `new T()` | also serves JavaScript |
| Java       | `method_invocation`, `object_creation_expression` | `new T()` | construct type stripped of generics + dotted prefix |
| C#         | `invocation_expression`, `object_creation_expression`, `implicit_object_creation_expression` | `new T()` | callee splitter handles `identifier`, `generic_name`, `member_access_expression`, `qualified_name`, `alias_qualified_name` |
| Kotlin     | `call_expression` | none (no `new`) | navigation_expression receiver via navigation_suffix |
| Scala      | `call_expression`, `instance_expression`, `generic_function` | `new T(...)` | receivers from `field_expression` |
| C++        | `call_expression`, `new_expression` | `new T()` | `qualified_identifier` / `scoped_identifier` split on `::`; `template_function` recurses into `name`; destructor names handled |
| Go         | `call_expression`, `composite_literal` | literal of a named type (`T{}`, `pkg.T{}`, `T[int]{}`), its elided elements; `new(T)` is just a regular call | `selector_expression` for receivers; a slice, array or map literal constructs the elements whose type it elides (`[]T{{…}}`, `map[K]*T{"a": {…}}`); an anonymous struct literal names no type. A literal resolves by package, never to a function (`calls/go.rs`): an import names no type a `_test.go` file declares, a dot import brings in exported names only, and a second alias of one path names the same package |
| PHP        | `function_call_expression`, `member_call_expression`, `nullsafe_member_call_expression`, `scoped_call_expression`, `object_creation_expression` | `new T()` (last `\` segment of qualified type) | `\Foo\bar()` namespace-prefixed free function drops the namespace and emits the bare name with `receiver: None` so pass B promotes it; `self::` / `static::` / `parent::` keywords drop receiver (case-folded by tree-sitter-php's `keyword()` helper); dynamic `$func()` and `new $cls()` return `None` |
| Ruby       | `call` (with `method` / `receiver` fields) | `Foo.new` (constant receiver) | tree-sitter-ruby 0.23.1 unifies all call shapes — `obj.method()`, `obj.method "x"`, `puts "hello"`, `Greeter.shout` — under the single `call` kind. Walker deliberately does **not** bail on `block` / `do_block` (closures over the enclosing method's scope, not separate methods). A CamelCase constant receiver sets `receiver_scope` |
| Elixir     | `call` (target `identifier` or `dot`), `\|>` into a bare `identifier`, `&name/arity` captures, `map` with a `struct` | `%Mod{}` (the expanded module, resolved by its full name) | receivers expanded to the full module (`Pricing.sum` → `Shop.Pricing`) and marked `Absolute`; a bare call records the modules imported where it is (an `import` or `alias` ends with its block, `only:`/`except:` select by name and arity, `only: :functions`/`:macros` by kind, a module imported again replaces its earlier import, and `except:` alone filters it per kind, bringing in minus `except:` a kind it did not import — after an `only:` list that is a kind the list named nothing of, which the resolver checks through `Imported::unless_listed`, as only it knows which definitions are macros); a call from outside a module, through an import or a module receiver, takes only its public definitions, and a `defguard` counts as a macro; a call, bare or remote, takes only a definition that accepts its argument count, default arguments included; a Kernel macro (`if`) is a call where `import Kernel, except:` leaves it to another import; a pattern (`%Mod{} = x`, a clause head) is not a call site, but its guard and a `receive` timeout are; control flow, definitions and directives are not call sites, but their contents are walked; a `quote` contributes only its `unquote`s; `map.key` is a field read |
| SQL        | n/a — no-op by design | — | — |
| Markdown   | n/a — no-op by design | — | — |

Languages still emitting empty `Declaration::calls`: **none.** JavaScript is served by the TypeScript adapter.

### Known per-language limitations

- **Ruby**: bare paren-less arg-less calls (`helper` with no parens, no args) parse as `identifier`, not `call`, so they aren't captured. Inherent to Ruby's grammar — can't disambiguate from a local variable reference at parse time.
- **Ruby**: a class method inherited from a superclass (`Child.create`, defined on `Base`) stays `Bare`: the scope-receiver rule does not walk ancestors.
- **Ruby**: a compact definition (`module Shop::Compact`) is one lexical level in Ruby, but the lookup walks it as two. When both `Shop::Pricing` and a top-level `Pricing` define the method, `Pricing.price` inside it binds to `Shop::Pricing`; Ruby takes the top-level one.
- **Ruby**: a receiver of several segments is looked up whole at each level. Ruby looks up the first segment and then stays under it: with `module Shop; module Tax; end; end`, `Tax::Rule` inside `Shop` is a `NameError` in Ruby, but binds to a top-level `Tax::Rule` here. Following Ruby needs to know which definitions are compact (above): otherwise `class RDoc::Comment` looks up `RDoc` inside `RDoc`, finds `RDoc::RDoc`, and 49 correct `Exact` edges in the Ruby 2.6 stdlib turn unresolved.
- **Ruby**: a constant nested in a superclass is found only when the lexical lookup fails. When a top-level scope of the same name also defines the method, the call binds to the top-level one; Ruby takes the superclass's.
- **Ruby**: the scope marker follows a naming convention, not syntax. A CamelCase constant can hold a value (`TimeoutMutex = Thread::Mutex.new`), and a call on it is then marked like a call on a module.
- **Ruby**: all-caps modules (`JSON.parse`, `CSV.read`, `URI.join`) and `Foo.new` are not marked, so they stay name-matched.
- **Python**: no Jedi-style receiver-type inference. `obj.method()` where `obj`'s type is inferred from runtime flow falls through to pass B/C; the bare-name + import-disambiguation pass gets most callers. Adding Jedi would mean a Python runtime dep — same trade-off doesn't fit a Rust binary.
- **Elixir**: a paren-less zero-argument call (`helper`) is an `identifier`, as in Ruby. Calls injected by `use Foo` and `apply/3` are not seen, and module-level code belongs to no function. A module's qn is the module Elixir defines: `defmodule __MODULE__.Sub` in `Outer` is `Outer::Sub`, and `defmodule Elixir.Top` or a `defimpl` written inside a module is named from the top level (`Top`, `String.Chars.Outer`). The call graph, `digest`, and `show` use these names; `map` keeps each module where it is written. A definition more than 16 wrappers deep (`if … do if … do … def`) is not listed: the walk enters at most `MAX_WRAPPER_DEPTH` nested blocks, so a deep chain cannot exhaust the stack. 4.6.0 listed them until the stack overflowed.
- **External-base ancestor walk** (`callees` on a type): capped at depth 1 when a base type doesn't resolve to a project file. Can't walk into types we can't see.

## Unified graph cache

The call graph does **not** get its own cache file. It rides inside a unified `UnifiedGraph { deps, calls: Option<CallGraph> }` at `.ast-bro/deps/graph.bin`. The schema constant is `JSON_SCHEMA_GRAPH_INDEX = "ast-bro.graph-index.v18"`. (The directory keeps its `deps/` name even though it now holds the call graph too — renaming would force every existing user to rebuild from a new path for no benefit.)

The encoded cache is followed by an xxh3-64 of its bytes (`search::cache::seal`), and a load whose bytes do not match it rebuilds, as one that does not decode does. A truncated or zeroed file never decoded, but one wrong byte inside a name did, and that file was served as the graph. Editing the damaged file did not clear it either: unchanged callers kept the damaged name (#202). The search index's four binaries carry the same trailer.

### Disk layout

```text
.ast-bro/
├── .gitignore             # auto-written: "*"
├── deps/
│   ├── graph.bin          # bincode CacheFile { schema, version, graph, files }, then an xxh3-64 of it
│   └── lock               # fs2 advisory exclusive lock during writes
└── index/                 # see search.md
    └── ...
```

### Lazy promotion

`deps` / `reverse-deps` / `cycles` / `graph` populate only the `deps` half — `calls` stays `None`. The first `callers` / `callees` invocation triggers `promote_calls`, which builds the call graph from the existing dep graph (no re-walk of the project) and persists the upgraded `UnifiedCacheFile` back to disk. Users who never run `callers` / `callees` never pay the call-graph build cost.

### Process-wide sharing

`src/graph_cache/shared.rs` holds a process-wide
`OnceLock<RwLock<HashMap<root, Entry>>>`, where each `Entry` pairs the parsed
`Arc<UnifiedGraph>` with the `FileRecord` fingerprints it was built from.
Within a single process — the `ast-bro mcp` long-running server is the case
that matters — every `tools/call` goes through `get_or_init`, which:

- **re-validates** the cached graph against the working tree on every call (a
  stat-only `compute_graph_delta` against the in-memory fingerprints in the steady
  state — no `graph.bin` re-read); an unchanged tree returns the memoised
  `Arc` with zero re-parse,
- on a detected edit, patches the in-memory graph via the same
  `apply_delta_*` machinery the cold load uses and swaps the `Arc`, so a
  long-lived session reflects edits **without** `--rebuild` (this is the fix
  for the prior "graph frozen after first query" behaviour), and
- serialises the slow load / patch / rebuild path behind a process-wide load
  lock with a double-check, so concurrent callers can't both load a stale
  graph and race on the on-disk write, and
- checks `graph.bin` itself as well (`cache::DiskStamp`: size, modification
  and creation time, and inode on Unix): when another process rewrote or
  removed it — a terminal `--rebuild`, another session's update, `rm -rf
  .ast-bro` — the entry is reloaded from disk instead of patched and saved
  over the newer file (#164). An entry holds the stamp its own load or save
  reported: a load takes it from the handle the bytes were read through,
  and `cache::save_checked` compares the caller's stamp under the save lock
  and returns the stamp of what it wrote, so a rebuild that lands while a
  session patches is not overwritten either.

`save` also leaves alone a cache written by a newer ast-bro: a session that
started before an upgrade would otherwise replace the new binary's cache on
every update, and the new binary, reading another version's cache as
missing, would rebuild it from scratch on every call. A run that hits this
keeps its graph in memory and says so once on stderr.

`Arc` swap on promotion or refresh means existing readers keep their prior
view safely. For one-shot CLI invocations the registry initialises, work
happens, the process exits.

### Schema migration

The legacy `deps-index.v1` cache (at `.ast-bro/deps/graph.bin`) was retired in the v2.1.0 cut. Users with an old cache hit the schema-mismatch branch in `cache::load_with_delta`, the loader returns `LoadOutcome::Missing`, and `load_or_build` rebuilds in place at `.ast-bro/deps/graph.bin` — the schema bumped (`deps-index.v1` → `graph-index.v1`), the path stayed. One-time, transparent.

The schema bump from `ast-outline.graph-index.v1` to `v2` happened mid-development to fix a silent bincode round-trip bug — `#[serde(skip_serializing_if)]` on `DepEdge::local_name` / `raw_path` and `CallEdge::receiver` / `candidates` corrupts bincode's positional encoding (a skipped Option/Vec field shifts every byte that follows). The skip annotations were a JSON-output ergonomics holdover that never applied to the cache; binary positional formats *require* every field to be encoded. Removed the annotations, bumped the schema, and any v1 cache files (which were all corrupt and silently re-cold-built every invocation) get a clean rebuild.

The `ast-bro.` name restarted at `graph-index.v1`. `ast-bro.graph-index.v2` adds `CallEdge::receiver_scope` and `CallGraph::namespaces`, and an older cache rebuilds once. `v3` adds Elixir files to the dep graph: a v2 cache already fingerprints `.ex` files, so without the bump nothing reads as changed and every Elixir file stays out until `--rebuild`. `v4` adds Elixir files to the call graph, for the same reason: a v3 cache holds them with no call sites. `v5` adds `Arity::is_callback`, so that a `@callback` takes no call: bincode encodes fields by position, so a v4 cache cannot be read with the new layout. `v6` keeps a bare call to its language family (issue #96): a v5 cache holds cross-language `Exact` edges, and an incremental update re-resolves only bare edges, so it would never revisit them. `v7` adds the definitions in module-level blocks, from user `def…` macros and in ExUnit tests: a v6 cache holds the old declarations of every Elixir file that did not change. `v8` keys a module defined in an ExUnit `describe` under its module, not under the `describe`, and adds the definitions in a block nested in a module-level block (`if … do if … do def …`): a v7 cache keeps the old key and leaves out those definitions for every file that did not change. `v9` adds `CacheFile::version`: a binary from before it reads `graph` where `version` now is, and bincode does not reject trailing bytes, so only the schema makes that binary rebuild after a downgrade. `v10` adds `DepGraph::imports`, each file's imports before resolution, so an incremental update resolves unchanged files again (#93). `v11` adds `Imported::unless_listed` to the call edges, for an Elixir `except:` re-import after an `only:` list, and `CallEdge::nesting`, the scopes a Ruby constant is looked up in inside a class named from the top (`class ::Top` in `module Outer` looks in `Top`, then `Outer`).

The cache also stores the version of the binary that wrote it (`CacheFile::version`), and `load_with_delta` treats another version's cache as missing (issue #81). Before this, an adapter fix reached only the files that changed after an upgrade, and every extraction change bumped the schema to reach the rest, which made concurrent PRs conflict on one line. Now the schema changes only with the bincode layout; an extraction change reaches every file with the next release, which bumps the version. Two builds of one version, such as `main` and a PR branch, share a cache, so a review compares them with `--rebuild`.

### Per-file invalidation

`load_with_delta` returns a three-armed `LoadOutcome`:

- `Fresh(graph)` — cache + no diff.
- `Stale { graph, delta, prev_records }` — cache + per-file diff to apply.
- `Missing` — schema mismatch, IO error, or decode error → caller rebuilds.

`load_or_build` drives the patch flow: on `Stale`, hand the delta to two sibling patchers in `src/graph_cache/delta.rs`. On patch failure, fall back to full `build_and_save` so a query never sees a half-applied state.

**`apply_delta_to_deps`:**

1. Rebuild the suffix index once. It decides which files the graph holds, as in a cold build, so a removed file drops out here.
2. Keep the cached imports (`DepGraph::imports`) of every file that did not change, and re-extract only added + modified files (parallel via rayon).
3. Resolve **every** file against the new index with `deps::resolve_all`, the same function the full build uses, which also recounts the file, edge, and external counts; `stats.build_ms` keeps the cold build's time. An added, removed, or edited file can move where an unchanged file's import resolves, so resolving only the changed files leaves stale edges (#93).

**`apply_delta_to_calls`** (more careful since the call graph has cross-file edges):

1. Drop forward entries originating in changed files.
2. Drop changed-file qns from `callable_meta` / `types` / `symbol_table` / `type_by_name` / `implementors`. Prune empty buckets so callers don't see ghost keys.
3. Re-extract changed files via `pass::extract_file`.
4. Splice new qns into the live indices **before** resolving — the resolver's pass A/B for a new edge needs to see qns just added by the same delta.
5. Resolve only the new passes via `resolve::run_with_table` (the split-out resolver entrypoint that takes a prebuilt symbol table instead of constructing one).
6. Validate every `Resolved` edge against the post-update qn set: callables and types both, since a construction (a Rust struct literal, a TS `new`) targets its type's qn, and checking callables alone took every such construction for a deleted target after any change (#128). Edges whose target qn no longer exists (deleted or renamed) get demoted to `Bare` with the original callee name preserved. So does an edge to another file's function whose name the update adds a definition of, when the name has another candidate: pass B bound the call to the one function of that name, and a cold build sees two now (#239). A C++ member that becomes a free function of the same qn counts as added too, since a C file can call it only now, and the reverse demotes a C call to it (`admits_by_method_rule`). "Adds" compares definitions, not counts: the changed files define a function of that name they did not define before the update (removing one `shared` while adding another still adds one), so an edit that leaves their definitions as they were, a comment or a body, demotes nothing. So does an `Inferred` edge when the caller's closure holds a file whose imports land on other files after the update than before it (`ImportResolver::rerouted`, which `apply_delta_to_deps` records by comparing each file's resolved targets): pass C answered it from that closure, even where the target is in the caller's own file (pass A's matches there are `Exact`), which can have gained a second candidate or lost the one it had with no edit to the caller or the target, and a Go call its own package answered can find one through the imports now. An update whose imports all land where they did, an edit to a body, demotes none of them. An edge that pass A resolved through an import (`CallEdge::import`) resolves that import again instead, on every update and whether or not its target survived, as a cold build would: the module may declare the name (`Exact`), not declare it (`Bare` under the declared name), or be gone (`Bare` under the local name, with the binding kept, so the update that restores the module resolves the import again). A cold build's answer follows the module, and a target can outlive it: demoting `alias()` from `import { real as alias } from "./a"` to `real` once `a.ts` was gone bound it to another file's `real`, and a barrel that starts declaring a re-exported name took no importer with it until its importers changed (#91). The aliases and suffix index come from `apply_delta_to_deps` (`ImportResolver`). Edges that *kept* their target — the common case for a modify without a rename — keep their original `Exact` confidence; we deliberately don't blanket-demote everything pointing into changed files because that would burn the high-trust tags for the 99% case.
7. Bare-name re-resolution: for every `Bare` edge, look up its name in the (now updated) symbol table and keep the candidates its language can call (pass B's language gate). With none left, the edge goes back to what a cold build leaves, `Bare` with no candidates, rather than keeping candidates that may since have been deleted. A call on an object first drops its free-function candidates by the flag the cold build stored (`CallEdge::object_receiver`), or by its receiver's import binding when the updated dep graph lists that binding's module as external (`CallEdge::receiver_import`; see pass B). Single-match, no-receiver hits promote to `Resolved/Exact` — pass B's rule *and* pass B's confidence, since parity covers the tag as well as the target (receiver suppression included); everything else goes through `resolve::disambiguate` — the *same* function pass C uses — so candidates are filtered to what the caller's file can reach through the dep graph, with a memoized per-file closure. Pass B's method gate and Python builtin rule apply here as well. A Go literal re-resolves by package on every update, `Resolved` or not, as a delta can add, move or remove its type, and so does a Go call without a receiver, whose package can gain or lose the function. The unexported-name rule applies here too. Picks up two cases the partial path would otherwise miss: edges demoted in step 6 whose target moved to a different file, and pre-existing `Bare` edges in unchanged files that finally have a target because a *new* file in this delta defines it.

   The invariant is parity — a partial update must produce the graph a cold build of the same content produces. This step used to assign the *unfiltered* symbol-table entry as an edge's candidate set, which broke that: it ran over the whole graph, so one edit to an unrelated file gave every bare edge in the project candidates the dep filter had ruled out. Measured on ast-bro itself, `callers CliError.new` reported 1023 unresolved sites cold and 1073 after appending a comment to `src/adapters/sql.rs` — every `Vec::new()` in the tree newly counted as a possible caller. Reusing pass C's own decision function is what keeps the two paths honest; `tests/calls_e2e.rs::incremental_update_matches_a_cold_build_of_the_same_content` pins it.
8. Rebuild reverse adjacency + recompute stats. Both are derived; rebuilding fresh is cheaper than incremental maintenance.

### Cost numbers (ast-bro against itself, release build)

| operation                       | before    | after  |
|---------------------------------|-----------|--------|
| deps, cold                      | 2.85 s    | 2.85 s |
| deps, warm (no edits)           | 2.85 s ⚠️ | 8 ms   |
| deps, warm + 1 file modified    | 2.85 s ⚠️ | 22 ms  |
| callers, cold                   | 125 ms    | 125 ms |
| callers, warm (no edits)        | 125 ms ⚠️ | 11 ms  |
| callers, warm + 1 file modified | 125 ms ⚠️ | ~45 ms |

⚠️ = pre-fix "warm" was actually cold every time due to the silent decode bug. The warm-no-edits row is the load-from-cache happy path that never happened until the schema-v2 cut; the warm-with-edits row is the new per-file patch path replacing full rebuild.

For `ast-bro mcp`, where the in-process `Arc<UnifiedGraph>` already shared parsed state across `tools/call`s, the schema-v2 fix recovers the *first* call of each session — which previously reloaded from scratch instead of deserialising the persisted cache — and makes the rest of the session correctly reflect file edits without forcing `--rebuild`.

### Concurrency

Same pattern as the search index: `fs2` advisory exclusive lock at `.ast-bro/deps/lock` during writes; atomic `.tmp` + rename so a SIGKILL mid-write leaves the previous cache intact. Reads use the in-memory `Arc` and don't touch the lock.

## Known gaps

- The suffix index gets a fresh full walk on every delta. The walk is the cheap part of a cold build (~hundreds of ms even on big repos); the per-file extract+resolve is the expensive part, which we now skip for unchanged files. A surgical suffix-index update would be more code than it saves.

## Adding a new language

If you've already added a `Declaration`-emitting adapter (see [architecture.md](architecture.md)), call-site extraction is one helper and one wiring step:

1. Add an `_extract_call_sites` (or `_walk_calls_in_body`) function in your `src/adapters/<lang>.rs` that walks the function body, bails on nested type/callable declarations (but not on anonymous closures, whose calls belong to the enclosing declaration), and emits one `CallSite` per recognised AST node kind.
2. Call it from inside each `_function_to_decl` / `_method_to_decl` / `_class_to_decl` builder so the populated `calls` ride along on the returned `Declaration`.
3. If the language has its own import syntax not already covered by `src/deps/extract.rs` and `src/surface/imports.rs`, populate `ParseResult::imports` so pass A can resolve same-file `use` / `import` / `using` bindings.
4. Set `CallSite::receiver_scope` only where the syntax tells a scope receiver from an object, and only if the [scope-receiver rule](#scope-receivers) matches how the language looks up that name. Check the lookup first: C++ also finds names through `using` and namespace aliases, and PHP through `use` imports, and PHP does not search enclosing namespaces. A language whose lookup differs needs its own rule, or the marker produces wrong `Exact` edges.
5. Add an end-to-end test in `tests/calls_e2e.rs` mirroring the existing per-language pairs (`<lang>_callers_finds_intra_file_caller` + `<lang>_callees_lists_construct_and_invocation`). Intra-file scope keeps the failure modes narrow — it exercises pass A without depending on the per-language import resolver.

For languages where AST kind names are case-folded by tree-sitter (PHP's late-binding keywords, Ruby's command unification), pin the assumption with a regression test so future grammar drift surfaces as a test failure instead of silently dropping edges.
