---
title: Integrations
group: Recall Gate
order: 740
summary: Connect rules with web addresses, Home Assistant and your own tools.
asks: turn on the lights with Home Assistant | send a message to Discord or Slack from a rule | call a website from a rule | is it safe to give it a token
settings: integrations
keys: gate.allowHosts, integrations.http, integrations.webhooks, integrations.homeAssistant, integrations.homeAssistantUrl, integrations.localApi, integrations.localApiPort
related: recall-gate, localhost-api, network, programs
---
Integrations work with Recall Gate rules. All are off by default. Turning one on asks for Windows Hello or your password. Turning one off works at once.

- **HTTP to other hosts**: rules may call the addresses under **Websites rules can call**. Addresses on the internet need https.
- **Webhooks**: rules send a message to an address, signed when you give a secret.
- **Home Assistant**: rules can call services of your Home Assistant and start when something changes there. You need its address (**Home Assistant URL**) and a long-lived access token.
- **Localhost API**: programs on this PC can use BetterRecall over HTTP. It needs a token that is shown once. Any program that has the token can search your history, after you allowed it to read. **Localhost API port** 0 picks a free port. See [Localhost API](localhost-api.md).

Tokens and secrets are stored encrypted by Windows. They are not in your rules and not in exports.

While an integration can reach another computer, the no-network guarantee is off.
