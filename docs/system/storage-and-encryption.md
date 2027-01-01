# Storage and encryption

This page describes how BetterRecall stores the history, how it limits its size and how it deletes.

## What it does

All captures, images, transcripts, chats and the search history are stored encrypted on the PC. Old captures are thinned after 7 days and deleted after 30 days by default. The history may use 20 GB. The user can delete by time, app, site or single capture, or everything at once. An export writes a normal ZIP file.

## How it works

**Files.** `store.db` holds text, titles, vectors, jobs, chats and the audit log. Images are in one file per month under `keyframes\`. Both are SQLite databases encrypted with SQLCipher. Saved replays are files encrypted with AES-256-GCM in blocks of 64 KB.

**Keys.** The database, the files and the audit log each use their own key. All are derived from one data key with HKDF-SHA256. How the data key is protected is described in [lock and keys](lock-and-keys.md).

**Writing.** Capture, search and maintenance share the database. Maintenance works in short steps and gives way to captures. A new capture is hidden until the scheduler has handled it.

**Places of the text.** Since 0.8.0 a capture also holds where each letter of its saved text is on the picture (column `places`, packed, about 0.3 to 1 KB). Hidden private text has no place. They are in the same row as the capture, so they are deleted with it. New text without places clears the old ones.

**Deleting.** Deleted rows are overwritten in the file (`secure_delete`), also in the word index. A delete also reaches the running replay, waiting jobs, small pictures in memory and chats that quote the capture. Captures that were on their way when the user deleted their time are refused. Since 0.8.0 large deletes run in steps of 500 rows, so capture can go on.

**Delete everything** removes the key and all files and starts a new empty history. It asks for Windows Hello or the password.

**Limits.** The check runs every 30 seconds:

| Situation | `storage.overwrite` off | `storage.overwrite` on |
|---|---|---|
| Free space below `storage.minFreeGb` | Pause | Delete the oldest if that is enough to help, else pause |
| History larger than `storage.maxGb` | Pause | Delete the oldest |
| Less than 100 MB free (0.8.0) | Pause, also when the check is off | Pause |

**Thinning.** After `retention.progressiveAfterDays` days BetterRecall deletes the captures with the smallest change first. Captures of a window change and sound stay until `retention.days`.

**Damage.** A month file that is proven to be damaged is renamed and a new one starts. The text of the month is in `store.db` and stays searchable.

## Features

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Storage guard | `rust/crates/br-agent/src/host/storage_guard.rs`, `StorageGuard::check` | Pauses capture or deletes the oldest captures when `storage.minFreeGb` or `storage.maxGb` is reached. Since 0.8.0 capture always pauses below 100 MB of free space and goes on at 200 MB. |
| Retention clock | `rust/crates/br-agent/src/host/retention_clock.rs`, `RetentionClock::allow` | Protects against a wrong PC clock: after a jump of a week or more, old captures are kept for 24 hours of run time. |

### Core and database

| Feature | Code entry point | Notes |
|---|---|---|
| Core host & purge-all | `rust/crates/br-core/src/core_host.rs`, `CoreHost::create` | Owns the settings, the key, the database, the pipes and the chat service. Runs "Delete everything". |
| Encrypted SQLCipher store | `rust/crates/br-core/src/store/encrypted_store.rs`, `EncryptedStore::open` | SQLite with SQLCipher encryption. One main database and one image database per month. Deleted text is overwritten. |
| Purge in slices | `rust/crates/br-core/src/store/encrypted_store/deletes.rs`, `EncryptedStore::finish_stopped_purge` | New in 0.8.0. Large deletes run in steps of 500 rows. A stopped delete is finished at the next start. |
| Scoped purge & fence | `rust/crates/br-core/src/store/encrypted_store/deletes.rs`, `EncryptedStore::purge` | Deletes by time, app, site or one capture. Late writes for the deleted time are refused, and all parts of the program are told. |
| Retention & progressive thinning | `rust/crates/br-core/src/store/storage.rs`, `EncryptedStore::thin_days_locked` | `retention.days` deletes old captures. `retention.progressiveAfterDays` and `retention.progressiveOverDays` thin older days once a day. |
| Retention limits memory | `rust/crates/br-core/src/retention_memory.rs`, `settle` | Keeps the last valid limits in the database. If `settings.json` is lost, nothing is deleted by a wrong default. |
| Damaged month file set aside | `rust/crates/br-core/src/store/set_aside.rs`, `EncryptedStore::set_month_aside` | A damaged month file is renamed and a new one starts. A file that is only locked stays. |
| Images of a set-aside month come back | `rust/crates/br-core/src/store/set_aside.rs`, `EncryptedStore::bring_months_back` | New in 0.8.0. If the key opens the file later, its images come back in small steps. |
| Set-aside file deletion | `rust/crates/br-core/src/store/set_aside.rs`, `EncryptedStore::purge_set_aside_locked` | The renamed file is deleted together with its captures. |
| Space deletion & month rebuild | `rust/crates/br-core/src/store/storage.rs`, `EncryptedStore::delete_for_space` | Images are deleted before rows, oldest first. |
| Maintenance & WAL checkpoint | `rust/crates/br-core/src/store/encrypted_store/upkeep.rs`, `EncryptedStore::run_maintenance_cancellable` | Hourly work that gives way to captures and deletes. |
| Store stats | `rust/crates/br-core/src/store/encrypted_store/upkeep.rs`, `EncryptedStore::stats` | Counts and sizes for the status. |
| Plain ZIP capture exporter | `rust/crates/br-core/src/store/capture_exporter.rs`, `CaptureExporter::write_with_lock` | A ZIP file with images and `captures.json`, not encrypted. A lock or delete stops it and removes the unfinished file. |
| Export partial journal | `rust/crates/br-core/src/store/export_journal.rs`, `ExportJournal::sweep` | Remembers unfinished exports and removes them later, also when the drive was away. |

### Security, keys and callers

| Feature | Code entry point | Notes |
|---|---|---|
| Atomic file write & temp sweep | `rust/crates/br-core/src/atomic_file.rs`, `sweep_home` | Settings and other small files are replaced in one step. Old temporary files are removed at start. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Scoped data paths & names | `rust/crates/br-contracts/src/layout.rs`, `DataPaths::home` | Default folder or `BETTERRECALL_HOME`. Pipe and lock names of another folder get a suffix. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Delete and export page | `rust/crates/br-ui/src/views/danger.rs`, `DangerZoneView::new` | Panic, delete recent captures, a time range, or an app or website from a list, export, delete everything. |

## Settings

See `retention.*` and `storage.*` in [settings](settings.md).

## Known limits

- An export is not encrypted. The dialog says so.
- A clip or export that the user saved elsewhere is not deleted by BetterRecall.
- An older version of BetterRecall cannot open a history with a newer index version (0.8.0).
