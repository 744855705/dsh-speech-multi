#pragma once

#include <QString>
#include <functional>
#include <vector>

class QMenu;

/** Actions behind the state-sensitive floating/tray menu. */
struct OverlayMenuActions {
    std::function<void(const QString &action)> trigger;
    std::function<void()> toggleBall;
    std::function<void()> openSettings;
    std::function<void()> openConfig;
    std::function<void()> exitApp;
};

/** One row of the shared menu model. A separator has an empty text and no action. */
struct OverlayMenuItem {
    QString text;
    bool separator = false;
    std::function<void()> action;
};

/**
 * Build the Windows-aligned menu rows. The floating button menu has state-sensitive
 * items first (recording: 取消录音; preview: 确认上屏, 取消预览) followed by 设置...,
 * 隐藏/显示麦克风悬浮窗 (when a tray exists), 打开配置目录 and 退出. The tray menu omits
 * the state-sensitive items, matching the Windows tray helper.
 */
std::vector<OverlayMenuItem> buildOverlayMenuItems(const QString &state, bool ballVisible, bool trayAvailable,
                                                   bool includeStateActions, const OverlayMenuActions &actions);

/** Populate a QMenu (tray menu, X11 floating menu) from the shared menu model. */
void populateOverlayMenu(QMenu *menu, const QString &state, bool ballVisible, bool trayAvailable,
                         bool includeStateActions, const OverlayMenuActions &actions);
