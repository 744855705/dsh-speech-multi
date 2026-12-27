//! Strongly typed model of the shared IME visual specification.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Badge drawn beside a floating-mic state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBadge {
    pub kind: String,
    pub color: String,
}

/// One visual state of the floating microphone button.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingMicState {
    pub bg: String,
    pub fg: String,
    pub opacity: f64,
    pub hover_opacity: f64,
    pub badge: Option<UiBadge>,
    pub label: String,
}

/// Floating microphone visual tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingMicSpec {
    pub shape: String,
    pub corner_radius_ratio: f64,
    pub size_min: u32,
    pub size_max: u32,
    pub size_default: u32,
    pub edge_margin: u32,
    pub drag_threshold_px: u32,
    pub states: BTreeMap<String, FloatingMicState>,
}

/// One visual state of the status HUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusHudState {
    pub accent: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_hold: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_toggle: Option<String>,
}

/// Status HUD visual tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusHudSpec {
    pub bg: String,
    pub bg_alpha: f64,
    pub border: String,
    pub border_alpha: f64,
    pub border_width: u32,
    pub corner_radius: u32,
    pub padding_y: u32,
    pub padding_x: u32,
    pub min_width: u32,
    pub max_width: u32,
    pub title_font_px: u32,
    pub subtitle_font_px: u32,
    pub error_display_ms: u32,
    pub offset_from_mic_px: u32,
    pub states: BTreeMap<String, StatusHudState>,
}

/// Menu labels shared across native shells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuSpec {
    pub header_title: String,
    pub items: BTreeMap<String, String>,
}

/// Full IME visual specification from ime/shared/ui-spec.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeUiSpec {
    pub version: u32,
    pub floating_mic: FloatingMicSpec,
    pub status_hud: StatusHudSpec,
    pub menu: MenuSpec,
}

/// Parse the IME UI specification text.
pub fn parse_ime_ui_spec(text: &str) -> Result<ImeUiSpec, serde_json::Error> {
    serde_json::from_str(text)
}
