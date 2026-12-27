//! Canonical cross-platform IME UI specification (floating mic, status HUD, menu labels).
//!
//! The JSON source of truth lives in `ime/shared/ui-spec.json` and is embedded at compile time
//! so the shipped binary never depends on loose files on disk.

use serde_json::{json, Value};
use speech_protocol::parse_ime_ui_spec;

/// Embedded copy of `ime/shared/ui-spec.json`.
pub const UI_SPEC_JSON: &[u8] = include_bytes!("../../../../ime/shared/ui-spec.json");

/// Built-in fallback spec, matching the baseline `DEFAULT_UI_SPEC`.
#[must_use]
pub fn default_ui_spec() -> Value {
    json!({
        "version": 1,
        "floatingMic": {
            "shape": "rounded-square",
            "cornerRadiusRatio": 0.28,
            "sizeMin": 20,
            "sizeMax": 64,
            "sizeDefault": 30,
            "edgeMargin": 24,
            "dragThresholdPx": 4,
            "states": {
                "idle": { "bg": "#1F6FEB", "fg": "#FFFFFF", "opacity": 0.90, "hoverOpacity": 1.0, "badge": null, "label": "待机 — 点击开始语音输入" },
                "recording": { "bg": "#CF222E", "fg": "#FFFFFF", "opacity": 0.96, "hoverOpacity": 1.0, "badge": { "kind": "dot", "color": "#FF9E94" }, "label": "录音中 — 点击结束" },
                "busy": { "bg": "#6E7781", "fg": "#FFFFFF", "opacity": 0.92, "hoverOpacity": 1.0, "badge": { "kind": "ellipsis", "color": "#FFFFFF" }, "label": "处理中…" },
                "preview": { "bg": "#1A7F37", "fg": "#FFFFFF", "opacity": 0.96, "hoverOpacity": 1.0, "badge": { "kind": "check", "color": "#FFFFFF" }, "label": "识别完成 — 点击确认上屏" },
                "error": { "bg": "#D97706", "fg": "#FFFFFF", "opacity": 0.96, "hoverOpacity": 1.0, "badge": { "kind": "exclamation", "color": "#FFFFFF" }, "label": "语音输入失败" },
                "disconnected": { "bg": "#57606A", "fg": "#FFFFFF", "opacity": 0.55, "hoverOpacity": 0.75, "badge": { "kind": "slash", "color": "#FFFFFF" }, "label": "助手未连接" }
            }
        },
        "statusHud": {
            "bg": "#1C1C20",
            "bgAlpha": 0.92,
            "border": "#FFFFFF",
            "borderAlpha": 0.14,
            "borderWidth": 1,
            "cornerRadius": 10,
            "paddingY": 12,
            "paddingX": 14,
            "minWidth": 220,
            "maxWidth": 420,
            "titleFontPx": 14,
            "subtitleFontPx": 12,
            "errorDisplayMs": 5000,
            "offsetFromMicPx": 8,
            "states": {
                "recording": { "accent": "#FF9E94", "title": "● 录音中…", "subtitleHold": "松开快捷键结束", "subtitleToggle": "再次点击或按键结束" },
                "transcribing": { "accent": "#FFD88A", "title": "… 识别中", "subtitle": "正在调用本地语音引擎" },
                "preparing": { "accent": "#B6CCFF", "title": "… 准备模型中", "subtitle": "正在检查或下载模型资源" },
                "preview": { "accent": "#F5F5F5", "title": "识别结果预览", "subtitle": "Enter/点击 确认上屏 · Esc 取消" },
                "error": { "accent": "#FF8A80", "title": "⚠ 语音输入失败", "subtitle": "" }
            }
        },
        "menu": {
            "headerTitle": "DSH 语音输入法",
            "items": {
                "openSettings": "打开设置…",
                "toggleFloatingMicHide": "隐藏麦克风悬浮窗",
                "toggleFloatingMicShow": "显示麦克风悬浮窗",
                "openConfigDir": "打开配置目录",
                "permissions": "权限与授权…",
                "restartHelper": "重启输入法助手",
                "quit": "退出"
            }
        }
    })
}

/// Load the canonical cross-platform UI spec, falling back to the embedded default.
#[must_use]
pub fn load_ime_ui_spec() -> Value {
    if let Ok(text) = std::str::from_utf8(UI_SPEC_JSON) {
        if let Ok(spec) = parse_ime_ui_spec(text) {
            if let Ok(value) = serde_json::to_value(&spec) {
                if value.get("version").and_then(Value::as_u64) == Some(1) {
                    return value;
                }
            }
        }
    }
    default_ui_spec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_the_canonical_cross_platform_ui_spec() {
        let spec = load_ime_ui_spec();
        assert_eq!(spec["version"].as_u64(), Some(1));
        assert_eq!(
            spec["floatingMic"]["shape"].as_str(),
            Some("rounded-square")
        );
        assert_eq!(
            spec["floatingMic"]["states"]["idle"]["bg"].as_str(),
            Some("#1F6FEB")
        );
        assert_eq!(
            spec["floatingMic"]["states"]["recording"]["bg"].as_str(),
            Some("#CF222E")
        );
        assert_eq!(spec["statusHud"]["bg"].as_str(), Some("#1C1C20"));
        assert_eq!(spec["statusHud"]["errorDisplayMs"].as_u64(), Some(5000));
    }
}
