#include "overlaymenu.h"

#include <QAction>
#include <QMenu>

std::vector<OverlayMenuItem> buildOverlayMenuItems(const QString &state, bool ballVisible, bool trayAvailable,
                                                   bool includeStateActions, const OverlayMenuActions &actions) {
    std::vector<OverlayMenuItem> items;
    if (includeStateActions && state == "recording") {
        items.push_back({QStringLiteral("取消录音"), false, [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("cancel"));
        }});
        items.push_back({QString(), true, nullptr});
    } else if (includeStateActions && state == "preview") {
        items.push_back({QStringLiteral("确认上屏"), false, [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("confirm"));
        }});
        items.push_back({QStringLiteral("取消预览"), false, [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("cancel"));
        }});
        items.push_back({QString(), true, nullptr});
    }
    items.push_back({QStringLiteral("设置..."), false, [open = actions.openSettings]() {
        if (open) open();
    }});
    if (trayAvailable) {
        items.push_back({ballVisible ? QStringLiteral("隐藏麦克风悬浮窗") : QStringLiteral("显示麦克风悬浮窗"),
                         false, [toggleBall = actions.toggleBall]() {
            if (toggleBall) toggleBall();
        }});
    }
    items.push_back({QStringLiteral("打开配置目录"), false, [open = actions.openConfig]() {
        if (open) open();
    }});
    items.push_back({QStringLiteral("退出"), false, [quit = actions.exitApp]() {
        if (quit) quit();
    }});
    return items;
}

void populateOverlayMenu(QMenu *menu, const QString &state, bool ballVisible, bool trayAvailable,
                         bool includeStateActions, const OverlayMenuActions &actions) {
    menu->clear();
    const std::vector<OverlayMenuItem> items = buildOverlayMenuItems(state, ballVisible, trayAvailable,
                                                                   includeStateActions, actions);
    for (const OverlayMenuItem &item : items) {
        if (item.separator) {
            menu->addSeparator();
            continue;
        }
        QAction *action = menu->addAction(item.text);
        if (item.action) QObject::connect(action, &QAction::triggered, menu, item.action);
    }
}
