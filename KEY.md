# key-docx

Key's fork of [WordCraft](https://github.com/storytold/wordcraft) (MIT OR Apache-2.0): upstream
plus the engine patches Key's DOCX editor needs. Key consumes it as the submodule
`vendor/key-docx`, pinned to a commit, and builds the engine crates into its office host.

Key's own code for the editor is in [Key's repository](https://github.com/JonasWeinert/key-research),
not here: the host (`crates/key-office`, binary `key-office-host`, which also runs Key's DeckCraft
fork [key-pptx](https://github.com/JonasWeinert/key-pptx)), the UI
(`apps/key-office/packages/docx-ui`, `@key/docx-ui`) and their docs (`docs/office/`). They lived
in this repository until 2026-11-29 (`crates/key-host`, `crates/key-macspell`,
`packages/key-docx-ui`, `docs/key`) and moved to Key with their history.

## Rules

- **Upstream stays mergeable.** Engine changes are small, focused commits, each with a test, so
  `git merge upstream/main` stays cheap. Prefer adding a command or a public accessor to
  rewriting upstream code. List every engine change in
  [docs/key/engine-changes.md](docs/key/engine-changes.md).
- **craft-libs in lockstep.** key-docx and key-pptx pin the same craft-libs revision (Key's
  `node tools/vendor-update.mjs check craft-libs` fails otherwise): moving it here means moving
  it in key-pptx too.
- **The egui front end (`crates/ui-egui`, `apps/wordcraft`, `apps/wordcraft-web`) is upstream's.**
  Key does not ship it; it is the reference for behaviour Key's UI reproduces.
- Commits: one imperative subject line, no body, no trailers, unsigned.

## Updating from upstream

```sh
git fetch upstream && git merge upstream/main
cargo test -p wordcraft-engine -p wordcraft-layout
# then in Key: node tools/vendor-update.mjs update key-docx (runs the DOCX back-end's tests)
```
