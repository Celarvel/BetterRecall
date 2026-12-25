---
title: Developer Mode
group: Problems and updates
order: 840
summary: For testing only. It turns protections off.
keys: developer.mode, inference.fake
related: updates, security
---
**Developer Mode** is for people who test BetterRecall. Leave it off on a PC with real data.

## What it turns off

- The unlock password and Windows Hello
- The questions before you lower your privacy, and the check that puts changed privacy settings back
- Stopping when program files are damaged or changed. A withdrawn signing key still stops BetterRecall.

## Turn it on

You confirm a warning, then confirm that it is you, then accept the Windows administrator prompt. A red banner stays on every page while it is on.

After you turn it off, a yellow banner says that Developer Mode was used. It stays until you delete all data and install BetterRecall again.

## Fake inference

**Fake inference** appears only while Developer Mode is on. Captures get test results instead of real ones, so search and text recognition do not work.
