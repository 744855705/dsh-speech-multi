#include "helperclient.h"

#include <QJsonDocument>
#include <QFileInfo>
#include <QLocalSocket>
#include <QProcessEnvironment>
#include <QTimer>
#include <algorithm>

namespace {
constexpr int kHelperWatchdogTickMs = 1000;
constexpr int kHelperHealthyMs = 15000;
constexpr int kHelperRetryDelaysMs[] = {2000, 4000, 8000, 15000};
constexpr int kConnectRetryMs = 250;
constexpr char kWriterMarker[] = "{\"type\":\"writer\"}\n";
constexpr qint64 kWriterMarkerBytes = static_cast<qint64>(sizeof(kWriterMarker) - 1);
} // namespace

HelperClient::HelperClient(QString socketPath, QString helperProgram, QObject *parent)
    : QObject(parent), socketPath_(std::move(socketPath)), helperProgram_(std::move(helperProgram)) {
    reader_ = new QLocalSocket(this);
    writer_ = new QLocalSocket(this);

    connect(reader_, &QLocalSocket::connected, this, [this]() {
        readerConnected_ = true;
        readerHealthyClock_.start();
        reader_->write("{\"type\":\"hello\"}\n");
        reader_->flush();
    });
    connect(reader_, &QLocalSocket::readyRead, this, [this]() {
        readerBuffer_.append(reader_->readAll());
        for (;;) {
            const int newline = readerBuffer_.indexOf('\n');
            if (newline < 0) break;
            const QByteArray line = readerBuffer_.left(newline).trimmed();
            readerBuffer_.remove(0, newline + 1);
            if (line.isEmpty()) continue;
            QJsonParseError parseError{};
            const QJsonDocument document = QJsonDocument::fromJson(line, &parseError);
            if (parseError.error != QJsonParseError::NoError || !document.isObject()) continue;
            if (messageHandler_) messageHandler_(document.object());
        }
    });
    connect(reader_, &QLocalSocket::disconnected, this, [this]() {
        readerBuffer_.clear();
        markReaderDisconnected();
    });
    connect(reader_, &QLocalSocket::errorOccurred, this, [this](QLocalSocket::LocalSocketError) {
        if (reader_->state() == QLocalSocket::UnconnectedState) markReaderDisconnected();
    });

    connect(writer_, &QLocalSocket::connected, this, [this]() {
        writerConnected_ = true;
        writerMarking_ = true;
        writerMarked_ = false;
        markerAck_ = 0;
        lineInFlight_ = false;
        lineAck_ = 0;
        // The writer marker must be confirmed before any queued command is sent so
        // bytesWritten accounting cannot mix marker bytes with a command line.
        writing_ = true;
        const qint64 accepted = writer_->write(kWriterMarker, kWriterMarkerBytes);
        writer_->flush();
        writing_ = false;
        if (accepted != kWriterMarkerBytes) {
            resetWriterState();
            return;
        }
        // bytesWritten can be delivered synchronously from write(); only flush the
        // first queued command after that marker write has returned.
        if (!writerMarking_) flushOutbox();
    });
    connect(writer_, &QLocalSocket::bytesWritten, this, [this](qint64 bytes) {
        onWriterBytesWritten(bytes);
    });
    connect(writer_, &QLocalSocket::disconnected, this, [this]() {
        resetWriterState();
    });
    connect(writer_, &QLocalSocket::errorOccurred, this, [this](QLocalSocket::LocalSocketError) {
        if (writer_->state() == QLocalSocket::UnconnectedState) resetWriterState();
    });

    connect(&helper_, &QProcess::started, this, [this]() {
        if (shuttingDown_) return;
        helperStarting_ = false;
        helperStarted_ = true;
        helperHealthyClock_.start();
        helperNextRetryAt_ = 0;
    });
    connect(&helper_, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (shuttingDown_ || error != QProcess::FailedToStart) return;
        helperStarting_ = false;
        helperStarted_ = false;
        helperHealthyClock_.invalidate();
        scheduleHelperRetry();
    });
    connect(&helper_, &QProcess::finished, this, [this](int, QProcess::ExitStatus) {
        if (shuttingDown_) return;
        helperStarting_ = false;
        helperStarted_ = false;
        helperHealthyClock_.invalidate();
        scheduleHelperRetry();
    });

    connectTimer_ = new QTimer(this);
    connectTimer_->setInterval(kConnectRetryMs);
    connect(connectTimer_, &QTimer::timeout, this, [this]() {
        ensureReader();
        ensureWriter();
    });

    watchdog_ = new QTimer(this);
    watchdog_->setInterval(kHelperWatchdogTickMs);
    connect(watchdog_, &QTimer::timeout, this, [this]() { superviseHelper(); });
}

HelperClient::~HelperClient() {
    shutdown();
}

void HelperClient::start() {
    if (uptime_.isValid()) return;
    uptime_.start();
    // Mirror the Windows tray helper: start the shared helper immediately, then
    // keep it alive from the watchdog. A second helper loses the helper's own
    // single-instance lock and simply exits.
    startHelperProcess();
    connectTimer_->start();
    watchdog_->start();
    ensureReader();
    ensureWriter();
}

void HelperClient::ensureReader() {
    if (reader_->state() == QLocalSocket::UnconnectedState) {
        reader_->connectToServer(socketPath_);
    }
}

void HelperClient::ensureWriter() {
    if (writer_->state() == QLocalSocket::UnconnectedState) {
        writer_->connectToServer(socketPath_);
    }
}

void HelperClient::markReaderDisconnected() {
    if (!readerConnected_) return;
    readerConnected_ = false;
    readerHealthyClock_.invalidate();
    readerBuffer_.clear();
    if (disconnectedHandler_) disconnectedHandler_();
}

void HelperClient::startHelperProcess() {
    if (shuttingDown_ || helperStarted_ || helperStarting_) return;
    if (helperProgram_.isEmpty()) return;
    helper_.setProgram(helperProgram_);
    helper_.setArguments({QStringLiteral("serve")});
    helper_.setStandardInputFile(QProcess::nullDevice());
    helper_.setStandardOutputFile(QProcess::nullDevice());
    helper_.setStandardErrorFile(QProcess::nullDevice());
    QProcessEnvironment environment = QProcessEnvironment::systemEnvironment();
    environment.insert(QStringLiteral("DSH_SPEECH_IME_SOCKET"), socketPath_);
    // The helper resolves its engine through DSH_SPEECH_ENGINE_BIN; without it the engine
    // client falls back to the helper executable itself.
    if (!environment.contains(QStringLiteral("DSH_SPEECH_ENGINE_BIN"))) {
        const QString engine = QStringLiteral("/usr/lib/dsh-speech-ime/dsh-speech-engine");
        if (QFileInfo::exists(engine)) environment.insert(QStringLiteral("DSH_SPEECH_ENGINE_BIN"), engine);
    }
    helper_.setProcessEnvironment(environment);
    helperStarting_ = true;
    helper_.start();
    helperNextRetryAt_ = 0;
}

void HelperClient::scheduleHelperRetry() {
    const int index = std::min(helperRetryIndex_, 3);
    helperNextRetryAt_ = nowMs() + kHelperRetryDelaysMs[index];
    if (helperRetryIndex_ < 3) ++helperRetryIndex_;
}

void HelperClient::superviseHelper() {
    if (shuttingDown_) return;
    // Defensive check in case a finished signal was missed; the normal path is
    // QProcess::started/errorOccurred/finished, so the GUI thread never blocks.
    if (helperStarted_ && helper_.state() == QProcess::NotRunning) {
        helperStarted_ = false;
        helperHealthyClock_.invalidate();
        scheduleHelperRetry();
    }
    if (helperStarted_) {
        if (helperHealthyClock_.isValid() && helperHealthyClock_.elapsed() >= kHelperHealthyMs) {
            helperRetryIndex_ = 0;
            helperNextRetryAt_ = 0;
        }
        return;
    }
    if (helperStarting_) return;
    if (readerConnected_) {
        if (readerHealthyClock_.isValid() && readerHealthyClock_.elapsed() >= kHelperHealthyMs) {
            helperRetryIndex_ = 0;
            helperNextRetryAt_ = 0;
        }
        return;
    }
    if (helperNextRetryAt_ != 0 && nowMs() < helperNextRetryAt_) return;
    startHelperProcess();
}

void HelperClient::resetWriterState() {
    writerConnected_ = false;
    writerMarking_ = false;
    writerMarked_ = false;
    writing_ = false;
    lineInFlight_ = false;
    markerAck_ = 0;
    lineAck_ = 0;
}

void HelperClient::onWriterBytesWritten(qint64 bytes) {
    if (writerMarking_) {
        markerAck_ += bytes;
        if (markerAck_ >= kWriterMarkerBytes) {
            writerMarking_ = false;
            writerMarked_ = true;
            markerAck_ = 0;
            flushOutbox();
        }
        return;
    }
    if (!lineInFlight_ || outbox_.empty()) return;
    lineAck_ += bytes;
    if (lineAck_ >= static_cast<qint64>(outbox_.front().size())) {
        outbox_.pop_front();
        lineInFlight_ = false;
        lineAck_ = 0;
        flushOutbox();
    }
}

void HelperClient::flushOutbox() {
    if (writing_ || !writerConnected_ || writerMarking_ || !writerMarked_ || lineInFlight_) return;
    if (writer_->state() != QLocalSocket::ConnectedState) return;
    writing_ = true;
    while (!outbox_.empty() && !lineInFlight_) {
        const QByteArray line = outbox_.front();
        lineInFlight_ = true;
        lineAck_ = 0;
        const qint64 accepted = writer_->write(line);
        if (accepted != static_cast<qint64>(line.size())) {
            // Keep the front line queued; a reconnect retries it instead of losing it.
            lineInFlight_ = false;
            lineAck_ = 0;
            writer_->abort();
            writing_ = false;
            resetWriterState();
            return;
        }
        writer_->flush();
        // With synchronous bytesWritten the line may already be acknowledged and
        // popped; the loop then sends the next queued line. Otherwise wait for the
        // asynchronous signal to call flushOutbox() again.
    }
    writing_ = false;
}

void HelperClient::sendCommand(const QJsonObject &message) {
    QByteArray line = QJsonDocument(message).toJson(QJsonDocument::Compact);
    line.append('\n');
    if (outbox_.size() >= 128) {
        if (lineInFlight_ && outbox_.size() > 1) outbox_.erase(outbox_.begin() + 1);
        else if (!lineInFlight_) outbox_.pop_front();
    }
    outbox_.push_back(line);
    ensureWriter();
    flushOutbox();
}

void HelperClient::shutdown() {
    if (shuttingDown_) return;
    shuttingDown_ = true;
    if (connectTimer_ != nullptr) connectTimer_->stop();
    if (watchdog_ != nullptr) watchdog_->stop();
    // Ask the helper to exit cleanly on its own before severing the sockets, so it can
    // flush session state instead of being killed mid-write (L-08).
    if (reader_ != nullptr && reader_->state() == QLocalSocket::ConnectedState) {
        const QByteArray line = QJsonDocument(
            QJsonObject{{QStringLiteral("type"), QStringLiteral("shutdown")}}).toJson(QJsonDocument::Compact) + '\n';
        reader_->write(line);
        reader_->flush();
        reader_->waitForBytesWritten(500);
        reader_->waitForDisconnected(500);
    }
    readerConnected_ = false;
    resetWriterState();
    if (reader_ != nullptr) reader_->abort();
    if (writer_ != nullptr) writer_->abort();
    if (helper_.state() != QProcess::NotRunning) {
        // Only our own child is terminated, by its PID, mirroring the Windows tray.
        helper_.terminate();
        if (!helper_.waitForFinished(2000)) {
            helper_.kill();
            helper_.waitForFinished(1000);
        }
    }
}
