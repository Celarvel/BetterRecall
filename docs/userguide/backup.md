---
title: Backup
group: Privacy and security
order: 330
summary: Keep a copy of your history that only your password opens.
asks: copy everything to a USB stick | #automatic-backups the automatic backup did not run | #restore how do I bring a backup back | #restore the restore failed | #good-to-know is the backup file safe in my cloud drive
settings: backup
related: recovery, storage, delete
---
A backup is one file with the ending .brarchive. It holds your history, its images, the replays in BetterRecall's own folder, your settings and your Recall Gate rules, encrypted with a password. You find it in Settings > Capture & Search > Backup.

## The password

Without the password nobody can open the backup, not even the makers of BetterRecall. It has at least 8 characters. The button with the dice makes a strong one for you. Save it somewhere else.

BetterRecall asks who you are before it makes a backup, takes a backup password or switches automatic backup on. This needs Windows Hello or an unlock password. Without either, no backup can be made. Set one up in Settings > Privacy & Security > Security first.

- "Back up now" asks for a password each time. BetterRecall does not keep it.
- Automatic backups use one password that you set in the settings. BetterRecall keeps a key made from it, encrypted, but never shows the password again. "Check password" tells you whether you still know it. If you change the password, older backups still need the old one.

"Copy password" puts it on the clipboard for one minute.

## Automatic backups

They are off from the start. Choose a folder and set a password, then choose once a day, every 3 days or every 7 days. BetterRecall keeps the newest three. Backups you made yourself are never deleted.

If an automatic backup fails, BetterRecall tells you once and tries again every hour. The Backup page shows why. A file that was not finished is removed before the next backup.

## Good to know

- The file is about as large as your history.
- Another drive is the best place for it. The page tells you when the folder is on the network or synced to a cloud.
- Screens that you delete later stay in older backups. "Delete everything" does not delete backups.
- These are not in the backup: models, saved keys for AI and integrations, and replays saved in a folder of your own.
- Anyone who has both the file and its password can read everything in it.

## Restore

A restore works on another PC too. It replaces the history, the settings and the Recall Gate rules on that PC. With Windows Hello or an unlock password, BetterRecall first asks who you are. Without either, anyone at the open window can restore a backup. Before you confirm, it shows what is in the backup and what changes. BetterRecall then restarts by itself.

- Recall Gate rules come back turned off until you have looked at them.
- Approvals of programs and AI clients do not come back. Settings that protect you never become weaker than they are on this PC.
- Screens from the backup stay, even if the NSFW filter on this PC is stricter. Screens that were not checked yet when the backup was made are checked on this PC.
- The recovery code comes from the backup too. If it is a different one, the one from before the restore no longer works. If the backup had none, or you do not have it, create a new one. A message reminds you until you do or close it.
- The unlock password of the backup is not taken over. If this PC has none, a message says so until you set one or close it.
- If you used a passphrase, turn it on again in Settings > Privacy & Security > Security.
- Automatic backup is off after a restore.
- A backup from a newer version needs an update first. Your present history stays as it is.
- After you restore a backup from an older version, BetterRecall may read its captures again for search by meaning.

If the restore cannot be finished during the restart, for example because another program has a file open, the history from before comes back by itself. The Backup page says so, and you can try again. Only if that is not possible either, a message asks what to do. Nothing is recorded until you answer.

The panic key, and the keys for lock and pause, also work while BetterRecall restarts.

## Go back

BetterRecall keeps the history from before the restore for 7 days, and longer while the restored one does not open. Select "Go back" on the Backup page to return to it. Screens saved since the restore are then deleted, and the recovery code from before the restore is the valid one again. If the earlier history had its own passphrase, you need it for this.

"Delete the earlier history" frees the space sooner. After that you can't go back.

What you delete after the restore is deleted in the earlier history too. The AI key, saved secrets and the token of the local API are not in a backup; those of this PC stay when you restore.
