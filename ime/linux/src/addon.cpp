/*
 * fcitx5 addon that provides a "Voice Input" input method.
 *
 * The addon only captures the trigger key, records the trigger press/release, shows a small
 * preedit status, and commits text returned by the IME helper. Recording, provider selection,
 * engine IPC and preparation live in the Node helper; the addon never runs inference.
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

#include <nlohmann/json.hpp>

#include <fcntl.h>
#include <sys/file.h>
#include <sys/socket.h>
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

std::string socketPath() {
    const std::string overridePath = environmentValue("DSH_SPEECH_IME_SOCKET");
    if (!overridePath.empty()) {
        return overridePath;
    }
    std::string base = environmentValue("XDG_RUNTIME_DIR");
    if (base.empty()) {
        base = "/tmp/dsh-speech-ime-" + std::to_string(static_cast<long long>(getuid()));
    } else {
        base += "/dsh-speech-ime";
    }
    return base + "/control.sock";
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
            else if (lower == "alt") states |= fcitx::KeyState::Alt;
            else if (lower == "shift") states |= fcitx::KeyState::Shift;
            else if (lower == "super" || lower == "meta" || lower == "win") states |= fcitx::KeyState::Super;
        }
        const auto sym = keySymFromName(tokens.back());
        if (!sym.has_value() || states == fcitx::KeyState::NoState) return result;
        result.sym = *sym;
        result.states = states;
        return result;
    }
};

struct ProviderChoice {
    std::string id;
    std::string label;
};

// Populated from the helper's provider list; the built-in list keeps the settings page usable
// while the helper is still connecting.
std::vector<ProviderChoice> providerChoices = {
    {"multi-xasr", "X-ASR zh-en (int8, punctuation)"},
    {"multi-mimo-q8", "MiMo-V2.5-ASR Q8_0"},
    {"multi-mimo-q6", "MiMo-V2.5-ASR Q6_K"},
    {"multi-gpu-qwen3-1.7b-bf16", "Qwen3-ASR 1.7B BF16 (GPU)"},
    {"multi-gpu-qwen3-1.7b-q8", "Qwen3-ASR 1.7B Q8_0 (GPU)"},
    {"multi-gpu-qwen3-06b-bf16", "Qwen3-ASR 0.6B BF16 (GPU)"},
    {"multi-gpu-qwen3-06b-q8", "Qwen3-ASR 0.6B Q8_0 (GPU)"},
};

struct ProviderEnumAnnotation : fcitx::EnumAnnotation {
    void dumpDescription(fcitx::RawConfig &config) const {
        fcitx::EnumAnnotation::dumpDescription(config);
        int index = 0;
        config.setValueByPath("Enum/" + std::to_string(index), "auto");
        config.setValueByPath("EnumI18n/" + std::to_string(index), "自动（默认 CPU provider）");
        ++index;
        for (const auto &choice : providerChoices) {
            config.setValueByPath("Enum/" + std::to_string(index), choice.id);
            config.setValueByPath("EnumI18n/" + std::to_string(index), choice.label);
            ++index;
        }
    }
};

using ProviderOption = fcitx::Option<std::string, fcitx::NoConstrain<std::string>,
                                      fcitx::DefaultMarshaller<std::string>, ProviderEnumAnnotation>;

void applyProviderList(const json &providers) {
    if (!providers.is_array()) return;
    std::vector<ProviderChoice> next;
    for (const auto &provider : providers) {
        if (!provider.is_object()) continue;
        const std::string id = provider.value("id", "");
        if (id.empty() || id == "auto") continue;
        const std::string name = provider.value("name", id);
        next.push_back({id, name.empty() ? id : name});
    }
    if (!next.empty()) providerChoices = std::move(next);
}

FCITX_CONFIGURATION(
    DshSpeechImeConfig,
    ProviderOption provider{this, "Provider", "Provider（下拉选择；自动=默认 CPU provider）", "auto"};
    fcitx::Option<std::string> language{this, "Language", "语言（auto/zh/en）", "auto"};
    fcitx::Option<std::string> hotkey{this, "Hotkey", "热键（如 Ctrl+Alt+Space）", "Ctrl+Alt+Space"};
    fcitx::Option<bool> toggleMode{this, "ToggleMode", "按一下开始/停止（关闭=按住说话）", false};
    fcitx::Option<bool> autoCommit{this, "AutoCommit", "自动上屏（关闭=预览确认）", true};
    fcitx::Option<bool> vadAutoStop{this, "VadAutoStop", "静音自动停止", false};
    fcitx::Option<std::string> hotwords{this, "Hotwords", "追加热词（逗号分隔）", ""};
    fcitx::ExternalOption remoteSettings{this, "RemoteSettings", "遥控器设置…", "/usr/bin/dsh-speech-ime-helper settings-web"};
);

class SpeechEngine : public fcitx::InputMethodEngine {
public:
    explicit SpeechEngine(fcitx::Instance *instance) : instance_(instance) {
        const json settings = readSettings();
        applySettingsToConfig(settings);
        hotkey_ = Hotkey::parse(config_.hotkey.value());
        watch_ = instance_->watchEvent(
            fcitx::EventType::InputContextKeyEvent,
            fcitx::EventWatcherPhase::PostInputMethod,
            [this](fcitx::Event &event) {
                auto &keyEvent = static_cast<fcitx::KeyEvent &>(event);
                if (keyEvent.filtered()) return;
                handleKey(keyEvent);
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
        config_.load(raw, true);
        hotkey_ = Hotkey::parse(config_.hotkey.value());
        writeSettingsFromConfig();
        reloadHelper();
    }

private:
    std::vector<std::string> splitHotwords(const std::string &text) {
        std::vector<std::string> result;
        std::stringstream stream(text);
        std::string item;
        while (std::getline(stream, item, ',')) {
            const size_t begin = item.find_first_not_of(" \t\r\n");
            const size_t end = item.find_last_not_of(" \t\r\n");
            if (begin == std::string::npos) continue;
            result.push_back(item.substr(begin, end - begin + 1));
        }
        return result;
    }

    void applySettingsToConfig(const json &settings) {
        const auto stringValue = [&settings](const char *key, const std::string &fallback) {
            return settings.contains(key) && settings[key].is_string()
                ? settings[key].get<std::string>()
                : fallback;
        };
        const auto boolValue = [&settings](const char *key, bool fallback) {
            return settings.contains(key) && settings[key].is_boolean()
                ? settings[key].get<bool>()
                : fallback;
        };
        const std::string provider = stringValue("providerId", "");
        config_.provider.setValue(provider.empty() ? "auto" : provider);
        config_.language.setValue(stringValue("language", "auto"));
        config_.hotkey.setValue(stringValue("hotkey", "Ctrl+Alt+Space"));
        config_.toggleMode.setValue(stringValue("triggerMode", "hold") == "toggle");
        config_.autoCommit.setValue(boolValue("autoCommit", true));
        config_.vadAutoStop.setValue(boolValue("vadAutoStop", false));
        std::string hotwords;
        if (settings.contains("hotwords") && settings["hotwords"].is_array()) {
            for (const auto &term : settings["hotwords"]) {
                if (!term.is_string()) continue;
                if (!hotwords.empty()) hotwords += ", ";
                hotwords += term.get<std::string>();
            }
        }
        config_.hotwords.setValue(hotwords);
    }

    void writeSettingsFromConfig() {
        try {
            json settings = readSettings();
            settings["schemaVersion"] = 1;
            const std::string provider = config_.provider.value();
            if (provider.empty() || provider == "auto") {
                settings["providerId"] = nullptr;
            } else {
                settings["providerId"] = provider;
            }
            settings["language"] = config_.language.value();
            settings["hotkey"] = config_.hotkey.value();
            settings["triggerMode"] = config_.toggleMode.value() ? "toggle" : "hold";
            settings["autoCommit"] = config_.autoCommit.value();
            settings["vadAutoStop"] = config_.vadAutoStop.value();
            settings["hotwords"] = splitHotwords(config_.hotwords.value());
            const std::string path = settingsPath();
            std::error_code error;
            std::filesystem::create_directories(std::filesystem::path(path).parent_path(), error);
            const std::string temporary = path + ".tmp";
            {
                std::ofstream output(temporary, std::ios::trunc);
                if (!output.good()) return;
                output << settings.dump(2) << "\n";
            }
            std::filesystem::rename(temporary, path, error);
            if (error) {
                std::filesystem::remove(path, error);
                std::filesystem::rename(temporary, path, error);
            }
        } catch (...) {
            std::cerr << "dsh-speech-ime: failed to save settings\n";
        }
    }

    void reloadHelper() {
        if (!ensureHelper()) return;
        writeJson({{"type", "reload"}});
    }

    bool handleKey(fcitx::KeyEvent &event) {
        const fcitx::Key key = event.key();
        const bool release = event.isRelease();

        if (!release) {
            if (state_ == "preview" && (key.sym() == FcitxKey_Return || key.sym() == FcitxKey_Escape)) {
                sendTrigger(key.sym() == FcitxKey_Return ? "confirm" : "cancel");
                return true;
            }
            if (state_ == "recording" && key.sym() == FcitxKey_Escape) {
                sendTrigger("cancel");
                return true;
            }
            if (key.sym() == hotkey_.sym && key.states().test(hotkey_.states)) {
                if (key.states().test(fcitx::KeyState::Repeat)) {
                    return true;
                }
                hotkeyDown_ = true;
                sendTrigger("press");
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
        io_ = instance_->eventLoop().addIOEvent(
            fd_,
            fcitx::IOEventFlags{fcitx::IOEventFlag::In},
            [this](fcitx::EventSourceIO *, int, fcitx::IOEventFlags) {
                readFromHelper();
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
        const size_t slash = socket.find_last_of('/');
        return (slash == std::string::npos ? std::string(".") : socket.substr(0, slash)) + "/overlay.lock";
    }

    // Cheap equivalent of the Windows named-mutex precheck: the overlay holds an
    // exclusive flock on overlay.lock for its lifetime. If it is held, skip the fork
    // instead of starting a full Qt/Wayland process only to lose the lock race.
    bool overlayRunning() {
        const std::string path = overlayLockPath();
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

    void closeHelper() {
        if (io_) io_.reset();
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
        // A reset means the helper exited or dropped the connection; allow the retry timer to
        // spawn a fresh helper instead of leaving the addon permanently disconnected.
        helperSpawned_ = false;
    }

    void readFromHelper() {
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
            if (message.contains("providers")) applyProviderList(message["providers"]);
            if (message.contains("settings") && message["settings"].is_object()
                && message["settings"].contains("hotkey") && message["settings"]["hotkey"].is_string()) {
                hotkey_ = Hotkey::parse(message["settings"]["hotkey"].get<std::string>());
            }
            if (message.contains("state") && message["state"].is_string()) state_ = message["state"].get<std::string>();
            return;
        }
        if (type == "providers") {
            if (message.contains("providers")) applyProviderList(message["providers"]);
            return;
        }
        if (type == "settings") {
            if (message.contains("settings") && message["settings"].is_object()
                && message["settings"].contains("hotkey") && message["settings"]["hotkey"].is_string()) {
                hotkey_ = Hotkey::parse(message["settings"]["hotkey"].get<std::string>());
            }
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
            clearPreedit();
            state_ = "idle";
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

    void writeJson(const json &message) {
        if (fd_ < 0) return;
        const std::string line = message.dump() + "\n";
        size_t sent = 0;
        while (sent < line.size()) {
            const ssize_t count = ::send(fd_, line.data() + sent, line.size() - sent, MSG_NOSIGNAL);
            if (count <= 0) {
                if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return;
                closeHelper();
                return;
            }
            sent += static_cast<size_t>(count);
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
        preeditShown_ = true;
        candidateShown_ = true;
    }

    void clearPreedit() {
        if (!preeditShown_) return;
        auto *ic = context();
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
        auto *ic = context();
        if (ic == nullptr) return;
        ic->commitString(text);
    }

    fcitx::Instance *instance_;
    DshSpeechImeConfig config_;
    Hotkey hotkey_;
    std::unique_ptr<fcitx::EventSourceIO> io_;
    std::unique_ptr<fcitx::EventSourceTime> retry_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> watch_;
    int fd_ = -1;
    std::string buffer_;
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
