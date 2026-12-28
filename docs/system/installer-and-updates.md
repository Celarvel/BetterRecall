# Installer and updates

Setup installs BetterRecall for one Windows user, and the agent keeps it up to date.

## What it does

Setup needs no administrator rights. It checks the PC, suggests the Full or Lite edition, installs the program and downloads the models. Updates come from GitHub Releases and are installed while the user is away. The user can turn that off or install by hand. The uninstaller asks whether to keep the data, keep only the models or delete everything.

## How it works

**Install.**

1. Setup checks the packed files against their hash and unpacks them into a second folder.
2. It checks the signed file list of the new folder.
3. It closes the agent and the window program and exchanges the folders by renaming. If that fails, the old folder comes back.
4. It writes the entries of the current user: start with Windows, Start menu, list of installed apps.
5. It loads the models and starts the agent.
6. After a silent update of an older version Setup keeps the old folder until the new version has passed the start check (0.8.0). See "Way back" below. Setup with a window has no start check and removes the old folder at once.

Up to step 3 Cancel leaves everything as it was. Afterwards it stops only the model download.

**Upgrade.** Files that did not change are kept. New model files are loaded before the exchange, so search works at once. An older Setup refuses to replace a newer version.

**System check.** Full is suggested from 6 processor cores, 12 GB of memory and an Intel AI accelerator or a graphics card of about 3.2 TFLOPS. Full needs Windows 11, Lite needs Windows 10 build 19041.

**Automatic updates** (`update.auto`, on by default):

1. Every 4 hours (0.7.1: 12 hours) the agent asks GitHub for the list of signing keys and the releases.
2. The signature of `update.json`, the hash of the installer and the version number must be right. Only newer versions are taken.
3. The download waits for a connection that is not metered.
4. The installation waits until the user was away for 10 minutes and nothing important runs.
5. After a failure the next try comes after 1 hour, later after up to 24 hours.

**Withdrawn signing key.** If the key of the installed version is no longer trusted, the update also loads over a metered connection.

**Emergency updates** are new in 0.7.1; the line in the window came in 0.8.0. A signed file marks a small fix as urgent, with a reason that the user sees. It does not wait for idle time or an unmetered connection, but it waits for running saves, exports, backups and deletes.

**Result of an update (0.8.0).** `updates/state.json` keeps the last result: version tried, version running, time, reason, and whether the user and the rules were told.

- *Silent.* The agent starts Setup with `/S /AUTO`. With `/AUTO` Setup does not open the window again, and the agent does not open it either (`UpdateManager::is_own_update`, `ui_due_at_start`). An update from the About page has no `/AUTO`, so a window that was open comes back.
- *Successful* means that the new version saved a screen (`AgentHost::prove_update_tick`), or that capture was off or paused by the user. If capture is known to be broken for 5 minutes while the user is at the PC, the result is a failure with `running` equal to `version`. A later screen turns it into a success. A screen that does not change is no failure.
- *Failed* is told once per version. The status verb of updates has it as `lastResult`, and the About page shows it even with notifications off.
- *Nothing left to report it.* After a silent update Setup waits until the new agent has run for 10 seconds (at most 45 seconds, one second try). If it does not, Setup puts the old version back and ends with code 13. If there is no old version to put back, or that fails too, Setup shows the notification itself, unless `updateFailed` is muted, and ends with code 12.
- *Recall Gate.* The `update` trigger gets the same result when the engine runs. Changelog and picture are `RELEASE-NOTES.md` and `WHATS-NEW.png` in the install folder.

**Way back (0.8.0).** A silent update that does not start is undone:

1. During the exchange Setup keeps the old folder as `.BetterRecall.old-<id>` and writes `updates/kept-program.json` with both versions and the folder name. If no version has proven itself since, the first kept folder stays, not a newer one that never ran.
2. If the new agent runs, Setup removes the old folder and the record. If Setup was stopped before that, the agent removes the record after it has run for 60 seconds, and the next Setup removes the folder.
3. If the new agent does not run, Setup writes code 13 into `last-install.json`, ends what is left of the new version, exchanges the folders again, and restores the version in the list of installed apps and the MCP relay. Then it starts the old agent and checks it in the same way.
4. The agent of 0.8.0 or later reads code 13, tells the user once, and keeps `putBackVersion` in `state.json`. It does not install this version by itself again. The user can, and a newer version comes as usual. Older versions do not know the code, so Setup shows the notification itself and refuses the automatic repeats of the same version.
5. If Setup or the PC stops between the two renames, there is no program folder. The next Setup takes the folder from the record (`restore_interrupted_install`). Nothing starts BetterRecall until then.

The history, the settings and the models are not changed back. 0.7.1 can write to a history that 0.8.0 has opened, because the index version is still 1. If a later version raises it, the version that was put back records nothing, and the notification says so.

The check for free space runs while the old folder is there, so keeping it needs no extra space. Unchanged files are links and take no space twice.

### Exit codes of Setup

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Other error |
| 2 | Wrong options |
| 3 | Files in use |
| 4 | A newer version is installed |
| 5 | Setup file damaged |
| 6 | Not enough space |
| 7 | Setup already runs |
| 8 | Cancelled |
| 9 | Models could not be loaded |
| 10 | File check failed |
| 11 | Windows version not supported |
| 12 | Silent update installed, but the new version does not keep running, and no old version could be put back (0.8.0) |
| 13 | The new version did not keep running, so the old version was put back (0.8.0) |

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Urgent update hold | `rust/crates/br-agent/src/host/agent_host/updates.rs`, `AgentHost::hold_work_for_update` | New in 0.7.1. An emergency update waits for a running save, export, backup, restore, delete or model download, then refuses new ones until it is done. |
| Late Setup fence | `rust/crates/br-agent/src/host/setup_fence.rs`, `SetupFence.enter` | New in 0.8.0. If Setup still runs after 10 minutes, work is allowed again. Either the agent or Setup holds the lock, never both. |

### Benchmark, models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| Auto-updater & GitHub feed | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::check` | Asks GitHub every 4 hours (0.7.1: 12 hours), first 10 minutes after the start. Checks the signature and the hash of the installer. `update.auto` turns it off. |
| Metered update for withdrawn key | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::waits_when_metered` | If the signing key of the installed version was withdrawn, the update also loads over a metered connection, with a limit of 2 wasted downloads. |
| Metered connection gate | `rust/crates/br-agent/src/host/metered.rs`, `Metered::run_unmetered` | Automatic downloads wait while the connection is metered. Downloads that the user starts do not wait. |
| Silent update step | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::auto_step` | Downloads and installs while the user is away. Checks idle time, running work, pause and lock again right before the start. Failures wait 1 hour, later up to 24 hours. |
| New models with an update | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::load_new_models` | New models of an update are loaded before the program is replaced, for at most 30 minutes of loading time. |
| Rest of update models | `rust/crates/br-agent/src/host/agent_host/model_updates.rs`, `AgentHost::finish_update_models` | The new version puts the loaded models in place and loads the rest as a visible download. |
| Emergency update | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::cuts_in` | New in 0.7.1. A signed `emergency.json` marks an urgent fix of the same version line. It does not wait for idle time or an unmetered connection. Only with `update.auto` on. |
| Install that ended without result | `rust/crates/br-agent/src/host/update.rs`, `UpdateManager::settle_install` | New in 0.8.0. The start of Setup is noted first. If the old version still runs afterwards, it counts as a failure and there is no install loop. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Update.auto | `rust/crates/br-contracts/src/settings.rs`, `UpdateSettings.auto` | On by default since 0.6.0. A saved "off" stays off. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| About, Update & Dev Mode | `rust/crates/br-ui/src/views/about.rs`, `AboutView::new` | Version, updates, changelog and Developer Mode. |
| Embedded Update card | `rust/crates/br-ui/src/views/update_page.rs`, `UpdateView::new` | Progress, size, signer and errors of an update. |

### Setup

| Feature | Code entry point | Notes |
|---|---|---|
| Setup keeps benchmark model choice | `rust/crates/br-installer/src/install.rs`, `keep_benchmark_choice` | An upgrade keeps the models that the benchmark chose. |
| Installer CLI & Modify dispatch | `rust/crates/br-installer/src/cli.rs`, `run_main` | `/S`, `/modify`, `/uninstall`, `/models=`, `/edition=`, `/norun`, `/auto`, `/deletedata`, `/keepmodels`. The installed copy opens Modify. |
| Setup window | `rust/crates/br-installer/src/wizard/ui.rs`, `run_wizard` | The window of Setup draws its own controls since 0.7.0. Pages: language, choice, licence, system check, edition, models, ready, progress, finish. |
| Setup for screen readers | `rust/crates/br-installer/src/wizard/ui/access.rs`, `FluentApp::access_tree` | New in 0.8.0. Screen readers can use Setup. |
| Setup text size | `rust/crates/br-installer/src/wizard/ui.rs`, `wanted_text_scale` | New in 0.8.0. Follows the Windows text size. |
| Setup Fluent theme | `rust/crates/br-installer/src/wizard/fluent.rs`, `current` | Light, dark and high contrast, in the accent colour of Windows. |
| Up-front downgrade refusal | `rust/crates/br-installer/src/wizard/ui.rs`, `run_wizard` | An older Setup refuses to replace a newer version (exit code 4) unless `/allowdowngrade` is given. |
| Setup upgrade mode | `rust/crates/br-installer/src/wizard/model.rs`, `pages_for_upgrade` | An upgrade skips the licence and the model pages and keeps the data. |
| Upgrade download size | `rust/crates/br-installer/src/wizard/ui.rs`, `FluentApp::start_remaining_check` | Shows how much is left to download. |
| Models before the swap | `rust/crates/br-installer/src/install.rs`, `stage_models` | New model files are loaded before the program folder is replaced. If that fails, the old models stay. |
| Model plan for the app | `rust/crates/br-installer/src/install.rs`, `write_model_plan` | Tells the running app which model files an update needs. |
| Models beside Setup | `rust/crates/br-installer/src/install.rs`, `models_beside_setup` | New in 0.8.0. A folder `models` next to Setup is used instead of a download. Each file is checked. |
| Setup language page & translations | `rust/crates/br-installer/src/lang.rs`, `initial_code` | 10 languages. Silent runs are in English. |
| Setup language handoff | `rust/crates/br-installer/src/registry.rs`, `write_setup_language` | The app takes over the language chosen in Setup. |
| Setup "models later" hand-over | `rust/crates/br-installer/src/registry.rs`, `write_models_later` | The app takes over the choice "Install models later". |
| Setup start choice | `rust/crates/br-installer/src/wizard/model.rs`, `WizardModel::choose_start` | Upgrade, full setup or uninstall. Since 0.8.0 also when only data is left on the PC. |
| Install in another folder | `rust/crates/br-installer/src/ctx.rs`, `Ctx::use_registered_dir` | Installs into the folder that is registered, after checks. |
| Wizard feature tour | `rust/crates/br-installer/src/wizard/tour_player.rs`, `TourPlayer::load` | Slides about the functions while the models load. |
| Cancel gate | `rust/crates/br-installer/src/progress.rs`, `CancelGate::press` | Before the exchange of the folder, Cancel stops everything. Afterwards it stops only the download. |
| Per-user install orchestrator | `rust/crates/br-installer/src/install.rs`, `install_with_progress` | The order of an installation: check, close the app, exchange the folder, register, load models, start. |
| Model mode Modify | `rust/crates/br-installer/src/install.rs`, `modify_with_progress` | Adds or removes model sets. |
| Three-choice uninstaller | `rust/crates/br-installer/src/install.rs`, `uninstall_with_progress` | Keep everything, delete the data but keep the models, or delete everything. |
| Uninstall data-left list | `rust/crates/br-installer/src/install.rs`, `DataLeft` | The last page lists what could not be deleted. Since 0.7.0 it also names the folders with exported replay videos (`export-folders.json`). |
| Old install folders clean-up | `rust/crates/br-installer/src/install.rs`, `sweep_setup_leftovers` | Removes program folders that earlier runs of Setup left. |
| Preselected model mode | `rust/crates/br-installer/src/install.rs`, `preselected_model_mode` | Which model set is chosen in advance. |
| Patient model folder removal | `rust/crates/br-fetch/src/download.rs`, `remove_dir_patiently` | Waits up to 5 seconds for files that are still in use. |
| Setup theme hand-over | `rust/crates/br-installer/src/registry.rs`, `hand_over_setup_theme` | The app takes over the theme chosen in Setup. |
| Interrupted upgrade restore | `rust/crates/br-installer/src/install.rs`, `restore_interrupted_install` | If Setup was interrupted between two renames, the old folder comes back. |
| Payload trailer & Authenticode | `rust/crates/br-installer/src/payload.rs`, `verify` | The program files are packed at the end of the Setup file, with their hash. |
| Staging extraction & space | `rust/crates/br-installer/src/extract.rs`, `extract_to_staging_with_progress` | Unpacks into a second folder, checks the free space and the signed file list. |
| Changed-files upgrade | `rust/crates/br-installer/src/extract.rs`, `same_content` | Files that did not change are linked instead of written again. |
| Way back after a failed start | `rust/crates/br-installer/src/rollback.rs`, `put_back` | Keeps the old folder until the new version runs, and puts it back if it does not. |
| Atomic folder swap & rollback | `rust/crates/br-installer/src/swap.rs`, `swap_into_place` | Exchanges the folders by renaming. An error puts the old folder back. |
| Running process closer | `rust/crates/br-installer/src/running.rs`, `close_running_report` | Closes the agent and the window before the exchange. |
| Edition rules & preservation | `rust/crates/br-installer/src/edition.rs`, `resolve_edition` | Lite needs Windows 10 build 19041, Full needs Windows 11 (build 22000). Weak PCs get Lite as the suggestion. |
| Stage 1 hardware & XDNA check | `rust/crates/br-installer/src/hwcheck/mod.rs`, `evaluate` | Suggests Full from 6 cores, 12 GB of memory and an Intel AI accelerator or a strong graphics card. |
| Stage 2 opt-in speed bench | `rust/crates/br-installer/src/hwcheck/speed.rs`, `run_bench` | A speed test during Setup, only with the environment variable `BR_SETUP_BENCH=1`. |
| HKCU registry & shell cleanup | `rust/crates/br-installer/src/registry.rs`, `register` | The entries of the current user in the registry and their removal. |
| Relay, CLI shim & client cleanup | `rust/crates/br-installer/src/shims.rs`, `place_relay_and_shim` | Puts the MCP relay and the command `betterrecall.cmd` into the data folder. The uninstaller removes the entries in AI programs. |
| Uninstall TPM key deletion | `rust/crates/br-installer/src/tpm.rs`, `delete_key_for` | Deletes the key in the TPM when the data is deleted. |

## Settings

See `update.auto` in [settings](settings.md).

## Known limits

- The installer has no Windows code signature yet, so SmartScreen may warn. BetterRecall's own signatures are separate from that.
- An installation with updates turned off does not learn that a signing key was withdrawn until someone presses Check.
- An installation is always for one user. There is no installation for all users of a PC.
