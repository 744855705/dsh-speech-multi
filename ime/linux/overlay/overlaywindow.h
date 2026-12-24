#pragma once

#include <QPoint>
#include <QRect>
#include <QString>
#include <QWidget>
#include <functional>
#include <optional>

class QScreen;
#ifdef HAVE_LAYERSHELLQT
namespace LayerShellQt { class Window; }
#endif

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

    /** Restore a persisted position; nullopt puts the button back in the default corner. */
    void setStoredPosition(const std::optional<QPoint> &position);
    /** Global rect of the button, used to anchor the status HUD above it. */
    QRect micGlobalRect() const;

    void placeAtDefault();
    void showOverlay();
    void hideOverlay();
    void toggleVisibility();

    std::function<void()> onClicked;
    std::function<void(const QPoint &)> onMenuRequested;
    /** Called after a drag that actually moved the button, so the caller can persist it. */
    std::function<void(const QPoint &)> onPositionCommitted;

protected:
    void paintEvent(QPaintEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mouseReleaseEvent(QMouseEvent *event) override;

private:
    QScreen *targetScreen() const;
    QRect availableGeometry() const;
    void bindScreen(QScreen *screen);
    void onScreenGeometryChanged();
    void refreshWorkArea();
    void clampPosition();
    void applyPosition();

    bool wayland_ = false;
#ifdef HAVE_LAYERSHELLQT
    LayerShellQt::Window *layer_ = nullptr;
#endif
    QScreen *connectedScreen_ = nullptr;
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
