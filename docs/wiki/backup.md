---
title: Backup
group: Privacy and security
order: 330
summary: Keep a copy of your history that only your password opens.
settings: backup
related: recovery, storage, delete
---
A backup is one file with the ending .brarchive. It holds your history, its images, the replays in BetterRecall's own folder, your settings and your Recall Gate rules, encrypted with a password. You find it in Settings > Capture & Search > Backup.

## The password

Without the password nobody can open the backup, not even the makers of BetterRecall. It has at least 8 characters. The button with the dice makes a strong one for you. Save it somewhere else.

- "Back up now" asks for a password each time. BetterRecall does not keep it.
- Automatic backups use one password that you set in the settings. BetterRecall keeps a key made from it, encrypted, but never shows the password again. "Check password" tells you whether you still know it. If you change the password, older backups still need the old one.

"Copy password" puts it on the clipboard for one minute.

## Automatic backups

They are off from the start. Choose a folder and set a password, then choose every day, every 3 days or every 7 days. BetterRecall keeps the newest three. Backups you made yourself are never deleted.

If an automatic backup fails, BetterRecall tells you once and tries again every hour. The Backup page shows why.

## Good to know

- The file is about as large as your history.
- Another drive is the best place for it. The page tells you when the folder is on the network or synced to a cloud.
- Screens that you delete later stay in older backups. "Delete everything" does not delete backups.
- These are not in the backup: models, saved keys for AI and integrations, and replays saved in a folder of your own.
- Anyone who has both the file and its password can read everything in it.

## Restore

A restore works on another PC too. It replaces the history on that PC, so BetterRecall first asks that it is you. Before you confirm, it shows what is in the backup and what changes. BetterRecall then restarts by itself.

- Recall Gate rules come back turned off until you have looked at them.
- Approvals of programs and AI clients do not come back. Settings that protect you never become weaker than they are on this PC.
- The unlock password of the backup is not taken over. If this PC has none, a message says so until you set one or close it.
- If you used a passphrase, turn it on again in Settings > Privacy & Security > Security.
- Automatic backup is off after a restore.
- A backup from a newer version needs an update first.

## Go back

BetterRecall keeps the history from before the restore for 7 days. Select "Go back" on the Backup page to return to it. Screens saved since the restore are then deleted. If the earlier history had its own passphrase, you need it for this.

"Delete the earlier history" frees the space sooner. After that you can't go back.
