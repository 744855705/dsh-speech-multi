#pragma once

#include <QColor>
#include <QIcon>
#include <QPainter>
#include <QRectF>
#include <QString>

/** Colour of the floating microphone button for one session state. */
QColor micStateColor(const QString &state);

/** Paint the rounded microphone button (icon and optional state badge). */
void paintMicIcon(QPainter &painter, const QRectF &bounds, const QString &state);

/** Build a multi-size QIcon for the tray/desktop entry. */
QIcon micIcon(const QString &state, int size = 64);
