# BetterRecall 0.4.5-beta: changelog

Covers `v045` on top of 0.4.4-beta.hotfix3 (`35b92d8`).

Status is "fixed" unless an entry says otherwise. Plan: [v0.4.5-plan.md](../v0.4.5-plan.md); OCR details: [v0.4.5-vi-ocr-plan.md](../v0.4.5-vi-ocr-plan.md).

## From 0.4.4-beta.hotfix3 (never released on its own)

- **Windows Hello prompt behind BetterRecall** and **"Replay cannot check screen text" during Unlock**: see [CHANGELOG-0.4.4-beta.hotfix3.md](CHANGELOG-0.4.4-beta.hotfix3.md).

## OCR

- **All text recognisers installed (user decision D1)**. Every install keeps all OCR recognisers (main, Cyrillic, Korean, Arabic, Devanagari, Thai, Greek, Tamil, Telugu). The agent no longer deletes the scripts no read used after a benchmark, and Setup selects again the ones 0.4.3 to 0.4.4 deleted, so an upgrade downloads them.
- **Russian and other scripts read as punctuation (main PC test, D2)**. Symptom: "Россия, Москва: погода сегодня" was read as `, :` at 0.89 confidence; Ukrainian and Greek lost their letters too. Cause: the main recogniser drops characters its dictionary lacks, and confidence is the mean over the characters it kept, so the read stayed above the 0.85 retry line and the script recognisers were never asked (and were only loaded for profile languages). Fix: every installed recogniser takes part, by the rules in the next entry. Recognisers after the first load on first use and are freed after 10 minutes unused; a good read never loads them.
- **Other scripts read right on the first read (sandbox check, route fix)**. Symptom in the 0.4.5 sandbox check: Russian read as Latin look-alikes ("Poccna, MockBa") or as `,  ?`, Korean as Greek capitals, Arabic as Devanagari; the right recogniser won only on the second or third read. Cause: the first passing read of a weak box was kept (a Greek or Devanagari recogniser reading Korean or Arabic as its own script passes), at most 3 recognisers were tried per box, and Latin look-alikes and low-confidence garbage from Thai, Tamil or Telugu did not count as weak. Fix, measured on rendered lines in 9 scripts:
  - A box is **foreign-looking** when its first read has letters of another script, fewer than 0.6 non-space characters per unit of width/height (boxes at least 2.5 times wider than tall; correct reads measure 1.2 or more), Latin look-alikes of Cyrillic ("MockBa"), confidence under 0.75 on a box at least twice as wide as tall, or nothing read from a box at least 1.5 times as wide as tall. Such a box is read by every recogniser; the best read **in that recogniser's own script** that beats main wins, and the winner then reads the other weak boxes in one batch. At most 3 boxes are explored per read; a box explored without a winner is left alone for 30 reads.
  - Other weak boxes (confidence under 0.85, digits only) are retried only by the last 3 winners.
  - A script recogniser's read replaces main's only when at least 60% of its letters are in its own script, so a Cyrillic recogniser reading an English line never wins.
  - When main runs on an NPU or GPU, the script recognisers run on the CPU: on the NPU each compiled for 6 s per recogniser and width (52 s for a first Russian page); on the CPU all 8 load in 0.6 s.
  - Host check with the real models (NPU main): Russian, Ukrainian, Greek, Korean, Arabic and a mixed English/Russian page read right on the first read, 0.1-0.2 s per page after the first; English pages unchanged (0.09 s). Arabic keeps small misreads of its own recogniser.
- **Laptop mode and languages Windows OCR lacks**. With Vietnamese (or another language Windows OCR has no pack for, but PaddleOCR reads) among the OCR languages, the power-limited laptop mode keeps PaddleOCR instead of switching to Windows OCR.
- **Manifest field `replacesMain`** for a recogniser whose dictionary holds all of main's (the Vietnamese one): it reads first and main is not loaded.

## Languages

- **BetterRecall in 10 languages**. English, Japanese, Korean, German, Simplified Chinese, Spanish, French, Brazilian Portuguese, Vietnamese and Russian. New setting `ui.language` (Settings > Appearance > Language, and on the first onboarding page): "Same as Windows" (`auto`, the default) follows the Windows display language; Traditional Chinese and other languages stay English. Changing it redraws every window at once. Dates, times and numbers follow the Windows Regional Format (Settings > Time & language > Language & region) whatever the language. Keyboard shortcuts and key names stay the same. The installer stays in English.
- **Fonts**: Japanese, Chinese and Korean text uses Yu Gothic UI, Microsoft YaHei UI and Malgun Gothic as fallbacks (in that order for Japanese, the language's own first otherwise), in every window and in text measuring; Indic, Thai and symbol fonts follow.
- **Fixed-width layout**: panels, columns, dialogs and the navigation pane keep their widths; longer translations end with "…" (buttons, nav items, column headers, tile labels) or wrap (descriptions, button rows).
- Translations are kept in `rust/crates/br-ui/locales/<code>.json`, keyed by the English text; `Scripts/i18n_catalog.py` extracts keys and checks every catalog (placeholders, line breaks, missing keys).

## Inference

- **CPU threads**. New setting `inference.cpuThreads` (Settings > Inference > "CPU threads for background AI"): Auto (0, the default) or a fixed count from 1 up to the PC's logical processors (at most 64). A fixed count applies on any CPU and covers image and text embedding, PaddleOCR, the NSFW gate and Whisper on the CPU. On a hybrid CPU, a fixed count above the number of efficiency cores also lets OpenVINO use the performance cores. Auto keeps the 0.4.4-beta.hotfix1 rule on hybrid CPUs (every efficiency core). On CPUs without efficiency cores, Auto now uses the benchmark's pick: the benchmark times CPU embedding at 2, 4, half and all but one of the logical processors and keeps the fewest threads within 10% of the fastest, at most half the logical processors. Before a benchmark, Auto uses a quarter of the logical processors, at least 2, as before. The pick is stored in `cache\cpu-threads.json` for the worker and in the benchmark report (`cpuThreads`). The worker logs `cpu threads: N (setting|auto-hybrid|auto-bench|auto-default)` after its `cpu:` line. Changing the setting restarts the worker.

## Settings and navigation

- **Settings in sections (user feedback: "way too cluttered")**. The Settings group list shows 8 headings, General, Capture, Privacy and security, Search and recognition, AI and integrations, Performance, Diagnostics, and Help and about, each with a chevron that folds its groups away. All are open on a new install; folded sections are kept in the new UI setting `ui.settingsCollapsed` and stay folded after a restart. Opening a group in a folded section (a link from Home or onboarding, `--page settings:<group>`) unfolds that section for the session; a folded section that holds the open page shows the selection bar on its heading. Narrow windows keep the flat tab strip, in the same order.
- **Groups split and merged**:
  - Privacy is split into Privacy (excluded apps and windows, private windows, history), Redaction (the eight "Hide ..." switches) and Explicit images (the filter and its detector, threshold and device).
  - Retention moves into Storage, shown as "Storage and retention". The old link `settings:retention` opens it.
  - Performance is renamed "Power and load".
  - In BetterRecall Lite, the "Not in BetterRecall Lite" banner now sits at the top of Explicit images.
- **Diagnostics section**: Logs, Benchmark and Audit log. The Logs page holds the Log level setting and the Diagnostics card (Export logs, Copy diagnostics), which moves there from About.
- **Shortcuts and Audit log move into Settings**: the main navigation keeps Home, Timeline, Ask, Replays, Danger zone and MCP. Home's quick links and `--page shortcuts|audit` still open both pages, now inside Settings.
- **Danger zone date and time pickers (user report: "it doesn't allow me to change to custom time, per click +1 hr")**. Export captures and Delete a time range had buttons that moved the date one day, the hour one hour and the minute 15 minutes per click. They are now the Windows controls: the date opens a month calendar under the box (the same CalendarDatePicker the timeline uses, date in the Regional Format), and the time opens a TimePicker flyout with hour and minute columns (any minute, AM/PM column when the Regional Format uses a 12-hour clock) and Accept / Dismiss buttons; clicking outside or Escape dismisses. One flyout is open at a time.
- **Log level defaults to Error** (was Information) on new installs and after Reset. Existing installs keep their saved level.
- **Card text ran past its card (MCP page)**. Symptom: after opening Tools or Approvals, a description such as the one under "Full-size images" sometimes stayed on one line and ran under the switch and off the card; about half the times. Cause: in gpui-ce 0.3.0, the text element paints the layout from its last measure call; Taffy answered the final wrapped size from its cache while a later unbounded size probe measured the text again unwrapped. Fix: gpui-ce is vendored in `rust/vendor/gpui-ce` with a patch (`PATCHES.md`): the last layout measured at a definite width is kept and painted when the stored one is an unwrapped probe wider than its box. The fix applies to all text in the app.

## Security

Plan: [v0.4.5-pqc-plan.md](../v0.4.5-pqc-plan.md).

- **TPM data key sealed in the TPM**. With TPM protection, the data key is now a sealed object under the Windows storage root key (SHA-256, AES-128-CFB parent), so the key file opens only on this PC's TPM. Before, the key was wrapped with an RSA-2048 TPM key (OAEP with SHA-1), which a quantum computer could open from the key file alone. Existing installs re-seal on their next unlock; the old RSA key is deleted only after the sealed file is written and reads back. If sealing fails (an old or busy TPM), the RSA wrap stays as before. Passphrase (Argon2id + AES-256-GCM) and DPAPI modes, store.db (SQLCipher, 256-bit key) and replay encryption (AES-256-GCM) are unchanged: symmetric 256-bit keys already hold against quantum attacks.
- **Hybrid release signatures (ECDSA P-256 + ML-DSA-65)**. Installer, integrity and update signatures from 0.4.5 on carry an ML-DSA-65 (FIPS 204) signature next to the ECDSA one, and the app needs both. The trust chain for this is published as `trust-pq-N` next to the classical `trust-N`; 0.4.4 and older keep reading the classical files and `update.sig.json`, so they can still update to 0.4.5. Signing tools: `br-sign pq-keygen`, `trust init --pq`, `update --classic-trust`; `release_keys.py ceremony --pq` adds the ML-DSA halves to the existing keys. Details: [key-trust.md](../key-trust.md).

## Checked

- OCR: unit tests for the coverage rule, script hints, retry order, recogniser order with `replacesMain`, the Windows-OCR language rule and Setup's selection; worker tests with a mock backend: a wide box main reads as one character is read by the second recogniser, which loads once; good reads never load it. The agent test for pruning now keeps OCR scripts.

- Languages: unit tests that every catalog parses, has every extracted key with the same placeholders and line breaks, Russian plural forms, placeholder fill, and en-US fallbacks for Regional Format dates, times and numbers; br-ui 164 tests and clippy clean. Sweep fixes: placeholders follow a language change, audit times keep seconds, copied diagnostics stay English, download sizes use the Regional Format decimal mark.
- Languages, sandbox screenshots (mock UI, 10 languages x 11 pages: onboarding page 1 and What's new, home, Settings Appearance and Capture, timeline, replays, danger zone, benchmark, MCP, search): no overlaps or cut panels, CJK fonts render, English buttons keep their full text. Found and fixed: 12 strings (timeline pause banner, Security password texts) were never sent to translation because the key extractor stopped at the first test module; two filter placeholders were cut off.
- OCR route fix: real recognisers on rendered pages (Russian, Ukrainian, Greek, Korean, Arabic, mixed, numbers after Russian); right on the first read, later reads 0.07 to 0.19 s.

- Unit tests for the setting (defaults, validation, worker hand-off), the thread rule and the pick (candidates, 10% rule, cap, ties), the benchmark step order, the `benchThreads` worker op and its client.
- Real benchmark on a uniform CPU: pending (not run on the build PC).
- Settings card look: pending (UI not started on the build PC).

- TPM sealing: unit tests for the TPM command encoding and parsing, a fake TPM for seal, unseal, re-seal of RSA files, fallback and tamper; the real TPM on the build PC sealed and unsealed as a standard user (Create 140 ms, Load 234 ms, Unseal 200 ms) and refused a tampered blob.
- Hybrid signatures: br-trust chain tests (format-2 chains, a missing or wrong ML-DSA half fails, no format change within a chain), br-integrity, br-agent update tests (a hybrid build fetches `trust-pq-N` and `update.pq.sig.json`), br-installer and br-core; br-sign end to end with the real binary (keys, hybrid trust, manifest, `key-check`, `update` writing both signature files). `release_keys.py` rehearsed on a throwaway vault: new vault with both chains, `ceremony --pq` on a classical vault, rerun refused, `sign` passes both chains to the build. Pending: the real key ceremony and a signed build (the maintainer).

## Known

- The approval prompt for MCP actions (the agent's own window) stays English: the agent does not know the UI language yet.
