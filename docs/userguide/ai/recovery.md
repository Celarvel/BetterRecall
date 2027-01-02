---
about: recovery code, lost password, passphrase, TPM
full: 9b0a38144d76
---
## Create a recovery code
Settings > Privacy & Security > Security. Create, replace, remove: asks for Windows Hello or password first. Shown once; keep outside this PC. Opens history when TPM or Windows lost the key, or passphrase forgotten. No code and key lost: nobody can open it, makers included. New code replaces old. After "Delete everything": create new one.

## Forgotten unlock password
Locked page > "Forgot password?". Windows Hello or recovery code sets a new one. Neither: only delete everything.

## Forgotten passphrase
1. Locked page > "Use a recovery code".
2. At once, before next lock: Security > Key protection = Automatic, save. Old passphrase not needed.
3. Optional: new passphrase.

Asked for the old passphrase: restart BetterRecall, use code again.

## The TPM stopped working
Banner offers passphrase while key is still in memory. Do it before restarting the PC.

## You copied an old history back
Case: recovery code used while `store.db` was missing, file copied back later, does not open. Before changing Key protection or "Delete everything":
1. Quit BetterRecall.
2. Folder `keys` next to `store.db`: rename `datakey.bin`.
3. Rename `datakey.bin.kept-<time>` to `datakey.bin`, start.

## No Windows Hello and no password
Anyone at the unlocked PC can set a passphrase and shut you out. Set unlock password, create recovery code.
