# Reviewing changes

Five entry points read code across commits rather than in one tree: `--rev` on `map` / `digest` / `show`, and the `diff`, `review`, `log` and `blame` commands, each with its MCP tool. They share one git layer and one way of matching two versions of a file.

| Module | What it does |
| --- | --- |
| [`src/git.rs`](../src/git.rs) | Repository discovery, revision resolution, `ls-tree`, blob reads, the mirror a revision is written into |
| [`src/rev.rs`](../src/rev.rs) | `--rev`: mirror the paths a call names, run the unchanged pipeline over them, spell the results back |
| [`src/changes/range.rs`](../src/changes/range.rs) | The two sides of a comparison, and what git says changed between them |
| [`src/changes/compare.rs`](../src/changes/compare.rs) | Matching the declarations of two versions of a file, and naming what changed about each |
| [`src/changes/mod.rs`](../src/changes/mod.rs) | The change set: every file's rows, plus moves across files |
| [`src/changes/render.rs`](../src/changes/render.rs), [`cli.rs`](../src/changes/cli.rs) | `diff`'s text and JSON, and its CLI and MCP entry points |
| [`src/review.rs`](../src/review.rs) | `review`: the change set read against the call graph at the head |
| [`src/history.rs`](../src/history.rs) | `log` and `blame`: one file's history, matched commit by commit |

## The git layer

Everything shells out to the `git` CLI. Every repository these commands are pointed at has `git` beside it, the CLI reads the user's configuration and object store exactly as their own `git` does, and the binary stays free of a second implementation of git's formats. Three settings ride every call: `--literal-pathspecs`, so a path the caller typed is never read as pathspec magic (`*`, `:(glob)`); `core.quotePath=false`, so a non-ASCII name comes back as itself; and `GIT_OPTIONAL_LOCKS=0`, so a read never takes the index lock a concurrent `git status` holds.

Blobs are read through one `git cat-file --batch` process per call, with the requests written from a second thread: git answers while it reads, and one thread writing a long request list would fill both pipes and stall the two processes. A request that names nothing (`missing`, `ambiguous`) or something other than a blob comes back as `None`, one answer per request, so the answers never drift out of step with the names.

Listings that come from one diff queue — `--name-status`, `--numstat`, `-U0` — are matched up by position, never by the paths in the patch's file headers. Those headers are hard to read back (git leaves a path with a space unquoted), and a removed line whose text starts with `-- ` (a SQL or Lua comment) prints as `--- …` and reads like one.

## `--rev`: a mirror, not a second walker

A revision's files are written out of the object store into a temporary directory that keeps their repository-relative layout, and the same walk, filters and parse that serve the working tree run over it. Each result's path is then spelled back the way the caller typed the path it came from (`./src` stays `./src/a.rs`, a glob's literal prefix stays as typed). The alternative, a walker over `git ls-tree`, would have been a second copy of the filter rules (`.gitignore`, the denylist, `.ast-bro-ignore`) to keep in step with the first; running the real pipeline over real files is what makes `map --rev X src` equal `map src` in a checkout of `X`, and the tests compare the two against a `git worktree` of the revision.

What the mirror holds:

- **The named paths**, recursively, and for a glob its literal prefix (`src/` for `src/**/*.rs`).
- **The ignore files of every directory above them** (`.gitignore`, `.ignore`, `.ast-bro-ignore`, `.ast-outline-ignore`): a walk of `src/` in a checkout still honours the root `.gitignore`.
- **An empty `.git` directory** at its top. The `ignore` crate applies `.gitignore` only inside a repository, which it recognises by a `.git` entry; without one, the mirror would walk files a checkout's walk skips. `.git/info/exclude` is the one ignore source the mirror does not carry.
- **No symlinks or submodules.** A walk skips the first and finds nothing in the second, so leaving them out answers the way a checkout does.

Past a few kilobytes of pathspecs (a shell-expanded glob of a few hundred files) the mirror lists the whole tree once and filters it, since Windows caps a command line at 32 KiB.

A path missing at the revision maps to where it would sit in the mirror, which holds nothing. Mapping it back unchanged instead would let the next existence check find the same path in the working tree and answer for the wrong commit — `show --rev 4.7.1 src/git.rs Repo` did exactly that before the fix. The error says where the path does exist ("exists in the working tree but not at 4.7.1").

The mirror is a `tempfile::TempDir`, removed when the `RevTree` that owns it drops. `process::exit` runs no destructors, so the command functions return their errors (`run_show`, `require_paths_at`) and exit only after the tree is gone. Answers start with `# at <rev> (<commit>)`; JSON gains a `rev` object; the oversized-`map` hint carries `--rev` (CLI) or `rev` (MCP), since following a hint without it would answer for the working tree.

## `diff`

### The two sides

No range compares the working tree with `HEAD` and adds untracked files (`git ls-files --others --exclude-standard`), since the change an agent just made includes the files it created. `--staged` compares the index (`--cached`). A range reads as git reads one: `A..B`; `A...B` from the merge base; `R^!` the one commit, whose base is the empty tree for a root commit; and one ref `R` as `R...HEAD`, what a branch changed since it left `R` — the question a pull request asks.

Each file's two versions are read in one `cat-file` batch per side (the working tree from disk) and parsed with `parse_source`, the bytes-in half of `parse_file_for_hook`: the path picks the adapter, and an extensionless file is read for a shebang in its bytes rather than on disk.

### Matching

Matching goes level by level, the way a reader scans an outline. The declarations directly in a file, or directly in a matched type, pair up by name and kind. Overloads share both, so every same-signature pair across the level is made first and only the rest pair in order: inserting an overload above the others must not shift every pairing below it. What is left at a level pairs as a **rename** when its text, its own name blanked out, matches exactly one candidate on each side. Matched pairs recurse into their members; anything unpaired is an addition or a removal, reported once at its outermost declaration with a member count, not once per member.

Across files, what every file left over pairs as a **move** by the same rule, applied to the whole change. Renames and moves are looked for only in callables, types and headings — a field's whole text is often just a type — and a fingerprint needs ten tokens of substance: below that, `fn doomed() {}` and an unrelated new `fn parses_verbose() {}` read the same and would pass for a rename. Git's own file renames (`-M`) pair a file's two paths before any of this.

Names follow `show` (`Store.get`, `tests.edge`), and each row also keeps the call graph's scope (`Store::get`), so `review` can find it there.

### Parts

What the IR keeps apart is compared there: `vis` the visibility, `sig` the signature, `docs`, `attrs` and `bases`. The signature is compared as an API: whitespace collapsed, the visibility keyword stripped (it is its own part), and for a field-like declaration (field, enum member, property, event) the initializer split off at the first top-level `=`. A version bump in `const VERSION = "4.7.2"` is a `value`, not a new signature, which keeps `review`'s signature section free of it. A renamed pair compares its signatures with the names blanked, since the rename is the row's status.

The body is compared as a syntax-tree token stream: leaf tokens in order, each named inner node as a `(kind … )` marker, comments dropped, and a declaration's members cut out (each is compared on its own, with its doc comment and attributes). Equal streams mean the code is the same up to whitespace and comments — and the markers are what keep a Python dedent that moves a statement out of a block from passing as one. So `format` is a claim the tree proves; Markdown and SQL, which parse without a tree, never get it, and any edit there is `body`. Four rules keep the streams honest:

- **Only nodes inside the span get a marker, and never the tree's root.** The root starts where a file's first declaration starts, and a marker for it made the same function read differently at the top of a file and further down.
- **`,` and `;` leaves are dropped.** A trailing comma is formatting, and a `;` that changes meaning (Rust's last expression) changes the nodes around it too.
- **A type never gets `format`.** Its own text is mostly the space between its members, which moves whenever one comes or goes; the member's row says so.
- **Where a declaration has a `body` field in the tree**, `body` compares that field alone, so a signature edit is `sig` and not `sig,body`.

A text change no part names (a keyword the signature does not carry) is still reported, as `body` or `value`, never as nothing.

### Output

Rows go by section — code, tests (test files, in-file test modules, test-marked declarations), docs (Markdown), other files — and by file within a section. A file no adapter reads is one line with its `+N -M`. Changed lines that no declaration covers (imports, module docs, a stray `impl` header) are listed under their file, minus blank lines; lines a hunk only removed are listed apart, at the base. Text counts formatting-only rows per file instead of listing them, so a reformatting sweep — 2,443 of the 2,939 rows between 4.6.0 and 4.7.2 — cannot push the real changes past `--limit`; JSON (`ast-bro.diff.v1`) keeps every row. `--limit` caps rows per section, and the headers keep the true totals.

## `review`

`review` builds the change set, then reads it against the call graph at the head of the range:

- **The graph.** When the head is the working tree, or the checked-out `HEAD` with no tracked file modified, the working tree's own cache answers (the same root `callers` uses, since `.git` wins in `find_root_for`). Otherwise the head — a commit, or the index through `git write-tree` — is written to a temporary tree and its graph built there, then dropped from the in-process registry (`shared::forget`) so an MCP session does not keep it. That root is canonicalised first: a temporary directory can sit behind a symlink (`/var` on macOS), and a graph keyed through one spelling of its root names its files absolutely under the other.
- **Touched.** A call site counts as updated when the declaration around it is a row of the change. That is a declaration-level answer: a caller whose body changed elsewhere counts as touched.
- **Signature and visibility changes** list every resolved call site (constructions, for a type), unchanged ones first. Unresolved call sites that name the target come apart, as possible; when other project declarations share the name they are counted and withheld, as `callers` does (`name_declarers`).
- **Removed, still named** lists the unresolved call sites at the head that name a removed function or type (for a type, also calls on it as a receiver).
- **Types whose members changed** groups added, removed, and re-typed members under their type, with the type's constructions, or its implementations for an interface or trait.
- **Calls added or dropped** keeps the calls that can name a project declaration — free calls, constructions, calls on a type, a path or `self` — and only those whose name the head's symbol table (or the change's removals) knows. Macros and methods on local values (`line.find`) are the language's own and would bury the rest. A Rust module path written with a lowercase head (`resolve::f()`) reaches the IR as a receiver indistinguishable from a value and is left out too.
- **Tests** walks the callers' cone of each changed function to `--depth` and counts a caller in a test file, or under a `tests` / `test` scope, as a test that reaches it. Formatting and doc-only edits ask no such question. Whether the depth cut any walk short is reported, since "no static test path within depth 2" and "none at all" are different claims — and in a repository whose tests run the built binary, the honest answer is usually the first.

Each section is left out when it has nothing to say, and capped by `--limit` on its own with its true total; JSON is `ast-bro.review.v1`.

## `log` and `blame`

`log` first finds the one declaration the name means, at `--rev`: the path (the repository when absent) is mirrored and searched the way `show` searches it, and a name that matches several declarations is refused with the candidates listed. Then it reads the file's history with `git log --follow -M --name-status -z`, and each commit as two versions matched as `diff` matches them. The pair whose head is the declaration being followed says what changed; its base gives the name to follow next, which is how a rename is crossed. When git follows the file through a rename or copy, the declaration moved with it and the row says so. When the declaration is new in the file, the commit's whole change set is read once to see whether it moved in from another file; if so, the walk continues there, and otherwise that commit added it and the walk stops. `-p` prints each commit's hunk for the declaration alone — its doc comment, attributes and body — with headers on real file lines.

`blame` tracks every declaration of the file at once through the same history and gives each the newest commit that renamed it or changed any part other than `format`. A commit `.git-blame-ignore-revs` lists (the working tree's copy, else the one at `--rev`) is passed over like a reformat, its renames still followed. A declaration that moved in from another file is credited to the commit that moved it; `log` follows it further.

## Known gaps

- `review`'s calls section leaves out calls through a lowercase receiver, a Rust module path included (above).
- A head that is not the checkout gets its graph built cold on every `review`; nothing caches it.
- A Rust method in a generic `impl` that the adapter does not join to its type is named `impl_Foo<'a>.new`, as `show` names it (#98).
- The mirror does not carry `.git/info/exclude`.
