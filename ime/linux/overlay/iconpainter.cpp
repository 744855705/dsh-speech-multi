#include "iconpainter.h"

#include <QPainterPath>
#include <QPixmap>

namespace {

/** Corner radius of the squircle is 28% of the side (ui-spec floatingMic.cornerRadiusRatio). */
constexpr qreal kCornerRadiusRatio = 0.28;

/** ui-spec floatingMic.states[*].opacity. */
qreal stateOpacity(const QString &state) {
    if (state == "idle") return 0.90;
    if (state == "disconnected") return 0.55;
    if (state == "recording" || state == "preview" || state == "error") return 0.96;
    return 0.92;
}

/** Merge transcribing/preparing/loading and the unknown default into the busy visual. */
QString canonicalState(const QString &state) {
    if (state == "transcribing" || state == "preparing" || state == "loading") return "busy";
    if (state == "recording" || state == "preview" || state == "error" || state == "disconnected") return state;
    return "idle";
}

} // namespace

QColor micStateColor(const QString &state) {
    const QString canonical = canonicalState(state);
    if (canonical == "recording") return QColor(0xcf, 0x22, 0x2e);
    if (canonical == "preview") return QColor(0x1a, 0x7f, 0x37);
    if (canonical == "busy") return QColor(0x6e, 0x77, 0x81);
    if (canonical == "error") return QColor(0xd9, 0x77, 0x06);
    if (canonical == "disconnected") return QColor(0x57, 0x60, 0x6a);
    return QColor(0x1f, 0x6f, 0xeb);
}

void paintMicIcon(QPainter &painter, const QRectF &bounds, const QString &state) {
    painter.save();
    painter.setRenderHint(QPainter::Antialiasing, true);
    const qreal side = qMin(bounds.width(), bounds.height());
    const QRectF area(bounds.x() + (bounds.width() - side) / 2.0,
                      bounds.y() + (bounds.height() - side) / 2.0, side, side);
    const QString canonical = canonicalState(state);
    const QColor colour = micStateColor(state);

    painter.setOpacity(stateOpacity(state));
    painter.setPen(Qt::NoPen);
    painter.setBrush(colour);
    painter.drawRoundedRect(area, side * 0.28, side * 0.28);

    // Microphone body, cradle, stem and base.
    const QPen glyphPen(Qt::white, qMax<qreal>(1.2, side * 0.075), Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin);
    painter.setPen(glyphPen);
    painter.setBrush(Qt::white);
    const QRectF body(area.x() + side * 0.38, area.y() + side * 0.15, side * 0.24, side * 0.40);
    painter.drawRoundedRect(body, body.width() / 2.0, body.width() / 2.0);
    painter.setBrush(Qt::NoBrush);
    painter.drawArc(QRectF(area.x() + side * 0.29, area.y() + side * 0.29, side * 0.42, side * 0.36),
                    190 * 16, 160 * 16);
    painter.drawLine(QPointF(area.x() + side * 0.5, area.y() + side * 0.66),
                     QPointF(area.x() + side * 0.5, area.y() + side * 0.81));
    painter.drawLine(QPointF(area.x() + side * 0.36, area.y() + side * 0.82),
                     QPointF(area.x() + side * 0.64, area.y() + side * 0.82));

    if (canonical == "idle") {
        painter.restore();
        return;
    }

    // White badge circle in the lower-right corner, present in every non-idle state.
    const QRectF badge(area.x() + side * 0.59, area.y() + side * 0.59, side * 0.34, side * 0.34);
    painter.setOpacity(stateOpacity(state));
    painter.setPen(Qt::NoPen);
    painter.setBrush(Qt::white);
    painter.drawEllipse(badge);
    const QPen badgePen(colour, qMax<qreal>(1.2, side * 0.06), Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin);

    if (canonical == "recording") {
        const QRectF stop(badge.center().x() - side * 0.075, badge.center().y() - side * 0.075,
                          side * 0.15, side * 0.15);
        painter.setPen(Qt::NoPen);
        painter.setBrush(colour);
        painter.drawRoundedRect(stop, side * 0.025, side * 0.025);
    } else if (canonical == "busy") {
        painter.setPen(Qt::NoPen);
        painter.setBrush(colour);
        const qreal dotRadius = side * 0.025;
        for (int index = -1; index <= 1; ++index) {
            painter.drawEllipse(QPointF(badge.center().x() + index * side * 0.07, badge.center().y()),
                                dotRadius, dotRadius);
        }
    } else if (canonical == "preview") {
        QPainterPath check;
        check.moveTo(badge.x() + side * 0.075, badge.y() + side * 0.17);
        check.lineTo(badge.x() + side * 0.14, badge.y() + side * 0.24);
        check.lineTo(badge.x() + side * 0.26, badge.y() + side * 0.10);
        painter.setPen(badgePen);
        painter.setBrush(Qt::NoBrush);
        painter.drawPath(check);
    } else if (canonical == "error") {
        painter.setPen(badgePen);
        painter.setBrush(Qt::NoBrush);
        painter.drawLine(QPointF(badge.center().x(), badge.y() + side * 0.09),
                         QPointF(badge.center().x(), badge.y() + side * 0.20));
        painter.setPen(Qt::NoPen);
        painter.setBrush(colour);
        painter.drawEllipse(QPointF(badge.center().x(), badge.y() + side * 0.255), side * 0.021, side * 0.021);
    } else {
        // disconnected: a slash through the badge.
        painter.setPen(badgePen);
        painter.setBrush(Qt::NoBrush);
        painter.drawLine(QPointF(badge.x() + side * 0.09, badge.y() + side * 0.25),
                         QPointF(badge.x() + side * 0.25, badge.y() + side * 0.09));
    }
    painter.restore();
}

QIcon micIcon(const QString &state, int size) {
    QIcon icon;
    for (int dimension : {24, 32, 48, 64, 128}) {
        if (size > 0 && dimension > size && dimension != 24) continue;
        QPixmap pixmap(dimension, dimension);
        pixmap.fill(Qt::transparent);
        QPainter painter(&pixmap);
        paintMicIcon(painter, QRectF(0, 0, dimension, dimension), state);
        painter.end();
        icon.addPixmap(pixmap);
    }
    return icon;
}
