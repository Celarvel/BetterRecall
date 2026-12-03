# BetterRecall 0.4.4-beta.hotfix3: changelog (fixes and problems)

Covers `v044-hf3` on top of 0.4.4-beta.hotfix2 (`c6eb35b`). Source: the user's report on the main PC with hotfix2 installed (Windows Hello prompt on screen behind BetterRecall, read-only window list taken while it was up).

Status is "fixed" unless an entry says otherwise. Like the earlier hotfixes, this one skips the sandbox recheck and the VirusTotal check.

## Security/unlock

- **Windows Hello prompt behind BetterRecall again (main PC, hotfix2)**. Symptom: Unlock opened the Windows Security prompt behind BetterRecall. The window list showed the prompt (`CredentialUIBroker`, "Windows Security") with no owner and not always on top, below the search window, which is always on top ("Search always on top" is on). 0.4.4 item 8 had the UI hand its front window to the agent as the prompt's owner; the prompt is drawn by another Windows process and that hand-off did not keep it above an always-on-top window. Fix: while a Hello request runs (Unlock, Delete everything, password reset), the UI makes its own always-on-top windows normal and makes them always on top again when the request returns. It also lets any process take the foreground it holds, so the prompt can come to the front.

## Checked

- `br-ui` clippy (`-D warnings`): pass.
- Main PC, prompt in front: pending.
