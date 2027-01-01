# File filtering

`ast-bro` skips a lot of files when walking a directory — by design. This page documents exactly what gets included, what gets skipped, and how to override it. It applies uniformly to every subcommand: `map`, `digest`, `show`, `implements`, `surface`, `deps`, `reverse-deps`, `cycles`, `graph`, `search`, `find-related`, and `index`.

## The five layers

Each file goes through five filter layers in order. The first to reject wins, and ast-bro never opens the file.

### 1. `.gitignore` (and friends)

ast-bro uses the [`ignore`](https://crates.io/crates/ignore) crate's `WalkBuilder`, which respects the same conventions `git` does:

- `.gitignore` at every level (root + nested directories)
- `.git/info/exclude`
- The user's global gitignore (`core.excludesfile`)
- `.ignore` files (the `ignore` crate's own convention — git itself doesn't read these, but `ripgrep`/`fd`/etc. do)
- The `.git/` directory itself

For most well-maintained repos this catches `node_modules/`, `dist/`, build outputs, etc.

### 2. Hardcoded denylist

Some repos forget to gitignore `node_modules/` (or are monorepos where it slipped through, or are vendoring deps). As a safety net, ast-bro always skips these directory names regardless of `.gitignore`:

```
.git .hg .svn .jj
__pycache__ .venv venv .tox
.mypy_cache .pytest_cache .ruff_cache
node_modules .next .nuxt .turbo .parcel-cache
dist .eggs
.cache .gradle .idea .vscode
.ast-bro
```

The list is in [`src/file_filter.rs`](../src/file_filter.rs) — `HARDCODED_IGNORE_DIRS`. New entries should be:

- virtually never containing searchable user code
- huge enough to slow indexing meaningfully
- a stable, conventional name

Some names are skipped only where they are output:

- **`build`, `out`, `target`** (`OUTPUT_DIRS`, #354). Source packages have such names too: most of Bazel's Java is in `com.google.devtools.build`, and Next.js has `packages/next/src/build`. Output stands beside the file that builds it (`BUILD_FILES`: `Cargo.toml`, `package.json`, `pom.xml`, …, or a `.csproj` and the like). So a directory with none beside it is source if it is below a `src/` of its project, or if it has one of `BUILD_FILES`, a `go.mod` or a `.csproj`, `.fsproj` or `.vbproj` of its own (`packages/angular/build/package.json`). A `Makefile` or a `.vcxproj` in it does not count, as CMake writes one there. The project is what `project_root::find_root_for` says: it starts at the nearest `.git`, or else at the nearest manifest (`Cargo.toml`, `go.mod`, `package.json`, …). Where there is neither, only a `src/` right above the directory counts.
- **`deps`, `_build`** (`MIX_OUTPUT_DIRS`). Skipped only beside a `mix.exs`: a Mix project without `.git` gets no help from its `.gitignore`, and `deps` alone is too common a name for source code (this repository has `src/deps/`).

**Linked worktrees** of the repository are not entered either (#187). A worktree (`git worktree add .claude/worktrees/wt1`) is a second checkout of the same code, and git leaves its directory untracked rather than ignored. Walking it counted every call site and definition twice.

`file_filter::LinkedWorktrees` decides what counts as one. A directory below the walk's root qualifies when it holds a `.git` *file* whose `gitdir:` names a git directory with a `commondir` file, and that common directory lies under the root repository's.
- Only a linked worktree's git directory has a `commondir` file.
- The "lies under" test also takes in a submodule's worktrees.

Other code is still walked:
- a submodule checkout;
- a clone with its own `.git` directory;
- a worktree of an unrelated repository.

A walk that starts inside a worktree walks it. `add_filters` installs the check for every walker, with the one for the names above (`LinkedWorktrees::skips`), and a walk over several roots, which sets its own entry filter, asks it too. It costs a `stat` per directory.

### 3. `.ast-bro-ignore`

Per-repo escape hatch. A file at any level using gitignore syntax — handled by `ignore::WalkBuilder::add_custom_ignore_filename(".ast-bro-ignore")` so the rules are applied identically to `.gitignore` (including `!` un-ignore patterns and nested files in subdirectories).

Useful for excluding paths from ast-bro that you don't want excluded from git itself. For example:

```gitignore
# .ast-bro-ignore
tests/fixtures/large_corpus/
benches/data/
*.generated.rs
```

`tests/fixtures/large_corpus/` stays git-tracked but doesn't get walked when you map or search the repo.

### 4. Extension allowlist (chunker)

For `search` / `find-related` / `index` only, an additional check: the file must have an extension that ast-bro can chunk structurally. The single source of truth is `chunker::is_indexable`:

- Anything `ast-grep` can parse (`.rs`, `.py`, `.pyi`, `.ts`/`.tsx`/`.js`/`.jsx`/`.mjs`/`.cjs`, `.java`, `.cs`, `.go`, `.kt`/`.kts`, `.scala`/`.sc`, `.bash`/`.sh`, `.cpp`/`.hpp`/`.c`/`.h`, `.css`, `.dart`, `.ex`/`.exs`, `.hs`, `.hcl`, `.html`, `.json`, `.lua`, `.nix`, `.php`, `.rb`, `.swift`, `.yaml`/`.yml`, `.zig`, `.sol`)
- Markdown variants (`.md`, `.markdown`, `.mdx`, `.mdown`)
- Plain-text formats with no tree-sitter grammar: `.toml` and PowerShell (`.ps1`/`.psm1`/`.psd1`), chunked at blank-line boundaries (LF or CRLF)

Everything else (binaries, lockfiles, images, fonts, `.min.js`, `.txt`, etc.) is skipped before the file is opened.

`map` / `digest` / `show` / `implements` use a narrower set — only the languages with a hand-written adapter at [`src/adapters/`](../src/adapters/) (Rust, Python, TS family, Java, C#, C++, Go, Kotlin, Scala, PHP, Ruby, Elixir, SQL, Markdown). The chunker's broader set means search supports more languages than map does. See [architecture.md](architecture.md).

### 5. File-level guards (search / index only)

Before chunking + embedding, search additionally skips files that:

- exceed `--max-file-size` (default not yet wired in v1; will land in phase 8)
- look generated/bundled by name (e.g. `*.min.js`, `*-lock.json`) — also pending wiring

These don't apply to map-family commands.

### The dependency-graph walk

`deps` / `reverse-deps` / `cycles` / `graph` (and the call graph built on them) walk with `deps_walk` + `is_deps_input` in [`src/deps/resolver/build.rs`](../src/deps/resolver/build.rs). Layers 1–3 apply, with three differences: hidden files are included, there is no size cap, and the allowlist is the deps languages plus every `go.mod`.

The graph cache's freshness check (`compute_graph_delta`) uses the same walk. It tracks the contents of the deps inputs and of every file `detect_aliases` reads (`manifest::alias_sources`: the root `Cargo.toml`, `tsconfig.json`, `jsconfig.json`, `composer.json`, `package.json` and `pnpm-workspace.yaml`, plus every walked nested `tsconfig.json`/`jsconfig.json`, every config any of them extends, and every matched workspace member `package.json`), and of every walked `Cargo.toml`, whose package name a Rust call path can start with (`resolve::rust_crate_names`, #145), and of every `Cargo.toml` above a walked Rust file up to the root, ignored or not, and only the existence of every other walked file, which a relative import may name (#123). It does not reuse the search corpus walk above: that one skips hidden and oversized files, and an edit to one of them alone kept the cached graph.

### Files named rather than walked

A walk keeps regular files only. A file named on the command line, in an MCP tool call, or by convention (the root `Cargo.toml`, `composer.json`, `go.mod`, `package.json`, `.git-blame-ignore-revs`) is opened through `file_filter::open_regular` or its two readers, which refuse anything else: opening a FIFO for reading waits for a writer that may never come (#163). On Unix the open is non-blocking and the check is made on the opened handle, so a FIFO swapped in after a check of the path cannot slip past it. `show` reports such a target as unparseable and `squeeze` as a wrong argument, both with exit 2. The ignore files are the exception: the `ignore` crate opens each directory's `.gitignore`, `.ignore` and `.ast-bro-ignore` itself as the walk enters it, so a FIFO under one of those names still blocks the walk, as it blocks `rg`.

## Overlapping roots

The layers above decide *whether* a file is walked. A separate question is how
many times it is reported once it is, because `ignore::WalkBuilder` visits each
root independently and has no idea the second one is inside — or *is* — the
first. All three of these name one file by two routes:

```bash
ast-bro map src ./src           # two spellings of one root
ast-bro run -p '…' src src/hot  # a root and a directory inside it
ast-bro show src/a.rs ./src Sym # an explicit file and a directory holding it
```

Comparing paths as walked doesn't catch any of it: results are rooted at the
spelling of the root they came from, so one file arrives as both `src/a.rs` and
`./src/a.rs`. (`PathBuf` equality compares *components*, so it folds an
interior `.` away by itself but keeps a leading `./`, a `..` traversal, and a
symlink.) `walk_paths` and `walk_and_parse` therefore post-filter their
collected results through `file_filter::file_identity` — `canonicalize`, which
resolves `.`, `..` and symlinks against the filesystem rather than guessing
lexically. Lexical is the unsafe direction: collapsing `link/../a.rs` by string
surgery can declare two *different* files equal and drop one. When
`canonicalize` fails (a path that went away mid-walk) the spelling is used,
keeping a duplicate rather than losing a file.

It is a post-filter rather than a check inside the walk closure because the
closure runs on every parallel worker: a shared set would need a lock taken
once per file in *every* walk, to save duplicate work only in the rare
overlapping one.

Which surviving spelling to *show* has no principled answer — two walk roots
are equally "the" root — so the tie-break is the one that reads best rather
than the one that falls out of the sort: **shortest wins**. That picks the bare
form over `./`, the relative over the absolute, and the direct route over a
`..` detour, every time. Equal lengths fall back to sort order, so the result
is still deterministic.

```bash
ast-bro map ./src src      # displays src/a.rs
ast-bro map "$PWD/src" src # displays src/a.rs
```

`show` runs the same dedup across its two routes, which are different
*pipelines* — explicitly named files are parsed directly (a file you typed is a
file you want, ignore rules notwithstanding) while directories and globs go
through the walker — so no single walk can see across them. Naming a file
alongside a directory containing it still cannot let the ignore rules hide it:
the routes are merged rather than chosen between, and only the walk filters.
When both reach the same file they produce the same parse, so shortest-wins
decides the display there too — which is also what keeps an explicitly typed
`src/a.rs` from being shown as the walk's `./src/a.rs`.

This was a correctness fix, not a cosmetic one: before it, `run --write` read
back its own output on the second visit and applied a re-matchable rewrite
twice, turning `log!("a")` into `log!(tag, tag, "a")`.

## Debugging "why is/isn't this file included?"

Quickest path:

```bash
# What does ast-bro actually walk?
ast-bro digest path/to/dir | head

# Compare against rg's ignore-respecting walk:
rg --files path/to/dir --no-ignore-vcs   # ignore .gitignore (still skips .git)
rg --files path/to/dir                   # respects .gitignore (closest baseline)
```

If `rg --files` shows a file but `ast-bro digest` doesn't:

1. Check the extension — is it in the allowlist for the command you're running?
2. Check for `.ast-bro-ignore` files at any level.
3. Check the hardcoded denylist (some directory in the path is in `HARDCODED_IGNORE_DIRS`, or is an `OUTPUT_DIRS` one that does not look like source).
4. Check whether a directory in the path is a linked worktree of the repository (its `.git` is a file naming `.git/worktrees/<name>`).

If `ast-bro` shows a file but you want it excluded:

1. Add it to `.ast-bro-ignore` (preferred — per-repo, version-controlled).
2. Or add it to `.gitignore` (also excludes from git).

## Trade-offs we've made

- **Hardcoded denylist over pure `.gitignore` reliance** — protects users with permissive `.gitignore` from accidentally indexing 1 GB of `node_modules`. Cost: a fresh repo can't index its own `node_modules` even if it wanted to (unlikely, but possible — see escape hatch below).
- **No CLI flag to disable the denylist in v1** — keeps the surface small. If you genuinely need to walk `node_modules`, point ast-bro at it directly: `ast-bro digest node_modules/some-package` (the denylist is component-based and only triggers when `node_modules` appears as an *intermediate* component).
- **Same filtering for map + search** — one mental model. Adding a map adapter for a new language and adding it to search both happen automatically once `is_indexable` claims the extension.
