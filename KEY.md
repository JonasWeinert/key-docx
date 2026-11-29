# key-docx

Key's fork of [WordCraft](https://github.com/storytold/wordcraft) (MIT OR Apache-2.0), the engine
behind Key's DOCX editor. Upstream's crates (`crates/doc`, `layout`, `docx`, `engine`, …) stay as
they are except for the changes Key needs; Key adds:

| Path | What it is |
|---|---|
| `crates/key-host` (`key-docx-host`) | Native host process: owns the engine `Session`s and speaks Key's framed stdio protocol ([docs/key/host-protocol.md](docs/key/host-protocol.md)) |
| `crates/key-macspell` (`key-docx-macspell`) | macOS's own spell checker (NSSpellChecker) for the host: the languages Key ships no dictionary for. One `unsafe` call (null out-pointer), so it has its own lints |
| `packages/key-docx-ui` (`@key/docx-ui`) | Key's TypeScript/React editor UI: document canvas, ribbon, dialogs, panes, citations |
| `docs/key/` | Architecture and protocol |

Key consumes this repository as the submodule `vendor/key-docx`, pinned to a commit.

## Rules

- **Upstream stays mergeable.** Engine changes are small, focused commits, each with a test, so
  `git merge upstream/main` stays cheap. Prefer adding a command or a public accessor to
  rewriting upstream code. List every engine change in `docs/key/engine-changes.md`.
- **The egui front end (`crates/ui-egui`, `apps/wordcraft`, `apps/wordcraft-web`) is upstream's.**
  Key does not ship it; it is the reference for behaviour the Key UI reproduces.
- **Core logic stays in Rust.** The UI renders state and sends input; editing, layout, hit
  testing, keymaps, formatting state and file IO run in the host.
- **Key's design rules apply to the UI** (`--kx-*` tokens only, no raw colours, document content
  never re-themed). See Key's `apps/key-office/CLAUDE.md`.
- Commits: one imperative subject line, no body, no trailers, unsigned.

## Updating from upstream

```sh
git fetch upstream && git merge upstream/main
cargo test -p wordcraft-engine -p key-docx-host
```
