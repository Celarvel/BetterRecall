---
about: HTTP, webhooks, Home Assistant, localhost
full: aa86304fc7b0
---
For Recall Gate rules. On: Windows Hello or password. Off: at once. Settings > Privacy & Security > Integrations.
- `integrations.http` "HTTP to other hosts": default off. Internet: https only.
- `gate.allowHosts` "Websites rules can call": default empty. Addresses for `integrations.http` and webhooks; this PC always works.
- `integrations.webhooks` "Webhooks": default off. message to an address, signed if secret given.
- `integrations.homeAssistant` "Home Assistant": default off. call services, start on state changes. Needs `integrations.homeAssistantUrl` "Home Assistant URL" (default empty) and long-lived access token.
- `integrations.localApi` "Localhost API": default off. HTTP on this PC, token shown once. Token holder can search history after read approval. `integrations.localApiPort` "Localhost API port": default 0 = free port. Page localhost-api.

Tokens and secrets: encrypted by Windows, not in rules or exports. Integration that can reach another computer: no-network guarantee off.
