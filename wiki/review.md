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

Everything shells out to the `git` CLI. Every repository these commands are pointed at has `git` beside it, the CLI reads the user's object store exactly as their own `git` does, and the binary stays free of a second implementation of git's formats. Every call carries `--literal-pathspecs`, so a path the caller typed is never read as pathspec magic (`*`, `:(glob)`); `core.quotePath=false`, so a non-ASCII name comes back as itself; `color.ui=never` and `log.showSignature=false`, so a user's configuration cannot put escape codes or signature checks into what is parsed; and `GIT_OPTIONAL_LOCKS=0`, so a read never takes the index lock a concurrent `git status` holds. A path that is not UTF-8 has no faithful spelling in the strings this crate passes around, so it is left out rather than merged with another under a lossy one.

Blobs are read through one `git cat-file --batch` process per call, with the requests written from a second thread: git answers while it reads, and one thread writing a long request list would fill both pipes and stall the two processes. Answers are handed over one at a time (`read_blobs_with`), so the mirror writes each file as it arrives instead of holding a revision in memory. A request that names nothing (`missing`, `ambiguous`) or something other than a blob comes back as `None`, one answer per request. An answer git cuts short, or a git that exits with an error, fails the call — a missing answer must not read as a missing file — and git is stopped and reaped on every path out.

A diff is listed with `--raw --numstat -z --no-abbrev` in one call — status, both file modes, both blob ids, and the line counts — and its hunks with `-U0 --inter-hunk-context=0` in a second, matched to the listing by position, never by the paths in the patch's file headers. Those headers are hard to read back (git leaves a path with a space unquoted), and a removed line whose text starts with `-- ` (a SQL or Lua comment) prints as `--- …` and reads like one. A file that changed type prints as two patches and an unmerged one as none, which the matching counts; a listing whose hunks still do not line up (the tree changed between the two calls) is read again, up to three times. The empty tree a root commit is compared against is asked of git, since it differs between SHA-1 and SHA-256 repositories.

## `--rev`: a mirror, not a second walker

A revision's files are written out of the object store into a temporary directory that keeps their repository-relative layout, and the same walk, filters and parse that serve the working tree run over it. Each result's path is then spelled back the way the caller typed the path it came from (`./src` stays `./src/a.rs`, a glob's literal prefix stays as typed). The alternative, a walker over `git ls-tree`, would have been a second copy of the filter rules (`.gitignore`, the denylist, `.ast-bro-ignore`) to keep in step with the first; running the real pipeline over real files is what makes `map --rev X src` equal `map src` in a checkout of `X`, and the tests compare the two against a `git worktree` of the revision.

What the mirror holds:

- **The named paths**, recursively, and for a glob its literal prefix (`src/` for `src/**/*.rs`).
- **The ignore files of every directory above them** (`.gitignore`, `.ignore`, `.ast-bro-ignore`, `.ast-outline-ignore`): a walk of `src/` in a checkout still honours the root `.gitignore`.
- **An empty `.git` directory** at its top. The `ignore` crate applies `.gitignore` only inside a repository, which it recognises by a `.git` entry; without one, the mirror would walk files a checkout's walk skips. `.git/info/exclude` is the one ignore source the mirror does not carry.
- **No symlinks or submodules.** A walk skips the first and finds nothing in the second, so leaving them out answers the way a checkout does.

Past a few kilobytes of pathspecs (a shell-expanded glob of a few hundred files) the mirror lists the whole tree once and filters it, since Windows caps a command line at 32 KiB.

A glob whose literal prefix is outside the repository, or whose pattern climbs back out of it with `..` after the first wildcard, names nothing: widening the first to the repository's top level would answer for other files under the caller's spelling, and the second would expand above the mirror into whatever the machine holds there. An absolute path is related to the top level through its own spelling, or through the one ancestor that is the top level once canonicalised (a symlinked spelling of the root such as `/var`), never by canonicalising anything inside the repository: a symlink in today's checkout says nothing about the revision. A tree lookup git could not answer is an error, never a set of missing paths.

A path missing at the revision maps to where it would sit in the mirror, which holds nothing. Mapping it back unchanged instead would let the next existence check find the same path in the working tree and answer for the wrong commit — `show --rev 4.7.1 src/git.rs Repo` did exactly that before the fix. The error says where the path does exist ("exists in the working tree but not at 4.7.1").

The mirror is a `tempfile::TempDir`, removed when the `RevTree` that owns it drops. `process::exit` runs no destructors, so the command functions return their errors (`run_show`, `require_paths_at`) and exit only after the tree is gone. Answers start with `# at <rev> (<commit>)`; JSON gains a `rev` object; the oversized-`map` hint carries `--rev` (CLI) or `rev` (MCP), since following a hint without it would answer for the working tree.

## `diff`

### The two sides

No range compares the working tree with `HEAD` and adds untracked files (`git ls-files --others --exclude-standard`), since the change an agent just made includes the files it created. A file `HEAD` has and the index dropped (`git rm --cached`) stays deleted, as `git diff HEAD` lists it, rather than also appearing as a new untracked file; a new file where a renamed one used to be is new. `--staged` compares the index (`--cached`). A range reads as git reads one: `A..B`; `A...B` from the merge base; `R^!` the one commit, whose base is the empty tree for a root commit; and one ref `R` as `R...HEAD`, what a branch changed since it left `R` — the question a pull request asks.

Each file's two versions are read by the blob ids the listing gave, in one `cat-file` batch per side, so a side is read in the state git compared; a working-tree file git did not hash is read from disk. A symlink is never read on either side — its text is a path, and following it in the working tree could put a file from outside the repository into the answer — and neither is a submodule; both are listed as other files. A side that cannot be read fails the command rather than reading as a removed file. Versions are parsed with `parse_source`, the bytes-in half of `parse_file_for_hook`: the path picks the adapter, and an extensionless file is read for a shebang in its bytes rather than on disk.

### Matching

Matching goes level by level, the way a reader scans an outline. The declarations directly in a file, or directly in a matched type, pair up by name and kind. Overloads share both, so every same-signature pair across the level is made first and only the rest pair in order: inserting an overload above the others must not shift every pairing below it. What is left at a level pairs as a **rename** when its text, its own name blanked out, matches exactly one candidate on each side. Matched pairs recurse into their members; anything unpaired is an addition or a removal, reported once at its outermost declaration with a member count, not once per member.

Across files, what every file left over pairs as a **move** by the same rule, applied to the whole change (a declaration that moved to another parent in the same file is one too). Renames and moves are looked for only in callables, types and headings — a field's whole text is often just a type, so a renamed field is an addition and a removal — and a fingerprint needs ten tokens of substance: below that, `fn doomed() {}` and an unrelated new `fn parses_verbose() {}` read the same and would pass for a rename. A type's fingerprint includes its members', which is what identifies a Rust unit struct whose methods live in an `impl` outside its own span; only the declared name is blanked, its first occurrence, since blanking every token spelled like it would pair `function old() { return obj.old }` with an unrelated `function newer() { return obj.newer }`. Git's own file renames (`-M`) pair a file's two paths before any of this.

Names follow `show` (`Store.get`, `tests.edge`), and each row also keeps the call graph's scope (`Store::get`), so `review` can find it there.

### Parts

What the IR keeps apart is compared there: `vis` the visibility, `sig` the signature, `docs`, `attrs` and `bases`. The signature is compared as an API: whitespace collapsed, the visibility keyword stripped (it is its own part), and for a field-like declaration (field, enum member, property, event) the initializer split off at the first top-level `=` (outside brackets and string and character literals; in Rust a `'` that does not close as a character literal is a lifetime, as in `&'static str`, and in every other language it opens a string, as in a TypeScript `'a=b'` type). A version bump in `const VERSION = "4.7.2"` is a `value`, not a new signature, which keeps `review`'s signature section free of it. A renamed pair compares its signatures with the names blanked, since the rename is the row's status.

The body is compared as a syntax-tree token stream: leaf tokens in order, each named inner node as a `(kind … )` marker, comments dropped, and a declaration's members cut out (each is compared on its own, with its doc comment and attributes). Equal streams mean the code is the same up to whitespace and comments — and the markers are what keep a Python dedent that moves a statement out of a block from passing as one. So `format` is a claim the tree proves; Markdown and SQL, which parse without a tree, never get it, and any edit there is `body`. Four rules keep the streams honest:

- **Only nodes inside the span get a marker, and never the tree's root.** The root starts where a file's first declaration starts, and a marker for it made the same function read differently at the top of a file and further down.
- **A `,` or `;` is dropped only where it says nothing the rest of the tree does not:** right after a member cut out of the text (the comma between two fields moves whenever a field comes or goes) and before a closing bracket (a trailing comma is formatting). Any other one stays, which is all a JavaScript array hole (`[1, , 3]`) is made of.
- **A declaration with members never gets `format`.** A type's or a section's own text is mostly the space between its members, which moves whenever one comes or goes; the member's row says so. An empty type (`struct Empty {}`) has nothing between members to move, so a whitespace edit to it is `format` like any other.
- **Where a declaration has a `body` field in the tree**, `body` compares that field alone, so a signature edit is `sig` and not `sig,body`. The field is looked for through a node that wraps the declaration and ends where it ends: a decorated Python definition, an export, a file that holds nothing else.

A text change no part names (a keyword the signature does not carry) is still reported, as `body` or `value`, never as nothing.

### Output

Rows go by section — code, tests (test files, in-file test modules, test-marked declarations), docs (Markdown), other files — and by file within a section. A file no adapter reads is one line with its `+N -M`. Changed lines that no declaration covers (imports, module docs, a stray `impl` header) are listed under their file, minus blank lines; lines a hunk only removed are listed apart, at the base. Text counts rows that only reformatted a declaration in place per file instead of listing them (a moved one stays listed: where it went is the change), so a reformatting sweep — 2,443 of the 2,939 rows between 4.6.0 and 4.7.2 — cannot push the real changes past `--limit`; JSON (`ast-bro.diff.v1`) keeps every row. `--limit` caps rows per section, and the headers keep the true totals.

## `review`

`review` builds the change set, then reads it against the call graph at the head of the range:

- **The graph.** When the head is the working tree, or the checked-out `HEAD` with nothing modified and nothing untracked (the walk would read an untracked file too), the working tree's own cache answers (the same root `callers` uses, since `.git` wins in `find_root_for`). Otherwise the head — a commit, or the index through `git write-tree`, whose failure is an error rather than a quiet fall back to the working tree — is written to a temporary tree and its graph built there, then dropped from the in-process registry (`shared::forget`) so an MCP session does not keep it. Either root is canonicalised first, as `find_root_for` does it: the graph cache keys a root by its canonical spelling, and a graph built from another one (`/var` against `/private/var` on macOS, git's `C:/…` against `\\?\C:\…` on Windows) names its files absolutely.
- **Touched.** A call site counts as updated when the declaration around it is a row of the change. That is a declaration-level answer: a caller whose body changed elsewhere counts as touched.
- **Signature and visibility changes** list every resolved call site (constructions, for a type), unchanged ones first. Unresolved call sites that name the target come apart, as possible; when other project declarations share the name they are counted and withheld, as `callers` does (`name_declarers`).
- **Still called by a name that is gone** lists the unresolved call sites at the head that use a removed function or type by its name, or a renamed or moved one by the name it had (for a type, also calls on it as a receiver). A call qualified by another module's path (`serde_json::from_str`) is not one: a removed free function is called bare, through `self` / `crate` / `super`, or through its own module; a removed method through its type, `self`, or a value. A call resolved to another package is never one.
- **Types whose members changed** groups added, removed, renamed (`~old→new`) and re-typed members under their type, with the type's constructions, or its implementations for an interface or trait.
- **Calls added or dropped** keeps the calls that can name a project declaration — free calls, constructions, calls on a type, a path or `self` — and only those whose name the head's symbol table (or the change's removals) knows. Macros and methods on local values (`line.find`) are the language's own and would bury the rest. A Rust module path written with a lowercase head (`resolve::f()`) reaches the IR as a receiver indistinguishable from a value and is left out too.
- **Tests** walks the callers' cone of each changed function to `--depth` and counts a caller in a test file, or inside a `tests` / `test` module, as a test that reaches it (a function that is itself named `test` is not one). Tests go by their full name, file included, so two files' `tests::parses` stay two. Formatting and doc-only edits ask no such question. Whether the depth cut any walk short is reported, since "no static test path within depth 2" and "none at all" are different claims — and in a repository whose tests run the built binary, the honest answer is usually the first.

Each section is left out when it has nothing to say, and capped by `--limit` on its own with its true total; JSON is `ast-bro.review.v1`.

## `log` and `blame`

`log` first finds the one declaration the name means, at `--rev`: the path (the repository when absent) is mirrored and searched the way `show` searches it, and a name that matches several declarations is refused with the candidates listed. Then it reads the file's history with `git log --follow -M --name-status -z --diff-merges=dense-combined`, and each commit as two versions matched as `diff` matches them. A merge is in that history only when its result differs from every parent — a conflict resolved by hand, which can change a declaration — and is compared against its first parent; a clean merge only repeats its parents' commits, which are listed themselves. A declaration is followed by its name and its place among the declarations that share it, so overloads never trade histories. The pair whose head is the declaration being followed says what changed; its base gives the identity to follow next, which is how a rename is crossed. When git follows the file through a rename or copy, the declaration moved with it and the row says so. When the declaration is new in the file, the commit's whole change set is read once to see whether it moved in — from another file, or from another parent in the same one, on its own or inside a type that moved; if so, the walk continues under its old name there, and otherwise that commit added it and the walk stops. `-p` prints each commit's hunk for the declaration alone — its doc comment, attributes and body — with headers on real file lines.

`blame` tracks every declaration of the file at once through the same history, by the same identity, and gives each the newest commit that renamed it or changed any part other than `format`. A commit `.git-blame-ignore-revs` lists (the working tree's copy, else the one at `--rev`) is passed over like a reformat, its renames still followed, and the header counts a commit as passed over only when it was, for some declaration it touched. A declaration that moved in is credited to the commit that moved it, labelled `moved`; `log` follows it further. Text output escapes control characters in what the repository supplies (paths, authors, subjects), so a crafted commit cannot drive the terminal.

## Known gaps

- `review`'s calls section leaves out calls through a lowercase receiver, a Rust module path included (above).
- A head that is not the checkout gets its graph built cold on every `review`; nothing caches it.
- A Rust method or associated const in a generic `impl` that the adapter does not join to its type is named `impl_Foo<'a>.new`, as `show` names it (#98).
- The mirror does not carry `.git/info/exclude`, nor a populated submodule's files: a submodule is a commit id in the tree, and its files live in another repository.
- `log` follows one declaration a name picks out; it refuses a name overloads share, listing them, and cannot be pointed at one of them.
- A working tree that keeps changing while `diff` reads it can still mix two moments: the listing is retried until its two halves agree, and each file is read once.
