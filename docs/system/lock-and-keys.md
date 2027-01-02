# Lock and keys

This page describes how the data key is protected, how the history is unlocked and what the panic key does.

## What it does

The history is encrypted with one key. By default the security chip of the PC (TPM) protects this key. To read the history, the user confirms with Windows Hello or an unlock password. BetterRecall locks again by itself. A passphrase can protect the key too. A recovery code helps when the PC loses its protection. The panic key locks at once, and a second press deletes the last minutes.

## How it works

**Data key.** 32 random bytes. `security.keyProtection` decides how the key file is protected:

| Value | Protection | Opens |
|---|---|---|
| `auto` | TPM, else the Windows account | By itself |
| `tpm` | Sealed in the TPM 2.0 of this PC | By itself |
| `passphrase` | Argon2id (64 MB, 3 passes) and AES-256-GCM | After the user typed the passphrase |
| `dpapi` | Windows account | By itself |

A new key file is read back and compared before it replaces the old one. A new data key is created only when no history exists.

**Unlock.** Unlocking is a second step for reading and does not change the encryption, except with `passphrase`. Windows Hello or the unlock password (Argon2id) opens two periods:

- The BetterRecall window locks after 30 minutes without input, or as soon as it is closed or minimised.
- Scripts and AI clients may read for 15 minutes. With `ipc.workWhileLocked`, which is on by default, they go on after that. A lock by the user, the panic key and a locked Windows stop them always.

**Wrong tries.** After 5 wrong passwords, the wait starts at 30 seconds and doubles up to 15 minutes. It survives a restart.

**Identity check.** Dangerous changes need Windows Hello or the password again. The check holds for 60 seconds and ends with a lock.

**Recovery code.** 30 characters, shown once. It opens a second copy of the data key. Creating, replacing and removing it needs Windows Hello or the unlock password in the last minute.

**Panic.** The first press locks, pauses capture, clears the replay and ends temporary approvals and bypasses. A second press within 10 seconds deletes the minutes set in `privacy.panicPurgeMinutes`, with the AI Ask chats that have a message from them. With 0 nothing is deleted. Capture goes on only after an unlock. Since 0.8.0 the tray and the Danger zone also need two steps, and the key works from the start of the agent.

**Memory.** The key is in memory that Windows does not write to disk, and is encrypted while it is not used. The agent limits access to its process and is left out of crash dumps.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Two-press panic key | `rust/crates/br-agent/src/host/panic_press.rs`, `PanicPresses::press` | The first press locks and pauses. A second press within 10 seconds deletes the last minutes set in `privacy.panicPurgeMinutes`. Since 0.8.0 the tray (30 seconds) and the Danger zone need two steps too. |
| Pauses & user lock across restarts | `rust/crates/br-agent/src/host/hold_file.rs`, `HoldFile::restore` | `holds.json` keeps pauses, the user's lock and unfinished deletes over a restart. An unreadable file means paused and locked. |
| Panic, lock, pause keys at start | `rust/crates/br-agent/src/host/early_keys.rs`, `EarlyKeys::start` | New in 0.8.0. The panic, lock and pause shortcuts work from the first moment of the agent. A press during the start never deletes. |
| Keys & tray while quitting | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::wind_down` | The same keys and tray choices work until the process ends, also during a restart or an update. |
| Read gate & UI relock | `rust/crates/br-agent/src/host/agent_state.rs`, `ReadGate::presence` | Keeps two unlock periods: one for the BetterRecall window, one for the pipes. |
| Lock state after remote connection | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::check_lock_after_connect` | After a console or remote connection, capture goes on only after an unlock event or 3 unlocked readings over at least 2 seconds. |
| Lock state without Windows events | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::match_lock_state` | If Windows does not deliver lock events, the agent reads the lock state every second. |
| Owed purge retry | `rust/crates/br-agent/src/host/agent_host/panic.rs`, `AgentHost::retry_owed_purges` | A panic delete that could not finish is tried again after 60 seconds, later up to every 30 minutes. |
| Process memory isolation | `rust/crates/br-agent/src/security/memory_isolation.rs`, `MemoryIsolation::apply_early` | `security.memoryIsolation`: no crash dumps, limited process access, locked memory for secrets. It does not stop programs with administrator rights. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Data key and its protection | `rust/crates/br-core/src/crypto/key_vault.rs`, `KeyVault::try_load_silent` | `security.keyProtection`: TPM, passphrase or Windows account. A weaker protection needs approval in the app. |
| Recovery code fits data key | `rust/crates/br-core/src/crypto/key_vault.rs`, `KeyVault::proves_key_of_the_data` | A recovery code must open the key of the present data. A code of an earlier history is refused. |
| Kept key files | `rust/crates/br-core/src/crypto/key_vault.rs`, `KeyVault::keep_key_file` | A copy of the old key file is kept while it is not proven that the new one opens the data. |
| New data key only when sure | `rust/crates/br-core/src/crypto/key_vault.rs`, `KeyVault::would_create_key` | A new key is created only when it is certain that there is no data. |
| Lost TPM key flag | `rust/crates/br-core/src/crypto/key_vault.rs`, `KeyVault::tpm_key_lost` | Special case: the TPM refuses its own unchanged file. |
| Direct TPM 2.0 seal/unseal | `rust/crates/br-core/src/crypto/tpm_seal.rs`, `Context::seal` | Seals the data key in the TPM. Older key files are sealed again at the next unlock. |
| Windows Hello verification | `rust/crates/br-core/src/crypto/hello_interop.rs`, `HelloInterop::verify_detailed` | The Windows Hello prompt belongs to the BetterRecall window. |
| Unlock password & throttle | `rust/crates/br-core/src/crypto/unlock_password.rs`, `UnlockPassword::verify` | 6 to 256 characters. After 5 wrong tries the wait starts at 30 seconds and doubles up to 15 minutes. |
| Memory-locked key & HKDF | `rust/crates/br-core/src/crypto/secure_key.rs`, `SecureKey::new` | The key is in locked memory and encrypted while idle. Each use has its own derived key. |
| Chunked AES-GCM blob cipher | `rust/crates/br-core/src/crypto/blob_cipher.rs`, `BlobCipher::open_write` | Encrypts saved replays in blocks. |
| Key protection guard | `rust/crates/br-core/src/settings_guard.rs`, `SettingsGuard::check_and_reconcile` | The same guard for `security.keyProtection`, compared with the real key file. |
| DPAPI secret file | `rust/crates/br-core/src/dpapi_file.rs`, `DpapiFile` | New in 0.8.0. One reader for all files that are encrypted for the Windows account. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Security.foregroundRelockMin | `rust/crates/br-contracts/src/settings.rs`, `SecuritySettings.foreground_relock_min` | Minutes without input in the BetterRecall window. `security.backgroundRelockMin` counts after the window was closed or minimised. |
| Security.unlockMethod | `rust/crates/br-contracts/src/settings.rs`, `SecuritySettings.unlock_method` | `hello` or `password`. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Presence & input reporter | `rust/crates/br-ui/src/presence.rs`, `watch` | Tells the agent if the window is in front and in use, at most every 30 seconds. |
| Hello prompt window guard | `rust/crates/br-ui/src/platform/window.rs`, `lower_own_topmost` | Keeps the Windows Hello prompt in front and puts the windows back afterwards. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Unlock in place | `rust/crates/br-ui/src/views/shell.rs`, `MainShell::show_unlock_overlay` | Unlocks on the page that is open. |
| Unlock & recovery panel | `rust/crates/br-ui/src/views/unlock.rs`, `UnlockPanelView::new` | Unlock with Windows Hello, password, passphrase or recovery code. |
| Unlock from the search shortcut | `rust/crates/br-ui/src/views/launcher.rs`, `LauncherView::start_unlock_when_ready` | New in 0.8.0. Starts Windows Hello, or focuses the password box, once per press and only when the search window is active. After the unlock the search box has the focus. |
| Recovery code on locked screen | `rust/crates/br-ui/src/views/unlock.rs`, `UnlockPanelView::submit_code` | The recovery code can be entered on the lock page. Typed secrets are cleared when the page hides. |
| New key passphrase dialog | `rust/crates/br-ui/src/views/settings/saving.rs`, `SettingsShellView::submit_new_passphrase` | Sets a first passphrase. |
| Unknown recovery status retry | `rust/crates/br-ui/src/views/settings.rs`, `SettingsShellView::load_security_status` | Asks again every 5 seconds while the state of the recovery code is unknown. |
| Presence confirmation modal | `rust/crates/br-ui/src/views/presence.rs`, `PresencePrompt::set_bool_with_presence` | Asks for Windows Hello or the password before a protection is lowered. |

## Settings

See `security.*` and `hotkeys.*` in [settings](settings.md).

## Known limits

- With the TPM or the Windows account, the key opens for the signed-in user. This protects a stolen disk and other accounts, not a PC with malware that runs as the same user.
- Without the key file, the passphrase or the recovery code, nobody can open the history. There is no other way in.
- Programs with administrator rights can read the memory of every process.
