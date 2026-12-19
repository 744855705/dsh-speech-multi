#include "iconpainter.h"

#include <QPainterPath>
#include <QPixmap>

QColor micStateColor(const QString &state) {
    if (state == "recording") return QColor(0xcf, 0x22, 0x2e);
    if (state == "preview") return QColor(0x1a, 0x7f, 0x37);
    if (state == "transcribing" || state == "preparing" || state == "loading") return QColor(0x6e, 0x77, 0x81);
    return QColor(0x1f, 0x6f, 0xeb);
}

void paintMicIcon(QPainter &painter, const QRectF &bounds, const QString &state) {
    painter.save();
    painter.setRenderHint(QPainter::Antialiasing, true);
    const qreal side = qMin(bounds.width(), bounds.height());
    const QRectF area(bounds.x() + (bounds.width() - side) / 2.0,
                      bounds.y() + (bounds.height() - side) / 2.0, side, side);
    const QColor colour = micStateColor(state);

    painter.setPen(Qt::NoPen);
    painter.setBrush(colour);
    painter.drawRoundedRect(area, side * 0.41, side * 0.41);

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

    if (state == "recording" || state == "preview") {
        const QRectF badge(area.x() + side * 0.59, area.y() + side * 0.59, side * 0.34, side * 0.34);
        painter.setPen(Qt::NoPen);
        painter.setBrush(Qt::white);
        painter.drawEllipse(badge);
        if (state == "recording") {
            const QRectF stop(badge.center().x() - side * 0.075, badge.center().y() - side * 0.075,
                              side * 0.15, side * 0.15);
            painter.setBrush(colour);
            painter.drawRoundedRect(stop, side * 0.025, side * 0.025);
        } else {
            QPainterPath check;
            check.moveTo(badge.x() + side * 0.075, badge.y() + side * 0.17);
            check.lineTo(badge.x() + side * 0.14, badge.y() + side * 0.24);
            check.lineTo(badge.x() + side * 0.26, badge.y() + side * 0.10);
            painter.setPen(QPen(colour, qMax<qreal>(1.2, side * 0.06), Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            painter.setBrush(Qt::NoBrush);
            painter.drawPath(check);
        }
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
