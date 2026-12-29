# Visual check of BetterRecall 0.8.0 (commit 148a3420)

## Summary

1. The app looks tidy and consistent, in light and dark. No page is broken. The three pages of "Inference & Performance" were left out, as asked.
2. The biggest gap is not a drawing fault: **the main window hides its main job**. Search is not in the left menu and Home has no search box.
3. Onboarding explains nine kinds of settings and never says how to search. Its last page only lists protections.
4. One text can cost a user the whole history: if the data belongs to another Windows account, the status line tells them to delete everything.
5. Warnings in Settings stand above the switch they belong to and also show when the switch is safe. They read as if they belong to the switch above, or as if the danger is real now.
6. Replays loses the time of each clip in a narrow window, also in English.
7. The hour bars on Timeline and the slider under them do not line up, and no hour is written anywhere.
8. Red is used the wrong way round in Danger zone: harmless "Panic now" is red, "Delete everything..." is grey.
9. MCP is spread over four places, and its on/off switch is the last link at the bottom of the MCP page.
10. In Setup, "Install models later" does not say that no screens are saved without text recognition.
11. The longest languages hold up well. Cut text: Replays, page titles in narrow windows, the search hint on Timeline.
12. Five pages deserve a new layout: Home, the end of onboarding, Timeline (top part), MCP, Danger zone. Layouts are at the end.
13. First, in this order: F1, F2, F3, F4 (all small), then R1 and R2.

Size: small = under an hour or two, medium = about a day of work, large = several days. These are judgements from the code layout, not measured.
Paths are below `rust/crates/`. The picture names refer to a local set of pictures that is not in the repository.

## A. Plain faults, worst first

| No. | Page and state | What a user sees | Why it is a problem | Proposal | Size | Picture | File and symbol |
|---|---|---|---|---|---|---|---|
| F1 | Home and status bar, data of another Windows account, or key missing | Status: "Paused: data key missing, delete everything in Danger zone to start over". The banner below says: sign in to the other account, or use a recovery code | The first thing they read tells them to destroy data that can still be opened. The two texts contradict each other | Short reason only: "history cannot be opened". For another account: "history belongs to another Windows account". Leave the way out to the banner. Same for the tray text | small | `key_wrong-account.png`, `key_keylost.png` | `br-ui/src/mock/types.rs` (reason `keylost`, used by the real app too); `br-agent/src/host/agent_host/status.rs` (`"keylost"`) |
| F2 | Settings: Security, Integrations, IPC and MCP, Storage, Instant replay, Search and index | The yellow warning stands above its switch. In Security, "When off, anyone who uses your signed-in session can search your history" comes right under "Hide BetterRecall windows from capture: Off" | It reads as the warning of the switch above, which really is off. It also stays when the setting is safe: "Old captures are deleted automatically" shows while "Overwrite oldest" is off, "A password is less secure than Windows Hello" while Windows Hello is chosen | Put the warning inside the card, under the switch it belongs to. Yellow only while the risky value is set; otherwise a normal grey line, "When off: ..." | medium | `set_security_dark.png`, `security_mid.png`, `set_storage_dark.png`, `replayset_bottom.png` | `br-ui/src/views/settings/pages.rs`, the `setting_warning` block; `settings/warnings.rs` |
| F3 | Instant replays, window about 660 wide | "Tuesday, 29 December 2026 12:5" and in German "Tuesday, 29 Decemt". Hard cut, no dots. In German, "not encrypted" is cut too | The time is the only thing that tells the clips apart | Below about 800: buttons on a second line, or only Play plus a "..." menu. Short date form | small | `narrow_en_replays.png`, `narrow_de_replays.png` | `br-ui/src/views/replays.rs`, clip row and its buttons |
| F4 | Timeline, bars and slider | The bars use the full width, the slider starts to the right of "Whole day". The mark for an hour is not under the bar of that hour. No hours are written | A user cannot aim at an hour | Same left and right edge for both, "00 06 12 18 24" below, "Whole day" moved to the line above | small | `tl_detail.png` | `br-ui/src/views/timeline.rs`, histogram and slider with "Whole day" |
| F5 | Home and status bar, storage limit reached | Status "Paused: storage limit", but the blue button still says "Pause" | It offers to pause what is paused, and there is no way to go on from here | While capture is held by something other than the user, make "Storage settings" (or the matching way out) the blue button and "Pause" a normal one | small | `st_storage_dark.png`, `storage_timeline.png` | `br-ui/src/mock/types.rs::pause_button_label`; `views/home.rs` |
| F6 | Search window, picture matches | Every card says "Found **zzqxv**", also for nonsense words, under "Visual matches" | It is not true: the word was not found, the picture only looks similar. Demo data exaggerates the number of hits, but the text is in the real card | For picture matches: "Looks like **zzqxv**". If there are no text matches, one line on top: "No text found. Similar pictures:" | small | `launch_none.png` | `br-ui/src/views/templates.rs::render_result_card` |
| F7 | Timeline cards | "WindowsTerminal.exe - 29/12/2026 21..." The minutes are cut, the date repeats the chosen day, and the app has its file name, while the pane beside it says "Microsoft Excel" | The useful part, the time, is the part that is cut | "Windows Terminal - 21:28": friendly name, time only | small | `main_timeline_dark.png` | `br-ui/src/views/timeline.rs`, card caption; name from `br_contracts::app_names::label` |
| F8 | Settings, audit log | The last column shows "C:\Program Files..." on every row, so all rows look the same | The page exists to say who asked | Show the file name ("claude.exe"), full path as tooltip. PID last | small | `set_audit_dark.png` | `br-ui/src/views/audit.rs`, column "Client" |
| F9 | Focus ring by keyboard | On the left menu only the top and bottom edge show, on the first item only the bottom. On the path in Settings only the right edge shows and looks like a text cursor | Keyboard users lose their place. Buttons and choices are fine | Draw the ring inside the item, or give the area room for it | small | `set_tab3.png`, `home_tab1a.png`, `set_tab.png` | `br-ui/src/fluent/nav_view.rs::render_nav_item`; `views/settings/pages.rs::render_breadcrumb` |
| F10 | Page title in Settings, narrow window or long language | "... > Speicher und Aufbewahru...", and at normal width "Privacy & Se... > MCP tools and approvals" | The name of the page itself is cut | When space is short, drop the parent first and shrink the title before cutting it | small | `narrow_de_storage.png`, `set_mcpTools_dark.png` | `br-ui/src/views/settings/pages.rs::render_breadcrumb` |
| F11 | Recall Gate off, and a rules file was changed from outside | The warning "A rules file was changed outside BetterRecall" lies greyed out behind the box "Recall Gate is off" | A security message that cannot be read or answered. To answer it, the user must first turn rules on | Keep this warning above the cover, or put it in the box | small | `st_gaterej_dark.png` | `br-ui/src/views/gate_page.rs` |
| F12 | Program question after 5 tries | "Block", "Allow for 5 minutes" and a blue "Close". Nothing says what Close does | The default button has an unknown effect | One line: "Close: nothing changes. BetterRecall asks again." | small | `ask_a1.png` | `br-ui/src/program_ask.rs`, button `program-ask-close` |
| F13 | Timeline search box, narrow or Russian | "Search everything you have seen or h" cut without dots | Looks broken | Shorter hint for narrow boxes: "Search" | small | `narrow_en_timeline.png`, `ru_timeline.png` | `br-ui/src/views/timeline.rs` |
| F14 | User guide | "User guide" twice as a big title, one under the other | Wasted space at the top | Remove the second | small | `main_help_dark.png` | `br-ui/src/views/help.rs` |
| F15 | OS Integrity with a finding | The same red message twice on one screen: on the page and as a banner whose button opens this same page | Doubled alarm, half the page is covered | Hide the banner on its own page | small | `osint_on.png` | `br-ui/src/views/shell.rs`, banners |
| F16 | Tray menu (from the code) | Always English, also in the 9 other languages. No entry for the main window | Already in the 0.8.0 plan for the language; the missing entry is new | Translate as planned. Add "Open BetterRecall" on top | small | none | `br-agent/src/host/message_window.rs`, `append(...)` |

## B. Redesign ideas, most useful first

| No. | Page and state | What a user sees | Why it is a problem | Proposal | Size | Picture | File and symbol |
|---|---|---|---|---|---|---|---|
| R1 | Home, first use | No search box. Search is one of ten equal tiles, and is missing in the left menu. Eight of the ten tiles repeat the menu, "Settings" or a switch beside them. The blue main button is "Pause" | A first-time user opens a search program and cannot tell what to do first | New layout 1. Also add "Search" to the left menu, second place | medium | `main_home_dark.png` | `views/home.rs`; `views/shell.rs`, `NAV_MENU` |
| R2 | Onboarding, last page | A list of seven protections, then Finish. The search shortcut appears nowhere. After that a donation note opens | The user ends setup without knowing how to use the app, and the first thing asked of them is money | New layout 2. Show the donation note only after some days of use | medium | `onb9_dark.png`, `onb_skip.png` | `views/onboarding.rs`; `views/donate.rs::should_auto_show` |
| R3 | MCP | Server state, "Agent pipe" and "Relay" paths come first. The switch is the last link on the page and leads to "IPC and MCP". Tools and approvals are a third page, allowed programs are at the bottom of the second | To connect Claude, a user visits three pages with three names | New layout 4 | large | `main_mcp_dark.png`, `mcp_bottom.png`, `set_ipc_dark.png` | `views/mcp.rs`; settings groups `ipc`, `mcpTools` |
| R4 | Danger zone | See summary, point 8. "Export" stands between Panic and Delete. To delete an app, the user must know and type its file name | Colours point at the wrong button, export is not a danger, file names are a guess | New layout 5 | medium | `main_danger_dark.png`, `danger_bottom.png` | `views/danger.rs` |
| R5 | Timeline, top part | Two text boxes side by side ("Search everything", "Filter by title, app or website"), three lists, a day picker, bars, a slider: about 40 % of the height before the first picture. An empty pane takes a quarter of the width | Two boxes that look alike and do different things; few pictures | New layout 3 | medium | `main_timeline_dark.png` | `views/timeline.rs` |
| R6 | Setup, "Choose Models" | "Install models later: Nothing is downloaded now." | By default no screen is saved without text recognition, so the app records nothing until a model is there | Add: "Until then BetterRecall does not save screens." Mark the preselected choice "Recommended for this PC" | small | `setup_4.png` | `br-installer/src/strings.rs`, models page |
| R7 | Setup, "System Check" on a good PC | No check result, but the choice between full and Lite | The title does not fit the page | Title "Choose edition", with one line "This PC can run the full version" | small | `setup_3.png` | `br-installer/src/strings.rs::SYSCHECK_HEADER` |
| R8 | Setup, "Ready to Install" | Three folder paths, but not the edition chosen two pages before | The summary misses the most important choice | First line: "BetterRecall (full), English" | small | `setup_5.png` | `br-installer/src/wizard/ui.rs` |
| R9 | Problem banners | Most banners sit at the bottom and cover the content; "runs without asking" sits at the top. Two red ones fill half of Home | The worst news is in the least seen place, and the place changes | All at the top under the title, worst first, one open and the rest as "1 more" | medium | `ocr_failing.png`, `st_bypass_dark.png` | `views/shell.rs`, banner stack |
| R10 | Backup, never used | The first card, "Back up now", is grey. The reason is two cards below | The order is the opposite of what to do | While nothing is set: 1 Folder, 2 Password, 3 Back up now and how often. Afterwards the order of today | small | `backup_new.png` | `views/backup_page.rs` |
| R11 | Backup, after a restore | Ten lines of small grey text beside "Go back" and "Delete the earlier history" | Things the user must do (set a password, turn rules on again) are hidden among facts | Title "Restored". Then "To do" with a button per item. The rest folded | medium | `backup_restored.png` | `views/backup_page.rs` |
| R12 | Onboarding, "Skip" | On most pages it leaves the whole guide, on the test page only the test. Both are called "Skip" | One word, two effects | "Skip setup" and "Skip the test" | small | `onb3_dark.png`, `onb8_dark.png` | `views/onboarding.rs`, `onb-skip` |
| R13 | Screen capture, Audio, Text recognition | Interval in milliseconds, monitors typed as numbers, languages typed as "en, ja". "Set by Normal" under many values. First card: "Consent given: Yes", which cannot be changed | Needs technical knowledge, and "Normal" is not explained | Seconds. Pick monitors and languages from a list. "Set by preset: Normal". Move the consent line to the end | medium | `set_capture_dark.png`, `set_audio_dark.png`, `set_ocr_dark.png` | `views/settings_schema.rs`, `ALL_SETTINGS` |
| R14 | Storage | Six limits, but not how much is used | One cannot choose a limit without the present size | First card: "32 MB used, 819 captures since 26 December, 412 GB free" with a bar | small | `set_storage_dark.png` | `views/settings/pages.rs`, group `storage` |
| R15 | Explicit images | "Sensitivity of the search-vector check: 0.80. A lower value blocks more" | More sensitivity should block more; "search vector" says nothing to a user | Three words instead: Low, Normal, High. The number under Advanced | small | `set_nsfw_dark.png` | `views/settings_schema.rs`, `NSFW_MAIN_KEYS` |
| R16 | Replays | Four red "Delete" buttons down the page, no picture of the clip | Red dominates a harmless page, clips look alike | Small preview picture, Delete in grey or in "...". The red one stays in the question | medium | `main_replays_dark.png` | `views/replays.rs` |
| R17 | Search window in Ask mode | Two text boxes at once: "Search everything" on top, "Ask about anything" at the bottom | Unclear where to type | One box on top that switches between Search and Ask | medium | `launch_ask.png` | `views/launcher.rs`; `views/chat_view.rs` |
| R18 | Names | "Fallback alerts", "Waiting to index", "Capture keyframes", "Agent pipe", "IPC", "Relay" on first-level pages. Page "AI Ask" sits beside "AI Features". Setup uses capitals ("Ready to Install"), the app does not | Internal words, two styles | "Problems", "Waiting to be searchable", "Take screenshots", "Background program", "Scripts" and one style of capitals. Do it with the planned text pass | medium | `main_home_dark.png`, `setup_5.png` | texts |
| R19 | Actions on a capture | Copy, save and delete exist only by right-click on Timeline, by "..." in the search window. The pane beside has only "Describe" | Many users never right-click | The same row of small buttons in the pane in both places: Copy, Save, Delete | small | `tl_context.png`, `launch_menu.png` | `views/detail_pane.rs` |

## C. New layouts

### 1. Home
Left menu: Home, **Search**, Timeline, AI Ask, Replays, Recall Gate, MCP; below a line, Danger zone; Settings at the bottom.
1. Title "Home"; "Learn more" at the right, as today.
2. Problem card, only if there is a problem: one sentence and one button.
3. Search box over the full width, 48 high, magnifier at the left, hint "Search everything you have seen or heard", the shortcut Ctrl+Shift+Space as keys at the right. Click or typing opens the search window with the text.
4. Under it up to four recent searches as small buttons. With no history yet: one line "BetterRecall has started. Work for a few minutes, then search for a word you saw."
5. "Continue where you were": one row of the last 4 to 6 captures with app and time, and "Open Timeline". When locked: a lock and "Unlock".
6. Status card, one line: green dot, "Capturing", "Unlocked until 21:45", at the right "Pause" and "Lock" as normal buttons. Second line in small text: captures, size, oldest day.
7. Two columns. Left "Features" with the switches of today. Right "Shortcuts".
8. Last line: version, "Up to date", "What's new". The large logo block and the "Quick access" tiles go. Benchmark and Audit log stay in Settings.
Narrow: one column in the same order, recent captures 2 wide.

### 2. Onboarding: the end
Page 8 (test): title "Test this PC?", text as today, then two choices as cards: "Test now (5 to 30 minutes, you can keep working)" and "Later". The Next button follows the choice.
New last page, title "Ready":
1. Large in the middle, the keys Ctrl + Shift + Space, below it "Press this anywhere to search what you have seen."
2. A button "Try it now" that opens the search window.
3. Three rows with an icon: "Pause: Ctrl+Alt+P or the tray icon", "Save the last 2 minutes: Ctrl+Alt+R", "Panic: Ctrl+Alt+Shift+X".
4. "What protects your history", closed. Opens to the list of today.
5. Footer: Back at the left of the pair, "Finish" at the right edge. The three links of today stay above it.
Keys come from the settings. If one is not set, its row shows "Set a shortcut". In Lite, the replay row is left out.

### 3. Timeline, top part
1. Title and, on the same line, the day picker (previous, date, next, Today). "Learn more" at the right.
2. One search box over the full width. Right of it one button "Filter" with a number when filters are on. It opens a small sheet with type, app, website and title. Active filters show as small buttons with an x below the box.
3. One line: "206 captures today", at the right "Whole day".
4. Bars, 48 high, full width; hours 00, 06, 12, 18, 24 below. A click on a bar picks the hour, arrow keys move it, the chosen bar has a frame and its hour is written above. The separate slider goes.
5. Notes such as "Capture paused 14:05 to 14:35" as a grey part in the bars with a tooltip, not as a card.
6. Pictures, using the full width until one is chosen. Then the pane opens at the right, as it already does in a narrow window.

### 4. MCP
One page "AI assistants (MCP)" in the left menu. The settings pages link to it.
1. Card with the main switch: "Let AI assistants search your history", Off/On, one sentence: "An assistant that uses a cloud model sends what it reads to its provider." When off, the rest is grey.
2. "Your assistants": first the programs found on this PC, each with its state in words (Connected, Not connected) and one button (Connect, Remove). Then "Others", closed: the programs not found, with "Copy config".
3. "What they may do": three rows: read text, see screenshots, change things. Each with Off, Ask, Allow, and "All tools" to open today's list.
4. "Allowed and blocked programs", with Remove.
5. "Details", closed: background program, relay path, limits, waiting time.
The pipe for scripts (IPC) keeps its own settings page, called "Scripts".

### 5. Danger zone
Page name "Delete and export", with a bin as icon. Panic moves to Home, next to "Lock", and stays in the tray.
1. "Delete the last...": buttons 15 minutes, 1 hour, today. The most common need, one click and the question that exists today.
2. "Delete a time range": from and to in one row, below it the live line "206 captures in this range", then "Delete...".
3. "Delete an app or website": a list with icon, name and number of captures, instead of a text box.
4. "Export": time range, app from the same list, format, "Export...".
5. A gap, then the framed card "Delete everything" with the only red button on the page.
Narrow: from and to below each other.

## D. Pages that are fine

- Consent page: clear, complete, the two buttons say what happens. Long, but it has to be.
- Onboarding pages 1 to 7: one topic each, fine in German, Russian and Vietnamese.
- Appearance, Keyboard shortcuts, Notifications, Redaction, Keyframes: clear.
- Privacy: fine. "Panic purge" would fit better beside the panic shortcut.
- "Find a setting": good, shows the present value and the place.
- About, and About with an update: clear.
- "What's new" window: fine.
- Locked and password pages, in the main window and the search window: clear, one action.
- Permission questions (Windows Hello and password): clear, the safe answer is the default.
- Delete question and replay player: fine, focus on Cancel.
- Calendar: fine, days with captures are marked by a ring.
- Recall Gate editor: fine for its audience. "Add step" could stand on top.
- Setup: language list, licence, uninstall choices: fine in German, Russian and Vietnamese.
- Selected states: always a bar, dot or frame besides the colour.
- Light theme: no fault found.

## E. What was not checked

- Real 150 % scaling. The message that changes the scale did not take effect on the hidden desktop. Instead, windows of 933 x 600 were checked (the same room as 1400 x 900 at 150 %), names `like150_*`. Sharpness and rounding at 150 % are open. All pictures are at 100 %.
- Setup after "Install" (progress, finish, errors) and the upgrade pages: not started, only the texts were read. Nothing was installed.
- The tray menu: judged from the code, no picture.
- Setup in light, the replay player with a real video, sound, animations, screen readers, high contrast and the Catppuccin themes.
- Truly empty states (a new history without captures): the demo data has no such mode. Empty Ask and empty search were seen.
- The demo shows "MCP server: On" on the MCP page and "off" on Home. That comes from the demo data, so it is not in the list.
- Dates stay in the Windows format in every language. That is intended.
