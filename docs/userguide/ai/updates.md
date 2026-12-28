---
about: automatic updates, About page
full: 519aa0ae2025
---
`update.auto` "Install updates automatically": default on. Looks at GitHub every 4 hours; installs after 10 minutes without use. Not while capture paused or history locked by you. Signature and content checked before running.

Off: GitHub only on "Check for updates"; no message about security fixes, critical ones included, or a withdrawn signing key. Releases page address stands at the switch; GitHub can mail new versions (Watch > Custom > Releases). Metered: download waits, except update replacing a withdrawn signing key.

Waiting version: banner on every page (closed until next version or start), yellow dot on tray and taskbar icon (taskbar only while the window is open), one notification per start.

After an automatic update the window stays closed. One notification: installed (once a screen was saved again; says so when capture was off or paused) or failed (tried version + version still running, once per version; also when the new version does not record). New version does not start: the previous one is put back and started, that version is not installed automatically again (by hand is possible, a newer one comes as usual); not after running Setup by hand. Switches: `notifications.show.updateInstalled`, `notifications.show.updateFailed`. About shows the last result and reason always. "What's new" opens with the first window the user opens and shows every version since the last look. Recall Gate trigger `update` gives the result, with `changelog = true` also short changelog and picture.

Urgent version (privacy leak, lost data): installs at once, reason in a notification before and after. Waits only for a running save, export, backup, restore, delete or model download; pause and lock stay. History with a passphrase: enter it again after the restart. Needs automatic updates on. After 3 failed tries: one notification asks the user to install it by hand; later tries only while the user is away.

New AI models: downloaded with the update before it installs, only changed files of installed models; old models work until replaced. Offline, metered or over 30 minutes: the new version downloads the rest later.

## Update a PC without internet
Copy `BetterRecall-Setup-<version>.exe` from the releases page by USB, run it, choose upgrade; no internet needed. Old models keep working, new ones download when online. Optional: folder `models` next to Setup, one subfolder per model (as in the models folder of an updated PC); every file is checked, only matching ones are used.

## The About page
Settings > About. Version, signer, no-network guarantee, licences. Report a problem: page feedback.
