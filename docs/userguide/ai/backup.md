---
about: encrypted backup, automatic, restore, go back
full: 42825847ec5c
---
One `.brarchive` file: history, images, replays in own folder, settings, Recall Gate rules. Password-encrypted. Settings > Capture & Search > Backup.

## The password
At least 8 characters. Lost: nobody can open the backup. Backing up, backup password, switching automatic on: needs Windows Hello or unlock password; without either no backup.
- "Back up now": asks each time, not kept.
- Automatic: one password, encrypted key kept, never shown. "Check password" tests it. After a change older backups need the old one.
- "Copy password": clipboard for one minute.

## Automatic backups
Default off. Choose folder, password, then every 1, 3 or 7 days. Keeps newest three; manual ones never deleted. Failure: one message, retry hourly, reason on page.

## Good to know
- Size about that of the history. Best on another drive.
- Later deleted screens stay in older backups. "Delete everything" does not delete backups.
- Not included: models, AI and integration keys, replays in a folder of your own.

## Restore
Works on another PC. Replaces history, settings, rules. Asks who you are if Windows Hello or unlock password exists; without either anyone at the open window can restore. Shows content first, then restarts.
- Rules come back off. Program and AI approvals do not come back. Protection never becomes weaker than on this PC.
- Backup screens stay even if the image filter here is stricter; unchecked ones are checked here.
- Recovery code comes from backup; the earlier one stops working. None or unknown: create new.
- Unlock password not taken over. Passphrase: turn on again. Automatic backup off.
- Backup from newer version: update first; present history untouched.
- Backup from older version: captures may be read again for search by meaning.

Restore fails at restart: earlier history comes back by itself. Not possible either: message asks, nothing recorded until answered. Panic, lock, pause keys work meanwhile.

## Go back
Earlier history kept 7 days, longer while the restored one does not open: "Go back" on Backup page. Deletes screens saved since; earlier recovery code valid again; earlier passphrase needed. "Delete the earlier history" frees space, no way back.
