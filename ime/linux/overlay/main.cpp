#include "helperclient.h"
#include "iconpainter.h"
#include "overlayhudwindow.h"
#include "overlaymenu.h"
#include "overlaymenuwindow.h"
#include "overlaywindow.h"

#include <QAction>
#include <QApplication>
#include <QCoreApplication>
#include <QDesktopServices>
#include <QDir>
#include <QFileInfo>
#include <QGuiApplication>
#include <QJsonObject>
#include <QJsonValue>
#include <QMenu>
#include <QProcess>
#include <QStandardPaths>
#include <QSystemTrayIcon>
#include <QTimer>
#include <QUrl>
#include <QDebug>

#include <csignal>
#include <fcntl.h>
#include <functional>
#include <optional>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

namespace {

volatile std::sig_atomic_t gTerminateRequested = 0;

void requestTerminate(int) {
    gTerminateRequested = 1;
}

constexpr int kMicSizeMin = 20;
constexpr int kMicSizeMax = 64;
constexpr int kDefaultErrorMs = 5000;

QString environmentValue(const char *name) {
    return QString::fromLocal8Bit(qgetenv(name)).trimmed();
}

QString socketPath() {
    const QString override = environmentValue("DSH_SPEECH_IME_SOCKET");
    if (!override.isEmpty()) return override;
    const QString runtime = environmentValue("XDG_RUNTIME_DIR");
    if (!runtime.isEmpty()) return QDir(runtime).filePath(QStringLiteral("dsh-speech-ime/control.sock"));
    return QDir(QDir::tempPath()).filePath(QStringLiteral("dsh-speech-ime-%1/control.sock")
                                               .arg(static_cast<qlonglong>(::getuid())));
}

QString helperProgram() {
    const QString override = environmentValue("DSH_SPEECH_IME_HELPER");
    return override.isEmpty() ? QStringLiteral("dsh-speech-ime-helper") : override;
}

QString configDirectory() {
    const QString override = environmentValue("DSH_SPEECH_IME_CONFIG");
    if (!override.isEmpty()) return QFileInfo(override).absolutePath();
    QString base = QStandardPaths::writableLocation(QStandardPaths::ConfigLocation);
    if (base.isEmpty()) base = QDir::homePath() + QStringLiteral("/.config");
    return QDir(base).filePath(QStringLiteral("dsh-speech-ime"));
}

/** The runtime directory must belong to this uid; /tmp is shared between accounts (L-09). */
bool runtimeDirectoryOwnedByUser(const QString &directory) {
    struct stat info {};
    if (::stat(directory.toLocal8Bit().constData(), &info) != 0) return false;
    return S_ISDIR(info.st_mode) && info.st_uid == ::getuid();
}

QString stateLabelFor(const QString &state) {
    if (state == "recording") return QStringLiteral("录音中");
    if (state == "transcribing") return QStringLiteral("识别中");
    if (state == "preparing" || state == "loading") return QStringLiteral("准备中");
    if (state == "preview") return QStringLiteral("预览中");
    if (state == "error") return QStringLiteral("错误");
    if (state == "disconnected") return QStringLiteral("未连接");
    return QStringLiteral("待机");
}

QString tooltipForState(const QString &state) {
    QString label = QStringLiteral("DSH 语音输入");
    if (state == "recording") label += QStringLiteral(" — 录音中");
    else if (state == "transcribing") label += QStringLiteral(" — 识别中");
    else if (state == "preparing" || state == "loading") label += QStringLiteral(" — 准备中");
    else if (state == "preview") label += QStringLiteral(" — 预览");
    else if (state == "error") label += QStringLiteral(" — 错误");
    else if (state == "disconnected") label += QStringLiteral(" — 助手未连接");
    return label;
}

} // namespace

int main(int argc, char **argv) {
    // The instance lock is an flock held for the process lifetime. The fcitx5
    // addon tests the same file before forking a duplicate overlay, and checking it
    // before QApplication avoids connecting a throwaway Wayland client.
    const QString socket = socketPath();
    const QString lockDirectory = QFileInfo(socket).absolutePath();
    const bool lockDirectoryExisted = QDir(lockDirectory).exists();
    QDir().mkpath(lockDirectory);
    if (!lockDirectoryExisted) {
        ::chmod(lockDirectory.toLocal8Bit().constData(), S_IRWXU);
    }
    if (!runtimeDirectoryOwnedByUser(lockDirectory)) {
        qWarning().noquote() << "dsh-speech-ime-overlay: refusing runtime directory not owned by this user:"
                             << lockDirectory;
        return 0;
    }
    const QString lockPath = QDir(lockDirectory).filePath(QStringLiteral("overlay.lock"));
    const int lockFd = ::open(lockPath.toLocal8Bit().constData(), O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    if (lockFd < 0) return 0;
    if (::flock(lockFd, LOCK_EX | LOCK_NB) != 0) {
        ::close(lockFd);
        return 0;
    }
    const QByteArray pidLine = QByteArray::number(static_cast<qlonglong>(::getpid())) + '\n';
    if (::ftruncate(lockFd, 0) == 0) {
        const ssize_t ignored = ::write(lockFd, pidLine.constData(), static_cast<size_t>(pidLine.size()));
        (void)ignored;
    }

    QApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);
    app.setApplicationName(QStringLiteral("dsh-speech-ime-overlay"));
    app.setApplicationDisplayName(QStringLiteral("DSH 语音输入"));

    const QString helper = helperProgram();
    const bool trayAvailable = QSystemTrayIcon::isSystemTrayAvailable();

    QString state = QStringLiteral("idle");
    QString previewText;
    QString providerName;
    QString triggerSource;
    QString lastError;
    bool errorActive = false;
    bool hudEnabled = true;
    QString tooltipText = tooltipForState(state);

    OverlayWindow ball;
    OverlayHudWindow hud;
    QSystemTrayIcon tray(micIcon(QStringLiteral("idle")), &app);
    tray.setToolTip(tooltipText);
    QMenu trayMenu;
    OverlayMenuWindow *activeMenu = nullptr;
    std::function<void()> refreshMenu;

    HelperClient client(socket, helper);

    auto showMessage = [&](const QString &text) {
        if (trayAvailable) {
            tray.showMessage(QStringLiteral("DSH 语音输入"), text, QSystemTrayIcon::Information, 5000);
        } else {
            qWarning().noquote() << "dsh-speech-ime-overlay: " << text;
        }
    };

    auto makeMenuActions = [&]() {
        OverlayMenuActions actions;
        actions.trigger = [&client](const QString &action) {
            client.sendCommand(QJsonObject{{QStringLiteral("type"), QStringLiteral("trigger")},
                                           {QStringLiteral("action"), action}});
        };
        actions.toggleBall = [&ball, &app, &refreshMenu]() {
            ball.toggleVisibility();
            QTimer::singleShot(0, &app, [&refreshMenu]() { refreshMenu(); });
        };
        actions.openSettings = [&helper, &showMessage]() {
            if (!QProcess::startDetached(helper, {QStringLiteral("settings-web")})) {
                showMessage(QStringLiteral("无法启动语音输入设置页。"));
            }
        };
        actions.openConfig = [&showMessage]() {
            const QString directory = configDirectory();
            QDir().mkpath(directory);
            if (!QDesktopServices::openUrl(QUrl::fromLocalFile(directory))) {
                showMessage(QStringLiteral("无法打开配置目录。"));
            }
        };
        actions.exitApp = []() { QCoreApplication::quit(); };
        return actions;
    };

    auto makeMenuContext = [&](bool fromFloatingButton) {
        OverlayMenuContext context;
        context.state = client.isConnected() ? state : QStringLiteral("disconnected");
        context.stateLabel = stateLabelFor(context.state);
        context.providerName = providerName;
        context.lastError = lastError;
        context.ballVisible = ball.isVisible();
        context.trayAvailable = trayAvailable;
        context.includeStateActions = fromFloatingButton;
        return context;
    };

    auto visualState = [&]() {
        if (!client.isConnected()) return QStringLiteral("disconnected");
        if (errorActive) return QStringLiteral("error");
        return state;
    };

    refreshMenu = [&]() {
        // The tray menu shows the same state actions as the floating-button menu, so
        // 取消录音 / 确认上屏 / 取消预览 are reachable from the panel too (L-04).
        populateOverlayMenu(&trayMenu, makeMenuContext(true), makeMenuActions());
        trayMenu.update();
    };

    auto updateUi = [&]() {
        const QString visual = visualState();
        ball.setState(visual);
        // Every visual transition also refreshes the tray icon so the panel never keeps
        // showing a stale recording/idle glyph (L-06).
        tray.setIcon(micIcon(visual));
        if (errorActive) {
            tooltipText = QStringLiteral("DSH 语音输入 — ") + lastError.left(40);
        } else {
            tooltipText = tooltipForState(visual);
        }
        tray.setToolTip(tooltipText);
        hud.setHudEnabled(hudEnabled);
        hud.setAnchorRect(ball.micGlobalRect());
        // Only a live helper state drives the HUD; the error card keeps its own timer and
        // a disconnected/offline overlay must not paint a stale recording card.
        const bool activeState = client.isConnected()
            && (state == "recording" || state == "transcribing" || state == "preparing"
                || state == "loading" || state == "preview");
        if (activeState) {
            hud.applyState(state, triggerSource, previewText);
        }
        refreshMenu();
    };

    QTimer errorTimer;
    errorTimer.setSingleShot(true);
    QObject::connect(&errorTimer, &QTimer::timeout, &app, [&]() {
        errorActive = false;
        lastError.clear();
        updateUi();
    });

    // The error card is a transient overlay on top of the state machine: clearing it
    // must always drop the timer too, or a stale timeout would fight the new state.
    auto clearError = [&]() {
        errorActive = false;
        lastError.clear();
        errorTimer.stop();
    };

    ball.onClicked = [&client, &activeMenu]() {
        if (activeMenu != nullptr) {
            // The floating button dismisses the menu instead of toggling dictation.
            activeMenu->closeFromOutside();
            return;
        }
        // Dropping clicks while the helper is unreachable prevents a stale toggle from
        // firing the next time the connection comes back (L-06).
        if (!client.isConnected()) return;
        client.sendCommand(QJsonObject{{QStringLiteral("type"), QStringLiteral("toggle-dictation")}});
    };
    ball.onPositionCommitted = [&client, &ball, &hud](const QPoint &position) {
        ball.setStoredPosition(position);
        hud.setAnchorRect(ball.micGlobalRect());
        client.sendCommand(QJsonObject{{QStringLiteral("type"), QStringLiteral("set-mic-position")},
                                       {QStringLiteral("x"), position.x()},
                                       {QStringLiteral("y"), position.y()}});
    };
    const bool wayland = QGuiApplication::platformName().startsWith(QStringLiteral("wayland"));
    ball.onMenuRequested = [&](const QPoint &position) {
        if (wayland) {
            if (activeMenu != nullptr) {
                activeMenu->closeFromOutside();
                activeMenu = nullptr;
            }
            // A Qt popup cannot attach to a no-focus layer-shell surface on KDE
            // Wayland (it closes immediately); use the layer-shell menu surface.
            auto *menu = new OverlayMenuWindow(buildOverlayMenuItems(makeMenuContext(true), makeMenuActions()));
            activeMenu = menu;
            menu->onClosed = [menu, &activeMenu]() {
                if (activeMenu == menu) activeMenu = nullptr;
                menu->deleteLater();
            };
            menu->openAt(position);
            return;
        }
        auto *menu = new QMenu(&ball);
        populateOverlayMenu(menu, makeMenuContext(true), makeMenuActions());
        QObject::connect(menu, &QMenu::aboutToHide, menu, &QObject::deleteLater);
        menu->popup(position);
    };

    auto applySettings = [&](const QJsonObject &settings) {
        const QJsonValue sizeValue = settings.value(QStringLiteral("floatingMicSize"));
        if (sizeValue.isDouble()) {
            const int size = qBound(kMicSizeMin, qRound(sizeValue.toDouble()), kMicSizeMax);
            ball.setMicSize(size);
        }
        if (settings.value(QStringLiteral("hudEnabled")).isBool()) {
            hudEnabled = settings.value(QStringLiteral("hudEnabled")).toBool();
        }
        hud.setHudEnabled(hudEnabled);
        const QJsonValue positionValue = settings.value(QStringLiteral("floatingMicPosition"));
        if (positionValue.isObject()) {
            const QJsonObject point = positionValue.toObject();
            const QJsonValue x = point.value(QStringLiteral("x"));
            const QJsonValue y = point.value(QStringLiteral("y"));
            if (x.isDouble() && y.isDouble()) {
                ball.setStoredPosition(QPoint(qRound(x.toDouble()), qRound(y.toDouble())));
            }
        } else if (positionValue.isNull()) {
            // The helper sends an explicit null after "重置悬浮球位置".
            ball.setStoredPosition(std::nullopt);
            hud.setAnchorRect(ball.micGlobalRect());
        }
    };

    client.setMessageHandler([&](const QJsonObject &message) {
        const QString type = message.value(QStringLiteral("type")).toString();
        if (type == "hello" || type == "settings") {
            const QJsonObject settings = message.value(QStringLiteral("settings")).toObject();
            applySettings(settings);
            const QJsonValue provider = message.value(QStringLiteral("providerName"));
            if (provider.isString()) providerName = provider.toString();
            if (type == "hello") {
                if (message.value(QStringLiteral("state")).isString()) {
                    state = message.value(QStringLiteral("state")).toString();
                }
                if (state == "idle") previewText.clear();
            }
            updateUi();
            return;
        }
        if (type == "state") {
            state = message.value(QStringLiteral("state")).toString(QStringLiteral("idle"));
            const QJsonValue source = message.value(QStringLiteral("triggerSource"));
            if (source.isString()) triggerSource = source.toString();
            const QJsonValue provider = message.value(QStringLiteral("providerName"));
            if (provider.isString()) providerName = provider.toString();
            if (state == "idle") {
                previewText.clear();
                const bool preserveError = message.value(QStringLiteral("preserveError")).toBool(false);
                // The helper emits idle right after an error; preserveError keeps the
                // error card and tooltip until the 5 s window ends (H-01/L-03).
                if (preserveError && errorActive) {
                    hud.dismissIdle(true);
                    updateUi();
                    return;
                }
                clearError();
                hud.dismissIdle(false);
            } else {
                // Any live state supersedes the transient error: without this the button
                // and tray icon stayed orange and the HUD kept the error card when the
                // user started another utterance inside the 5 s window.
                clearError();
            }
            updateUi();
            return;
        }
        if (type == "preview") {
            previewText = message.value(QStringLiteral("text")).toString();
            clearError();
            state = QStringLiteral("preview");
            updateUi();
            return;
        }
        if (type == "error") {
            const QString text = message.value(QStringLiteral("message")).toString();
            const int expiresMs = message.value(QStringLiteral("expiresMs")).toInt(kDefaultErrorMs);
            errorActive = true;
            lastError = text.isEmpty() ? QStringLiteral("语音输入失败") : text;
            errorTimer.start(expiresMs > 0 ? expiresMs : kDefaultErrorMs);
            hud.showError(lastError, expiresMs);
            updateUi();
            return;
        }
        // commit is inserted by the fcitx5 addon; providers/prepare are addon-only.
    });

    client.setDisconnectedHandler([&]() {
        state = QStringLiteral("disconnected");
        previewText.clear();
        triggerSource.clear();
        hud.hideHud();
        updateUi();
    });

    // Install the termination path before spawning the helper child so an early
    // SIGTERM still runs client.shutdown() through aboutToQuit.
    std::signal(SIGTERM, requestTerminate);
    std::signal(SIGINT, requestTerminate);
    QTimer terminateTimer;
    QObject::connect(&terminateTimer, &QTimer::timeout, &app, []() {
        if (gTerminateRequested != 0) QCoreApplication::quit();
    });
    terminateTimer.start(250);

    QObject::connect(&app, &QCoreApplication::aboutToQuit, &app, [&]() {
        client.shutdown();
        tray.hide();
        ball.hideOverlay();
        hud.hideHud();
    });

    tray.setContextMenu(&trayMenu);
    tray.show();
    ball.showOverlay();
    hud.setHudEnabled(hudEnabled);
    refreshMenu();
    client.start();

    const int code = app.exec();
    ::close(lockFd);
    return code;
}
