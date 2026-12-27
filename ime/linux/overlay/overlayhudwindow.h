#pragma once

#include <QColor>
#include <QRect>
#include <QString>
#include <QWidget>
#include <optional>

class QTimer;
#ifdef HAVE_LAYERSHELLQT
namespace LayerShellQt { class Window; }
#endif

/**
 * Cross-desktop, click-through status HUD.
 *
 * Mirrors the macOS/Windows HUD: a dark rounded card placed above the floating
 * microphone that never steals focus and never receives mouse input. On Wayland it
 * is a wl-layer-shell overlay surface (KeyboardInteractivityNone); on X11 it is a
 * frameless always-on-top Tool window with WA_TransparentForMouseEvents.
 */
class OverlayHudWindow : public QWidget {
public:
    explicit OverlayHudWindow(QWidget *parent = nullptr);

    void setHudEnabled(bool enabled);
    bool hudEnabled() const { return hudEnabled_; }
    /** Global rect of the floating microphone; the card is anchored above it. */
    void setAnchorRect(const QRect &globalMicRect);

    /** Present a helper state; the preview text is used by the preview state. */
    void applyState(const QString &state, const QString &triggerSource, const QString &previewText);
    /** Show the error card for expiresMs milliseconds (defaults to the spec value). */
    void showError(const QString &message, int expiresMs);
    /** Hide on idle unless an error is preserved for the rest of its display window. */
    void dismissIdle(bool preserveError);
    void hideHud();

protected:
    void paintEvent(QPaintEvent *event) override;

private:
    void presentCard(const QString &title, const QString &subtitle, const QColor &accent);
    void relayout();
    void reposition();
    QRect targetGlobalRect() const;
    void updateLayerMargins(const QPoint &topLeft);

    bool hudEnabled_ = true;
    bool errorActive_ = false;
    bool visible_ = false;
    bool wayland_ = false;
#ifdef HAVE_LAYERSHELLQT
    LayerShellQt::Window *layer_ = nullptr;
#endif
    QTimer *errorTimer_ = nullptr;
    QString title_;
    QString subtitle_;
    QColor accent_;
    QRect anchorRect_;
    int width_ = 220;
    int height_ = 72;
};
