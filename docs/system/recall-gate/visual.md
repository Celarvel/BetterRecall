# Recall Gate rules: visual editor

The visual editor shows each rule as a flow: a trigger node on the left, then the steps in the order they run. It edits the same rules file as the code view; switch views at any time with Visual / Code at the top of the window.

## The window

- Rules list (left): every rule with its on/off switch. Badges show rules that run while locked and rules with powerful steps. Add rule creates a new rule with a schedule trigger.
- Canvas (middle): the selected rule's flow.
- Properties (right): every setting of the selected node. Limits written inside `[rule.trigger]` and the table form of `emit` and `ipc` are shown and edited where they stand.
- Save checks the whole file and applies it. Powerful rules and rules that run while locked ask for Windows Hello or your password when they are on or you turn them on. Discard goes back to the saved rules. When the rules were changed somewhere else in the meantime (Recall Gate page, MCP), an editor without unsaved changes shows the newer rules when you return to it; with unsaved changes, Save asks whether to reload them or save yours anyway.
- The editor closes when BetterRecall locks. Unsaved changes stay in memory, are never written to disk, and come back after you unlock.

## Canvas

| Do | How |
|---|---|
| Move around | Drag empty space, or the middle mouse button |
| Zoom | Ctrl + mouse wheel, or the zoom buttons (25 % to 200 %) |
| Fit the rule | Fit button, or F |
| Select a node | Click it; Tab and Shift+Tab move between nodes, then on to the next control |
| Move a node | Drag its header (it snaps to the grid) |
| Add a step | Drag from a node's output to empty space, or right-click the canvas, then pick from the list (type to search) |
| Connect | Drag from an output to a node's input |
| Open the menu for a trigger or step | Right-click it, or select it and press Shift+F10: edit, add a step after it, copy, paste, duplicate, delete, turn the rule on or off |
| Remove | Select and press Delete |
| Copy / paste / duplicate | Ctrl+C, Ctrl+V, Ctrl+D |
| Undo / redo | Ctrl+Z, Ctrl+Y (the code view's text editor keeps its own undo) |

Node positions are kept while the window is open and do not change what the rule does. Reopening the editor lays each flow out again.

## Nodes

Trigger node: what starts the rule (schedule, capture, app switch, idle, active, locked, unlocked, paused, resumed, power, started, message, manual, app open, app exit, model health, transcript, frame blocked, frame dropped, Home Assistant). Triggers that fire only after BetterRecall has processed the frame or audio (transcript, model health, frame blocked, and capture with text or entity filters) show a "Delayed" badge: they fire seconds later, or minutes when BetterRecall is behind, on battery, or after a pause or lock. BetterRecall triggers are not real-time; for instant reactions to keys, windows or sound, use a tool built for that, such as AutoHotkey or Python. Its properties hold the trigger fields, the `when` condition, cancel-on, and the rule settings: name, enabled, run while locked, max running, when busy, debounce, throttle, cooldown and clock window.

Step nodes, one per step kind:

| Node | Does |
|---|---|
| Notify | Shows a Windows notification |
| Command (ipc) | Runs one BetterRecall command, such as `pause 10m` |
| Sleep | Waits, without blocking other rules |
| Wait for message | Pauses until a message arrives |
| Emit message | Sends a message to rules with a message trigger |
| Call rule / Stop rule / Reset rule | Works with another rule |
| Set saved variable / Set run variable | Changes variables (`set` / `let`) |
| For each | Repeats its Body branch once per item |
| Parallel | Runs its branches at the same time; Join decides whether to wait for all or the first |
| PowerShell, Program, Write file, HTTP, Pipe, Webhook, Home Assistant, Screenshot, Reply with screenshot | Powerful steps, marked with the warning colour. Program can send text to the program and read its output; Pipe sends a message (or screenshot) to another app's named pipe; Webhook sends signed JSON; Home Assistant calls a service such as light.turn_on; Screenshot takes a redacted capture for Write file, HTTP, Pipe or Reply with screenshot |

Outputs and wires:

- Next: the step that runs after this one. A step has one Next.
- Body (For each): the steps repeated for each item.
- Branch 1, Branch 2, ... (Parallel): one output per branch; add a branch from the properties.
- On error: steps that run when this step fails after its retries.

Wires only set the order. Values such as conditions and text with `{{ }}` parts are typed in the properties as text, with the same syntax as the code view (Docs in the code view lists it).

## Properties

Every step has: Id (so later steps can read its result), Run only if (condition), Clock window, Timeout and Retry (times and wait between tries), plus the fields of its kind. A field is applied when you press Enter or leave it; a value that is not valid shows a red line under the field. A value with line breaks, such as a script, opens in a larger box where Enter starts a new line; it is applied when you leave the box, for example with Escape. Save checks conditions and the whole file.

## Switching views

The graph and the code are the same rules. Rules you did not change in the visual view keep their text exactly as written. A rule you change in the visual view is written back in a standard layout. While the code has a syntax error the editor stays in the code view.

## Keyboard

| Key | Does |
|---|---|
| Ctrl+S | Save |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Ctrl+C / Ctrl+V / Ctrl+D | Copy / paste / duplicate |
| Delete | Remove the selected node |
| F | Fit the rule on screen |
| Ctrl+= / Ctrl+- | Zoom in / out |
| Tab / Shift+Tab | Next / previous node |
| Enter | Edit the selected node's first field |
| Esc | Close the add-step list or the docs |
