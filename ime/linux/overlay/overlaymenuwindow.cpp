#include "overlaymenuwindow.h"

#include <LayerShellQt/window.h>

#include <QFontMetrics>
#include <QGuiApplication>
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
constexpr int kMenuMargin = 8;
} // namespace

OverlayMenuWindow::OverlayMenuWindow(std::vector<OverlayMenuItem> items, QWidget *parent)
    : QWidget(parent), items_(std::move(items)) {
    setWindowFlags(Qt::FramelessWindowHint | Qt::WindowStaysOnTopHint | Qt::Tool | Qt::WindowDoesNotAcceptFocus);
    setAttribute(Qt::WA_TranslucentBackground, true);
    setAttribute(Qt::WA_NoSystemBackground, true);
    setAttribute(Qt::WA_ShowWithoutActivating, true);
    setFocusPolicy(Qt::NoFocus);
    setCursor(Qt::ArrowCursor);
    setMouseTracking(true);
    leaveCloseTimer_ = new QTimer(this);
    leaveCloseTimer_->setSingleShot(true);
    leaveCloseTimer_->setInterval(250);
    connect(leaveCloseTimer_, &QTimer::timeout, this, [this]() { closeMenu(); });

    QScreen *screen = QGuiApplication::primaryScreen();
    screenGeometry_ = screen != nullptr ? screen->geometry() : QRect(0, 0, 1280, 720);
    const QFontMetrics metrics(font());
    int textWidth = 0;
    for (const OverlayMenuItem &item : items_) {
        if (!item.separator) textWidth = std::max(textWidth, metrics.horizontalAdvance(item.text));
    }
    menuWidth_ = std::max(kMinMenuWidth, std::min(420, textWidth + 2 * kHorizontalPadding));
    menuHeight_ = 2 * 4;
    for (const OverlayMenuItem &item : items_) menuHeight_ += item.separator ? kSeparatorHeight : kItemHeight;
    resize(menuWidth_, menuHeight_);

    wayland_ = QGuiApplication::platformName().startsWith(QStringLiteral("wayland"));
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
                layer_->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
                layer_->setExclusiveZone(-1);
                layer_->setActivateOnShow(false);
                layer_->setScope(QStringLiteral("dsh-speech-ime-overlay-menu"));
                layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
                if (screen != nullptr) layer_->setScreen(screen);
            }
        }
    } else {
        setFixedSize(menuWidth_, menuHeight_);
    }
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
        if (screen->geometry() != screenGeometry_) {
            screenGeometry_ = screen->geometry();
            if (!wayland_) setFixedSize(screenGeometry_.size());
            resize(menuWidth_, menuHeight_);
            if (layer_ != nullptr) {
                layer_->setScreen(screen);
                layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
            }
        }
    }
    const QPoint localPosition = globalPosition - screenGeometry_.topLeft();
    const int maxX = std::max(kMenuMargin, screenGeometry_.width() - menuWidth_ - kMenuMargin);
    const int maxY = std::max(kMenuMargin, screenGeometry_.height() - menuHeight_ - kMenuMargin);
    const QPoint position(std::clamp(localPosition.x(), kMenuMargin, maxX),
                          std::clamp(localPosition.y(), kMenuMargin, maxY));
    rebuildLayout();
    hovered_ = -1;
    closing_ = false;
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->stop();
    if (layer_ != nullptr) {
        layer_->setDesiredSize(QSize(menuWidth_, menuHeight_));
        layer_->setMargins(QMargins(position.x(), position.y(), 0, 0));
    } else {
        move(screenGeometry_.topLeft() + position);
    }
    show();
    raise();
    update();
}

int OverlayMenuWindow::indexAt(const QPointF &local) const {
    for (size_t i = 0; i < itemRects_.size(); ++i) {
        if (items_[i].separator || !items_[i].action) continue;
        if (itemRects_[i].contains(local)) return static_cast<int>(i);
    }
    return -1;
}

void OverlayMenuWindow::closeMenu() {
    if (closing_) return;
    closing_ = true;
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
        const bool selected = static_cast<int>(i) == hovered_;
        if (selected) {
            painter.setPen(Qt::NoPen);
            painter.setBrush(highlight);
            painter.drawRoundedRect(row.adjusted(1, 1, -1, -1), 5.0, 5.0);
        }
        painter.setPen(selected ? QColor(Qt::white) : textColor);
        painter.setBrush(Qt::NoBrush);
        painter.drawText(row.adjusted(kHorizontalPadding - 4, 0, -8, 0),
                         Qt::AlignVCenter | Qt::AlignLeft, item.text);
        offset += rowHeight;
    }
}

void OverlayMenuWindow::mouseMoveEvent(QMouseEvent *event) {
    const int next = indexAt(event->position());
    if (next != hovered_) {
        hovered_ = next;
        update();
    }
    event->accept();
}

void OverlayMenuWindow::mousePressEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton) {
        const int index = indexAt(event->position());
        if (index >= 0) {
            const std::function<void()> action = items_[static_cast<size_t>(index)].action;
            closeMenu();
            if (action) action();
            event->accept();
            return;
        }
    }
    closeMenu();
    event->accept();
}

void OverlayMenuWindow::enterEvent(QEnterEvent *event) {
    if (leaveCloseTimer_ != nullptr) leaveCloseTimer_->stop();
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