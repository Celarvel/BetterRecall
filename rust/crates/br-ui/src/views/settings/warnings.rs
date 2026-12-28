// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Questions before a setting is turned on.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOnWarning {
    Cloud { provider_label: String },
    Local,
    Gate,
    ScreenshotsOut,
    Http,
    Webhooks,
    HomeAssistant,
    LocalApi,
    Mcp,
    Ipc,
    TextRecognitionOff,
}

impl TurnOnWarning {
    pub fn for_change(key: &str, next: bool, ai: &crate::mock::AiSettings) -> Option<Self> {
        if next {
            Self::for_key(key, ai)
        } else {
            (key == "ocr.enabled").then_some(Self::TextRecognitionOff)
        }
    }

    fn for_key(key: &str, ai: &crate::mock::AiSettings) -> Option<Self> {
        Some(match key {
            "gate.enabled" => Self::Gate,
            "gate.screenshotsOut" => Self::ScreenshotsOut,
            "integrations.http" => Self::Http,
            "integrations.webhooks" => Self::Webhooks,
            "integrations.homeAssistant" => Self::HomeAssistant,
            "integrations.localApi" => Self::LocalApi,
            "mcp.enabled" => Self::Mcp,
            "ipc.enabled" => Self::Ipc,
            "ai.enabled" if !br_contracts::AiDefaults::leaves_pc(ai) => Self::Local,
            "ai.enabled" => Self::Cloud {
                provider_label: if br_contracts::AiDefaults::is_local(ai) {
                    ai.model.trim().to_string()
                } else {
                    provider_display_name(&ai.provider).to_string()
                },
            },
            _ => return None,
        })
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::Cloud { .. } | Self::Local => "ai.enabled",
            Self::Gate => "gate.enabled",
            Self::ScreenshotsOut => "gate.screenshotsOut",
            Self::Http => "integrations.http",
            Self::Webhooks => "integrations.webhooks",
            Self::HomeAssistant => "integrations.homeAssistant",
            Self::LocalApi => "integrations.localApi",
            Self::Mcp => "mcp.enabled",
            Self::Ipc => "ipc.enabled",
            Self::TextRecognitionOff => "ocr.enabled",
        }
    }

    pub fn value(&self) -> bool {
        *self != Self::TextRecognitionOff
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => "settings-ai-confirm",
            Self::Local => "settings-local-ai-confirm",
            Self::Gate => "settings-gate-confirm",
            Self::ScreenshotsOut => "settings-shots-confirm",
            Self::Http => "settings-http-confirm",
            Self::Webhooks => "settings-webhooks-confirm",
            Self::HomeAssistant => "settings-home-assistant-confirm",
            Self::LocalApi => "settings-local-api-confirm",
            Self::Mcp => "settings-mcp-confirm",
            Self::Ipc => "settings-ipc-confirm",
            Self::TextRecognitionOff => "settings-ocr-off-confirm",
        }
    }

    pub(super) fn title(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => tr("End the no-network guarantee?"),
            Self::Local => tr("Turn on Local AI?"),
            Self::Gate => tr("Turn on Recall Gate?"),
            Self::ScreenshotsOut => tr("Let Recall Gate send screenshots?"),
            Self::Http => tr("Turn on HTTP to other hosts?"),
            Self::Webhooks => tr("Turn on webhooks?"),
            Self::HomeAssistant => tr("Turn on Home Assistant?"),
            Self::LocalApi => tr("Turn on the localhost API?"),
            Self::Mcp => tr("Allow AI assistants (MCP)?"),
            Self::Ipc => tr("Allow scripts (IPC)?"),
            Self::TextRecognitionOff => tr("Turn off text recognition?"),
        }
    }

    fn primary(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => tr("Turn on and end guarantee"),
            Self::Gate => tr("Turn on Recall Gate"),
            Self::TextRecognitionOff => tr("Turn off"),
            Self::ScreenshotsOut
            | Self::Local
            | Self::Http
            | Self::Webhooks
            | Self::HomeAssistant
            | Self::LocalApi
            | Self::Mcp
            | Self::Ipc => tr("Turn on"),
        }
    }

    pub(super) fn message(&self) -> String {
        match self {
            Self::Cloud { provider_label } => trf(
                "This ends the no-network guarantee: BetterRecall will be able to send data to {0} over the internet.\n\n\
                 - Describe sends the image shown in the preview after you press Send. When redaction is on, that is the redacted copy.\n\
                 - AI Ask sends your question and the chat so far right away. It asks before it sends anything from your captures; with Bypass permissions on, it does not ask.\n\
                 - AI Rule Assist sends your request and the rule you edit. It shows the exact message the first time and whenever it hid details in it.\n\
                 - {1}'s own privacy terms apply to what you send.\n\
                 - Turn AI Features off to stop all of this.",
                &[provider_label, provider_label],
            ),
            Self::Local => tr(LOCAL_AI_ENABLE_TEXT).to_string(),
            Self::Gate => tr(GATE_ENABLE_TEXT).to_string(),
            Self::ScreenshotsOut => tr(SHOTS_OUT_ENABLE_TEXT).to_string(),
            Self::Http => tr(HTTP_ENABLE_TEXT).to_string(),
            Self::Webhooks => tr(WEBHOOKS_ENABLE_TEXT).to_string(),
            Self::HomeAssistant => tr(HOME_ASSISTANT_ENABLE_TEXT).to_string(),
            Self::LocalApi => tr(LOCAL_API_ENABLE_TEXT).to_string(),
            Self::Mcp => tr(MCP_WARNING).to_string(),
            Self::Ipc => tr(IPC_WARNING).to_string(),
            Self::TextRecognitionOff => tr("New screens can no longer be found by their text. Card numbers and other private text on screen stay readable in what BetterRecall saves. Only password boxes in the active window can still be hidden.").to_string(),
        }
    }
}

pub fn render_turn_on_dialog(
    w: &TurnOnWarning,
    t: &FluentTheme,
    on_ok: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    render_content_dialog_scroll(
        w.id(),
        w.title(),
        body(w.message()).text_color(t.text_primary).into_any_element(),
        w.primary(),
        tr("Cancel"),
        true,
        t,
        on_ok,
        on_cancel,
    )
}

// PRIVACY: moving AI Features to a cloud provider the user has not accepted yet needs the same warning as turning them on with it.
pub(super) fn provider_ends_guarantee(original: &crate::mock::Settings, working: &crate::mock::Settings, picked: &str) -> bool {
    let mut next = working.ai.clone();
    next.provider = picked.to_string();
    let accepted = |ai: &crate::mock::AiSettings| crate::mock::ai_ends_guarantee(ai) && ai.provider == picked;
    crate::mock::ai_ends_guarantee(&next) && !accepted(&working.ai) && !accepted(&original.ai)
}
