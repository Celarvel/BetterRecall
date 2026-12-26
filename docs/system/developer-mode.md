# Developer Mode

Developer Mode turns protections off for people who test BetterRecall. Leave it off on a PC with real data.

The setting keys are `developer.mode` and `inference.fake`. This page is not part of the user guide.

## What it turns off

- The unlock password and Windows Hello
- The questions before you lower your privacy, and the check that puts changed privacy settings back
- Stopping when program files are damaged or changed. A withdrawn signing key still stops BetterRecall.

## Turn it on

You confirm a warning, then confirm that it is you, then accept the Windows administrator prompt. A red banner stays on every page while it is on.

After you turn it off, a yellow banner says that Developer Mode was used. It stays until you delete all data and install BetterRecall again.

## Fake inference

**Fake inference** appears only while Developer Mode is on. Captures get test results instead of real ones, so search and text recognition do not work.

## In the code

A release needs two things: the setting `developer.mode` and a value in the machine part of the registry that only the administrator prompt can write. The check is `active` in `rust/crates/br-contracts/src/developer.rs`. Development builds count as having the registry value and turn the mode on at every start. More: [build and tests](build-and-tests.md) and [integrity and signing](integrity-and-signing.md).
