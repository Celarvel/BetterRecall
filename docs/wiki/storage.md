---
title: Storage and how long history is kept
group: Capture and search
order: 430
summary: Limits for size and age, and what happens when the drive is full.
asks: it fills up my drive | #by-age delete old captures by itself | #by-age why are my old pictures gone | #by-size it stopped because the disk is full | use less space
settings: storage
keys: storage.minFreeGb, storage.maxGb, storage.overwrite, retention.days, retention.progressiveAfterDays, retention.progressiveOverDays
related: capture, delete, replays
---
## By age

- **Keep captures for (days)**: 30 days by default. Older captures are deleted.
- **Start thinning after (days)**: from this age the captures with the smallest changes are deleted first, a little more each day. The default is 7. 0 turns thinning off.
- **Thin over (days)**: after this many more days only captures of window and app switches are left, until the age limit deletes them too.

## By size

- **Maximum size (GB)**: the database and the pictures. The default is 20 GB. Saved replays don't count.
- **Keep free on the data drive (GB)**: 25 GB by default. 0 turns this check off. BetterRecall always pauses when less than 100 MB is free.
- **Overwrite oldest**: what happens at a limit. When off, capture pauses. When on, the oldest captures are deleted to make room. They can't be brought back.

Saved replays stay until you delete them.
