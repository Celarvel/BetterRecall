---
about: connections, no-network guarantee
full: d609745eea08
---
By itself connects only to GitHub (updates) and Hugging Face (models). Captures not sent. Updates and automatic model downloads wait for consent plus finished first pages, or one day of use after consent. `inference.amdPackages` on with `inference.amdMode` `on`: Windows may download AMD packages from Microsoft. Metered connection: automatic downloads wait, except urgent update (page updates) and update replacing a withdrawn signing key.

## The no-network guarantee
State: Settings > About. Off, with reason, when one is on:
- AI Features with cloud provider, or local model that runs in the cloud
- MCP or IPC
- Localhost API
- Recall Gate rules reaching other computers, sending screenshots there, or running programs
- Integrations with host or address
- Saving files to network folder

Local AI: "Not checked" before "Check connection"; "Not confirmed" if server does not say where the model runs. Covers BetterRecall only, not programs you gave a capture to.
