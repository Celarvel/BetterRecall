# Code style

The rules for code in this repository. Most of it is Rust in `rust/crates`; the build scripts are Python in `Scripts`.

## File header

Every source file starts with the licence and the copyright. Then one short line says what the file does.

```rust
// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Test-only guard that prints why a test exists when that test fails.
```

## Comments

There are no other comments, except these three kinds:

| Mark | Where |
|---|---|
| `// SAFETY:` | At every `unsafe` block: why it is sound. Clippy checks that it is there. |
| `// PRIVACY:` | Where data is hidden, refused or wiped, and why the check stands there |
| `// LOCK:` | Where the order of locks or a wait matters |

Everything else that needs an explanation goes into the plan of the version or into [docs/system](../system/). Clear names replace comments. This rule is from 2026-12-09; older text in the code may differ. The Python scripts keep their description at the top, because it is their help text.

Don't remove a marked comment while the code it is about is still there.

## Changes

- The smallest correct change. Reuse what exists. No cleanup on the side.
- Read who calls a function before you change what it does.
- No `cargo fmt` over existing files: it changes lines that have nothing to do with your work. Write new code like the code around it.
- `cargo clippy --workspace --all-targets -- -D warnings` in `rust/` must be clean.
- Rust version: the one in `rust/rust-toolchain.toml`. `rustup` installs it by itself.
- A new dependency needs a reason, a licence that fits AGPL-3.0-only, and its notice in the release. Say so in the pull request.

## Line endings and encoding

- Text files are UTF-8. New files have LF in the repository. Git on Windows may show CRLF in your folder; that is fine.
- A few older files are stored with CRLF, for example `rust/crates/br-agent/src/capture/capture_service.rs`. Keep the line endings a file has. If a small change shows the whole file as changed, the line endings were converted: undo that. `git ls-files --eol <file>` shows both sides.
- Some files must stay exactly as they are, byte for byte, because they are signed or hashed: `tests/fixtures/integrity`, `ci` and `rust/vendor`. `.gitattributes` protects them. A converted line ending there breaks tests or signatures.

## The patched GPUI

The window uses `gpui-ce` 0.3.0, a library for drawing windows. BetterRecall uses its own copy with patches in `rust/vendor/gpui-ce`, connected in `rust/Cargo.toml` under `[patch.crates-io]`. The branches for 0.7.1 and 0.8.0 also have `rust/vendor/gpui_ce_windows`.

- `rust/vendor/gpui-ce/PATCHES.md` lists every patch: fault, cause, fix, file. A change in the vendor folder without an entry there is not accepted.
- Prefer a fix in `br-ui`. Patch the library only if the fault is in the library.
- Before an update of the library, check for each patch whether the new version has the fix. Take over what is still needed, and test the faults in `PATCHES.md` again.

## Files that are read by the program

- `docs/recall-gate/*.md` is built into the program. Changing one of these files changes the help inside the app, and the tests check it.
- Moving or renaming a file in `docs` can break the build. Search for its name in `rust` and `Scripts` first.
