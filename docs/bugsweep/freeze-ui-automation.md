# Other programs freeze while BetterRecall looks for password fields

Report of 2027-01-03. This is a single bug, not a sweep. Severity: **performance-critical**, because other programs stop responding for seconds.

| | |
|---|---|
| Found | 2027-01-02 and 2027-01-03, on a PC with Windows 11 build 29728 (Experimental channel) and BetterRecall 0.7.1 |
| Affected | Every release from 0.4.2-Prerelease to 0.7.1-beta has the same search. Only 0.7.1 was measured. The C# versions before it were not checked |
| Fixed | In 0.8.0: `0400e151` (time limits), `a82a49b5` (long lists) |
| Process Lasso | Confirmed as caused by BetterRecall (2027-01-03) |
| Brave | Edge case: Brave froze and the password search waited for it. Too hard to reproduce, but recorded live on video. Who froze Brave is not proven |
| Task Manager | Ruled out as of 2027-01-03 |
| Planned | 0.7.2, as an update that installs at once. The fix is ported, not released |

## What happens

A program with long lists stops responding for seconds while its window is in front. It repeats about every 5 seconds. Process Lasso is the confirmed case. Its menus stalled for 1 to 8 seconds.

Capture stops as well, because the thread that waits for the answer also decides whether a screen may be saved.

## Cause

BetterRecall blacks out password fields. To find them it asks the window in front for every element inside it, through UI Automation, the Windows interface for screen readers. It did this once for a new window and then every 5 seconds.

UI Automation answers a classic Windows list one cell at a time, and the program's own window thread does that work. Process Lasso has two lists, one with 604 rows and one with 512. While it reads them out it cannot draw or react to a click.

Cost of each part of the Process Lasso window:

| Part | Time |
|---|---|
| List with 604 rows | 5,216 ms |
| List with 512 rows | 1,332 ms |
| Tab control | 261 ms |
| Every other part | 16 ms or less |

## Evidence

- The old search, repeated from outside BetterRecall on the same window, took 7.3 s in the median of 4 runs and 17.6 s at most.
- Stack samples of the stalled window thread were inside UI Automation's provider code.
- An event trace of UI Automation showed two short bursts of requests from BetterRecall about 5 seconds apart, as in `REPROBE_MS`. Between them Process Lasso handled about 200,000 events a second while BetterRecall was almost silent. The work therefore runs inside the other program.
- An earlier timing of the same search gave 14 and 23 ms. Process Lasso was not in front then. Why it was fast is not known.

The trace does not name the function that asked. The password search fits the timing and the kind of request, and the same search reproduces the stall on its own.

## Why a time limit was not enough

The first fix of the same day, `0400e151`, gave each request a limit of 3 seconds. That ends BetterRecall's wait. In the trace the other program went on working. The change also stops saving screens when a window does not answer, so 0.8.0 would have saved nothing while Process Lasso was in front. No release has that state.

## Fix

1. Classic password boxes are windows of their own with a password style. BetterRecall now finds them by that style, without a message to the program. This covers boxes inside lists and takes 0.2 ms for the 54 child windows of Process Lasso.
2. The UI Automation search leaves out classic lists, trees and list boxes. The rest of the window is searched as before, so password fields in web pages and newer programs are still found.
3. After a search that ran into its limit, the next one waits 5, 10, 20 and then 30 seconds. Nothing is saved from that window in the meantime.
4. A window that Windows reports as hung is not asked at all.

## Result

Median of 8 searches with the new code, each with a new connection:

| Window | Before | After |
|---|---|---|
| Process Lasso | 7,339 ms | 40 ms |
| File Explorer | 42 to 56 ms | 33 ms |
| Brave | 20 to 23 ms | 23 ms |

The values before come from 4 searches. For Process Lasso they were taken with a script a few minutes earlier, not in the same run.

Tests are in `rust/crates/br-agent/tests/hung_window_tests.rs`. One builds a window with a list of 600 rows and two password boxes, one of them inside the list. Both are found and nothing else is.

## Limits

- A list control that draws its own password field, without a window for it, is no longer seen. No program that does this is known.
- Long lists in newer interfaces such as WPF, WinUI and web pages are still read in full. None was slow in these measurements, and only the three programs above were tried.
- The menus of Process Lasso were not timed again with 0.8.0, because the installed version was still 0.7.1.

## Linked freezes

These were reported together with this one. Brave is an edge case of this bug. Task Manager is ruled out for now.

### Brave, 2027-01-02

Brave stopped responding for about 90 seconds on a video page that showed a player error. Mouse and keyboard were slow in the whole system, and all was well after Brave closed.

- BetterRecall's log has no capture lines from 23:51:13. At 23:52:45 a password search failed with error 0x80040201, and capture was back 2 seconds later.
- A normal search on Brave takes about 23 ms, so long lists do not explain it. With Windows' default limits a search on a test window that never answers gave up after 2 seconds.
- In the event trace of Process Lasso, Brave was active in one second only. That trace does not cover the freeze.
- There is no stack or dump from the freeze. It is too hard to reproduce on purpose. The user recorded it live on video (70 seconds).
- BetterRecall has no mouse or keyboard hooks.

**Video and log side by side.** The taskbar clock in the video can't be used: it was stuck at 23:51:37. The times come from a small display in the picture that shows how long the PC has been on. It is a board of its own that draws without Windows, so a stuck taskbar or desktop can't stop it. The number itself comes from the PC: a small program reads Windows' own tick counter (`GetTickCount64`) twice a second and sends it to the board, and the board does not count on by itself (checked in the code of both). It kept counting: 17 seconds between two readings that are 17.6 seconds apart in the video. Together with the start time of Windows that puts the start of the video at 23:51:38, give or take 2 seconds.

| Time | Video | BetterRecall's log |
|---|---|---|
| 23:51:13 | | Last capture line. The next one was due about 10 to 20 seconds later |
| 23:51:37 | The taskbar clock stops | Silent |
| 23:51:38 | The video starts. Brave is already not responding. The page inside it still moves | Silent |
| 23:51:57 | Windows asks whether to close Brave. The window turns see-through | Silent |
| 23:52:27 to 23:52:29 | Discord on the second monitor is blank when it comes into the picture, then draws itself again while Brave is still frozen | Silent |
| 23:52:45 | Brave is closed | 23:52:45.3: the password search fails with 0x80040201 |
| 23:52:47 | The mouse moves on the free desktop | Capture is back |

The display shows 12 to 18% processor load, so the PC was not short of processor time.

**What this shows (2027-01-03):**

1. BetterRecall's search was stuck on Brave until Brave closed. It ended within about 2 seconds of that, and capture came back right after.
2. More than Brave was stuck. The taskbar stopped too, and Discord was blank for some seconds. Discord is built on Chromium like Brave. It recovered before Brave closed, so it was held up only for a time. Windows itself and programs without a window kept working: the number on the display went on, and it has to be read and sent by a program on the PC.
3. The mouse stood still and then jumped every few hundred milliseconds, without catching up. The user saw this; the video cannot show it. That pattern is typical of a program that listens to every mouse move (a low-level mouse hook) and answers too late. BetterRecall has no such hook.

**What stays open:** which came first. Capture fell silent at about the same time as Brave froze, so the log and the video fit both orders: Brave froze by a fault of its own and the search got stuck on it, which is the user's reading, or the search itself held up Brave's window. The mouse, the taskbar, Brave and the search all came back together, so the timing cannot tell which of them held up the others.

Since 0.8.0 (`0400e151`) BetterRecall does not search a window that Windows reports as not responding, and it gives up on a silent one after about 1 second. So such a wait can no longer last. It was tested with a made-up window that never answers, not with a frozen browser.

Open question: a browser builds extra data for screen readers once a program asks it through UI Automation. What that costs on a heavy page was not measured.

### Task Manager

**Ruled out as of 2027-01-03:** the user who reported the freezes found that BetterRecall is not the cause here. This is looked at again if new evidence turns up.

Task Manager stops responding when its search box is emptied or shortened. The longest freeze measured was 11.6 seconds, with about 710 processes running (2026-12-23).

- In the profile, Task Manager spends 67% of the samples on adding its rows again. That is its own code. 54% are in the call that tells other programs about changed elements. The two overlap.
- BetterRecall's only event hook takes changes of the window in front, which is a different event.

## To do

- [ ] Time the menus of Process Lasso again with 0.8.0.
- [ ] Brave: open the same kind of video page with BetterRecall running and closed. In a freeze, take a dump before closing the browser. If the mouse jumps, move it for 10 seconds while an event trace runs, and close programs with mouse features one by one. Since 0.8.0 the log has a line "slow window check" for every check over 1 second.
- [ ] Measure the search on long lists in WPF, WinUI and web pages.
