# Bug sweep 7

Bug sweep 7 ran on 2026-11-24 and 2026-11-25 against BetterRecall 0.3.0-dev (at commit `e9a1a18a`, right after bug sweep 6), searching across module seams (updater, installer, agent, core, worker, MCP, and C# contracts) using six code sweepers, three cross-checks, and live Windows Sandbox reproduction; no standalone sweep report exists in the repository, so this page is reconstructed from the commits, [rust-port.md](../versions/plan/rust-port.md), and architecture notes.

## Result

The six sweepers and three cross-checks produced 24 findings, deduplicating to 19 real bugs (1 finding refuted: `B3 = E1`), plus 2 additional findings (`N1`, `N2`) discovered during live Windows Sandbox testing. All 12 lightweight reproductions reproduced live in Windows Sandbox. Ten of the 19 bugs were gaps or side effects of the sweep 6 fixes. All fixes landed in five slices (updater, installer, agent, core/worker/MCP, and C# contracts), merged into `main` in `b36507fa`. Severity counts are not recorded in the sources.

## Findings

| Id | Severity | Area | Symptom | Cause | Fix | Commit |
|---|---|---|---|---|---|---|
| C3, D2 | Unknown | Agent / update | One failed silent update install was counted twice, and a failure report written after a backward clock step was ignored. | The installer watcher did not mark `last-install.json` handled, and reports were matched by timestamp ordering rather than equality. | Mark `lastInstallHandledUtc` in the watcher and detect new reports by `utc` equality. | `c5818f9d` |
| C4 | Unknown | Agent / update | A non-zero installer exit during a post-swap step caused the newly installed version to show a false `"could not be installed"` error. | Any non-zero exit report was treated as a failed update even when the running version already matched or exceeded it. | Warn only on a non-zero report for the running version and clear stale install errors in `cleanup_on_start` once running >= failed version. | `c5818f9d` |
| D3 | Unknown | Agent / update | An update check cleared an active `applying` flag or install-failure error, and clicking Install twice could start two installers. | `check_at` reset status fields, and `apply` set `applying` outside the lock. | Preserve `applying` and install-failure errors during `check_at`, and test-and-set `applying` under the lock. | `c5818f9d` |
| C1 | Unknown | Installer / MCP | Refused or slow installs ended relayed MCP sessions, and model downloads ran while holding the MCP-watched setup mutex. | Install, upgrade, and uninstall took the setup mutex from the very start of the run. | Take the setup mutex only from closing the app through starting the new agent; download models after the new agent starts and restart it once if anything was fetched. | `a120a1ab` |
| C2 | Unknown | Installer | Running Modify deleted models that the user had previously downloaded through the Models page. | The agent never updated HKCU `ModelMode`, so Setup treated stored `minimal` as current even when Full-only models were on disk. | Derive effective model mode as Full whenever Full-only models exist on disk (used by wizard and silent `/modify`), and list what Minimal will remove. (Note: reversed in sweep 9 finding `E2`, `8d46ade8`, where stored `ModelMode` took precedence again.) | `a120a1ab` |
| F4 | Unknown | Installer | Clicking Cancel during uninstall or Modify showed `"Cancelling..."` and then deleted everything anyway, including user data. | Uninstall and Modify never checked the cancel flag. | Check Cancel up to the point of no return and disable Cancel once file removal begins. | `a120a1ab` |
| F1 | Unknown | Installer | Modify closed and restarted BetterRecall twice, or closed and restarted it even when nothing changed. | Each Modify step closed and restarted the app independently. | Download first, close and restart the app at most once, and skip closing when nothing changed. | `a120a1ab` |
| N1 (sandbox) | Unknown | Installer | Failed installs, uninstalls, and modifies left no exit code or reason in `setup.log`. | Only the success path wrote a completion log entry. | Log `<action> failed (exit N): <reason>` on every failure path. | `a120a1ab` |
| N2 (sandbox) | Unknown | Installer | Delete-data uninstall reported data removed even when unknown user files caused the data folder to stay on disk. | Keeping the folder was silent on the Finish page. | Set `data_folder_kept` and tell the user on the Finish page when the data folder was kept. | `a120a1ab` |
| A1 | Unknown | Agent / replay | Saving a replay after a range purge performed while replay was paused could still include frames from inside the purged range. | `reaches_ring` tested the purge against the current wall-clock window rather than the timestamps held in the paused ring and samples. | Check the oldest ring packet and oldest replay sample timestamp against range purges and trim aged samples with the ring. | `6b6a810f` |
| B1 | Unknown | Agent | Clicking the Start menu shortcut while the agent was already running did nothing. | A bare second agent start exited silently on single-instance collision. | Have a bare second agent start signal the running instance to show the launcher. | `6b6a810f` |
| D1 | Unknown | Agent | After a caught timer panic, storage guard, benchmark, or loopback restart stayed stuck `"busy"` for the rest of the session. | A poisoned mutex made `try_lock` return an error treated as busy. | Recover poisoned locks via `try_lock_recover` with one warning log. | `6b6a810f` |
| A3 | Unknown | Agent / worker | A transcribe request queued in the worker writer queue hung forever if the worker connection closed. | Connection disposal dropped queued `WriteJob`s without failing their callers. | Drain and fail every queued `WriteJob` (`drain_writer_queue`) when the connection disposes. | `6b6a810f` |
| D4 | Unknown | Agent / bench | A pending benchmark keyframe request could be picked up and stored by the real capture pipeline without normal privacy checks. | Benchmark grabs were not tagged separately from live capture grabs. | Tag `KeyframeRequest.bench`, clear bench requests when a benchmark ends, and refuse them in the real pipeline. | `6b6a810f` |
| B2 | Unknown | Core / IPC | Calling `replay save` while instant replay was turned off returned `"Internal error."` and wrote an error log. | The replay-off refusal was unmapped in Core. | Map `ERR_REPLAY_OFF` to reply error `"Instant replay is off."` and log at info level. | `175c6aa0` |
| B4 | Unknown | Core / IPC | Setting the system clock backward silenced connect and reject logging and auditing. | `AuditThrottle` used wall-clock timestamps. | Switch `AuditThrottle` to a monotonic clock. | `175c6aa0` |
| E3 | Unknown | Core / AI chat | A slow cloud provider that took over 60 seconds before sending its first byte was cut off prematurely. | The 60-second chat idle timeout started at request dispatch instead of first response byte. | Start the 60-second idle timeout when the first body byte arrives. | `175c6aa0` |
| E4, A4 | Unknown | Core / search | Search snippets containing Greek capital sigma (`Σ`) landed off-center. | Text was lowercased per character while the query was lowercased as a whole string, producing different forms for final sigma (`ς` vs `σ`). | Lowercase both text and query per character and fold `ς` to `σ`. | `175c6aa0` |
| E2, A2 | Unknown | Worker | Worker request payloads, OCR crops, tensors, Windows OCR copies, and transcription PCM buffers stayed in freed memory unzeroed. | Buffers were dropped without zeroizing, especially on error paths. | Wrap worker buffers in `ZeroOnDrop<T: Zeroize>` so every normal and error path zeroes them on drop. | `175c6aa0` |
| F3 | Unknown | MCP | One invalid UTF-8 byte on stdin ended the MCP server session. | `read_line` errored on non-UTF-8 input. | Read raw bytes with `read_until` and decode lossily. | `175c6aa0` |
| F2 | Unknown | Contracts / integrity | The C# integrity checker could refuse an install layout that Rust `br-integrity` signed when file paths contained punctuation between letters (`[`, `\`, `]`, `^`, `_`, `` ` ``). | .NET `OrdinalIgnoreCase` uppercases ASCII for sorting while Rust `cmp_ordinal_ignore_case` lowercases ASCII. | Add `AsciiIgnoreCaseComparer` in C# Contracts matching Rust's ASCII-lowercase ordering. | `42bc0ea0` |

## False alarms and rejected findings

- **B3 = E1:** Refuted during cross-checks and deduplication ([rust-port.md](../versions/plan/rust-port.md)).

## Left open or moved

- Live sandbox verification was not run for `D3` and the full `C3`/`C4` updater reproductions (which required a release-key signed build) or `D4` (which required running a benchmark).
- Finding `C2`'s behavior (letting on-disk Full-only models override stored `ModelMode`) caused a new seam issue when a user added a single Full-only model from the Models page; sweep 9 (`E2`, `8d46ade8`) reversed the rule so stored `ModelMode` takes precedence.

## Lessons

- More than half of sweep 7's findings (10 of 19) were gaps or unintended side effects of the sweep 6 fixes, confirming that large bug-fix batches need an immediate follow-up seam sweep.
- Cross-language parity checks must inspect subtle sorting and string rules (like ASCII upper- vs lower-casing in manifest path sorting, `F2`, and Greek final sigma folding, `E4`).

## Sources

- Git commits: `c5818f9d`, `175c6aa0`, `a120a1ab`, `6b6a810f`, `42bc0ea0`, `d6d4bc1e`, and merge `b36507fa`.
- [rust-port.md](../versions/plan/rust-port.md) (2026-11-24 sweep 7 fixes entry).
- Internal architecture notes (past problems timeline and component logs for 2026-11-24 and 2026-11-25).
