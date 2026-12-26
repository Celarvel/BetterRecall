# Integrity and signing

This page describes how BetterRecall notices changed program files, how releases are signed and what the OS Integrity checks do.

## What it does

Every release contains a signed list of its files. Each program checks the list when it starts and stops if a file was changed, is missing or was added. Updates are accepted only with a valid signature. OS Integrity is a separate function that looks for signs that Windows itself was changed. It is off by default, only reads and shows steps to do by hand.

## How it works

**File list.** `integrity.json` has the size and SHA-256 of every file. `integrity.sig.json` has the signature. The agent, the worker, the window program, the command line, the MCP server and the relay check it at start. The agent checks the window program and the MCP server again when they connect. A failed check writes a line to `integrity.log` and ends the program with exit code 86, or 87 if a file could not be read.

**Signing keys.** Programs do not contain one fixed key. They contain a list of keys that is signed by root keys and can be replaced by newer lists. See [key trust](key-trust.md).

| Key state | At start | Setup | Update |
|---|---|---|---|
| Active | Accepted | Accepted | Accepted |
| Retired | Accepted | Accepted | Refused |
| Revoked | Starts with a warning | Refused | Refused |
| Unknown | Stops | Refused | Refused |

**Two signature methods.** Since 0.4.5 releases are signed with ECDSA P-256 and ML-DSA-65. A program with the newer key list accepts only both together.

**Development builds** have no key list. They skip the file check and cannot update.

**Builds for hand checks** (0.7.0) have their own key and the name "Evaluation Build Only". Released programs refuse that key.

**OS Integrity** has 22 checks, for example replaced accessibility programs, changed sign-in entries, protection that is off, an open remote desktop, and a Windows version without support. It runs at start, daily and on demand, and never changes anything.

## Features

### Benchmark, models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| OS Integrity agent service | `rust/crates/br-agent/src/host/os_integrity.rs`, `OsIntegrityService::run` | Runs the OS Integrity checks at start, daily and on demand. They only read. |

### OS Integrity checks

| Feature | Code entry point | Notes |
|---|---|---|
| OS Integrity 22 checks | `rust/crates/br-osintegrity/src/checks.rs`, `run_all` | 22 checks for changed Windows files, start entries, protection that is off, and unsupported Windows versions. Read only. |
| OS Integrity Windows provider | `rust/crates/br-osintegrity/src/win.rs`, `WindowsProvider` | Reads the registry, signatures, tasks and WMI without administrator rights. |
| Windows EOS table | `rust/crates/br-osintegrity/src/supported_builds.rs`, `check_build_support` | A table of Windows versions and their end of support. Also warns after 60 days without an update. |
| Fingerprint ignore store | `rust/crates/br-osintegrity/src/ignore.rs`, `IgnoreList::load` | An ignored finding comes back when its value changes. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Install integrity verifier | `rust/crates/br-core/src/install_integrity.rs`, `check_install_file_cached` | Checks the window program and the MCP program against the signed file list before start and at each connection. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Startup integrity check | `rust/crates/br-ui/src/integrity_gate.rs`, `enforce` | The window program checks its files before a window opens. A changed file ends it with code 86. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| OS Integrity page | `rust/crates/br-ui/src/views/os_integrity_page.rs`, `OsIntegrityView::new` | Findings by severity with steps to do by hand. |

### Command line

| Feature | Code entry point | Notes |
|---|---|---|
| Offline OS Integrity check | `rust/crates/br-cli/src/lib.rs`, `os_check_text` | `betterrecall os-check`: the same checks without the agent. |

### File check

| Feature | Code entry point | Notes |
|---|---|---|
| Integrity gate | `rust/crates/br-integrity/src/lib.rs`, `enforce_or_exit` | Release builds check the signed file list at every start. A changed file ends the program with code 86. |
| Directory & file manifest verifier | `rust/crates/br-integrity/src/lib.rs`, `check_dir` | Checks each file and refuses files that are not in the list. |
| Driver dump sweep | `rust/crates/br-integrity/src/lib.rs`, `remove_known_driver_dumps` | Removes known crash files of drivers from the install folder before the check. |
| Embedded trust & update verifier | `rust/crates/br-integrity/src/lib.rs`, `verify_update_manifest` | Checks `update.json` against the newest known signing keys. |
| Trust files from two folders | `rust/crates/br-integrity/src/lib.rs`, `load_trust_from_dirs` | Key files in the data folder and the install folder form one chain, so a withdrawn key stays withdrawn. |
| Evaluation (hand-check) build | `rust/crates/br-integrity/src/lib.rs`, `is_eval_build` | Test builds for hand checks have their own key and name and cannot update. |
| Emergency mark | `rust/crates/br-integrity/src/emergency.rs`, `EmergencyManifest` | New in 0.8.0. The format and the checks of the mark for urgent updates. |

### Signing keys

| Feature | Code entry point | Notes |
|---|---|---|
| Release-key trust chain verifier | `rust/crates/br-trust/src/lib.rs`, `verify_chain` | Checks the list of signing keys step by step from the one built into the program. See [key trust](key-trust.md). |
| Release signature purpose check | `rust/crates/br-trust/src/lib.rs`, `VerifiedTrust::check_release_signature` | Decides which keys count at start, at installation and for updates. |
| Canonical JSON serializer | `rust/crates/br-trust/src/canonical.rs`, `to_canonical_json_bytes` | One fixed text form, so that signatures match. |
| Hybrid ML-DSA-65 verification | `rust/crates/br-trust/src/pq.rs`, `verify` | The second signature method against future quantum computers. |

### Signing tool

| Feature | Code entry point | Notes |
|---|---|---|
| Offline keygen & PQ keypair CLI | `rust/crates/br-sign/src/main.rs`, `cmd_keygen` | Creates keys that are encrypted with a passphrase. |
| Trust chain CLI | `rust/crates/br-sign/src/main.rs`, `cmd_trust` | Creates, extends, signs and checks the list of keys. |
| Manifest, pack & update signer | `rust/crates/br-sign/src/main.rs`, `cmd_manifest` | Signs the file list and the update file and packs Setup. |
| Sign & verify existing file | `rust/crates/br-sign/src/main.rs`, `cmd_sign_file` | New in 0.8.0. Signs or checks one finished file, for releases that were built by GitHub. |
| Release key passphrase verifier | `rust/crates/br-sign/src/main.rs`, `cmd_key_check` | Checks the passphrase and the state of a key before a build starts. |

## Settings

See `security.osIntegrity` in [settings](settings.md).

## Known limits

- The file check is a deterrent. A program that can write to the install folder can also replace the program that does the check.
- OS Integrity finds known traces. A clean result does not prove that a PC is clean.
- [Developer Mode](developer-mode.md) turns the stop at start off, except for a revoked key.
