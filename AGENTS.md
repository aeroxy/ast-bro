## Preparing Release

1. Bump the version with `make bump-patch` (or `bump-minor` / `bump-major`) and commit the updated manifests, wrappers, formula URL, and `Cargo.lock`.
2. Push the matching version tag (for example, `4.2.1`, without a `v` prefix). Push the tag first; do not create or publish a GitHub release by hand beforehand.
3. Wait for the `Release packages` workflow to build both platforms and attach their ZIPs to a draft release. The macOS ZIP is cross-built on Linux and nothing waits for its test, so check that `Install on macOS (optional)` passed; if it got no runner, run `make smoke-macos` on a Mac.
4. Run `make update-formula` and commit the formula's checksum. This requires authenticated `gh` access to the draft and hashes its uploaded macOS asset, not a local build. Keep the existing version tag on the tested commit.
5. Review and publish the draft GitHub release, then publish the matching npm, PyPI, and crates.io packages (`make publish-npm`, `make publish-pypi`, and `cargo publish --locked` from the tagged commit), and copy the updated `Formula/ast-bro.rb` into `aeroxy/homebrew-tap`.

See [docs/releasing.md](docs/releasing.md) for local validation and release details. `make release` is for local macOS testing; its ZIP must not supply the published Homebrew checksum.

## WIKI

@wiki/architecture.md

The architecture page links to nine deeper wiki files — read them on-demand when your work touches that subsystem:

- [wiki/deps.md](wiki/deps.md) — dependency-graph internals (deps / reverse-deps / cycles / graph)
- [wiki/calls.md](wiki/calls.md) — call-graph internals (callers / callees / trace, three-pass resolver, unified graph cache, per-language extraction)
- [wiki/impact.md](wiki/impact.md) — cross-file impact analysis (`impact`): combines callers + callees + file deps + test detection in one command
- [wiki/context.md](wiki/context.md) — token-budgeted context (`context`): greedy knapsack over call graph for LLM-friendly context packs
- [wiki/search.md](wiki/search.md) — semantic search internals (BM25 + dense, chunking, on-disk format)
- [wiki/squeeze.md](wiki/squeeze.md) — log/text token compression (squeeze): multi-stage pipeline, reversible legend, degenerate fallback
- [wiki/network-security.md](wiki/network-security.md) — model download, TLS policy, mirror fallback
- [wiki/file-filtering.md](wiki/file-filtering.md) — what gets walked, ignore layers, escape hatches, shebang detection, test-file heuristics
- [wiki/review.md](wiki/review.md) — code across commits (`--rev`, `diff`, `review`, `log`, `blame`): the git layer, the revision mirror, declaration matching, the syntax-tree token streams behind `body` and `format`

## Keep the CLI and MCP in sync

Each MCP tool mirrors a CLI subcommand (`reverse_deps` for `reverse-deps`); only `install`, `uninstall`, `status`, `hook`, `prompt`, and `mcp` are CLI-only. Change a flag on both surfaces in the same commit: no test compares them (issue #58).

An MCP argument is declared twice: in the schema in `tools::list()` (`src/mcp/tools.rs`) and in the tool's serde `Args` struct (`src/mcp/tools.rs`, `src/search/mcp.rs`, or a local `struct Args` in `src/impact.rs` and `src/context.rs`). No struct denies unknown fields, so a schema property missing from the struct is silently ignored.

Defaults live in `src/defaults.rs`, and its tests reject a literal default elsewhere.

`--compact` is CLI-only on purpose. The other differences listed in issue #58 are gaps to close, not precedent to copy.
