---
about: exclusions, private windows, panic, site names
full: e6bb79e7af83
---
Settings > Privacy & Security > Privacy. Surest way: pause before sensitive work.

## Excluded apps
- `privacy.denyProcesses` "Never capture these apps": program names, such as KeePass.exe. Default: password managers, Remote Desktop, Windows password prompts.
- `privacy.denyPathPrefixes` "Never capture apps in these folders": every program below the folder. Default empty.
- `privacy.denyTitlePatterns` "Never capture windows whose title contains": text. Default: InPrivate, Incognito, Private Browsing.

Effects:
- Excluded window visible on a screen: that screen not saved. In front, or visible on all captured screens: nothing saved, Home says so.
- Speech: not captured while excluded app in front.
- Background sound of excluded programs and folders: left out of transcripts, muted in replays. Not for title matches: background sound can still be captured.
- Older captures and replays keep the app. Delete by hand.

## Private browser windows
`privacy.browserBadgeDetection` "Detect private browser windows": default on. Chrome, Edge, Brave; failed check drops the picture. Window in front not responding: no screens saved until it answers.

Also known: Vivaldi, Opera, Arc, Chromium, Thorium, Yandex Browser, Cốc Cốc, Whale, Comet, Iridium, Slimjet, Maxthon, 360, QQ, Sogou, Ulaa, Avast, AVG, CCleaner browsers; Firefox, LibreWolf, Waterfox, Floorp, Zen, Pale Moon, Basilisk, SeaMonkey, IceCat. Tor Browser, Mullvad Browser: never captured. Unknown browser: skipped only when title says private; exclude it.

## Apps that hide themselves
`privacy.honorDisplayAffinity` "Respect apps that hide from capture": default on. Screen not saved while such window visible.

## When Windows is locked
`privacy.pauseOnLock` "Pause capture while Windows is locked": default on.

## Panic
`privacy.panicPurgeMinutes` "Delete on second Panic press (minutes)": default 0 = delete nothing, up to 1440. Minutes deleted by second press within 10 seconds (tray: 30), with whole AI Ask chats that have a message from them. First press keeps history and saved chats.

## Websites and searches
- `privacy.recordSite` "Record the website": default on. Site name such as github.com, never full address. Chromium browsers.
- `privacy.searchHistory` "Search history": default on. Encrypted. Off deletes them.
- `privacy.searchHistoryMax` "Searches to keep": default 100, 10 to 1000.
