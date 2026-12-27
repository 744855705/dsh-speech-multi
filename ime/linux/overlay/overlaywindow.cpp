#include "overlaywindow.h"

#include "iconpainter.h"
#include "workarea.h"

#ifdef HAVE_LAYERSHELLQT
#include <LayerShellQt/window.h>
#endif

#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QGuiApplication>
#include <QMouseEvent>
#include <QPainter>
#include <QScreen>
#include <QWindow>
#include <algorithm>

namespace {
constexpr int kMicSizeMin = 20;
constexpr int kMicSizeMax = 64;
constexpr int kMicSizeDefault = 30;
constexpr int kEdgeMargin = 24;
constexpr int kDragThreshold = 4;

/**
 * Plasma panels reserve screen space through layer-shell exclusive zones, which
 * Qt's QScreen::availableGeometry() does not subtract on Wayland. The running
 * Plasma shell reports visible panels; workAreaFromPlasmaPanels() subtracts their
 * thickness (height for horizontal panels, width for vertical panels).
 */
QRect plasmaWorkArea(const QDBusMessage &reply, const QRect &fallback, int screenIndex) {
    const QByteArray payload = reply.type() == QDBusMessage::ReplyMessage && !reply.arguments().isEmpty()
        ? reply.arguments().constFirst().toString().trimmed().toUtf8() : QByteArray();
    return workAreaFromPlasmaPanels(payload, fallback, screenIndex);
}
} // namespace

OverlayWindow::OverlayWindow(QWidget *parent) : QWidget(parent), micSize_(kMicSizeDefault) {
    setWindowFlags(Qt::FramelessWindowHint | Qt::WindowStaysOnTopHint | Qt::Tool | Qt::WindowDoesNotAcceptFocus);
    setAttribute(Qt::WA_TranslucentBackground, true);
    setAttribute(Qt::WA_NoSystemBackground, true);
    setAttribute(Qt::WA_ShowWithoutActivating, true);
    setFocusPolicy(Qt::NoFocus);
    setCursor(Qt::PointingHandCursor);
    setWindowTitle(QStringLiteral("DSH 语音输入 — 悬浮麦克风"));
    setFixedSize(micSize_, micSize_);

    wayland_ = QGuiApplication::platformName().startsWith(QStringLiteral("wayland"));
#ifdef HAVE_LAYERSHELLQT
    if (wayland_) {
        createWinId();
        if (QWindow *handle = windowHandle()) {
            // Force the platform window before assigning the layer-shell role so Qt
            // applies the role to this surface before it is created.
            handle->create();
            layer_ = LayerShellQt::Window::get(handle);
            if (layer_ != nullptr) {
                layer_->setLayer(LayerShellQt::Window::LayerOverlay);
                LayerShellQt::Window::Anchors anchors;
                anchors.setFlag(LayerShellQt::Window::AnchorTop);
                anchors.setFlag(LayerShellQt::Window::AnchorLeft);
                layer_->setAnchors(anchors);
                layer_->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
                layer_->setExclusiveZone(-1);
                layer_->setActivateOnShow(false);
                layer_->setScope(QStringLiteral("dsh-speech-ime-overlay"));
                layer_->setDesiredSize(QSize(micSize_, micSize_));
                if (QScreen *screen = targetScreen()) layer_->setScreen(screen);
            }
        }
    }
#endif
    // Bind the primary screen once and re-bind only when the primary actually changes;
    // connecting unconditionally on every primaryScreenChanged duplicated the same
    // QScreen connections and refreshed the work area several times per event (L-08).
    bindScreen(QGuiApplication::primaryScreen());
    connect(qGuiApp, &QGuiApplication::primaryScreenChanged, this, [this](QScreen *screen) {
#ifdef HAVE_LAYERSHELLQT
        if (layer_ != nullptr && screen != nullptr) layer_->setScreen(screen);
#endif
        bindScreen(screen);
        onScreenGeometryChanged();
    });
    refreshWorkArea();
    placeAtDefault();
}

void OverlayWindow::bindScreen(QScreen *screen) {
    if (screen == connectedScreen_) return;
    if (connectedScreen_ != nullptr) {
        disconnect(connectedScreen_, &QScreen::availableGeometryChanged, this, nullptr);
        disconnect(connectedScreen_, &QScreen::geometryChanged, this, nullptr);
    }
    connectedScreen_ = screen;
    if (connectedScreen_ != nullptr) {
        connect(connectedScreen_, &QScreen::availableGeometryChanged, this,
                [this](const QRect &) { onScreenGeometryChanged(); });
        connect(connectedScreen_, &QScreen::geometryChanged, this,
                [this](const QRect &) { onScreenGeometryChanged(); });
    }
}

void OverlayWindow::onScreenGeometryChanged() {
    refreshWorkArea();
    clampPosition();
    applyPosition();
}

QScreen *OverlayWindow::targetScreen() const {
    return QGuiApplication::primaryScreen();
}

void OverlayWindow::refreshWorkArea() {
    QScreen *screen = targetScreen();
    const QRect fallback = screen != nullptr ? screen->availableGeometry() : QRect(0, 0, 1280, 720);
    const bool plasma = wayland_ && screen != nullptr
        && qEnvironmentVariable("XDG_CURRENT_DESKTOP").contains(QStringLiteral("KDE"), Qt::CaseInsensitive);
    if (!plasma) {
        workArea_ = fallback;
        workAreaScreen_ = screen;
        return;
    }
    if (!workArea_.isValid() || workAreaScreen_ != screen) {
        workArea_ = fallback;
        workAreaScreen_ = screen;
    }
    const int screenIndex = QGuiApplication::screens().indexOf(screen);
    if (screenIndex < 0) return;
    const int generation = ++workAreaGeneration_;
    const QString script = QStringLiteral(
        "var out=[]; var ps=panels(); for(var i=0;i<ps.length;i++){var p=ps[i];"
        "out.push({screen:p.screen,location:p.location,width:p.width,height:p.height,hiding:p.hiding,floating:p.floating});}"
        " print(JSON.stringify(out));");
    QDBusMessage message = QDBusMessage::createMethodCall(
        QStringLiteral("org.kde.plasmashell"), QStringLiteral("/PlasmaShell"),
        QStringLiteral("org.kde.PlasmaShell"), QStringLiteral("evaluateScript"));
    message << script;
    QDBusPendingCallWatcher *watcher = new QDBusPendingCallWatcher(
        QDBusConnection::sessionBus().asyncCall(message, 400), this);
    connect(watcher, &QDBusPendingCallWatcher::finished, this,
            [this, watcher, fallback, screenIndex, generation, screen](QDBusPendingCallWatcher *) {
                const QRect parsed = plasmaWorkArea(watcher->reply(), fallback, screenIndex);
                watcher->deleteLater();
                if (generation != workAreaGeneration_ || screen != targetScreen()) return;
                workArea_ = parsed;
                workAreaScreen_ = screen;
                if (!userMoved_) placeAtDefault();
                else {
                    clampPosition();
                    applyPosition();
                }
                update();
            });
}

QRect OverlayWindow::availableGeometry() const {
    if (workArea_.isValid()) return workArea_;
    QScreen *screen = targetScreen();
    if (screen != nullptr) return screen->availableGeometry();
    return QRect(0, 0, 1280, 720);
}

void OverlayWindow::clampPosition() {
    const QRect area = availableGeometry();
    const int maxX = area.x() + std::max(0, area.width() - micSize_);
    const int maxY = area.y() + std::max(0, area.height() - micSize_);
    position_.setX(std::clamp(position_.x(), area.x(), maxX));
    position_.setY(std::clamp(position_.y(), area.y(), maxY));
}

void OverlayWindow::applyPosition() {
#ifdef HAVE_LAYERSHELLQT
    if (layer_ != nullptr) {
        QScreen *screen = targetScreen();
        const QRect geometry = screen != nullptr ? screen->geometry() : QRect(0, 0, 0, 0);
        const int marginX = std::max(0, position_.x() - geometry.x());
        const int marginY = std::max(0, position_.y() - geometry.y());
        layer_->setDesiredSize(QSize(micSize_, micSize_));
        layer_->setMargins(QMargins(marginX, marginY, 0, 0));
        return;
    }
#endif
    move(position_);
}

void OverlayWindow::placeAtDefault() {
    const QRect area = availableGeometry();
    position_ = QPoint(area.x() + area.width() - micSize_ - kEdgeMargin,
                       area.y() + area.height() - micSize_ - kEdgeMargin);
    userMoved_ = false;
    clampPosition();
    applyPosition();
}

void OverlayWindow::setStoredPosition(const std::optional<QPoint> &position) {
    // A null stored position means "reset to the default corner"; anything else is
    // clamped into the current work area so a saved point from a removed monitor
    // never puts the button off-screen.
    if (!position.has_value()) {
        placeAtDefault();
        return;
    }
    position_ = *position;
    userMoved_ = true;
    clampPosition();
    applyPosition();
}

QRect OverlayWindow::micGlobalRect() const {
    // position_ already lives in the work-area (= global) coordinate space.
    return QRect(position_, QSize(micSize_, micSize_));
}

void OverlayWindow::setMicSize(int size) {
    size = std::clamp(size, kMicSizeMin, kMicSizeMax);
    if (size == micSize_) return;
    // Keep the button's centre fixed while changing its side length.
    const int shift = (micSize_ - size) / 2;
    position_ += QPoint(shift, shift);
    micSize_ = size;
    setFixedSize(micSize_, micSize_);
    clampPosition();
    applyPosition();
    update();
}

void OverlayWindow::setState(const QString &state) {
    const QString next = state.isEmpty() ? QStringLiteral("idle") : state;
    if (next == state_) return;
    state_ = next;
    update();
}

void OverlayWindow::showOverlay() {
    refreshWorkArea();
    clampPosition();
    applyPosition();
    show();
    raise();
    update();
}

void OverlayWindow::hideOverlay() {
    hide();
}

void OverlayWindow::toggleVisibility() {
    if (isVisible()) hideOverlay();
    else showOverlay();
}

void OverlayWindow::paintEvent(QPaintEvent *) {
    QPainter painter(this);
    painter.setCompositionMode(QPainter::CompositionMode_Source);
    painter.fillRect(rect(), Qt::transparent);
    painter.setCompositionMode(QPainter::CompositionMode_SourceOver);
    paintMicIcon(painter, QRectF(rect()), state_);
}

void OverlayWindow::mousePressEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton) {
        pressing_ = true;
        dragging_ = false;
        pressLocal_ = event->position();
        lastLocal_ = pressLocal_;
        event->accept();
        return;
    }
    event->ignore();
}

void OverlayWindow::mouseMoveEvent(QMouseEvent *event) {
    if (!pressing_) {
        event->ignore();
        return;
    }
    // Qt Wayland does not know a layer-surface window's global position, so drag
    // from incremental local pointer deltas (and account for clamping) instead of
    // globalPosition().
    const QPointF local = event->position();
    if (!dragging_) {
        if (std::abs(local.x() - pressLocal_.x()) <= kDragThreshold &&
            std::abs(local.y() - pressLocal_.y()) <= kDragThreshold) {
            event->accept();
            return;
        }
        dragging_ = true;
    }
    const QPointF delta = local - lastLocal_;
    const QPoint previous = position_;
    position_ += QPoint(qRound(delta.x()), qRound(delta.y()));
    clampPosition();
    const QPoint applied = position_ - previous;
    lastLocal_ = local - QPointF(applied);
    if (applied.x() != 0 || applied.y() != 0) {
        userMoved_ = true;
        applyPosition();
        update();
    }
    event->accept();
}

void OverlayWindow::mouseReleaseEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton && pressing_) {
        const bool dragged = dragging_;
        pressing_ = false;
        dragging_ = false;
        if (!dragged) {
            if (onClicked) onClicked();
        } else if (onPositionCommitted) {
            // Persist only a drag that really changed the position, so a tiny
            // wobble under the threshold does not overwrite the saved point.
            onPositionCommitted(position_);
        }
        event->accept();
        return;
    }
    if (event->button() == Qt::RightButton) {
        if (onMenuRequested) onMenuRequested(position_ + event->position().toPoint());
        event->accept();
        return;
    }
    event->ignore();
}
