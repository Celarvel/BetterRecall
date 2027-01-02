---
title: Recovery code and forgotten passwords
group: Privacy and security
order: 250
summary: Get back into your history, and what to prepare for that.
asks: I am locked out | #create-a-recovery-code where do I find my recovery code | #the-tpm-stopped-working Windows was installed again and the history does not open
related: security, delete, troubleshooting
---
## Create a recovery code

Open Settings > Privacy & Security > Security and create a recovery code. BetterRecall asks for Windows Hello or your password first, also when you replace or remove the code. It is shown only once. Write it down and keep it somewhere outside this PC. It opens your history when the TPM or Windows has lost the key, or when you forgot the passphrase.

Without a recovery code, nobody can open your history when the key is lost. That includes the makers of BetterRecall.

A new code replaces the old one. After "Delete everything" you need a new code, because the old one belongs to the deleted history.

## Forgotten unlock password

Select "Forgot password?" on the locked page. Windows Hello or the recovery code lets you set a new password. If you have neither, you can only delete everything and start over.

## Forgotten passphrase

1. Select "Use a recovery code" on the locked page and type the code. The history opens.
2. Right after that, set Key protection to Automatic in Settings > Privacy & Security > Security and save. The old passphrase is not needed for this.
3. Choose a new passphrase if you want one.

Do step 2 before BetterRecall locks again. If it asks for the old passphrase, restart BetterRecall and use the code again.

## The TPM stopped working

A banner offers to protect the key with a passphrase while BetterRecall still has it in memory. Do this before you restart the PC.

## You copied an old history back

This is for one case: you used a recovery code while the file `store.db` was missing, you copied that file back later, and it does not open. Do this before you change Key protection or use "Delete everything":

1. Quit BetterRecall.
2. In the folder `keys` next to `store.db`, rename `datakey.bin` to another name.
3. Rename `datakey.bin.kept-<time>` to `datakey.bin` and start BetterRecall.

## No Windows Hello and no password

Then anyone at the unlocked PC can set a passphrase and shut you out. Set an unlock password and create a recovery code.
