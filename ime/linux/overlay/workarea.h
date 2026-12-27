#pragma once

#include <QByteArray>
#include <QRect>

/**
 * Subtract the visible Plasma panels for one screen from fallback. The payload is
 * the JSON array printed by PlasmaShell.evaluateScript (panels()).
 */
QRect workAreaFromPlasmaPanels(const QByteArray &payload, const QRect &fallback, int screenIndex);
