# Search and timeline

Search finds captures by words and by meaning, and the timeline shows them by time.

## What it does

A shortcut (Win+Shift+J by default) opens the search window. If the history is locked, it starts the unlock at once. The user types words or describes what was on the screen. Results can be limited by time, app, site and kind: screen, sound or replay. The timeline shows a day as a grid with hours, filters and gaps where capture was paused. A capture can be opened in full size, copied, saved, described by AI or deleted.

## How it works

**Index.** Every new capture gets a search vector from the worker. New captures come first, then the backlog. The capture becomes visible after the explicit-image filter has passed it. Without a model the capture is still found by its words.

**Search.** Two searches run side by side:

1. Words: SQLite's full-text index over text, title and app. Languages without spaces are searched by character. The last word counts as a beginning.
2. Meaning: the words become a vector. A short form of all vectors is in memory, and the best 400 are compared exactly.

The two lists are merged by rank. Hits without a matching word and with low similarity (`index.weakMatchBelow`) are marked as weak. If the search model is not ready after 3 or 4 seconds, the answer has word hits only and the search window asks again.

**After a change of the search model** old and new vectors do not fit together. The Home page offers "Update older captures". In 0.8.0 the number of the model generation is stored with the history, so an older program does not mix them.

**Deleted captures** disappear at once from all open views.

## Features

### Scheduling and link to the worker

| Feature | Code entry point | Notes |
|---|---|---|
| Embedding job scheduler | `rust/crates/br-agent/src/scheduling/embedding_scheduler.rs`, `EmbeddingScheduler::start` | Works through new captures first, then the backlog. Handles retries, captures that crash a model, and store errors. The explicit-image filter checks only screens that are still hidden. |
| Given-up capture check | `rust/crates/br-agent/src/scheduling/embedding_scheduler.rs`, `EmbeddingScheduler::give_up` | After too many failures only the explicit-image filter runs. A passed screen becomes visible without a search vector. |
| Set-aside capture retry | `rust/crates/br-agent/src/scheduling/embedding_scheduler.rs`, `EmbeddingScheduler::aside_due_now` | A screen that could not be checked stays hidden and is tried again: at start, after a model change, then after 1 hour up to 24 hours. |
| Model-update reindex runner | `rust/crates/br-agent/src/scheduling/reindex.rs`, `ReindexRunner::start_reindex` | "Update older captures" after a model change. Shows the rate and the time left. |

### Core and database

| Feature | Code entry point | Notes |
|---|---|---|
| Index version of the search model | `rust/crates/br-core/src/store/index_version.rs`, `EncryptedStore::ensure_own_space` | New in 0.8.0. A number for the generation of the search model. It only goes up. An older version refuses a newer index and does not write to it. |
| Vector side index | `rust/crates/br-core/src/store/side_index.rs`, `EncryptedStore::check_migration_space` | New in 0.8.0. Side tables for vectors, so opening and counting need no full scan. |
| Hybrid FTS5 & vector search | `rust/crates/br-core/src/store/encrypted_store/find.rs`, `EncryptedStore::search` | Combines word search and vector search. Filters for time, app, site and kind work inside the search. Languages without spaces are searched by character. |
| Binary sign-bit vector index | `rust/crates/br-core/src/store/vector_index.rs`, `BinaryVectorIndex::new` | Short form of all vectors in memory for a first fast pass. The best ones are compared exactly. |
| Timeline & neighbor queries | `rust/crates/br-core/src/store/encrypted_store/reads.rs`, `EncryptedStore::timeline` | Newest first, up to 5,000 rows per request. |
| Facets & search history | `rust/crates/br-core/src/store/encrypted_store/find.rs`, `EncryptedStore::facets` | The 30 most used apps and sites as filters. The search history is encrypted (`privacy.searchHistory`). |
| Capture pause span log | `rust/crates/br-core/src/store/pause_spans.rs`, `EncryptedStore::add_pause_span` | Stores when capture was paused. The timeline shows these gaps. |

### Shared security rules

| Feature | Code entry point | Notes |
|---|---|---|
| Local time ranges | `rust/crates/br-contracts/src/local_time.rs`, `local_range_start` | Handles days with a clock change. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| Warm search launcher | `rust/crates/br-ui/src/views/launcher.rs`, `LauncherView::new` | The search window. A second press of the shortcut hides it. Searches 120 ms after the last key. |
| Windowed Timeline | `rust/crates/br-ui/src/views/timeline.rs`, `TimelineView::new` | Shows up to 50,000 captures per day, with hours, filters and pauses. |
| Full-window capture viewer | `rust/crates/br-ui/src/views/viewer.rs`, `render_capture_viewer` | One capture in full size with its text and details. |
| Selecting text on the picture (0.8.0) | `rust/crates/br-ui/src/views/text_pick.rs`, `TextPage`, `TextPick` | Uses the saved places of the letters. A capture without places is read again on request ("Select text"), before all other waiting work. |
| Detail & Describe pane | `rust/crates/br-ui/src/views/detail_pane.rs`, `render_detail_pane` | Text, sound source and the function Describe beside the list. |
| Calendar capture rings | `rust/crates/br-ui/src/views/timeline.rs`, `TimelineView::load_day_counts` | New in 0.8.0. Rings in the calendar show how much was captured per day. |

## Settings

See `index.*` and `privacy.searchHistory` in [settings](settings.md).

## Known limits

- Search by meaning in Lite uses the text of a capture, not the image.
- A capture that waits for the explicit-image filter cannot be found yet.
- The timeline loads at most 50,000 captures per day.
