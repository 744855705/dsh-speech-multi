#include "workarea.h"

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QJsonParseError>
#include <QJsonValue>
#include <algorithm>

namespace {
constexpr int kFloatingPanelMargin = 8;
}

QRect workAreaFromPlasmaPanels(const QByteArray &payload, const QRect &fallback, int screenIndex) {
    QJsonParseError parseError{};
    const QJsonDocument document = QJsonDocument::fromJson(payload.trimmed(), &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isArray()) return fallback;
    int insetTop = 0, insetLeft = 0, insetRight = 0, insetBottom = 0;
    for (const QJsonValue &value : document.array()) {
        const QJsonObject panel = value.toObject();
        if (panel.value(QStringLiteral("screen")).toInt(-1) != screenIndex) continue;
        if (panel.value(QStringLiteral("hiding")).toString() != QStringLiteral("none")) continue;
        const QString location = panel.value(QStringLiteral("location")).toString();
        const bool vertical = location == QStringLiteral("left") || location == QStringLiteral("right");
        const int thickness = vertical ? panel.value(QStringLiteral("width")).toInt(0)
                                       : panel.value(QStringLiteral("height")).toInt(0);
        if (thickness <= 0) continue;
        const int inset = thickness + (panel.value(QStringLiteral("floating")).toBool() ? kFloatingPanelMargin : 0);
        if (location == QStringLiteral("bottom")) insetBottom = std::max(insetBottom, inset);
        else if (location == QStringLiteral("top")) insetTop = std::max(insetTop, inset);
        else if (location == QStringLiteral("left")) insetLeft = std::max(insetLeft, inset);
        else if (location == QStringLiteral("right")) insetRight = std::max(insetRight, inset);
    }
    QRect area = fallback.adjusted(insetLeft, insetTop, -insetRight, -insetBottom);
    if (area.width() <= 0 || area.height() <= 0) return fallback;
    return area;
}
