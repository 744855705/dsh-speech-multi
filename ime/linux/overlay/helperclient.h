#pragma once

#include <QByteArray>
#include <QElapsedTimer>
#include <QJsonObject>
#include <QObject>
#include <QProcess>
#include <QString>
#include <deque>
#include <functional>

class QLocalSocket;
class QTimer;

/**
 * Reads IME helper events and sends commands over separate control connections.
 *
 * The reader connection sends hello and receives session events; the writer
 * connection is marked writer so the helper never broadcasts events back to it.
 * The helper child is supervised with the same 1 s watchdog, 2/4/8/15 s retry
 * backoff and 15 s healthy reset as the Windows tray helper.
 */
class HelperClient : public QObject {
public:
    using MessageHandler = std::function<void(const QJsonObject &)>;
    using DisconnectedHandler = std::function<void()>;

    HelperClient(QString socketPath, QString helperProgram, QObject *parent = nullptr);
    ~HelperClient() override;

    void start();
    void sendCommand(const QJsonObject &message);
    void shutdown();

    /** True while the reader connection to the helper is live. */
    bool isConnected() const { return readerConnected_; }

    void setMessageHandler(MessageHandler handler) { messageHandler_ = std::move(handler); }
    void setDisconnectedHandler(DisconnectedHandler handler) { disconnectedHandler_ = std::move(handler); }

private:
    void ensureReader();
    void ensureWriter();
    void markReaderDisconnected();
    void startHelperProcess();
    void scheduleHelperRetry();
    void superviseHelper();
    void flushOutbox();
    void onWriterBytesWritten(qint64 bytes);
    void resetWriterState();
    qint64 nowMs() const { return uptime_.elapsed(); }

    QString socketPath_;
    QString helperProgram_;
    QLocalSocket *reader_ = nullptr;
    QLocalSocket *writer_ = nullptr;
    QTimer *connectTimer_ = nullptr;
    QTimer *watchdog_ = nullptr;
    QByteArray readerBuffer_;
    bool readerConnected_ = false;
    QElapsedTimer readerHealthyClock_;
    bool writerConnected_ = false;
    bool writerMarking_ = false;
    bool writerMarked_ = false;
    bool writing_ = false;
    bool lineInFlight_ = false;
    qint64 markerAck_ = 0;
    qint64 lineAck_ = 0;
    std::deque<QByteArray> outbox_;
    QProcess helper_;
    bool helperStarting_ = false;
    bool helperStarted_ = false;
    QElapsedTimer helperHealthyClock_;
    bool shuttingDown_ = false;
    int helperRetryIndex_ = 0;
    qint64 helperNextRetryAt_ = 0;
    QElapsedTimer uptime_;
    MessageHandler messageHandler_;
    DisconnectedHandler disconnectedHandler_;
};