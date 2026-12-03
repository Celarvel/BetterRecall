# BetterRecall 0.4.4-beta.hotfix3: changelog (fixes and problems)

Covers `v044-hf3` on top of 0.4.4-beta.hotfix2 (`c6eb35b`). Source: the user's reports on the main PC with hotfix2 installed (Windows Hello prompt on screen behind BetterRecall, read-only window list taken while it was up; "text recognition not on" warning, agent and worker logs of 2026-12-03).

Status is "fixed" unless an entry says otherwise. Like the earlier hotfixes, this one skips the sandbox recheck and the VirusTotal check.

## Security/unlock

- **Windows Hello prompt behind BetterRecall again (main PC, hotfix2)**. Symptom: Unlock opened the Windows Security prompt behind BetterRecall. The window list showed the prompt (`CredentialUIBroker`, "Windows Security") with no owner and not always on top, below the search window, which is always on top ("Search always on top" is on). 0.4.4 item 8 had the UI hand its front window to the agent as the prompt's owner; the prompt is drawn by another Windows process and that hand-off did not keep it above an always-on-top window. Fix: while a Hello request runs (Unlock, Delete everything, password reset), the UI makes its own always-on-top windows normal and makes them always on top again when the request returns. It also lets any process take the foreground it holds, so the prompt can come to the front.

## Capture

- **"Replay cannot check screen text right now" during Unlock (main PC, hotfix2)**. Symptom: the warning came on while text reading worked (every worker read succeeded, about 2 s each). The agent logged `replay text unchecked` 36 s after the search hotkey opened Unlock, with screen 0 unchecked and screens 1 and 2 checked. Cause: the Windows Hello prompt (`CredentialUIBroker.exe`) is on the default list of apps that are never captured. While it is up, the screen it is on gets no screenshot and no text read, by design, but that screen still counted toward the warning, whose delay ran out. The prompt opening behind BetterRecall (above) kept it up for minutes. Fix: screens the privacy rules keep out of capture (a blocked app's window on them, or every screen for rules that stop all capture) are left out of the warning, like screens that deliver no images. A screen let back in starts the warning delay again and is read first.

## Checked

- `br-ui` clippy (`-D warnings`): pass.
- `br-agent` tests (478, 2 new) and clippy (`-D warnings`): pass.
- Main PC, prompt in front: pending.
- Main PC, no warning while the Hello prompt is up: pending (needs the user to start Unlock).
