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
    bool disabled = false;
    std::function<void()> action;
};

/** Session facts the unified menu renders as header rows. */
struct OverlayMenuContext {
    QString state;
    QString stateLabel;
    QString providerName;
    QString lastError;
    bool ballVisible = true;
    bool trayAvailable = false;
    bool includeStateActions = false;
};

/**
 * Build the Windows/macOS-aligned menu rows:
 *   状态：<label> (disabled), 引擎：<provider> (disabled), 最近错误：<40 chars>
 *   (disabled), separator, state actions (取消录音 / 确认上屏 取消预览), 打开设置…,
 *   隐藏/显示麦克风悬浮窗, 打开配置目录, separator, 退出.
 */
std::vector<OverlayMenuItem> buildOverlayMenuItems(const OverlayMenuContext &context,
                                                   const OverlayMenuActions &actions);

/** Populate a QMenu (tray menu, X11 floating menu) from the shared menu model. */
void populateOverlayMenu(QMenu *menu, const OverlayMenuContext &context, const OverlayMenuActions &actions);
