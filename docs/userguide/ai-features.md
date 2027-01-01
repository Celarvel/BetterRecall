---
title: AI Features
group: AI
order: 610
summary: Use a cloud provider or an AI server on this PC for AI Ask, Describe and rules.
asks: how do I set up Gemini or Claude with my key | #local-ai use Ollama instead of the cloud | #limits-and-history the AI stopped, it says limit reached | #what-is-sent what does the AI provider get to see | how much do the AI features cost
settings: ai
keys: ai.enabled, ai.askEnabled, ai.ruleAssist, ai.provider, ai.model, ai.endpoint, ai.localApi, ai.localVision, ai.rulePlaceholders, ai.share, ai.chatMaxHits, ai.chatMaxImages, ai.dailyRequests, ai.dailyTokens, ai.chatHistory, ai.fullImages
related: ai-ask, network, mcp, recall-gate
---
**AI Features** is off by default. Normal search does not need it. When it is on, you can use **AI Ask**, **AI Rule Assist** in the Recall Gate Editor, and the Describe button.

## What is sent

- Describe sends a picture only after you press Send in its preview.
- AI Ask sends your question at once, and asks before it sends anything from your captures.
- AI Rule Assist sends your request and the rule you edit.

With a cloud provider this leaves your PC, and the terms of the provider apply. The no-network guarantee is then off. Each send is in the audit log.

## Set up a cloud provider

1. Choose the **Provider**: Google Gemini, Anthropic Claude, or a server that is compatible with OpenAI.
2. Save your API key. It is stored encrypted for your Windows account and not shown again.
3. **Model** and **Endpoint** can stay empty. Then the default of the provider is used.

The provider may charge you for use.

## Local AI

Choose "Local AI (on this PC)" to use a server such as Ollama, LM Studio or llama.cpp. BetterRecall accepts only an address on this PC.

1. Start your server and load a model.
2. Use Detect, or type the address in **Endpoint**.
3. Select "Check connection" and pick a model. This also checks whether the model runs in the cloud.

- **Local server API**: how BetterRecall talks to the server. "Check connection" sets it.
- **Local model can read images**: turn it on only when the model accepts pictures. While it is off, older pictures in a chat are not sent either.
- **Hide secrets in rules sent to Local AI**: replaces tokens and similar with placeholders. Cloud providers always get placeholders.

The server is a separate program. BetterRecall can't stop it from sending data on.

## What a chat may share

- **Capture details to share**: text and images, only text, or only time, app and website.
- **Captures per search** and **Images per search**: how much one search in a chat may share.
- **Larger images for the AI provider**: sends the stored screenshot, up to 2048 pixels, instead of a smaller one. It can show more of the screen and costs more.

A picture is sent only after BetterRecall has checked it for private text.

## Limits and history

- **Daily request limit** and **Daily token limit**: 200 requests and 500,000 tokens by default. 0 means no limit. BetterRecall warns at 80 % and stops at 100 %.
- **Save chat history**: keeps chats encrypted. Turning it off deletes saved chats.
