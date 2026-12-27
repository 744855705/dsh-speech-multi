#include "overlaymenu.h"

#include <QAction>
#include <QMenu>

namespace {

OverlayMenuItem row(const QString &text, std::function<void()> action, bool disabled = false) {
    OverlayMenuItem item;
    item.text = text;
    item.action = std::move(action);
    item.disabled = disabled;
    return item;
}

OverlayMenuItem separator() {
    OverlayMenuItem item;
    item.separator = true;
    return item;
}

} // namespace

std::vector<OverlayMenuItem> buildOverlayMenuItems(const OverlayMenuContext &context,
                                                   const OverlayMenuActions &actions) {
    std::vector<OverlayMenuItem> items;
    // Header rows that describe the session; they are informational and therefore
    // rendered disabled, matching the macOS/Windows unified menu (3.3).
    const QString stateLabel = context.stateLabel.isEmpty() ? context.state : context.stateLabel;
    items.push_back(row(QStringLiteral("状态：") + stateLabel, nullptr, true));
    if (!context.providerName.isEmpty()) {
        items.push_back(row(QStringLiteral("引擎：") + context.providerName, nullptr, true));
    }
    const QString error = context.lastError.trimmed();
    if (!error.isEmpty()) {
        items.push_back(row(QStringLiteral("最近错误：") + error.left(40), nullptr, true));
    }
    items.push_back(separator());

    if (context.includeStateActions && context.state == "recording") {
        items.push_back(row(QStringLiteral("取消录音"), [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("cancel"));
        }));
        items.push_back(separator());
    } else if (context.includeStateActions && context.state == "preview") {
        items.push_back(row(QStringLiteral("确认上屏"), [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("confirm"));
        }));
        items.push_back(row(QStringLiteral("取消预览"), [trigger = actions.trigger]() {
            if (trigger) trigger(QStringLiteral("cancel"));
        }));
        items.push_back(separator());
    }

    items.push_back(row(QStringLiteral("打开设置…"), [open = actions.openSettings]() {
        if (open) open();
    }));
    if (context.trayAvailable) {
        items.push_back(row(context.ballVisible ? QStringLiteral("隐藏麦克风悬浮窗")
                                               : QStringLiteral("显示麦克风悬浮窗"),
                            [toggleBall = actions.toggleBall]() {
            if (toggleBall) toggleBall();
        }));
    }
    items.push_back(row(QStringLiteral("打开配置目录"), [open = actions.openConfig]() {
        if (open) open();
    }));
    items.push_back(separator());
    items.push_back(row(QStringLiteral("退出"), [quit = actions.exitApp]() {
        if (quit) quit();
    }));
    return items;
}

void populateOverlayMenu(QMenu *menu, const OverlayMenuContext &context, const OverlayMenuActions &actions) {
    menu->clear();
    const std::vector<OverlayMenuItem> items = buildOverlayMenuItems(context, actions);
    for (const OverlayMenuItem &item : items) {
        if (item.separator) {
            menu->addSeparator();
            continue;
        }
        QAction *action = menu->addAction(item.text);
        // Disabled rows are still visible so the menu can describe the session.
        action->setEnabled(!item.disabled);
        if (item.action) QObject::connect(action, &QAction::triggered, menu, item.action);
    }
}
