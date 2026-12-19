#pragma once

#include <QPoint>
#include <QRect>
#include <QString>
#include <QWidget>
#include <functional>

class QScreen;
namespace LayerShellQt { class Window; }

/**
 * Topmost, no-activate floating microphone button.
 *
 * On Wayland it is a wl-layer-shell overlay surface anchored to the primary
 * screen; on X11 it is a frameless Tool window. Both use logical pixels, so
 * Qt's high-DPI scaling matches the Windows system-DPI scaling.
 */
class OverlayWindow : public QWidget {
public:
    explicit OverlayWindow(QWidget *parent = nullptr);

    int micSize() const { return micSize_; }
    void setMicSize(int size);
    const QString &state() const { return state_; }
    void setState(const QString &state);

    void placeAtDefault();
    void showOverlay();
    void hideOverlay();
    void toggleVisibility();

    std::function<void()> onClicked;
    std::function<void(const QPoint &)> onMenuRequested;

protected:
    void paintEvent(QPaintEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mouseReleaseEvent(QMouseEvent *event) override;

private:
    QScreen *targetScreen() const;
    QRect availableGeometry() const;
    void refreshWorkArea();
    void clampPosition();
    void applyPosition();

    bool wayland_ = false;
    LayerShellQt::Window *layer_ = nullptr;
    int micSize_ = 30;
    QRect workArea_;
    QScreen *workAreaScreen_ = nullptr;
    int workAreaGeneration_ = 0;
    bool userMoved_ = false;
    QString state_ = QStringLiteral("idle");
    QPoint position_;
    bool pressing_ = false;
    bool dragging_ = false;
    QPointF pressLocal_;
    QPointF lastLocal_;
};