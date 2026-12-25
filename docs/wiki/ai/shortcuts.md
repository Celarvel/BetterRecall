---
about: global keys, changing them, panic key
full: db15ce80a565
---
Work in every app while BetterRecall runs.

| Key | Action | Default |
|---|---|---|
| `hotkeys.search` | open or hide search | Ctrl+Shift+Space |
| `hotkeys.timeline` | open Timeline | none |
| `hotkeys.home` | open Home | none |
| `hotkeys.pause` | pause or resume capture | Ctrl+Alt+P |
| `hotkeys.replay` | save instant replay | Ctrl+Alt+R |
| `hotkeys.lock` | lock history until unlock | none |
| `hotkeys.panic` | lock, pause, clear memory | Ctrl+Alt+Shift+X |

## Change a shortcut
Settings > Appearance & Behavior > Keyboard shortcuts: select it, press new keys. Needs Ctrl, Alt or Win. Keys taken by Windows or another app: page says so, retried every minute.

## Keys on the settings pages
Page Up, Page Down, Home, End scroll. Tab: next control. Inside text box, dropdown, list these keys act there.

## The panic key
- First press: lock, pause, clear memory. Capture paused until unlock.
- Second press within 10 seconds (tray: 30 seconds): also deletes last `privacy.panicPurgeMinutes` minutes. Default 0 = nothing. Can't be undone.
