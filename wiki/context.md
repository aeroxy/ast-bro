# Context packing

`context` takes a symbol and a token budget and packs "everything an LLM needs
to understand this symbol" into a single structured response — replacing
chains of 4–5 `show` / `callers` / `callees` / `reverse-deps` calls with one
command.

## What it answers

Given a target symbol and a `--budget N`, return the most relevant surrounding
code within that budget:

- The target itself (full body if it fits).
- Direct callees (full bodies while budget permits).
- Direct callers (signatures).
- Transitive callees and callers (signatures only, depth 2).

For **type targets** (structs, classes, traits, enums, interfaces) the walk
is reshaped to fit the use case:

- The type definition (full body if it fits).
- Implementors (full bodies while budget permits — labelled `implementor (body)`).
- Methods of the type (full bodies — labelled `method (body)`).
- Dependents — the functions that build the type, then callers of any of its methods (signatures — `dependent (signature)`).

Budget allocation degrades gracefully: once the budget runs out, remaining
entries are left out and the report flags `truncated: true`. So it does when a list
of callers is cut: at 50 for a function and for what builds a type, and at 20 for
each method of a type. If even the target's body won't fit, it is replaced by its
signature and the report flags `target_omitted: true`. If the target can't be
resolved to source (e.g. external trait), the report carries
`body_unavailable: true` and the best available fallback.

## CLI surface

```bash
ast-bro context <symbol>                     # 8000-token default budget
ast-bro context <symbol> --budget 2000       # tight pack
ast-bro context <symbol> --budget 32000      # big context window
ast-bro context <symbol> --json              # schema: ast-bro.context.v1 (always wrapped)
```

Target form matches `callers`/`callees`/`impact`: bare name, dotted path, or
file-scoped `<file>:<name>` when disambiguation is needed.

## Output

Text mode groups entries under labelled headers (`target`, `direct dependency
(body)`, `implementor (body)`, `dependent (signature)`, ...), each entry
preceded by its `qn`, file, line, kind, and per-entry token count.

```text
context for src/adapters/base.rs::LanguageAdapter (budget: 4000 tokens, used: 167 tokens)

  target:
    trait LanguageAdapter (src/adapters/base.rs:5, ~63 tokens)
      pub trait LanguageAdapter {
          fn language_name(&self) -> &'static str;
          ...
      }

  implementor (body):
    struct CppAdapter (src/adapters/cpp.rs:6, ~6 tokens)
    struct PythonAdapter (src/adapters/python.rs:6, ~7 tokens)
    ...

  method (body):
    method language_name (src/adapters/base.rs:6, ~10 tokens)
    method parse (src/adapters/base.rs:9, ~23 tokens)

  dependent (signature):
    function parse_file_for_hook (src/main_helpers.rs:39, ~93 tokens)
```

Budget-exhausted runs print two advisory lines at the top:

```text
# note: target body omitted to fit budget (show only signature)
# warning: some context was left out: the budget or a limit on callers was reached
```

JSON mode returns `ast-bro.context.v1` wrapped as `{"schema": "...", "report": {...}}`
so MCP and CLI consumers see the same structure. Every entry carries `tokens`
so the agent can decide whether to re-fetch at a larger budget. When the
target matched more than one definition, the report is about the first, a
`# note:` on stderr says so, and the envelope gains `candidates`: each
definition's `qualified_name` and `kind` (`callable` or `type`), the reported
one first, so a consumer can ask again with one of them. The list stops at
25, since a bare `new` matches hundreds of symbols in a large repository;
`candidates_total` carries the true count and `candidates_truncated` says
whether the list was cut.

A suffix picks between definitions with different qualified names, but a
function and a type can share one: Kotlin's `fun Job()` beside
`interface Job`, a TS interface merged with a function, C++'s `struct stat`
beside `stat()`, a Ruby conversion method beside its class. `--kind callable`
or `--kind type` picks between those (#192), and the note says which to pass
instead of suggesting a suffix that cannot help:

```
# note: 'Job' matched 2 symbols; showing 'Job.kt::app::Job' (callable). A type shares that qualified name, so no suffix picks it: pass --kind type to see it.
```

A class reached through its `new Foo()` or `Foo()` edges matches as a function
too. That match stands for the type (`cli_helpers::stands_for_type`) and is
left out (`without_function_sides`), so a plain class is one definition, with
no note and no `candidates`, and its report walks the type, whether something
constructs it or not. A `--kind` that leaves no match exits 2 with a
`symbol_not_found` error naming the kind the target does have.

## Internals (src/context.rs)

`build_context(c, calls, root, opts)`:

1. Resolves the target via `resolve_qn_source` (parses file, calls `find_symbols`
   to get body + first-line signature, falls back to `callable_meta` / `types`
   when parse fails).
2. Walks four buckets in priority order:
   - For **callables**: target body → direct callees → direct callers → transitive callees (depth 2) → transitive callers (depth 2).
   - For **types**: type body → implementors → methods (any callable whose qn is `<type_qn>::*`) → functions that build the type → callers of each method.
3. Each entry is budget-checked before being pushed — body is added if it
   fits, otherwise the signature is tried, otherwise the bucket is skipped
   and `truncated` is set.
4. An internal `seen_qns: HashSet<String>` prevents the same qn appearing in
   multiple sections (a callee reachable both directly and via a transitive
   path is counted once).

Token estimation uses `bytes.div_ceil(4)` — a rough ~4 bytes per token
heuristic that matches the calibration across Rust / Python / TypeScript
source files. The budget is a hard ceiling; never exceeded, always flagged
when hit.

## MCP integration

MCP consumers get the same payload through the `context` tool — arguments:
`target`, optional `path`, optional `budget` (default 8000), optional `kind`
(`callable` or `type`, as `--kind`), optional `json`
(default false inside MCP — text unless `json: true`). The response is wrapped in the same `{"schema":
"ast-bro.context.v1", "report": ...}` envelope the CLI emits with `--json`,
so downstream tooling that parses the JSON doesn't need a code path split
between MCP and CLI output. MCP has no stderr a client reads, so an
ambiguous target's note leads the text response instead (#192), spelling
`--kind type` as `kind: "type"`; the JSON carries `candidates` as on the
CLI.
