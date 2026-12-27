/*
 * fcitx5 addon that provides a "Voice Input" input method.
 *
 * The addon only captures the trigger key, records the trigger press/release, shows a small
 * preedit status, and commits text returned by the IME helper. Recording, provider selection,
 * engine IPC and preparation live in the native dsh-speech-ime-helper process; the addon never
 * runs inference.
 */
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/candidatelist.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>
#include <fcitx-config/configuration.h>
#include <fcitx-config/option.h>
#include <fcitx-config/rawconfig.h>
#include <fcitx-utils/eventloopinterface.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysymgen.h>
#include <fcitx-utils/trackableobject.h>

#include <nlohmann/json.hpp>

#include <fcntl.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <cerrno>
#include <cctype>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <filesystem>
#include <functional>
#include <iostream>
#include <optional>
#include <sstream>
#include <string>
#include <vector>

namespace {

using json = nlohmann::json;

/** Modifier bits that matter for hotkey/confirm matching (ignoring Repeat and friends). */
constexpr fcitx::KeyState kModifierBits =
    static_cast<fcitx::KeyState>(static_cast<uint32_t>(fcitx::KeyState::Ctrl)
                                 | static_cast<uint32_t>(fcitx::KeyState::Alt)
                                 | static_cast<uint32_t>(fcitx::KeyState::Shift)
                                 | static_cast<uint32_t>(fcitx::KeyState::Super));
const fcitx::KeyStates kModifierMask = fcitx::KeyStates(kModifierBits);

/** A candidate that simply runs a callback when the user selects it. */
class ActionCandidate : public fcitx::CandidateWord {
public:
    ActionCandidate(fcitx::Text text, std::function<void()> action)
        : fcitx::CandidateWord(std::move(text)), action_(std::move(action)) {}

    void select(fcitx::InputContext *) const override {
        if (action_) action_();
    }

private:
    std::function<void()> action_;
};

std::string environmentValue(const char *name) {
    const char *value = std::getenv(name);
    return value == nullptr ? std::string() : std::string(value);
}

std::string homeDirectory() {
    const std::string home = environmentValue("HOME");
    return home.empty() ? std::string("/tmp") : home;
}

std::string settingsPath() {
    const std::string overridePath = environmentValue("DSH_SPEECH_IME_CONFIG");
    if (!overridePath.empty()) {
        return overridePath;
    }
    std::string base = environmentValue("XDG_CONFIG_HOME");
    if (base.empty()) {
        base = homeDirectory() + "/.config";
    }
    return base + "/dsh-speech-ime/config.json";
}

// Create the private runtime directory and require it to belong to this uid.
// Without XDG_RUNTIME_DIR the fallback lives in the shared /tmp namespace, so an
// unrelated account could otherwise pre-create the path and receive our
// transcripts; refusing a foreign owner closes that window (L-09).
bool ensurePrivateRuntimeDirectory(const std::string &directory) {
    if (directory.empty()) return false;
    if (::mkdir(directory.c_str(), 0700) != 0 && errno != EEXIST) {
        std::cerr << "dsh-speech-ime: cannot create runtime directory " << directory << "\n";
        return false;
    }
    struct stat info {};
    if (::stat(directory.c_str(), &info) != 0) return false;
    if (!S_ISDIR(info.st_mode) || info.st_uid != ::getuid()) {
        std::cerr << "dsh-speech-ime: runtime directory " << directory << " is not owned by this user\n";
        return false;
    }
    return true;
}

std::string socketPath() {
    const std::string overridePath = environmentValue("DSH_SPEECH_IME_SOCKET");
    if (!overridePath.empty()) {
        return overridePath;
    }
    const std::string runtime = environmentValue("XDG_RUNTIME_DIR");
    if (!runtime.empty()) {
        const std::string directory = runtime + "/dsh-speech-ime";
        // An unusable directory must abort the connection attempt instead of pointing
        // the socket at a path another account controls (L-09).
        if (!ensurePrivateRuntimeDirectory(directory)) return std::string();
        return directory + "/control.sock";
    }
    const std::string fallback = "/tmp/dsh-speech-ime-" + std::to_string(static_cast<long long>(getuid()));
    if (!ensurePrivateRuntimeDirectory(fallback)) return std::string();
    return fallback + "/control.sock";
}

json readSettings() {
    try {
        std::ifstream input(settingsPath());
        if (!input.good()) {
            return json::object();
        }
        json value;
        input >> value;
        return value.is_object() ? value : json::object();
    } catch (...) {
        return json::object();
    }
}

std::optional<fcitx::KeySym> keySymFromName(const std::string &raw) {
    std::string name;
    name.reserve(raw.size());
    for (char c : raw) {
        if (std::isalnum(static_cast<unsigned char>(c)) != 0) {
            name.push_back(static_cast<char>(std::tolower(static_cast<unsigned char>(c))));
        }
    }
    if (name == "space") return FcitxKey_space;
    if (name == "tab") return FcitxKey_Tab;
    if (name == "return" || name == "enter") return FcitxKey_Return;
    if (name == "escape" || name == "esc") return FcitxKey_Escape;
    if (name.size() >= 2 && name[0] == 'f') {
        try {
            int number = std::stoi(name.substr(1));
            if (number >= 1 && number <= 12) {
                return static_cast<fcitx::KeySym>(FcitxKey_F1 + number - 1);
            }
        } catch (...) {
            return std::nullopt;
        }
    }
    if (name.size() == 1 && std::isalnum(static_cast<unsigned char>(name[0])) != 0) {
        return static_cast<fcitx::KeySym>(name[0]);
    }
    return std::nullopt;
}

struct Hotkey {
    fcitx::KeySym sym = FcitxKey_space;
    fcitx::KeyStates states = fcitx::KeyStates{fcitx::KeyState::Ctrl, fcitx::KeyState::Alt};

    // Both the configured chord and the incoming event go through Key::normalize(),
    // which keeps only ctrl/alt/shift/super and resolves the Shift+letter case, so
    // matching is symmetric regardless of how the keysym was written down (L-05).
    static Hotkey fromKey(fcitx::KeySym sym, fcitx::KeyStates states) {
        const fcitx::Key normalized = fcitx::Key(sym, states).normalize();
        Hotkey result;
        result.sym = normalized.sym();
        result.states = normalized.states() & kModifierMask;
        return result;
    }

    bool matches(const fcitx::Key &eventKey) const {
        return eventKey.sym() == sym && (eventKey.states() & kModifierMask) == states;
    }

    static std::optional<Hotkey> fromSpec(const json &spec) {
        if (!spec.is_object() || !spec.contains("keysym") || !spec["keysym"].is_number_integer()) {
            return std::nullopt;
        }
        const auto sym = static_cast<fcitx::KeySym>(spec["keysym"].get<uint32_t>());
        fcitx::KeyStates states = fcitx::KeyStates{fcitx::KeyState::NoState};
        if (spec.value("ctrl", false)) states |= fcitx::KeyState::Ctrl;
        if (spec.value("alt", false)) states |= fcitx::KeyState::Alt;
        if (spec.value("shift", false)) states |= fcitx::KeyState::Shift;
        if (spec.value("meta", false)) states |= fcitx::KeyState::Super;
        return fromKey(sym, states);
    }

    static Hotkey parse(const std::string &text) {
        Hotkey result;
        std::stringstream stream(text);
        std::string token;
        std::vector<std::string> tokens;
        while (std::getline(stream, token, '+')) {
            if (!token.empty()) tokens.push_back(token);
        }
        if (tokens.empty()) return result;
        fcitx::KeyStates states = fcitx::KeyStates{fcitx::KeyState::NoState};
        for (size_t i = 0; i + 1 < tokens.size(); ++i) {
            std::string lower = tokens[i];
            std::transform(lower.begin(), lower.end(), lower.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
            if (lower == "ctrl" || lower == "control") states |= fcitx::KeyState::Ctrl;
            else if (lower == "alt" || lower == "option") states |= fcitx::KeyState::Alt;
            else if (lower == "shift") states |= fcitx::KeyState::Shift;
            else if (lower == "super" || lower == "meta" || lower == "win" || lower == "cmd" || lower == "command") states |= fcitx::KeyState::Super;
        }
        const auto sym = keySymFromName(tokens.back());
        if (!sym.has_value()) return result;
        const bool isFnKey = *sym >= FcitxKey_F1 && *sym <= FcitxKey_F24;
        if (states == fcitx::KeyState::NoState && !isFnKey) return result;
        return fromKey(*sym, states);
    }
};

// All IME settings are edited exclusively in the unified local Web settings center
// (`dsh-speech-ime-helper settings-web`), avoiding partial competing forms that could
// overwrite fields stored in `~/.config/dsh-speech-ime/config.json`.
FCITX_CONFIGURATION(
    DshSpeechImeConfig,
    fcitx::ExternalOption settingsCenter{this, "SettingsCenter", "打开语音输入设置…", "/usr/bin/dsh-speech-ime-helper settings-web"};
);

class SpeechEngine : public fcitx::InputMethodEngine {
public:
    explicit SpeechEngine(fcitx::Instance *instance) : instance_(instance) {
        const json settings = readSettings();
        if (settings.contains("hotkey") && settings["hotkey"].is_string()) {
            hotkey_ = Hotkey::parse(settings["hotkey"].get<std::string>());
        }
        // The watcher runs after the active input method resolved the key, so a
        // hotkey pressed while another IME (or the plain keyboard layout) is active
        // would otherwise leak into the focused application. Claiming it here is what
        // makes the global hotkey work from any input method (L-01).
        watch_ = instance_->watchEvent(
            fcitx::EventType::InputContextKeyEvent,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto &keyEvent = static_cast<fcitx::KeyEvent &>(event);
                if (keyEvent.filtered()) return;
                if (handleKey(keyEvent)) keyEvent.filterAndAccept();
            });
        retry_ = instance_->eventLoop().addTimeEvent(
            CLOCK_MONOTONIC,
            fcitx::now(CLOCK_MONOTONIC) + 500000,
            1000000,
            [this](fcitx::EventSourceTime *, uint64_t) {
                if (fd_ < 0) {
                    ensureHelper();
                }
                return true;
            });
    }

    ~SpeechEngine() override {
        if (watch_ != nullptr) watch_.reset();
        if (retry_ != nullptr) retry_.reset();
        if (io_) io_.reset();
        preeditIc_.unwatch();
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
    }

    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &keyEvent) override {
        if (handleKey(keyEvent)) {
            keyEvent.filterAndAccept();
        }
    }

    void activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &) override {
        ensureHelper();
        spawnOverlay();
    }

    void deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &) override {
        clearPreedit();
    }

    void reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &) override {
        clearPreedit();
    }

    const fcitx::Configuration *getConfig() const override {
        return &config_;
    }

    void setConfig(const fcitx::RawConfig &raw) override {
        // ExternalOption launches the unified settings page; never clobber IME config.json here.
        config_.load(raw, true);
    }

private:
    void applyHotkeyFromSettings(const json &settingsObj) {
        if (!settingsObj.is_object()) return;
        if (settingsObj.contains("linuxHotkeySpec")) {
            const auto parsed = Hotkey::fromSpec(settingsObj["linuxHotkeySpec"]);
            if (parsed.has_value()) {
                hotkey_ = *parsed;
                return;
            }
        }
        if (settingsObj.contains("hotkey") && settingsObj["hotkey"].is_string()) {
            hotkey_ = Hotkey::parse(settingsObj["hotkey"].get<std::string>());
        }
    }

    bool handleKey(fcitx::KeyEvent &event) {
        // Normalize before matching so the left/right modifier variants and the
        // X11 alias order (Alt+Ctrl vs Ctrl+Alt) compare symmetrically (L-05).
        const fcitx::Key rawKey = event.key();
        const fcitx::Key key = rawKey.normalize();
        const bool release = event.isRelease();
        const fcitx::KeyStates modifiers = key.states() & kModifierMask;
        const bool plainKey = (modifiers & kModifierMask) == fcitx::KeyStates{fcitx::KeyState::NoState};
        const bool isConfirmKey =
            key.sym() == FcitxKey_Return || key.sym() == FcitxKey_KP_Enter || key.sym() == FcitxKey_Escape;

        if (!release) {
            // Confirmation only fires for a bare key: Ctrl+Enter and friends must keep
            // reaching the application instead of being eaten as a preview decision.
            if (state_ == "preview" && plainKey && isConfirmKey) {
                sendTrigger(key.sym() == FcitxKey_Escape ? "cancel" : "confirm");
                return true;
            }
            if (state_ == "recording" && plainKey && key.sym() == FcitxKey_Escape) {
                sendTrigger("cancel");
                return true;
            }
            if (hotkey_.matches(key)) {
                // normalize() strips the Repeat bit, so look at the raw event state.
                if (rawKey.states().test(fcitx::KeyState::Repeat)) {
                    // Auto-repeat keeps the key claimed but must not re-fire press.
                    return true;
                }
                if (!hotkeyDown_) {
                    hotkeyDown_ = true;
                    sendTrigger("press");
                }
                return true;
            }
            return false;
        }

        if (hotkeyDown_ && key.sym() == hotkey_.sym) {
            hotkeyDown_ = false;
            sendTrigger("release");
            return true;
        }
        return false;
    }

    bool ensureHelper() {
        if (fd_ >= 0) return true;
        const std::string path = socketPath();
        if (path.empty()) return false;
        int fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
        if (fd < 0) return false;
        sockaddr_un address{};
        address.sun_family = AF_UNIX;
        if (path.size() >= sizeof(address.sun_path)) {
            ::close(fd);
            return false;
        }
        std::strncpy(address.sun_path, path.c_str(), sizeof(address.sun_path) - 1);
        if (::connect(fd, reinterpret_cast<sockaddr *>(&address), sizeof(address)) != 0) {
            ::close(fd);
            if (!helperSpawned_) {
                helperSpawned_ = true;
                spawnHelper();
            }
            return false;
        }
        const int flags = ::fcntl(fd, F_GETFL, 0);
        if (flags >= 0) ::fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        fd_ = fd;
        writeQueue_.clear();
        writeOffset_ = 0;
        writeInterest_ = false;
        io_ = instance_->eventLoop().addIOEvent(
            fd_,
            fcitx::IOEventFlags{fcitx::IOEventFlag::In},
            [this](fcitx::EventSourceIO *, int, fcitx::IOEventFlags flags) {
                if (flags & fcitx::IOEventFlag::In) readFromHelper();
                // A half-written line is finished here once the socket drains.
                if (fd_ >= 0 && (flags & fcitx::IOEventFlag::Out)) flushWrites();
                return true;
            });
        writeJson({{"type", "hello"}});
        if (!pendingAction_.empty()) {
            const std::string action = pendingAction_;
            pendingAction_.clear();
            sendTrigger(action);
        }
        return true;
    }

    static void reapMiddleChild(pid_t pid) {
        if (pid <= 0) return;
        int status = 0;
        while (::waitpid(pid, &status, 0) < 0 && errno == EINTR) {
        }
    }

    std::string overlayLockPath() {
        const std::string socket = socketPath();
        // socketPath() is empty when the runtime directory failed its ownership check;
        // returning an empty lock path keeps the precheck from writing ./overlay.lock.
        if (socket.empty()) return std::string();
        const size_t slash = socket.find_last_of('/');
        if (slash == std::string::npos) return std::string();
        return socket.substr(0, slash) + "/overlay.lock";
    }

    // Cheap equivalent of the Windows named-mutex precheck: the overlay holds an
    // exclusive flock on overlay.lock for its lifetime. If it is held, skip the fork
    // instead of starting a full Qt/Wayland process only to lose the lock race.
    bool overlayRunning() {
        const std::string path = overlayLockPath();
        if (path.empty()) return false;
        const int fd = ::open(path.c_str(), O_RDWR | O_CREAT | O_CLOEXEC, 0600);
        if (fd < 0) return false;
        const bool locked = ::flock(fd, LOCK_EX | LOCK_NB) != 0;
        if (!locked) ::flock(fd, LOCK_UN);
        ::close(fd);
        return locked;
    }

    void spawnHelper() {
        std::string helper = environmentValue("DSH_SPEECH_IME_HELPER");
        if (helper.empty()) helper = "dsh-speech-ime-helper";
        pid_t pid = ::fork();
        if (pid == 0) {
            ::setsid();
            pid_t second = ::fork();
            if (second == 0) {
                if (std::getenv("DSH_SPEECH_ENGINE_BIN") == nullptr) {
                    const char *engine = "/usr/lib/dsh-speech-ime/dsh-speech-engine";
                    if (::access(engine, X_OK) == 0) ::setenv("DSH_SPEECH_ENGINE_BIN", engine, 1);
                }
                ::execlp(helper.c_str(), helper.c_str(), "serve", static_cast<char *>(nullptr));
                ::_exit(127);
            }
            ::_exit(0);
        }
        reapMiddleChild(pid);
    }

    // Mirrors the Windows TSF Activate path: selecting the DSH voice input starts the
    // floating button/tray helper on demand. The overlay's own instance lock makes a
    // repeated activate cheap, and switching away never stops it.
    void spawnOverlay() {
        if (overlayRunning()) return;
        std::string overlay = environmentValue("DSH_SPEECH_IME_OVERLAY");
        if (overlay.empty()) overlay = "dsh-speech-ime-overlay";
        pid_t pid = ::fork();
        if (pid == 0) {
            ::setsid();
            pid_t second = ::fork();
            if (second == 0) {
                ::execlp(overlay.c_str(), overlay.c_str(), static_cast<char *>(nullptr));
                ::_exit(127);
            }
            ::_exit(0);
        }
        reapMiddleChild(pid);
    }

    // Full reset of every per-connection field. Leaving buffer_, writeQueue_ or
    // state_ behind made the next connection parse stale bytes or resume a preview
    // that no longer exists (L-05).
    void closeHelper() {
        const bool hadPreedit = preeditShown_;
        if (io_) io_.reset();
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
        buffer_.clear();
        writeQueue_.clear();
        writeOffset_ = 0;
        writeInterest_ = false;
        state_ = "idle";
        hotkeyDown_ = false;
        pendingAction_.clear();
        // A reset means the helper exited or dropped the connection; allow the retry timer to
        // spawn a fresh helper instead of leaving the addon permanently disconnected.
        helperSpawned_ = false;
        if (hadPreedit) clearPreedit();
        preeditIc_.unwatch();
    }

    void readFromHelper() {
        if (fd_ < 0) return;
        char buffer[4096];
        for (;;) {
            const ssize_t count = ::recv(fd_, buffer, sizeof(buffer), 0);
            if (count > 0) {
                buffer_.append(buffer, static_cast<size_t>(count));
                continue;
            }
            if (count == 0) {
                closeHelper();
                break;
            }
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            closeHelper();
            break;
        }
        size_t position = 0;
        while (true) {
            const size_t newline = buffer_.find('\n', position);
            if (newline == std::string::npos) break;
            const std::string line = buffer_.substr(position, newline - position);
            position = newline + 1;
            if (line.empty()) continue;
            try {
                handleMessage(json::parse(line));
            } catch (...) {
                std::cerr << "dsh-speech-ime: invalid helper message\n";
            }
        }
        buffer_.erase(0, position);
    }

    void handleMessage(const json &message) {
        if (!message.is_object()) return;
        const std::string type = message.value("type", "");
        if (type == "hello") {
            if (message.contains("settings")) applyHotkeyFromSettings(message["settings"]);
            if (message.contains("state") && message["state"].is_string()) state_ = message["state"].get<std::string>();
            return;
        }
        if (type == "providers") {
            return;
        }
        if (type == "settings") {
            if (message.contains("settings")) applyHotkeyFromSettings(message["settings"]);
            return;
        }
        if (type == "state") {
            state_ = message.value("state", "idle");
            if (state_ == "recording") showStatus("● 录音中…");
            else if (state_ == "transcribing") showStatus("… 识别中");
            else if (state_ == "loading" || state_ == "preparing") showStatus("… 准备中");
            else if (state_ == "preview") { /* preview text arrives in its own event */ }
            else if (state_ == "idle") clearPreedit();
            return;
        }
        if (type == "preview") {
            state_ = "preview";
            showPreview(message.value("text", ""));
            return;
        }
        if (type == "commit") {
            commit(message.value("text", ""));
            // A queued transcript can commit while the next utterance is still
            // recording or transcribing; keep that state until the next state event.
            if (state_ != "recording" && state_ != "transcribing") {
                clearPreedit();
                state_ = "idle";
            }
            return;
        }
        if (type == "error") {
            const std::string text = message.value("message", "语音输入失败");
            std::cerr << "dsh-speech-ime: " << text << "\n";
            showStatus("语音输入: " + text);
            return;
        }
    }

    void sendTrigger(const std::string &action) {
        if (!ensureHelper()) {
            pendingAction_ = action;
            return;
        }
        writeJson({{"type", "trigger"}, {"action", action}});
    }

    // The socket is non-blocking: a send() that hits EAGAIN used to drop the rest of
    // the line, truncating JSON mid-object. Queue the remainder and ask the event loop
    // for writability instead (L-05).
    void writeJson(const json &message) {
        if (fd_ < 0) return;
        writeQueue_.append(message.dump() + "\n");
        flushWrites();
    }

    void flushWrites() {
        if (fd_ < 0) return;
        while (writeOffset_ < writeQueue_.size()) {
            const ssize_t count = ::send(fd_, writeQueue_.data() + writeOffset_,
                                         writeQueue_.size() - writeOffset_, MSG_NOSIGNAL);
            if (count <= 0) {
                if (count < 0 && errno == EINTR) continue;
                if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                    pendingWriteRemainder();
                    return;
                }
                writeQueue_.clear();
                writeOffset_ = 0;
                closeHelper();
                return;
            }
            writeOffset_ += static_cast<size_t>(count);
        }
        writeQueue_.clear();
        writeOffset_ = 0;
        if (writeInterest_) {
            writeInterest_ = false;
            if (io_) io_->setEvents(fcitx::IOEventFlags{fcitx::IOEventFlag::In});
        }
    }

    void pendingWriteRemainder() {
        if (writeInterest_) return;
        writeInterest_ = true;
        if (io_) {
            io_->setEvents(fcitx::IOEventFlags{fcitx::IOEventFlag::In, fcitx::IOEventFlag::Out});
        }
    }

    fcitx::InputContext *context() {
        return instance_->inputContextManager().mostRecentInputContext();
    }

    bool isVoiceInputActive() {
        auto *ic = context();
        if (ic == nullptr) return false;
        // fcitx5 identifies an input method by its config file stem; the addon name itself is
        // "dshspeechime", while the input method entry is "dshspeechime-im".
        const std::string active = instance_->inputMethod(ic);
        return active == "dshspeechime-im" || active == "dshspeechime";
    }

    void showStatus(const std::string &text) {
        if (!isVoiceInputActive() && state_ != "preview") return;
        auto *ic = context();
        if (ic == nullptr) return;
        if (candidateShown_) {
            ic->inputPanel().setCandidateList(nullptr);
            ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
            candidateShown_ = false;
        }
        ic->inputPanel().setPreedit(fcitx::Text(text));
        ic->inputPanel().setClientPreedit(fcitx::Text(text));
        ic->updatePreedit();
        preeditIc_ = ic->watch();
        preeditShown_ = true;
    }

    void showPreview(const std::string &text) {
        auto *ic = context();
        if (ic == nullptr) return;
        if (!isVoiceInputActive()) {
            showStatus(text);
            return;
        }
        auto list = std::make_unique<fcitx::CommonCandidateList>();
        list->setPageSize(2);
        list->append<ActionCandidate>(fcitx::Text("上屏"), [this] { sendTrigger("confirm"); });
        list->append<ActionCandidate>(fcitx::Text("取消"), [this] { sendTrigger("cancel"); });
        ic->inputPanel().setCandidateList(std::move(list));
        ic->inputPanel().setPreedit(fcitx::Text(text));
        ic->inputPanel().setClientPreedit(fcitx::Text(text));
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
        preeditIc_ = ic->watch();
        preeditShown_ = true;
        candidateShown_ = true;
    }

    void clearPreedit() {
        if (!preeditShown_) return;
        // Prefer the context that actually received the preedit: by the time the helper
        // reports idle the user may already have focused another window, and clearing
        // the most recent context would leave a stale status line behind (L-05).
        auto *ic = preeditIc_.get();
        if (ic == nullptr) ic = context();
        preeditIc_.unwatch();
        preeditShown_ = false;
        if (ic == nullptr) return;
        if (candidateShown_) {
            ic->inputPanel().setCandidateList(nullptr);
            ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
            candidateShown_ = false;
        }
        ic->inputPanel().setPreedit(fcitx::Text());
        ic->inputPanel().setClientPreedit(fcitx::Text());
        ic->updatePreedit();
    }

    void commit(const std::string &text) {
        if (text.empty()) return;
        auto *ic = preeditIc_.get();
        if (ic == nullptr) ic = context();
        if (ic == nullptr) return;
        ic->commitString(text);
    }

    fcitx::Instance *instance_;
    DshSpeechImeConfig config_;
    Hotkey hotkey_;
    std::unique_ptr<fcitx::EventSourceIO> io_;
    std::unique_ptr<fcitx::EventSourceTime> retry_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> watch_;
    /** Context that owns the preedit we wrote; weak so a destroyed window is detected. */
    fcitx::TrackableObjectReference<fcitx::InputContext> preeditIc_;
    int fd_ = -1;
    std::string buffer_;
    /** Bytes accepted from send() but not yet written; never truncated mid-line. */
    std::string writeQueue_;
    size_t writeOffset_ = 0;
    bool writeInterest_ = false;
    std::string state_ = "idle";
    std::string pendingAction_;
    bool hotkeyDown_ = false;
    bool helperSpawned_ = false;
    bool preeditShown_ = false;
    bool candidateShown_ = false;
};

class SpeechEngineFactory : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        return new SpeechEngine(manager->instance());
    }
};

} // namespace

FCITX_ADDON_FACTORY_V2(dshspeechime, SpeechEngineFactory)
