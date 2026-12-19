#include "helperclient.h"
#include "iconpainter.h"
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

QString tooltipForState(const QString &state) {
    QString label = QStringLiteral("DSH 语音输入");
    if (state == "recording") label += QStringLiteral(" — 录音中");
    else if (state == "transcribing") label += QStringLiteral(" — 识别中");
    else if (state == "preparing" || state == "loading") label += QStringLiteral(" — 准备中");
    else if (state == "preview") label += QStringLiteral(" — 预览");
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
    QString tooltipText = QStringLiteral("DSH 语音输入");

    OverlayWindow ball;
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

    auto populateMenu = [&](QMenu *menu, bool fromFloatingButton) {
        const OverlayMenuActions actions = makeMenuActions();
        populateOverlayMenu(menu, state, ball.isVisible(), trayAvailable, fromFloatingButton, actions);
    };

    refreshMenu = [&]() {
        populateMenu(&trayMenu, false);
        trayMenu.update();
    };

    auto updateUi = [&]() {
        ball.setState(state);
        tray.setToolTip(tooltipText);
        refreshMenu();
    };

    ball.onClicked = [&client, &activeMenu]() {
        if (activeMenu != nullptr) {
            // The floating button dismisses the menu instead of toggling dictation.
            activeMenu->closeFromOutside();
            return;
        }
        client.sendCommand(QJsonObject{{QStringLiteral("type"), QStringLiteral("toggle-dictation")}});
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
            auto *menu = new OverlayMenuWindow(
                buildOverlayMenuItems(state, ball.isVisible(), trayAvailable, true, makeMenuActions()));
            activeMenu = menu;
            menu->onClosed = [menu, &activeMenu]() {
                if (activeMenu == menu) activeMenu = nullptr;
                menu->deleteLater();
            };
            menu->openAt(position);
            return;
        }
        auto *menu = new QMenu(&ball);
        populateMenu(menu, true);
        QObject::connect(menu, &QMenu::aboutToHide, menu, &QObject::deleteLater);
        menu->popup(position);
    };

    client.setMessageHandler([&](const QJsonObject &message) {
        const QString type = message.value(QStringLiteral("type")).toString();
        if (type == "hello" || type == "settings") {
            const QJsonObject settings = message.value(QStringLiteral("settings")).toObject();
            const QJsonValue sizeValue = settings.value(QStringLiteral("floatingMicSize"));
            if (sizeValue.isDouble()) {
                const int size = qBound(kMicSizeMin, qRound(sizeValue.toDouble()), kMicSizeMax);
                ball.setMicSize(size);
            }
            if (type == "hello") {
                if (message.value(QStringLiteral("state")).isString()) {
                    state = message.value(QStringLiteral("state")).toString();
                }
                if (state == "idle") previewText.clear();
                tooltipText = tooltipForState(state);
            }
            updateUi();
            return;
        }
        if (type == "state") {
            state = message.value(QStringLiteral("state")).toString(QStringLiteral("idle"));
            if (state == "idle") previewText.clear();
            tooltipText = tooltipForState(state);
            updateUi();
            return;
        }
        if (type == "preview") {
            previewText = message.value(QStringLiteral("text")).toString();
            tooltipText = QStringLiteral("DSH 语音输入 — ") + previewText.left(40);
            updateUi();
            return;
        }
        if (type == "error") {
            const QString error = message.value(QStringLiteral("message")).toString();
            tooltipText = QStringLiteral("DSH 语音输入 — ") + error.left(40);
            tray.setToolTip(tooltipText);
            return;
        }
        // commit is inserted by the fcitx5 addon; providers/prepare are addon-only.
    });

    client.setDisconnectedHandler([&]() {
        state = QStringLiteral("idle");
        previewText.clear();
        tooltipText = QStringLiteral("DSH 语音输入");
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
    });

    tray.setContextMenu(&trayMenu);
    tray.show();
    ball.showOverlay();
    refreshMenu();
    client.start();

    const int code = app.exec();
    ::close(lockFd);
    return code;
}