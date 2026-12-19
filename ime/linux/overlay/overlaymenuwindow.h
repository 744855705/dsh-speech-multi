#pragma once

#include "overlaymenu.h"

#include <QPoint>
#include <QRect>
#include <QString>
#include <QWidget>
#include <functional>
#include <vector>

class QScreen;
namespace LayerShellQt { class Window; }

/**
 * Wayland-safe floating context menu.
 *
 * Qt's QMenu popup needs an xdg_popup whose parent is a layer-shell surface; on
 * KDE Wayland that popup is immediately dismissed without pointer focus. This menu
 * is instead a small wl-layer-shell surface positioned at the pointer that paints
 * the menu rows, runs an item action on click, and closes after the pointer leaves
 * (or when the floating button is clicked). It never takes keyboard focus.
 */
class OverlayMenuWindow : public QWidget {
public:
    explicit OverlayMenuWindow(std::vector<OverlayMenuItem> items, QWidget *parent = nullptr);
    void openAt(const QPoint &globalPosition);
    void closeFromOutside() { closeMenu(); }

    std::function<void()> onClosed;

protected:
    void paintEvent(QPaintEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void enterEvent(QEnterEvent *event) override;
    void leaveEvent(QEvent *event) override;

private:
    void rebuildLayout();
    int indexAt(const QPointF &local) const;
    void closeMenu();

    bool wayland_ = false;
    LayerShellQt::Window *layer_ = nullptr;
    std::vector<OverlayMenuItem> items_;
    std::vector<QRectF> itemRects_;
    QRect screenGeometry_;
    QPoint menuOrigin_;
    int menuWidth_ = 200;
    int menuHeight_ = 0;
    int hovered_ = -1;
    bool closing_ = false;
    QTimer *leaveCloseTimer_ = nullptr;
};