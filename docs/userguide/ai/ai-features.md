---
about: providers, Local AI, sharing, limits
full: 2debc0bb8aec
---
`ai.enabled` "AI Features": default off. Normal search does not need it. `ai.askEnabled` "AI Ask": default on. `ai.ruleAssist` "AI Rule Assist": default on. Both and Describe need "AI Features". Settings > Inference & Performance > AI Features.

## What is sent
- Describe: picture, only after Send in preview.
- AI Ask: question at once; captures only after asking.
- AI Rule Assist: request plus edited rule.

Cloud provider: leaves the PC, provider terms, no-network guarantee off. Each send in audit log.

## Set up a cloud provider
1. `ai.provider` "Provider": `gemini` (default), `claude`, `openai-compatible`.
2. API key: encrypted for Windows account, never shown again.
3. `ai.model` "Model": default empty. `ai.endpoint` "Endpoint": default empty. Empty = provider default.

Provider may charge.

## Local AI
Provider `local`: Ollama, LM Studio, llama.cpp. Only addresses on this PC.
1. Start server, load model.
2. Detect, or type `ai.endpoint`.
3. "Check connection", pick model. Also checks whether model runs in the cloud.
- `ai.localApi` "Local server API": `openai` (default), `ollama`. Set by "Check connection".
- `ai.localVision` "Local model can read images": default off. While off, older pictures in a chat are not sent either.
- `ai.rulePlaceholders` "Hide secrets in rules sent to Local AI": default on. Cloud: always.

Server can send data on.

## What a chat may share
- `ai.share` "Capture details to share": `textImages` (default), `text`, `metadata` (time, app, site).
- `ai.chatMaxHits` "Captures per search": default 8, 1 to 20.
- `ai.chatMaxImages` "Images per search": default 3, 0 to 8.
- `ai.fullImages` "Larger images for the AI provider": default off. Up to 2048 px, costs more.

Pictures only after private text check.

## Limits and history
- `ai.dailyRequests` "Daily request limit": default 200. `ai.dailyTokens` "Daily token limit": default 500000. 0 = none. Warns at 80 %, stops at 100 %.
- `ai.chatHistory` "Save chat history": default on, encrypted. Off deletes saved chats.
