---
about: HTTP, webhooks, Home Assistant, localhost
full: 799b5c476f7a
---
For Recall Gate rules. All default off. On: Windows Hello or password. Off: at once. Settings > Privacy & Security > Integrations.
- `integrations.http` "HTTP to other hosts": hosts in `gate.allowHosts`. Internet: https only.
- `integrations.webhooks` "Webhooks": message to an address, signed if secret given.
- `integrations.homeAssistant` "Home Assistant": call services, start on state changes. Needs `integrations.homeAssistantUrl` "Home Assistant URL" and long-lived access token.
- `integrations.localApi` "Localhost API": HTTP on this PC, token shown once. Token holder can search history after read approval. `integrations.localApiPort` "Localhost API port": default 0 = free port. Page localhost-api.

Tokens and secrets: encrypted by Windows, not in rules or exports. Integration that can reach another computer: no-network guarantee off.
