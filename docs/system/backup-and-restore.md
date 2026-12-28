# Backup and restore

A backup is one encrypted file with the whole history that can be restored on the same or another PC. It is new in 0.8.0.

## What it does

The user chooses a password and a folder. BetterRecall writes a backup now, or automatically every 1, 3 or 7 days. Capture goes on in the meantime. A restore shows first what is in the file and which settings will change. After a restore the earlier history stays for 7 days, so the user can go back. Without the password a backup cannot be opened by anyone.

## How it works

**Content.** Database, images, saved replays, settings, Recall Gate rules and the recovery code file. Not in it: models, logs, the running replay, API keys, tokens, and key files that only work on this PC. The format is described in [.brarchive](brarchive-format.md).

**Writing.** The agent reads a fixed state of the database while new captures go into the log. The file is written as `.partial`, read again and then renamed. If the user deletes captures during a backup, the backup ends, so it cannot keep what was deleted.

**Automatic backups.** The password itself is not stored. A key derived from it is in the encrypted database. The newest 3 automatic backups stay, manual ones are never deleted. A failed backup is tried again after an hour.

**Restore.**

1. The file is opened with the password and the databases are checked before anything is written. A part that BetterRecall does not create itself refuses the whole backup.
2. The new history is built in `restore\new` with a new key file for this PC.
3. The agent restarts and exchanges the data before it opens anything. Every step can be repeated after a crash.
4. If the new history does not open, the earlier one comes back.

**Protections win.** A restore cannot lower the protections of this PC. Settings for AI, scripts, MCP, Recall Gate and folders stay as they are here. All restored rules are off. The unlock password of the backup is not taken over.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Restore at start & backup timer | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::backup_tick` | New in 0.8.0. The timer runs once a minute. Automatic backups start 5 minutes after the agent at the earliest and not in battery saver. A finished restore is put in place before the data is opened. |
| Restart after restore | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::restart_asked` | New in 0.8.0. The agent restarts itself and shows the window again. |
| Restore & backup banners | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::note_restored` | New in 0.8.0. Banners for a failed backup, restored rules, a changed recovery code, an unreadable restore state and a missing unlock password. |
| Restored rules off | `rust/crates/br-agent/src/host/gate/model.rs`, `all_rules_off` | New in 0.8.0. Restored Recall Gate rules are turned off. Their comments stay. |

### Core and database

| Feature | Code entry point | Notes |
|---|---|---|
| Schema check of foreign databases | `rust/crates/br-core/src/store/schema_guard.rs`, `check_file` | New in 0.8.0. Checks every table, index and trigger of a database from outside before anything is written. |
| Store snapshot for backup | `rust/crates/br-core/src/store/snapshot.rs`, `EncryptedStore::snapshot` | New in 0.8.0. Capture goes on while the backup reads a fixed state. Ends after 512 MB of new log or 2 hours. |

### Backup engine

| Feature | Code entry point | Notes |
|---|---|---|
| Backup file format | `rust/crates/br-core/src/backup/container.rs`, `ArchiveWriter::create` | New in 0.8.0. One encrypted `.brarchive` file. See [the format](brarchive-format.md). |
| Make a backup | `rust/crates/br-core/src/backup/mod.rs`, `create` | New in 0.8.0. Writes a `.partial` file, checks it and renames it. A delete by the user ends the backup. |
| Backup service | `rust/crates/br-core/src/backup/service.rs`, `BackupService::run_if_due` | New in 0.8.0. One job at a time. Alert after 3 stops. Waits after wrong passwords. Warns about synced folders. |
| Backup state | `rust/crates/br-core/src/backup/state.rs`, `BackupState::due` | New in 0.8.0. Folder, interval (0, 1, 3 or 7 days) and the derived key are kept in the encrypted database, not in `settings.json`. The newest 3 automatic backups stay. |
| Restore a backup | `rust/crates/br-core/src/backup/restore.rs`, `build` | New in 0.8.0. Builds the restored history beside the present one with a new key file for this PC. |
| Restore swap at start | `rust/crates/br-core/src/backup/restore.rs`, `apply_at_start` | New in 0.8.0. Exchanges the data at the next start. The steps can be repeated after a crash. If the new history does not open, the old one comes back. |
| Go back to earlier history | `rust/crates/br-core/src/backup/restore.rs`, `ask_undo` | New in 0.8.0. The earlier history stays for 7 days. Going back keeps the stricter protections of now. |
| Backup target access | `rust/crates/br-core/src/backup/target.rs`, `TargetIo::cancel` | New in 0.8.0. A drive or network folder that hangs can be cancelled. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Backup contract | `rust/crates/br-contracts/src/backup.rs`, `BackupStatus` | New in 0.8.0. Shared types and limits: 3 automatic backups, 7 days for the earlier history, passwords of at least 8 characters. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Backup settings section | `rust/crates/br-ui/src/views/backup_page.rs`, `BackupView::new` | New in 0.8.0. Back up now, automatic backups, restore and going back. |

## Settings

Backup has no keys in `settings.json`. Folder, interval and state are in the encrypted database, so another program cannot change them. The page is Settings > Capture & Search > Backup.

## Known limits

- A backup made by a newer index version cannot be restored in an older program.
- Images of a month file that cannot be read are left out. The result shows how many months.
- Deletes after a restore are written down in `restore\deletes.bin` (encrypted for the Windows account) and repeated in the earlier history (`restore::delete_in_earlier`), in the background when its key opens silently, else before going back. If images could not be removed yet, the maintenance goes on with them.
- `ai-key.bin`, the integration secrets, `localapi-token.bin` and `replay-folders.json` of this PC stay through a restore.
- A restore needs the size of the backup plus `storage.minFreeGb` plus 1 GB.
- A second restore is refused while the earlier history of the first one is still kept.
- A synced folder uploads the encrypted file to the cloud service. BetterRecall shows a hint.
