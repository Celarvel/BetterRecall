---
about: global keys, changing them, panic key
full: 5863161cfdfe
---
Work in every app while BetterRecall runs.

- `hotkeys.search`: open or hide search. Default Ctrl+Shift+Space.
- `hotkeys.timeline`: open Timeline. Default none.
- `hotkeys.home`: open Home. Default none.
- `hotkeys.pause`: pause or resume capture. Default Ctrl+Alt+P.
- `hotkeys.replay`: save instant replay. Default Ctrl+Alt+R.
- `hotkeys.lock`: lock history until unlock. Default none.
- `hotkeys.panic`: lock, pause. Saved history not deleted. Default Ctrl+Alt+Shift+X.

## Change a shortcut
Settings > Appearance & Behavior > Keyboard shortcuts: select it, press new keys. Needs Ctrl, Alt or Win. Keys taken by Windows or another app: page says so, retried every minute.

## Keys on the settings pages
Page Up, Page Down, Home, End scroll. Tab: next control. Inside text box, dropdown, list these keys act there. Mouse: drag circle at end of accent line, or click line to jump.

## The panic key
- First press: lock, pause until unlock. Saved history not deleted. Dropped: unsaved data, for example minutes kept for instant replay.
- Second press within 10 seconds (tray: 30 seconds): also deletes last `privacy.panicPurgeMinutes` minutes. Default 0 = nothing. Can't be undone.
