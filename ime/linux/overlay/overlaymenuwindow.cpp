#include "overlaymenuwindow.h"

#ifdef HAVE_LAYERSHELLQT
#include <LayerShellQt/window.h>
#endif

#include <QEvent>
#include <QFontMetrics>
#include <QGuiApplication>
#include <QKeyEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QEnterEvent>
#include <QScreen>
#include <QTimer>
#include <QWindow>
#include <algorithm>

namespace {
constexpr int kItemHeight = 30;
constexpr int kSeparatorHeight = 9;
constexpr int kHorizontalPadding = 16;
constexpr int kMinMenuWidth = 160;
constexpr int kMaxMenuWidth = 420;
constexpr int kMenuMargin = 8;
/** Close an untouched menu so a stray right-click can never leave a hidden grab behind. */
constexpr int kIdleCloseMs = 12000;
} // namespace

OverlayMenuWindow::OverlayMenuWindow(std::vector<OverlayMenuItem> items, QWidget *parent)
    : QWidget(parent), items_(std::move(items)) {
    setWindowFlags(Qt::FramelessWindowHint | Qt::WindowStaysOnTopHint | Qt::Tool | Qt::WindowDoesNotAcceptFocus);
    setAttribute(Qt::WA_TranslucentBackground, true);
    setAttribute(Qt::WA_NoSystemBackground, true);
    setAttribute(Qt::WA_ShowWithoutActivating, true);
    setCursor(Qt::ArrowCursor);
    setMouseTracking(true);
    leaveCloseTimer_ = new QTimer(this);
    leaveCloseTimer_->setSingleShot(true);
    leaveCloseTimer_->setInterval(250);
    connect(leaveCloseTimer_, &QTimer::timeout, this, [this]() { closeMenu(); });
    idleCloseTimer_ = new QTimer(this);
    idleCloseTimer_->setSingleShot(true);
    idleCloseTimer_->setInterval(kIdleCloseMs);
    connect(idleCloseTimer_, &QTimer::timeout, this, [this]() { closeMenu(); });

    QScreen *screen = QGuiApplication::primaryScreen();
    screenGeometry_ = screen != nullptr ? screen->geometry() : QRect(0, 0, 1280, 720);
    workArea_ = screen != nullptr ? screen->availableGeometry() : screenGeometry_;
    const QFontMetrics metrics(font());
    int textWidth = 0;
    for (const OverlayMenuItem &item : items_) {
        if (!item.separator) textWidth = std::max(textWidth, metrics.horizontalAdvance(item.text));
    }
    menuWidth_ = std::max(kMinMenuWidth, std::min(kMaxMenuWidth, textWidth + 2 * kHorizontalPadding));
    menuHeight_ = 2 * 4;
    for (const OverlayMenuItem &item : items_) menuHeight_ += item.separator ? kSeparatorHeight : kItemHeight;
    resize(menuWidth_, menuHeight_);

    wayland_ = QGuiApplication::platformName().startsWith(QStringLiteral("wayland"));
#ifdef HAVE_LAYERSHELLQT
    if (wayland_) {
        createWinId();
        if (QWindow *handle = windowHandle()) {
            handle->create();
            layer_ = LayerShellQt::Window::get(handle);
            if (layer_ != nullptr) {
                layer_->setLayer(LayerShellQt::Window::LayerOverlay);
                LayerShellQt::Window::Anchors anchors;
                anchors.setFlag(LayerShellQt::Window::AnchorTop);
                anchors.setFlag(LayerShellQt::Window::AnchorLeft);
                layer_->setAnchors(anchors);
                // OnDemand instead of None so Escape reaches the menu and closes it;
                // the surface still never grabs the keyboard until the user clicks.
                layer_->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityOnDemand);
                layer_->setExclusiveZone(-1);
                layer_->setActivateOnShow(false);
                layer_->setScope(QStringLiteral("dsh-speech-ime-overlay-menu"));
                layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
                if (screen != nullptr) layer_->setScreen(screen);
            }
        }
        setFocusPolicy(Qt::StrongFocus);
    } else {
        setFocusPolicy(Qt::StrongFocus);
        setFixedSize(menuWidth_, menuHeight_);
    }
#else
    setFocusPolicy(Qt::StrongFocus);
    setFixedSize(menuWidth_, menuHeight_);
#endif
    rebuildLayout();
}

void OverlayMenuWindow::rebuildLayout() {
    itemRects_.assign(items_.size(), QRectF());
    menuOrigin_ = QPoint(0, 0);
    qreal y = menuOrigin_.y() + 4;
    for (size_t i = 0; i < items_.size(); ++i) {
        const qreal rowHeight = items_[i].separator ? kSeparatorHeight : kItemHeight;
        if (!items_[i].separator) {
            itemRects_[i] = QRectF(menuOrigin_.x() + 4, y, menuWidth_ - 8, rowHeight);
        }
        y += rowHeight;
    }
}

void OverlayMenuWindow::openAt(const QPoint &globalPosition) {
    if (QScreen *screen = QGuiApplication::primaryScreen()) {
        const QRect geometry = screen->geometry();
        const QRect available = screen->availableGeometry();
        if (geometry != screenGeometry_ || available != workArea_) {
            screenGeometry_ = geometry;
            workArea_ = available;
            resize(menuWidth_, menuHeight_);
#ifdef HAVE_LAYERSHELLQT
            if (layer_ != nullptr) {
                layer_->setScreen(screen);
                layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
            }
#endif
        }
    }
    // Clamp into the work area (panel-excluding) instead of the raw screen so the
    // menu never opens underneath a dock or panel (L-04).
    const QPoint localPosition = globalPosition - workArea_.topLeft();
    const int maxX = std::max(0, workArea_.width() - menuWidth_ - kMenuMargin);
    const int maxY = std::max(0, workArea_.height() - menuHeight_ - kMenuMargin);
    const QPoint position(std::clamp(localPosition.x(), kMenuMargin, std::max(kMenuMargin, maxX)),
                          std::clamp(localPosition.y(), kMenuMargin, std::max(kMenuMargin, maxY)));
    rebuildLayout();
    hovered_ = -1;
    closing_ = false;
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->stop();
    restartIdleTimer();
    // `position` is relative to the work area, but layer-shell margins are measured
    // from the screen origin, so the panel offset must be added back before anchoring
    // the surface; otherwise a top panel pushes the menu under itself (L-04).
    const QPoint globalTopLeft = workArea_.topLeft() + position;
#ifdef HAVE_LAYERSHELLQT
    if (layer_ != nullptr) {
        layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
        layer_->setMargins(QMargins(std::max(0, globalTopLeft.x() - screenGeometry_.x()),
                                    std::max(0, globalTopLeft.y() - screenGeometry_.y()), 0, 0));
    } else {
        move(globalTopLeft);
    }
#else
    move(globalTopLeft);
#endif
    show();
    raise();
    if (isVisible()) setFocus(Qt::PopupFocusReason);
    update();
}

void OverlayMenuWindow::restartIdleTimer() {
    if (idleCloseTimer_ != nullptr) idleCloseTimer_->start();
}

int OverlayMenuWindow::indexAt(const QPointF &local) const {
    for (size_t i = 0; i < itemRects_.size(); ++i) {
        // Disabled rows describe the session and must not respond to clicks.
        if (items_[i].separator || items_[i].disabled || !items_[i].action) continue;
        if (itemRects_[i].contains(local)) return static_cast<int>(i);
    }
    return -1;
}

void OverlayMenuWindow::closeMenu() {
    if (closing_) return;
    closing_ = true;
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->stop();
    if (idleCloseTimer_ != nullptr) idleCloseTimer_->stop();
    hide();
    if (onClosed) onClosed();
}

void OverlayMenuWindow::paintEvent(QPaintEvent *) {
    QPainter painter(this);
    painter.setCompositionMode(QPainter::CompositionMode_Source);
    painter.fillRect(rect(), Qt::transparent);
    painter.setCompositionMode(QPainter::CompositionMode_SourceOver);
    painter.setRenderHint(QPainter::Antialiasing, true);
    const QRectF box(menuOrigin_.x(), menuOrigin_.y(), menuWidth_, menuHeight_);
    const QColor background(43, 43, 43, 246);
    const QColor border(110, 110, 110, 220);
    const QColor textColor(242, 242, 242);
    const QColor disabledText(150, 150, 160);
    const QColor highlight(31, 111, 235);
    painter.setPen(QPen(border, 1.0));
    painter.setBrush(background);
    painter.drawRoundedRect(box.adjusted(0.5, 0.5, -0.5, -0.5), 8.0, 8.0);
    qreal offset = menuOrigin_.y() + 4;
    for (size_t i = 0; i < items_.size(); ++i) {
        const OverlayMenuItem &item = items_[i];
        const qreal rowHeight = item.separator ? kSeparatorHeight : kItemHeight;
        if (item.separator) {
            painter.setPen(QPen(border, 1.0));
            painter.drawLine(QPointF(menuOrigin_.x() + 12, offset + kSeparatorHeight / 2.0),
                             QPointF(menuOrigin_.x() + menuWidth_ - 12, offset + kSeparatorHeight / 2.0));
            offset += rowHeight;
            continue;
        }
        const QRectF row = itemRects_[i];
        const bool selected = static_cast<int>(i) == hovered_ && !item.disabled;
        if (selected) {
            painter.setPen(Qt::NoPen);
            painter.setBrush(highlight);
            painter.drawRoundedRect(row.adjusted(1, 1, -1, -1), 5.0, 5.0);
        }
        painter.setPen(item.disabled ? disabledText : (selected ? QColor(Qt::white) : textColor));
        painter.setBrush(Qt::NoBrush);
        painter.drawText(row.adjusted(kHorizontalPadding - 4, 0, -8, 0),
                         Qt::AlignVCenter | Qt::AlignLeft, item.text);
        offset += rowHeight;
    }
}

void OverlayMenuWindow::mouseMoveEvent(QMouseEvent *event) {
    restartIdleTimer();
    const int next = indexAt(event->position());
    if (next != hovered_) {
        hovered_ = next;
        update();
    }
    event->accept();
}

void OverlayMenuWindow::mousePressEvent(QMouseEvent *event) {
    restartIdleTimer();
    if (event->button() == Qt::LeftButton) {
        const int index = indexAt(event->position());
        if (index >= 0) {
            const std::function<void()> action = items_[static_cast<size_t>(index)].action;
            closeMenu();
            if (action) action();
            event->accept();
            return;
        }
        // Any click that is not on an enabled row dismisses the menu; this is the
        // behaviour a Wayland client cannot get for free without an xdg grab (L-04).
        closeMenu();
        event->accept();
        return;
    }
    closeMenu();
    event->accept();
}

void OverlayMenuWindow::keyPressEvent(QKeyEvent *event) {
    if (event->key() == Qt::Key_Escape) {
        closeMenu();
        event->accept();
        return;
    }
    QWidget::keyPressEvent(event);
}

void OverlayMenuWindow::changeEvent(QEvent *event) {
    if (event->type() == QEvent::WindowDeactivate || event->type() == QEvent::ApplicationDeactivate) {
        // Losing focus (clicking another window, switching workspace) must dismiss the
        // menu; otherwise the layer surface stays mapped with no way to close it.
        closeMenu();
    }
    QWidget::changeEvent(event);
}

void OverlayMenuWindow::enterEvent(QEnterEvent *event) {
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->stop();
    restartIdleTimer();
    QWidget::enterEvent(event);
}

void OverlayMenuWindow::leaveEvent(QEvent *event) {
    if (hovered_ != -1) {
        hovered_ = -1;
        update();
    }
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->start();
    QWidget::leaveEvent(event);
}
