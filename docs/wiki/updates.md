---
title: Updates and About
group: Problems and updates
order: 820
summary: How BetterRecall updates itself, and what the About page shows.
pages: about
settings: about
keys: update.auto
related: network, install, whats-new, feedback
---
**Install updates automatically** is on by default. BetterRecall then looks at GitHub every 12 hours. It installs an update when you have not used the PC for 10 minutes. It does not install while capture is paused or your history is locked by you.

Each update is signed. BetterRecall checks the signature and the content before it runs the file.

When automatic updates are off, BetterRecall goes to GitHub only when you select "Check for updates". You then also miss the message that a signing key was withdrawn.

On a metered connection the automatic download waits. An update that replaces a withdrawn signing key does not wait, and a notification tells you.

## The About page

About shows the version, who signed it, the state of the no-network guarantee and the licences. To report a problem, see [Diagnostics & feedback](feedback.md).
