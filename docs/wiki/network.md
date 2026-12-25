---
title: What goes online
group: Privacy and security
order: 320
summary: When BetterRecall uses the internet, and what the no-network guarantee means.
related: updates, models, ai-features, integrations, programs
---
On its own, BetterRecall connects to two places:

- GitHub, to look for updates and download them.
- Hugging Face, to download models.

Your captures are not sent there. Both wait until you have agreed and finished the first pages. On a metered connection, automatic downloads wait. The exception is an update that replaces a withdrawn signing key.

## The no-network guarantee

Settings > Diagnostic & Feedback > About shows the state of the guarantee. "On" means that no feature is turned on that could take your history off this PC. It turns off, with the reason, when one of these is on:

- AI Features with a cloud provider, or with a local model that runs in the cloud
- AI clients (MCP) or scripts (IPC)
- The localhost API
- Recall Gate rules that can reach other computers or run programs
- Integrations with a host or address
- Saving files to a network folder

With Local AI, the state is "Not checked" until you use "Check connection", and "Not confirmed" when your server does not say where the model runs.

BetterRecall can only speak for itself. A program that you gave a capture to, or a server on this PC, can send it on.
