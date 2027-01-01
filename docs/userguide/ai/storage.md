---
about: age and size limits, full drive
full: 06493b4d8428
---
Settings > Capture & Search > Storage and retention.

## By age
- `retention.days` "Keep captures for (days)": default 30, 1 to 3650. Older deleted.
- `retention.progressiveAfterDays` "Thin out captures older than (days)": default 7, 0 = off. Deletes smallest changes first, more each day.
- `retention.progressiveOverDays` "Finish thinning after (more days)": default 30, 1 to 3650. After that only window and app switches left until age limit.

## By size
- `storage.maxGb` "Maximum size (GB)": default 20, 1 to 20000. Database plus pictures, no saved replays.
- `storage.minFreeGb` "Keep free on the data drive (GB)": default 25, 0 = off. Always pauses below 100 MB free.
- `storage.overwrite` "Overwrite oldest": default off = capture pauses at a limit. On: oldest captures deleted, can't be undone.

Saved replays stay until deleted.
