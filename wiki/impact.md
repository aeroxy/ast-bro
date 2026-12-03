# Impact analysis

`impact` is the "one command to size up the blast radius of touching symbol X".
It wraps `callers`, `callees`, file-level `reverse-deps`, file-level `deps`,
and test-file detection into a single structured report.

## What it answers

- **What would break if I change this?** — callers + file reverse-deps + file deps, grouped by section.
- **Which tests exercise this?** — filters the callers list to test code, by the same rule as `--tests` / `--exclude-tests`: a caller in a test file, or one that is a test itself (see [Test code](#test-code)).
- **What does it touch internally?** — callees + file deps.
- **How far does the change propagate?** — transitive callers at configurable depth.

Works for both **callable targets** (functions, methods) and **type targets** (structs, classes, traits, enums, interfaces). Type targets additionally show:

- **Implementors / constructors** in the "called by" section.
- **File-level imports and reverse-deps** of the file containing the type (same as callables — types also have blast radius at the file level).

## CLI surface

```bash
ast-bro impact <symbol>                          # default mode: all sections
ast-bro impact <symbol> --mode deps              # only deps sections
ast-bro impact <symbol> --mode dependents        # only dependents sections
ast-bro impact <symbol> --mode tests             # only affected tests section
ast-bro impact <symbol> --depth 3                # deeper transitive window
ast-bro impact <symbol> --exclude-tests          # drop test code from every section
ast-bro impact <symbol> --tests                  # keep only test code in every section
ast-bro impact <symbol> --hide-ambiguous         # drop Ambiguous call edges
```

## Output

Text mode is rendered section-by-section. Empty sections are dropped by the
renderer, so `--mode tests` on a symbol with no test callers is a clean
single-line target header instead of a noisy report.

```text
⊕ function handleRequest (src/handler.ts::42)

  → callees (6)
    → call db.query  (src/db.ts)
    → call logger.info  (src/logger.ts)
    ...

  → imports (file, 3)
    → use src/db.ts
    → use src/logger.ts
    → use src/auth.ts

  ← called by (4)
    → function route  (src/router.ts)
    → function handler  (src/server.ts)
    ...

  ← imported by (file, 2)
    → bare src/router.ts
    → bare src/server.ts

  ! 3 entities transitively affected (depth 2)
    → function bootstrap  (src/main.ts)
    → function start  (src/app.ts)
    → function listen  (src/server.ts)

  affected tests (2)
    → function test_handle_request  (tests/handler.test.ts)
    → function test_routing  (tests/router.test.ts)
```

JSON schema is `ast-bro.impact.v1`. The envelope carries per-section entry arrays
with `qn`, `file`, `line`, `kind`, `confidence`, and optional `depth`. The report
also surfaces `transitive_count` and `test_count` for downstream filters.

Each report carries `frontier_truncated` beside those counts: true when
`--depth` stopped the transitive-dependents walk while reachable callers
remained, so `transitive_count` is the blast radius *within* `--depth` rather
than all of it (issue #32). It sits on the report rather than on a section
because the four direct sections are pinned to depth 1 whatever `--depth` says
— only the transitive cone, and the test list derived from it, can be cut short
by the depth cap. Both walks feed it: the single-source `callers_info` BFS for
callable targets and the multi-source construction-site walk
(`callers_multi`) for type targets. Text mode prints the same note `callers`
does, on stderr and only above depth 1.

The flag is cleared whenever raising `--depth` could not change the answer:
under `--mode deps` and `--mode dependents`, whose report is built entirely
from depth-1 sections, and under `--exclude-tests` when the affected-tests
list was the only consumer (`--mode tests`, or `--tests` on another mode) —
that list is hard-coded to zero entries at every depth, so the hint would be a
lie. `--mode all` always keeps the flag, including when `transitive_count` is
zero: the BFS expands *through* predicate-rejected nodes, so a deeper
qualifying caller behind an excluded one turns that zero into a positive count
(`impact_all_mode_keeps_the_flag_on_a_zero_transitive_count` pins the case).
A zero that a depth cap produced is exactly the confidently-wrong answer issue
#32 is about, so it is the last count that should go unqualified.

## Internals (src/impact.rs)

`run_impact` resolves the target to one or more `ResolvedTarget`s (kind-aware —
callable or type), then for each candidate builds an `ImpactReport` by calling
these helper functions in priority order:

A constructed class also matches as a callable, its function side, since a TS
`new Foo()` targets the class's qn. `fold_function_sides` drops that report when
the class's own report already lists every entry it does, so `impact Foo` shows
the class once instead of `matched 2 symbols` (#100). A Rust tuple-struct call
`TFoo(3)` reaches the type through its function side alone, so that report stays,
as does any report a `--limit` cut. The `matched N symbols` note counts the
reports left.

1. `build_callees_section(c, calls, opts)` — calls one-hop `callees_one_hop`.
2. `build_file_deps_section(file, deps, root)` — `dep_traverse::forward` depth 1.
3. `build_callers_section(c, calls, opts, marks)` — `traverse::callers` depth 1,
   plus (for types) implementors via `calls.implementors`.
4. `build_file_reverse_deps_section(file, deps, root, opts)` — `dep_traverse::reverse`
   depth 1, honouring `--tests` / `--exclude-tests`.
5. Transitive collection — re-walks `traverse::callers` at `opts.depth` and
   buckets entries by `h.depth > 1`.
6. Optional `affected tests` section — same callers walk, filtered by
   `TestMarks::is_test(h.file, h.source)` (see [Test code](#test-code)).

Mode gates determine which subset renders. `--exclude-tests` is applied both as
a post-filter on the sections' entries and as a hint that short-circuits the
test-only section.

`build_callers_section` always runs regardless of `SymbolKind` — the `reverse`
graph is callable-keyed, so type dependents appear via their implementors'
callers (the "calls implementor's method" path), not via the type qn directly.

## Test code

A path tells a test file apart (`tests/`, `__tests__/`, `foo_test.go`,
`FooTest.cpp`; see `is_test_file`), but not a Rust unit test: it sits in a
`#[cfg(test)]` module inside the file it tests, or in a file its parent loads
with `#[cfg(test)] mod tests;`, whose path reads like any other module (#186).
So `impact`, `callers` and `review` judge a caller by
[`src/test_marks.rs`](../src/test_marks.rs), which counts it as test code when

- its file is a test file by path;
- it is a test declaration: `#[test]`, an `@Test` method, or anything inside a
  `#[cfg(test)]` or `tests` module — the rule `diff` files rows under tests by
  (`changes::compare::marks_test`). The methods of a `#[cfg(test)] impl` carry
  the impl's mark once the Rust adapter merges them into their type, so `map`
  shows it on each;
- a module enclosing it, not a type, is named `tests` or `test` (a function
  itself named `test` is not one);
- or its file is a Rust module that only test code loads: every `mod`
  declaring it is under test, named `tests` or `test`, or in a test file, and
  there is one. A file the library loads as well is built outside tests too.
  The declaration is looked for where Rust looks: `lib.rs`, `main.rs` or
  `mod.rs` beside the file, `<dir>.rs` beside its directory, and inline modules
  in the files above (`mod checks { mod fixtures; }` in `src/lib.rs` for
  `src/checks/fixtures.rs`). Only a `mod x;` loads a file, an inline
  `mod x { … }` does not, and `src/lib.rs` and `src/main.rs` are crate roots
  that no `mod` makes test code. A `#[path]` override is not followed.

Two definitions under `#[cfg(test)]` and `#[cfg(not(test))]` share one name
in the call graph, which is test code only when every definition with it is.

The call graph records the test declarations as it is built
(`CallGraph::tests`), from the declarations it parses anyway, so a query reads
them with a hash lookup rather than parsing the callers' files: on tokio,
`callers new --exclude-tests` stays at 48 ms warm while its count drops from
159 to 112. The file-level sections (imports, imported by) and `reverse-deps`
use the module rule too, which is all a whole file can be judged by.
