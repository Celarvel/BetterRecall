# AI Features

AI Features are optional functions that send chosen captures to an AI provider or to a model on the PC.

## What it does

Three functions exist. Describe explains one screenshot. AI Ask answers questions about the history. AI Rule Assist helps to write Recall Gate rules. All are off until the user turns on `ai.enabled` and picks a provider: Gemini, OpenAI or a compatible service, Claude, or a local server such as Ollama. The user sees what will be sent and approves it. A daily limit stops surprises.

## How it works

**Before anything leaves.** The agent makes the image smaller, reads its text again and covers private values in exactly this image. If that fails, the image is not sent. Text goes through its own filter: mail addresses, long numbers, tokens and parts of web addresses become `[redacted]`. `ai.share` sets the limit: details only, text, or text and images.

**AI Ask.**

1. The model gets the question and tools to search the history. At most 5 calls to the model per question.
2. When it wants to use captures, a card shows their text and images. The user can untick some, allow or deny.
3. Later answers in the same chat ask again only for captures that the user has not seen, or when more of a capture would be sent.
4. The answer names its sources as numbers that open the capture.

While a question is answered, the page shows the current step and the time. The steps (searches with the number of results, looks at apps, sound and screenshots) are saved encrypted with the answer. The answer has no message box, only the question has one.

**Bypass permissions in one chat** (new in 0.8.0). A switch below the Send button skips the card in this chat only. It is off for each new chat, and turning it on needs an identity check of the last 60 seconds. It is saved with the chat (`chats.bypass_to`, `chats.bypass_since`) and holds only for the AI server it was turned on for. The panic key and "Turn off" of all bypasses end it, and a restored backup never brings it back. The audit log notes when it is turned on or off.

A lock, a panic or turning AI off stops all chats. Since 0.8.0 the first press of the panic key keeps the saved chats and drops only unsaved ones and approvals; before, it deleted all chats. The second press deletes the chats with a message from the deleted minutes. Chats are stored encrypted. A chat that quotes a deleted capture is deleted too.

**Local AI.** The address must be on this PC. The app looks for Ollama, LM Studio and llama.cpp and asks which models can read images. Some local servers pass requests on to a cloud model. Since 0.8.0 only a model that is proven to run on the PC keeps the no-network guarantee.

**AI Rule Assist.** Secrets in the rule are replaced with placeholders such as `<secret-1>`. The user sees the text before it is sent. The answer is shown as a difference and must be accepted.

**API key.** Encrypted for the Windows account, never shown again and tied to one provider and address.

## Features

### Window checks and redaction

| Feature | Code entry point | Notes |
|---|---|---|
| Cloud describe redaction gate | `rust/crates/br-agent/src/privacy/describe_redactor.rs`, `AgentDescribeRedactor::new` | Runs text recognition and redaction again on the exact image before the preview is shown or sent. |

### AI functions in the core

| Feature | Code entry point | Notes |
|---|---|---|
| DPAPI API key store | `rust/crates/br-core/src/ai/api_key_store.rs`, `ApiKeyStore::set` | The key is encrypted for the Windows account and tied to one provider and address. |
| Cloud screenshot describer | `rust/crates/br-core/src/ai/cloud_describer.rs`, `CloudDescriber::describe` | Describes one screenshot. The user sees the exact redacted image first. |
| Streaming multi-turn chat | `rust/crates/br-core/src/ai/chat_service.rs`, `ChatService::send` | AI Ask: answers with search tools, sources and a daily limit (`ai.dailyRequests`, `ai.dailyTokens`). |
| Chat share gate & redaction | `rust/crates/br-core/src/ai/chat_share.rs`, `ChatShareGate::build` | `ai.share` sets how much of a capture may leave: details, text, or text and images. The user approves each capture. |
| Chat approval by shown content | `rust/crates/br-core/src/ai/chat_service.rs`, `Shown` | More content than shown before needs a new approval. |
| Cloud provider SSE adapters | `rust/crates/br-core/src/ai/providers/mod.rs`, `ChatProviders::for_provider` | OpenAI, Claude, Gemini and compatible servers. |
| Ollama native chat | `rust/crates/br-core/src/ai/providers/ollama_chat.rs`, `OllamaChat` | `ai.localApi` set to `ollama` uses Ollama's own interface. |
| One-shot AI completion | `rust/crates/br-core/src/ai/chat_service.rs`, `ChatService::complete_once` | One question without chat history, for AI Rule Assist. |
| Local AI probe | `rust/crates/br-core/src/ai/local_ai.rs`, `probe` | Asks a local server on this PC which models it has. Time limit 3 seconds. |
| Local AI port detect | `rust/crates/br-core/src/ai/local_ai.rs`, `detect` | Looks for Ollama (11434), LM Studio (1234) and llama.cpp (8080). |
| Local AI cloud-model flag | `rust/crates/br-core/src/ai/local_ai.rs`, `leaves_pc` | Finds local models that in truth run on another server. |
| Local AI proof mark | `rust/crates/br-contracts/src/settings.rs`, `AiDefaults::unchecked` | New in 0.8.0. `ai.localCheckedModel`, `ai.localCloudModel`: only a model that is proven to run on this PC keeps the no-network guarantee. |
| Local AI plain errors | `rust/crates/br-core/src/ai/local_ai.rs`, `plain_failure` | Error texts for users. Server errors count for the alert. |
| Local AI outcome hook | `rust/crates/br-core/src/ai/chat_service.rs`, `ChatService::set_local_outcome` | Tells the agent if the local server works. |
| AI Rule Assist redaction | `rust/crates/br-core/src/ai/rule_assist.rs`, `redact_rule` | Replaces secrets in a rule with placeholders before it is sent. Since 0.8.0 also login values. |
| AI Rule Assist restore | `rust/crates/br-core/src/ai/rule_assist.rs`, `restore` | Puts the secrets back. Placeholders that are missing or invented are marked. |
| Rule secrets for AI clients | `rust/crates/br-core/src/ai/rule_assist.rs`, `redact_for_mcp` | New in 0.8.0. The same placeholders when an AI client reads a rule. |
| AI Rule Assist prompt | `rust/crates/br-core/src/ai/rule_assist.rs`, `system_text` | The instructions for the model: the rule reference of the app. A rule may have up to 64,000 characters. |

### Shared types and settings

| Feature | Code entry point | Notes |
|---|---|---|
| AI feature switches | `rust/crates/br-contracts/src/settings.rs`, `AiDefaults::ask_on` | `ai.askEnabled`, `ai.ruleAssist`, `ai.rulePlaceholders`. |
| Local AI vision gate | `rust/crates/br-contracts/src/settings.rs`, `AiDefaults::share_rank` | `ai.localVision`: a local model gets images only when this is on. While it is off, pictures from earlier in a chat are left out of each question too (`ChatShareGate::sent_transcript`); the kept chat is not changed. |
| Ai.localApi | `rust/crates/br-contracts/src/settings.rs`, `AiSettings.local_api` | `ai.localApi`: `openai` or `ollama`. |
| Local AI provider | `rust/crates/br-contracts/src/settings.rs`, `AiDefaults::wire` | `ai.provider` set to `local`: only addresses on this PC are allowed. A key is optional. |

### Window program: start and platform

| Feature | Code entry point | Notes |
|---|---|---|
| Local AI + Rule Assist client | `rust/crates/br-ui/src/agent/client.rs`, `WireAgentApi::ai_probe` | Requests for the local server and AI Rule Assist. |

### Window program: pages

| Feature | Code entry point | Notes |
|---|---|---|
| AI Ask chat page | `rust/crates/br-ui/src/views/chat.rs`, `ChatPageView::new` | The AI Ask page with approvals and links to the sources. |
| AI text with formatting | `rust/crates/br-ui/src/views/ai_text.rs`, `ai_text` | Shows bold, lists, tables and code in AI Ask answers and Describe results. A source number such as [S1] opens that capture. All other links, pictures and HTML stay plain text; nothing is opened or loaded. |
| App names people know | `rust/crates/br-contracts/src/app_names.rs`, `label` | Shows "Microsoft Teams" for `ms-teams` in the app and in what AI Ask reads. A fixed list; other programs keep their program name. |
| AI Ask off state | `rust/crates/br-ui/src/views/chat_view.rs`, `ask_block_reason` | Says why AI Ask cannot be used now. |
| Cloud provider switch warning | `rust/crates/br-ui/src/views/settings/warnings.rs`, `provider_ends_guarantee` | Asks before a change from a local to a cloud provider. |
| Local AI setup card | `rust/crates/br-ui/src/views/settings/ai_cards.rs`, `SettingsShellView::render_local_ai_card` | Finds the local server, tests it and lists the models. |
| AI Features + Local AI UI | `rust/crates/br-ui/src/views/settings.rs`, `LOCAL_AI_ENABLE_TEXT` | The page AI Features with the local provider. |

## Settings

See `ai.*` in [settings](settings.md).

## Known limits

- What was sent to a provider cannot be taken back. Its rules apply.
- Redaction can miss something. The preview is the last check.
- The answers of a model can be wrong.
- Lite cannot give transcripts to AI Ask.
