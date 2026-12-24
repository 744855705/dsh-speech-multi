#include "overlayhudwindow.h"

#ifdef HAVE_LAYERSHELLQT
#include <LayerShellQt/window.h>
#endif

#include <QFont>
#include <QFontMetrics>
#include <QGuiApplication>
#include <QPainter>
#include <QScreen>
#include <QTimer>
#include <QWindow>
#include <algorithm>

namespace {
/** ui-spec statusHud tokens. */
constexpr int kCornerRadius = 10;
constexpr int kPaddingX = 14;
constexpr int kPaddingY = 12;
constexpr int kMinWidth = 220;
constexpr int kMaxWidth = 420;
constexpr int kOffsetFromMic = 8;
constexpr int kTitleFontPx = 14;
constexpr int kSubtitleFontPx = 12;
constexpr int kDefaultErrorMs = 5000;

/** ui-spec statusHud background #1C1C20 at 92% opacity. */
QColor cardBackground() {
    return QColor(0x1c, 0x1c, 0x20, 235);
}

/** ui-spec statusHud.border = #FFFFFF at 14% (36/255). */
QColor cardBorder() {
    return QColor(0xff, 0xff, 0xff, 36);
}

QColor subtitleColour() {
    return QColor(0xbe, 0xbe, 0xc6);
}

QColor accentForState(const QString &state) {
    if (state == "recording") return QColor(0xff, 0x9e, 0x94);   // #FF9E94
    if (state == "transcribing") return QColor(0xff, 0xd8, 0x8a); // #FFD88A
    if (state == "preparing" || state == "loading") return QColor(0xb6, 0xcc, 0xff); // #B6CCFF
    if (state == "preview") return QColor(0xf5, 0xf5, 0xf5);      // #F5F5F5
    if (state == "error") return QColor(0xff, 0x8a, 0x80);        // #FF8A80
    return QColor(0xf5, 0xf5, 0xf5);
}
} // namespace

OverlayHudWindow::OverlayHudWindow(QWidget *parent) : QWidget(parent) {
    setWindowFlags(Qt::FramelessWindowHint | Qt::WindowStaysOnTopHint | Qt::Tool | Qt::WindowDoesNotAcceptFocus);
    setAttribute(Qt::WA_TransparentForMouseEvents, true);
    setAttribute(Qt::WA_TranslucentBackground, true);
    setAttribute(Qt::WA_NoSystemBackground, true);
    setAttribute(Qt::WA_ShowWithoutActivating, true);
    setFocusPolicy(Qt::NoFocus);
    setWindowTitle(QStringLiteral("DSH 语音输入 — 状态"));
    accent_ = accentForState(QStringLiteral("recording"));

    errorTimer_ = new QTimer(this);
    errorTimer_->setSingleShot(true);
    connect(errorTimer_, &QTimer::timeout, this, [this]() {
        errorActive_ = false;
        visible_ = false;
        hide();
    });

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
                layer_->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
                layer_->setExclusiveZone(-1);
                layer_->setActivateOnShow(false);
                layer_->setScope(QStringLiteral("dsh-speech-ime-hud"));
                layer_->setDesiredSize(QSize(width_, height_));
                if (QScreen *screen = QGuiApplication::primaryScreen()) layer_->setScreen(screen);
            }
        }
    }
#endif
    resize(width_, height_);
    setFixedSize(width_, height_);
    hide();
}

void OverlayHudWindow::setHudEnabled(bool enabled) {
    hudEnabled_ = enabled;
    if (!enabled) hideHud();
}

void OverlayHudWindow::setAnchorRect(const QRect &globalMicRect) {
    anchorRect_ = globalMicRect;
    if (visible_) {
        relayout();
        reposition();
    }
}

void OverlayHudWindow::applyState(const QString &state, const QString &triggerSource, const QString &previewText) {
    if (!hudEnabled_) return;
    if (state == "idle") return;
    // A new live state supersedes a transient error card.
    errorActive_ = false;
    if (errorTimer_ != nullptr) errorTimer_->stop();

    if (state == "recording") {
        const bool holdKey = triggerSource.isEmpty() || triggerSource == QStringLiteral("hold-key");
        presentCard(QStringLiteral("● 录音中…"),
                    holdKey ? QStringLiteral("松开快捷键结束 · Esc 取消")
                            : QStringLiteral("再次点击或按键结束 · Esc 取消"),
                    accentForState(state));
        return;
    }
    if (state == "transcribing") {
        presentCard(QStringLiteral("… 识别中"), QStringLiteral("正在调用本地语音引擎"), accentForState(state));
        return;
    }
    if (state == "preparing" || state == "loading") {
        presentCard(QStringLiteral("… 准备模型中"), QStringLiteral("正在检查或下载模型资源"),
                    accentForState(state));
        return;
    }
    if (state == "preview") {
        const QString text = previewText.trimmed();
        presentCard(text.isEmpty() ? QStringLiteral("识别结果预览") : text,
                    QStringLiteral("Enter/点击 确认上屏 · Esc 取消"), accentForState(state));
    }
}

void OverlayHudWindow::showError(const QString &message, int expiresMs) {
    if (!hudEnabled_) return;
    const int displayMs = expiresMs > 0 ? expiresMs : kDefaultErrorMs;
    errorActive_ = true;
    presentCard(QStringLiteral("⚠ 语音输入失败"),
                message.trimmed().isEmpty() ? QStringLiteral("语音输入失败") : message.trimmed(),
                accentForState(QStringLiteral("error")));
    if (errorTimer_ != nullptr) {
        errorTimer_->start(displayMs);
    }
}

void OverlayHudWindow::dismissIdle(bool preserveError) {
    // The helper emits state:'idle' right after an error with preserveError, and that
    // idle must not wipe the error card before its own timer expires (H-01/L-03).
    // Without preserveError the idle is authoritative and must really close the card —
    // returning early for any active error made a failed utterance stick until the
    // user happened to trigger another one.
    if (preserveError && errorActive_) return;
    errorActive_ = false;
    if (errorTimer_ != nullptr) errorTimer_->stop();
    hideHud();
}

void OverlayHudWindow::hideHud() {
    visible_ = false;
    hide();
}

void OverlayHudWindow::presentCard(const QString &title, const QString &subtitle, const QColor &accent) {
    title_ = title;
    subtitle_ = subtitle;
    accent_ = accent;
    visible_ = true;
    relayout();
    reposition();
    show();
    raise();
    update();
}

void OverlayHudWindow::relayout() {
    QFont titleFont = font();
    titleFont.setPixelSize(kTitleFontPx);
    titleFont.setWeight(QFont::DemiBold);
    QFont subtitleFont = font();
    subtitleFont.setPixelSize(kSubtitleFontPx);

    const QFontMetrics titleMetrics(titleFont);
    const QFontMetrics subtitleMetrics(subtitleFont);
    int textWidth = titleMetrics.horizontalAdvance(title_);
    if (!subtitle_.isEmpty()) textWidth = std::max(textWidth, subtitleMetrics.horizontalAdvance(subtitle_));
    width_ = std::clamp(textWidth + 2 * kPaddingX + 24, kMinWidth, kMaxWidth);
    height_ = 2 * kPaddingY + titleMetrics.height() + (subtitle_.isEmpty() ? 0 : subtitleMetrics.height() + 2);
    setFixedSize(width_, height_);
#ifdef HAVE_LAYERSHELLQT
    if (layer_ != nullptr) layer_->setDesiredSize(QSize(width_, height_));
#endif
}

QRect OverlayHudWindow::targetGlobalRect() const {
    QScreen *screen = QGuiApplication::primaryScreen();
    const QRect available = screen != nullptr ? screen->availableGeometry() : QRect(0, 0, 1280, 720);
    const QRect anchor = anchorRect_.isValid() ? anchorRect_
        : QRect(available.x() + available.width() - 54, available.y() + available.height() - 54, 30, 30);
    int x = anchor.center().x() - width_ / 2;
    int y = anchor.top() - kOffsetFromMic - height_;
    if (y < available.top()) {
        // No room above the button: drop the card below it instead of clipping.
        y = anchor.bottom() + kOffsetFromMic;
    }
    x = std::clamp(x, available.x(), available.x() + std::max(0, available.width() - width_));
    y = std::clamp(y, available.y(), available.y() + std::max(0, available.height() - height_));
    return QRect(x, y, width_, height_);
}

void OverlayHudWindow::reposition() {
    const QRect target = targetGlobalRect();
    updateLayerMargins(target.topLeft());
}

void OverlayHudWindow::updateLayerMargins(const QPoint &topLeft) {
#ifdef HAVE_LAYERSHELLQT
    if (layer_ != nullptr) {
        QScreen *screen = QGuiApplication::primaryScreen();
        const QRect geometry = screen != nullptr ? screen->geometry() : QRect(0, 0, 0, 0);
        layer_->setDesiredSize(QSize(width_, height_));
        layer_->setMargins(QMargins(std::max(0, topLeft.x() - geometry.x()),
                                    std::max(0, topLeft.y() - geometry.y()), 0, 0));
        return;
    }
#endif
    move(topLeft);
}

void OverlayHudWindow::paintEvent(QPaintEvent *) {
    QPainter painter(this);
    painter.setCompositionMode(QPainter::CompositionMode_Source);
    painter.fillRect(rect(), Qt::transparent);
    painter.setCompositionMode(QPainter::CompositionMode_SourceOver);
    painter.setRenderHint(QPainter::Antialiasing, true);

    const QRectF box(0.5, 0.5, width_ - 1.0, height_ - 1.0);
    painter.setPen(QPen(cardBorder(), 1.0));
    painter.setBrush(cardBackground());
    painter.drawRoundedRect(box, kCornerRadius, kCornerRadius);

    QFont titleFont = font();
    titleFont.setPixelSize(kTitleFontPx);
    titleFont.setWeight(QFont::DemiBold);
    QFont subtitleFont = font();
    subtitleFont.setPixelSize(kSubtitleFontPx);

    const QFontMetrics titleMetrics(titleFont);
    const QRect titleRect(kPaddingX, kPaddingY, width_ - 2 * kPaddingX, titleMetrics.height());
    painter.setFont(titleFont);
    painter.setPen(accent_);
    painter.drawText(titleRect, Qt::AlignLeft | Qt::AlignVCenter,
                     titleMetrics.elidedText(title_, Qt::ElideRight, titleRect.width()));

    if (!subtitle_.isEmpty()) {
        const QFontMetrics subtitleMetrics(subtitleFont);
        const QRect subtitleRect(kPaddingX, titleRect.bottom() + 3, width_ - 2 * kPaddingX,
                                 subtitleMetrics.height());
        painter.setFont(subtitleFont);
        painter.setPen(subtitleColour());
        painter.drawText(subtitleRect, Qt::AlignLeft | Qt::AlignVCenter,
                         subtitleMetrics.elidedText(subtitle_, Qt::ElideRight, subtitleRect.width()));
    }
}
