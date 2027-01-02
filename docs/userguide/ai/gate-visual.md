---
about: visual rule editor, keys
full: bf56e5405102
---
Flow: trigger left, steps in order. Same rules file as code view; switch Visual / Code on top.

## The window
- Left: rules, on/off, badges for while-locked and powerful. Add rule: new one with schedule trigger.
- Middle: flow. Right: properties.
- Save checks whole file. Powerful or while-locked, rule on or being turned on: Windows Hello or password. Discard: saved rules. Rules changed elsewhere: reload or save yours anyway.
- Closes when BetterRecall locks; unsaved changes stay in memory, never on disk, back after unlock.

## Canvas
- Move: drag empty space or middle mouse button. Zoom: Ctrl + wheel, 25 % to 200 %. Fit: F.
- Add step: drag from output to empty space, or right-click canvas, pick.
- Connect: drag output to input. Node menu: right-click or Shift+F10.
- Node positions last while window is open; no effect on the rule.

## Nodes
Trigger node holds trigger fields, `when`, cancel-on, rule settings (name, enabled, while locked, max running, when busy, debounce, throttle, cooldown, clock window). "Delayed" badge: transcript, model health, frame blocked, capture with text or entity filters. Limits inside `[rule.trigger]` and table form of `emit`/`ipc`: shown, edited in place.

Step nodes: Notify, Command (ipc), Sleep, Wait for message, Emit message, Call / Stop / Reset rule, Set saved variable (`set`), Set run variable (`let`), For each, Parallel. Powerful: PowerShell, Program, Write file, HTTP, Pipe, Webhook, Home Assistant, Screenshot, Reply with screenshot.

Outputs: Next (one per step), Body (For each), Branch 1, 2 ... (Parallel), On error (after retries fail). Wires set only order; values typed as text, `{{ }}` as in code.

## Properties
All steps: Id, Run only if, Clock window, Timeout, Retry. Applied on Enter or leaving field; invalid: red line. Multi-line box: Enter = new line, Escape leaves and applies.

## Switching views
Unchanged rules keep their text; changed ones rewritten in standard layout. Syntax error in code: stays in code view.

## Keyboard
Ctrl+S save. Ctrl+Z, Ctrl+Y undo, redo. Ctrl+C, Ctrl+V, Ctrl+D copy, paste, duplicate. Delete removes node. F fit. Ctrl+=, Ctrl+- zoom. Tab, Shift+Tab nodes. Enter first field. Esc closes list or docs.
