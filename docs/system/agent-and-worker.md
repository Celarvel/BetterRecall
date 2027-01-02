# Agent and worker

The agent is the background program that does all the work, and the worker is its helper process for the AI models.

## What it does

The agent starts with Windows and shows an icon in the tray. It captures, stores and answers searches. The worker starts when a model is needed and ends when there is nothing to do, so its memory is free again. The user can choose a preset under Performance and Quality Limit, and another one for battery. Since 0.8.0 BetterRecall chooses by itself which part of the PC runs each model. When another program needs the graphics card, BetterRecall can step aside.

## How it works

**Start.** The agent checks its files, waits for Setup if one runs, takes a lock so that only one copy serves a data folder, and writes its process number to `agent.pid`. Then it opens the pipes and the database. Capture starts only after the user has agreed to it.

**Threads.** The agent has no async runtime. Each job has its own thread:

| Thread | Job |
|---|---|
| Main | Tray, shortcuts, Windows messages |
| One per screen | Copy the screen |
| `keyframes` | Text recognition, redaction, encoding, storing |
| `guardrails` | Check the visible windows, twice a second and after each change |
| `replay-engine` and one per encoder | Video of the replay |
| Audio threads | PC sound, microphone, transcripts |
| `BetterRecall.EmbeddingScheduler` | Jobs for the worker |
| Timers | Status (1 second), storage (30 seconds), maintenance (1 hour), updates, backup |
| One per pipe connection | Commands |
| `BetterRecall.RecallGate` and helpers | Rules |

**Worker link.** The agent creates a pipe, starts the worker and gives it the settings through standard input. Requests carry an urgency, so a search never waits behind the backlog. The worker runs three lanes side by side: text recognition, search and filter models, and speech. A worker that gives no sign of life for 90 seconds is ended. After a crash the wait before the next start doubles from 1 to 60 seconds. If a job crashed the worker three times, it is given up.

**Performance and Quality Limit.** Called "Performance mode" before 0.8.0. The six presets (modes in the code) set 16 setting keys and internal limits, for example the share of processor time for image encoding. A key that the user changes by hand is listed in `performance.custom` and keeps its value in every preset, until the user resets it or chooses a preset.

**Background work waits** on battery, in full screen, and while the processor or graphics card is busier than the limits. The mode `fullSteam` does not wait.

**Automatic balancing (0.8.0).** BetterRecall decides which device runs each model and changes it while it works. The parts below describe how: run times, checks, the choice, a move and the limits. It is always on. In debug builds the environment variable `BR_AUTO_PLACEMENT=0` turns it off, to compare with a fixed order: each model then uses the first device that loads it and passes the test at load.

**Model run times.** The worker counts every finished model run: how often, and how long it took on its device. The time spent waiting for the device is not part of it, and the first run after a load is counted apart. The totals travel with a normal reply, at most every 5 seconds. The agent turns them into a median, the slowest 10 %, the amount of work per minute and the load of each device by BetterRecall and by other programs. It calculates every 30 seconds, and up to every 5 minutes when nothing happens. Each calculation is one line in the log, and the command `performance models` returns the same as JSON.

The figures are kept in `cache\live-hw.json`. The file has at most 64 KB and holds no user content, window titles or program names. It is written after a change of 10 % or more, at most once an hour, and when the agent ends normally. A new graphics driver removes the figures of that card. A new runtime version keeps the times as a weak starting point. The times of a check are kept apart from the times of real work.

**Checks of a model on a device.** The agent can ask whether a model works correctly on a device and how fast it is. The helper program that prepares models does the work, so the worker does not restart. It compiles the model, runs it on built-in test pages and compares the answer with the one made on the processor when the version was built. It never gets a real screen. The result also says which device the runtime used, so a silent switch to the processor counts as an error. A device that gives a wrong answer is not used for that model. The processor is the exception: every model can fall back to it, so its answers are only noted. The expected answers belong to one version of a model. A version without them is never moved off the processor.

| Model | Counts as correct | Measured on good devices |
|---|---|---|
| Text recognition | at most 2 % other characters | up to 0.26 % |
| Filter | same decision, score at most 0.05 off | up to 0.0023, and 0.011 for the filter part of the search model |
| Names | the same places marked | the same |
| Search | similarity of at least 0.999 | 0.9997 or better |
| Speech | at most 10 % wrong in a known sentence | 6.7 % on every device |

A check has a memory limit: the measured need of that model and device plus 20 %. This is separate from the memory limit of the worker, so during a check both together can go over that limit. It starts only if that much memory is free, the PC is not on battery, no full-screen program runs, no game or graphics program uses the same device, and other programs use little of the processor and the device. A program on one graphics card does not hold up the checks on the other devices. A check stops at once when that changes, and after 10 minutes at the latest, without the time the PC sleeps; the same check is tried again after 10 minutes. If only the memory is missing, search on the processor is unloaded for that time. Running out of memory means "too large" and is never held against the device. A wrong answer blocks the device for that model. A model that does not run is tried again after a day. The result also holds how busy the device and the processor were during the test and how much memory the model needs. A result counts only for the same version of the model, the runtime and the driver. A check that had to stop is tried again after 10 minutes, then 20, 40, 80 and 160. One that took too long or broke off is tried three times and then not again until the agent restarts; the plan does not wait for it any more. Time the PC sleeps does not count towards the limits of a check or a move. A check that takes too long or ends the worker is tried three times, after 10, 20 and 40 minutes, and then not again until BetterRecall restarts.

The worker also runs the test page of a model after each load on a device the agent chose, and again after 2 hours of use. After a wrong answer the same request is done again on the processor, and the device is out for that model. The agent notes the time of the last good test, and the work done on that device since then is done again (see "Work done again" below).

**Where each model should run.** The agent works out after each calculation where every model should run, and moves one model at a time.

- Order of the devices: NPU, integrated graphics, graphics cards, processor. The user can sort the list (`performance.deviceOrder`) and switch devices off (`performance.devicesOff`); the processor stays on. After a change of the order each model may move once without waiting. AMD cards are left out while they are not allowed (see "AMD graphics" below). A model with a device set by hand stays where it is.
- Use of a device: the time the models need there for the wanted work, and the load from the Windows counters against the limit of the preset (NPU 100 %, processor 50 % and graphics 60 % times the factor of the preset, at most 95 %). The user can set each limit by hand. The three lanes of the worker are checked as well, because a lane does one job at a time.
- Memory: the memory of the PC that the worker uses (see "Memory limit" below) against 3 GB (Throttled, Low), 4 GB (Normal), 5 GB (High) or 6 GB (Highest, Full Steam Ahead), never more than a quarter of the memory above 6 GB, and less when Windows has little free memory. Graphics cards also need room in their own memory.
- Only two things are a reason to move: too slow or too much memory, on average over 5 minutes and with at least 20 runs. For the memory it takes the middle one of the readings of these 5 minutes, so a peak of a few seconds moves nothing. The agent compares all combinations of checked devices. It takes the one nearest to the top of the order that needs at most 90 % of every limit, or one that is at least 20 % better if none fits. Then it names the first single move that does not make anything worse on the way.
- Too much memory alone never moves a model from the NPU to a graphics card.
- The memory limit comes before speed. A move over the limit is never planned. When the worker is over the limit, a model moves to a place that fits, also if that is slower, without the 10 minutes between two moves and outside the 6 moves a day. The memory that a move really took is remembered until the program ends. A processor copy that was never measured counts as giving back nothing.
- A model goes back up the order after 30 minutes with room (at most 70 % after the move). The wait doubles each time the planner itself moved the model away from that device in the last 24 hours. Moves for a switch-off or another program do not count, here and in the limit of 6 moves. There are at least 10 minutes between two moves and at most 6 moves in 24 hours. On a PC where no place was ever saved, the first move of a model comes right after its check passed, without these waits.
- A device that another program uses, that is blocked or that has no passed check is never a target. If such a check could help, the agent asks for it: first the model on its present device, so that both times come from the same test pages, then the other devices in the order. If the present device is too busy for its check, text recognition is planned with twice the time of the test pages, and names and speech stay where they are.
- The edition of a model, Lite and the image detail are never changed.

Each decision is one line in the log that starts with `placement:`, with the reason, the best place for each model, the use now and after, and the checks that are missing. The command `performance models`, which only the window program may send, returns the same under `plan`, with the last 50 moves that were really made. The plan is kept in memory only; the measured times, the check results and the last places of the models are in `cache\live-hw.json`. At the next start the models begin at those places if the check is still valid. The edition stays the user's choice.

**When the PC is too small for the models.** If text recognition, search or speech was too slow for 24 hours of use, or the models did not fit into the memory limit for 30 minutes, the window shows a banner that can be closed, and Windows one notification (`hardware`). The banner offers the Lite text recognition or the settings page. The same message comes again after 7 days at the earliest. BetterRecall never changes the model or a quality value by itself.

**A move.** The worker does not restart for a move.

1. The agent sends the new placement with the precision and the runtime of the checked result. No move starts while a replay is saved, while Panic is on, or for the search model within 15 seconds of a search.
2. The worker loads the model on the new device from its compiled copy, on a thread of its own. The old copy keeps working. With little free memory the old copy goes first, and requests wait for the new one.
3. The new copy must be the same version of the model with the wanted precision, and must pass the built-in test on the new device.
4. The two are swapped between two requests, and the old copy is released.
5. The agent counts the move only when the worker reports it as done.

If a step fails, the old copy stays, or is loaded again, or the processor takes over when the old device is gone. The new device is then blocked for this model for 6 hours, and for 24 hours after the next failure. The same happens when the worker crashes during the move or when nothing is reported for 10 minutes, without the time the PC sleeps.

After a model leaves Intel graphics under OpenVINO, the worker restarts in the next moment without a request, with the same placement. This restart never holds a request back.

When another program uses a graphics card (`governance.gpuYield`), the models leave that card with a move instead of a restart: to the NPU if they passed the check there, else to the processor. If a program asked for the graphics card by command, all cards are left, and after 30 seconds the worker restarts if a model is still there. All models that left go back when the card is free, unless the device was switched off or blocked in the meantime.

**AMD graphics.** `inference.amdMode` decides whether a model may run on an AMD card. While AMD is not allowed, no part of the worker offers an AMD card, not even its own first choice.

| `inference.amdMode` | AMD cards |
|---|---|
| `auto` | Used only if every real graphics adapter of the PC is from AMD. Virtual, software and Microsoft adapters do not count. The list must stay the same for 10 minutes, and an empty list changes nothing. A fault can turn AMD off. |
| `on` | Used. A fault blocks only the model that had it, and the switch stays on. |
| `off` | Never used, and no model is checked there. |

Cards run with DirectML, which is part of BetterRecall. The AMD packages of Windows ML are a separate choice: they are used and downloaded only with `on` and the consent `inference.amdPackages`. The old key `inference.amdExperimental` is read once: on becomes `on` with the consent, off becomes `auto`.

A model gets a place on an AMD card only after its check there. What counts as a fault:

| What happened | When it counts |
|---|---|
| Wrong answer in a check or in the built-in test, or a result that is not a number | at once; a result that is not a number is never saved |
| The model fails twice in a row, or runs on another device than asked | at once |
| The worker or a check crashed, or the card was reset by Windows | at once if no other device ran a model, else the second time within a day |
| The model does not load | the second time within 7 days |
| No answer | the second time within a day |
| The card has too little memory | never; the model rests for 6 hours |

In automatic mode, one wrong answer, crash or reset, or faults of two models, turn AMD off for all models. One model that does not run is only blocked itself. The agent knows which model caused a crash from a small shared memory block, in which the worker notes the model and the device before each load and each run. After a crash the model goes to the processor before the worker starts again.

The fault is written to `cache\live-hw.json` at once, with a copy in `amd-faults.json` next to the settings. The window shows a banner that can be closed, and Windows one notification per fault. A closed banner stays closed after a restart. The agent tries AMD again after a new graphics driver or runtime, at most once in 7 days and no more after three versions with a fault. The command `notice retry amd`, which only the window program may send, forgets the faults and tries at once.

In automatic mode the worker makes no choice of its own: a model without a place from the agent runs on the processor. If a model fails on a card or NPU of another maker, it rests from that device for 6 hours. A change of settings removes only the places it concerns, for example `ocr.device` those of text recognition and names.

In a debug build `BR_ADAPTERS` limits the graphics makers the agent sees, for example `1002` for AMD only, and hides the NPU unless `npu` is in the list. Release builds ignore it.

**Memory limit.** There is one limit, sent by the agent. The worker does not unload models to stay under its own budget. It unloads the model that was not used for the longest time only when Windows has less than 8 % of the memory free (at least 1 GB), three checks in a row.

What counts is the memory of the PC, measured per device with the counters of Windows while a model was loaded:

| Device | What Windows shows | Counted |
|---|---|---|
| NPU | 819 MB private and 851 MB shared device memory; the memory in use by Windows rose by both | both |
| Integrated graphics (OpenVINO and DirectML) | 2,648 MB private, of that 1,995 MB shared device memory; the memory in use rose by the private part only | private only |
| Graphics card (DirectML) | 3,390 MB private, of that 2,541 MB in the memory of the card; the memory of the PC rose by about 800 MB | private without the memory of the card |

A model that leaves a device frees what its check measured. Without a check of that device, 70 % of the smallest known need of the model is counted.

**Work done again.** When a device gave a wrong answer in the built-in test, the work done there since its last good test is in doubt. The agent puts these screens in a list in the database, so a restart does not lose it.

- Text recognition or names: the picture is read again, private data is masked again in the picture, the text and the title.
- Filter: the picture is checked again. A screen that the filter would now drop stays visible to the user.
- Search: the search data is made again, and the filter part of the search model checks the picture again.
- Speech: nothing, because the sound is not kept.

These screens stay visible in the app and are never deleted because of the test. Until they are done, connected apps and the AI features do not get them. A screen that the filter would now drop is never given to them again. The time of the AI work of each screen is kept for 8 days, so an old screen that was indexed late is found as well. New screens go first, so on a busy PC with slow text recognition the second reading waits until there is a gap.

**Editions.** Full needs Windows 11. Lite runs on weaker PCs and on Windows 10 from build 19041. Lite has no replays, no speech, no image search, no name redaction and no image tools for AI clients. The worker may use about 2,200 MB for models in Full and 600 MB in Lite.

**Stop.** Quitting is limited to about 10 seconds. At sign-out the agent has less time and saves only what is needed. The panic, lock and pause keys work until the end.

## Features

### Agent process

| Feature | Code entry point | Notes |
|---|---|---|
| Agent start | `rust/crates/br-agent/src/lib.rs`, `run_with_args` | Start options: `--no-autostart`, `--unregister`, `--from-setup` and the `--selftest-*` tests. Runs the integrity check first. A development build refuses the normal data folder. |
| Setup mutex gate | `rust/crates/br-agent/src/lib.rs`, `setup_gate` | The agent exits with code 4 while Setup runs. With `--from-setup` it waits up to 7 minutes instead. |
| Second-instance routing | `rust/crates/br-agent/src/lib.rs`, `second_instance_action` | A second start without options shows the search window of the running copy. There is never a second agent for one data folder. |
| Agent host coordinator | `rust/crates/br-agent/src/host/agent_host.rs`, `AgentHost::run` | Connects capture, audio, replay, the scheduler, re-indexing, the pipes, the tray icon, the updater and OS Integrity. |
| First-run UI auto-open | `rust/crates/br-agent/src/host/agent_host.rs`, `ui_due_at_start` | Opens Home when `ui.startMinimized` is off, before consent, and after an upgrade by Setup. |
| UI tether job | `rust/crates/br-agent/src/host/ui_tether.rs`, `UiTether::attach` | A Windows job object ties the window program to the agent. When the user quits the window program, the agent ends too. |
| Side windows | `rust/crates/br-agent/src/host/ui_tether.rs`, `SideWindows` | New in 0.8.0. The approval, "program asks often" and screenshot windows are recognised by their command line and are not treated as the main window. They end with the agent. |
| UI restart after crash | `rust/crates/br-agent/src/host/ui_tether.rs`, `ui_end_action` | After a crash the window starts again once, hidden and locked. A second crash within 10 minutes ends the agent. No pipe connection within 60 seconds counts as a crash. |
| Autostart registration | `rust/crates/br-agent/src/host/shell.rs`, `StartupRegistration::register` | Writes the `Run` value of the current user. Only an installed copy with the normal data folder does this. |
| UI launcher activation | `rust/crates/br-agent/src/host/shell.rs`, `UiLauncher::show_launcher` | Shows the search window through a named event, or starts the verified window program. |
| Restart at end of quit | `rust/crates/br-agent/src/lib.rs`, `LastStep` | New in 0.8.0. The new agent waits up to 15 seconds for the old one and takes over the panic, lock and pause keys early. |
| Logoff shutdown | `rust/crates/br-agent/src/host/agent_host/stop.rs`, `AgentHost::end_session_shutdown` | At sign-out the agent stops the writers side by side, saves transcripts that wait, and writes the database log back, within the time Windows gives. |
| Hardware capability probe | `rust/crates/br-agent/src/host/hardware_probe.rs`, `HardwareProbe::collect` | Finds the processor, memory, battery, graphics cards, AI accelerator and screens. |
| Laptop power mode switch | `rust/crates/br-agent/src/host/laptop_power.rs`, `LaptopPower::tick` | Chooses the preset and the allowed accelerators when the power source changes. |

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Resource governance | `rust/crates/br-agent/src/scheduling/governance.rs`, `Governance::decide` | Background work waits on battery, in full screen and above the limits `governance.deferCpuPercent` and `governance.deferGpuPercent`. |
| GPU load probe | `rust/crates/br-agent/src/scheduling/governance.rs`, `busiest_engine_percent` | Reads the busiest graphics engine of all cards without BetterRecall's own load. |
| Model run times | `rust/crates/br-agent/src/worker/measure.rs`, `Measure::calculate` | The file is handled by `rust/crates/br-agent/src/worker/run_figures.rs`, `RunFigures`. |
| Checks of a model on a device | `rust/crates/br-agent/src/worker/device_check.rs`, `run_check` | Started by `rust/crates/br-agent/src/host/agent_host/checking.rs`. The test pages and the comparison are in `rust/crates/br-worker/src/checks.rs`, the test after a load is `load_tested` in `rust/crates/br-worker/src/engine/real/checks.rs`. |
| Best place for each model | `rust/crates/br-agent/src/worker/planner.rs`, `Planner::decide` | Gets the devices, limits and figures from `rust/crates/br-agent/src/host/agent_host/measuring.rs`, `plan_places`. |
| AMD graphics allowed or not | `rust/crates/br-agent/src/worker/amd_gate.rs`, `AmdGate` | The agent acts on it in `rust/crates/br-agent/src/host/agent_host/amd.rs`, `amd_tick`. The worker keeps to it in `rust/crates/br-worker/src/inference/card_watch.rs`. |
| Move of a model | `rust/crates/br-agent/src/host/agent_host/moving.rs`, `start_planned_move` | The agent follows the move in `rust/crates/br-agent/src/worker/placement_book.rs`, `PlacementBook::start_move`. The worker does it in `rust/crates/br-worker/src/engine/real/moving.rs`, `run_moves`. |
| Notice that the PC is too small | `rust/crates/br-agent/src/worker/shortage.rs`, `ShortTime` | Counts the time in use. Ends when the models fit again. |
| Work of a faulty device done again | `rust/crates/br-core/src/store/encrypted_store/redo.rs`, `EncryptedStore::queue_redo` | Filled by `redo_doubtful_work` in `moving.rs` of the agent. Read again by `rust/crates/br-agent/src/scheduling/reindex/redo.rs`, checked again by the embedding scheduler. |
| External GPU AI & game scanner | `rust/crates/br-agent/src/scheduling/gpu_apps.rs`, `GpuApps::scan` | Finds other AI programs and games that use the graphics card. |
| GPU yield coordinator | `rust/crates/br-agent/src/host/gpu_yield.rs`, `GpuYield::tick` | `governance.gpuYield`: moves the models off the graphics card or pauses indexing while another program needs it. A full-screen program counts as a game, also when a helper process of the same name draws for it (browsers): 40 % graphics use or more and no video decoding. See [add-ons](addons.md). |
| Worker supervisor & liveness | `rust/crates/br-agent/src/worker/worker_supervisor.rs`, `WorkerSupervisor::ensure` | Starts one worker, watches it (90 seconds without a sign of life ends it) and waits longer after each crash. A damaged file (exit code 86) stops new starts. |
| Old worker exit before next start | `rust/crates/br-agent/src/worker/worker_supervisor.rs`, `WorkerSupervisor::wait_for_retired` | A new worker starts only after the old one has ended. After 5 seconds the old one is ended by force. |
| Per-lane worker liveness & crash blame | `rust/crates/br-agent/src/worker/worker_connection.rs`, `WorkerConnection::oldest` | Knows for each lane which job runs, so that only the job that caused a crash is blamed. |
| Worker lanes flag | `rust/crates/br-agent/src/worker/worker_client.rs`, `WorkerClient::worker_lanes` | The worker reports how many jobs it can run side by side. |
| Worker restart on settings change | `rust/crates/br-agent/src/worker/worker_supervisor.rs`, `WorkerSupervisor::request_restart_drain` | After a change of a model setting, new jobs wait, running ones finish (up to 10 seconds) and the worker restarts. |
| Worker 5-lane write gate | `rust/crates/br-agent/src/worker/worker_connection.rs`, `WorkerConnection::new` | Jobs go to the worker in 5 orders of urgency: search, current screen, replay sample, normal, backlog. |
| Worker client & screen-reads-first | `rust/crates/br-agent/src/worker/worker_client.rs`, `ScreenReadsFirst::read` | The text of the current screen is read before speech is transcribed. |
| Worker kill-on-close job | `rust/crates/br-agent/src/worker/kill_on_close_job.rs`, `KillOnCloseJob::assign` | If the agent ends, Windows ends the worker too. |
| Helper for the first compile | `rust/crates/br-agent/src/worker/prepare_helper.rs`, `PrepareRequest::watch` | New in 0.8.0. When no saved choice fits the models and drivers, the worker asks the agent through a named event. The agent runs the worker program once with `--prepare-models`: it tests the devices, compiles the models, saves the choice and the compiled copies, and ends. The worker then loads the saved copies, so it never holds the memory of that work. Text recognition runs in the worker meanwhile. The helper ends with the worker, after 10 minutes at the latest. If it fails, the worker does the work itself. |
| Worker settings stdin diff | `rust/crates/br-agent/src/worker/worker_settings_diff.rs`, `WorkerSettingsDiff::changed` | Sends 33 settings and the performance limits to the worker when it starts. It restarts when one of them changes. |
| VC++ runtime probe | `rust/crates/br-agent/src/worker/vc_runtime.rs`, `VcRuntime::probe` | Checks the Visual C++ files before the worker starts. Raises `vc-runtime-missing`. |

### Models, updates and approvals in the agent

| Feature | Code entry point | Notes |
|---|---|---|
| Benchmark files removed (0.8.0) | `rust/crates/br-agent/src/host/models.rs`, `remove_benchmark_files` | The benchmark was removed in 0.8.0. At the start the agent deletes its result files in `cache\`, by exact name. |

### Worker process

| Feature | Code entry point | Notes |
|---|---|---|
| Worker entry | `rust/crates/br-worker/src/lib.rs`, `run` | Checks its own files, then serves the agent. |
| Stdin settings parser | `rust/crates/br-worker/src/hosting/settings.rs`, `WorkerSettings::read_agent_input` | Reads its settings from the agent through standard input. Invalid input ends it with code 2. |
| Binary pipe loop & keepalives | `rust/crates/br-worker/src/protocol/worker_loop.rs`, `WorkerLoop::run` | Three lanes run side by side: text recognition, search and filter models, speech. Other jobs wait until the lanes are free. A sign of life goes out every 20 seconds. |
| Agent pipe verification | `rust/crates/br-worker/src/protocol/agent_pipe.rs`, `AgentPipe::verify_server` | The worker checks that the pipe belongs to the agent in its own install folder. |
| Operation router | `rust/crates/br-worker/src/protocol/handler.rs`, `RequestHandler::handle` | Sends each request to the right function: greeting, embeddings, filter, speech, text recognition, placement, end. |
| Worker fallback resend | `rust/crates/br-worker/src/protocol/handler.rs`, `RequestHandler::attach_fallbacks` | Reports parts that run on a fallback. A lost report is sent again. |
| Process hardening | `rust/crates/br-worker/src/hosting/hardening.rs`, `ProcessHardening::apply` | Runs in efficiency mode with low memory priority. Since 0.8.0 failed protections are reported to the agent. |
| Hybrid CPU topology & threads | `rust/crates/br-worker/src/hosting/cpu_topology.rs`, `CpuTopology::resolve_threads` | `inference.cpuThreads`, else the measured number, else the efficiency cores. |
| Laptop power watcher | `rust/crates/br-worker/src/hosting/power.rs`, `PowerWatch::plan` | Moves models to another device when the power source changes. |
| Memory priority, trim & probes | `rust/crates/br-worker/src/memory.rs`, `MemProbe::start` | Measures the memory of each model and gives unused memory back. |
| LRU model residency | `rust/crates/br-worker/src/engine/residency.rs`, `Residency::make_room_except` | `inference.residencyEnabled`, off by default: unloads the model that was not used for the longest time. |

### Core and database

| Feature | Code entry point | Notes |
|---|---|---|
| Cancellation timer thread | `rust/crates/br-core/src/cancel.rs`, `CancelSource::with_timeout` | One shared timer thread for all time limits. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| Worker exec lanes | `rust/crates/br-contracts/src/worker_lanes.rs`, `ExecLane::of` | Says which jobs may run side by side. |
| Side window flags & process command line | `rust/crates/br-contracts/src/process_args.rs`, `is_side_window` | New in 0.8.0. The list of start options of side windows. |
| Worker fallback contract | `rust/crates/br-contracts/src/models.rs`, `WorkerFallbacks` | The form in which the worker reports fallbacks. |
| Presets of Performance and Quality Limit | `rust/crates/br-contracts/src/performance.rs`, `apply` | Six modes set 18 keys and the internal limits. `performance.batteryMode` applies on battery. |
| Editions | `rust/crates/br-contracts/src/edition.rs`, `effective_settings` | `inference.edition`: Full or Lite. Lite has no replay, no speech, no image search, no name redaction and no image tools. |
| Performance.mode | `rust/crates/br-contracts/src/settings.rs`, `PerformanceSettings.mode` | `throttled`, `low`, `normal`, `high`, `highest`, `fullSteam`. |
| Inference.residencyEnabled | `rust/crates/br-contracts/src/settings.rs`, `InferenceSettings.residency_enabled` | Off by default. |
| Governance.gpuYield | `rust/crates/br-contracts/src/settings.rs`, `GovernanceSettings.gpu_yield` | `cpu`, `pause` or `off`. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|

## Settings

See `inference.*`, `governance.*` and `performance.*` in [settings](settings.md).

## Known limits

- One worker serves all models. On a slow PC the backlog can grow faster than it is worked off. A banner says so.
- AMD accelerators (NPU, Windows ML) are experimental and not tested on real hardware. AMD graphics with DirectML were tested on one card, a Radeon RX 6600.
- While Setup exchanges the program files, no agent runs, so the global shortcuts do nothing.
