/*
 * Windows tray helper for route C (global hotkey + SendInput) with a TSF fallback.
 *
 * It owns the Windows-facing edges: the global low-level keyboard hook, the shared native IME
 * helper process, the GDI+ floating microphone and status HUD, and the tray menu. Provider
 * selection, recording (inside the Rust helper) and engine IPC all stay in the native
 * dsh-speech-ime-helper.exe, the same one the Linux fcitx5 addon talks to.
 *
 * Rendering contract: ime/shared/ui-spec.json is the single source of truth for the floating
 * microphone (28% corner-radius squircle, six visual states) and the status HUD (10 px rounded
 * #1C1C20 card at 92% opacity). Every window is a layered GDI+ surface presented through
 * UpdateLayeredWindow, so the edges stay anti-aliased at any DPI and the HUD really is
 * click-through.
 */
// Windows 10 is the floor: WM_DPICHANGED, GetTickCount64 and CancelSynchronousIo all need it,
// and the SDK hides them when _WIN32_WINNT still defaults to an older target.
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#define NOMINMAX

// <gdiplustypes.h> calls unqualified min/max the moment <gdiplus.h> pulls it in, and NOMINMAX has
// already removed the macros. Both the standard header and the Gdiplus-scope using-declarations
// therefore have to be visible BEFORE <gdiplus.h>; placing them after it was an MSVC/Wine C3861.
#include <algorithm>

namespace Gdiplus {
using std::max;
using std::min;
}

#include <windows.h>
#include <objbase.h>
#include <UIAutomationClient.h>
#include <shellapi.h>
#include <gdiplus.h>

#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "uuid.lib")
#pragma comment(lib, "gdiplus.lib")

#include "../resource.h"

#include <atomic>
#include <cmath>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace {

constexpr UINT kStateMessage = WM_APP + 1;
constexpr UINT kCommitMessage = WM_APP + 2;
constexpr UINT kPreviewMessage = WM_APP + 3;
constexpr UINT kTrayMessage = WM_APP + 4;
constexpr UINT kMicSizeMessage = WM_APP + 5;
constexpr UINT kMicPositionMessage = WM_APP + 6;
constexpr UINT kCaretReadyMessage = WM_APP + 7;
constexpr UINT_PTR kHelperWatchdogTimerId = 2;
constexpr UINT kHelperWatchdogTickMs = 1000;
constexpr UINT_PTR kHudTimerId = 1;
constexpr UINT kHudTickMs = 300;
constexpr ULONGLONG kHelperHealthyMs = 15000;
constexpr ULONGLONG kHelperRetryDelaysMs[] = {2000, 4000, 8000, 15000};
constexpr int kMicSizeMin = 20;
constexpr int kMicSizeMax = 64;
constexpr int kMicSizeDefault = 30;
constexpr int kMicEdgeMargin = 24;
constexpr int kMicDragThresholdPx = 4;
constexpr float kMicCornerRadiusRatio = 0.28f;
constexpr int kHudCornerRadius = 10;
constexpr int kHudPaddingX = 14;
constexpr int kHudPaddingY = 12;
constexpr int kHudMinWidth = 220;
constexpr int kHudMaxWidth = 420;
constexpr int kHudTitlePx = 14;
constexpr int kHudSubtitlePx = 12;
constexpr int kHudBorderWidth = 1;
constexpr ULONGLONG kErrorDisplayMs = 5000;
// UIA caret snapshots are refreshed proactively while the HUD is visible; freshness never
// expires a valid same-window snapshot back to the mouse pointer.
constexpr ULONGLONG kUiaRequestIntervalMs = 200;
constexpr ULONGLONG kUiaInitialShowWaitMs = 250;
constexpr ULONGLONG kUiaWindowSwitchGraceMs = 500;
constexpr size_t kTooltipSummaryChars = 40;
const wchar_t *kPipeName = L"\\\\.\\pipe\\dsh-speech-ime-control";
const wchar_t *kHudClass = L"DshSpeechImeHud";
const wchar_t *kMicClass = L"DshSpeechImeMicFloat";
const wchar_t *kTaskbarCreatedName = L"TaskbarCreated";

struct HotkeySpec {
    UINT vk = VK_SPACE;
    bool ctrl = true;
    bool alt = true;
    bool shift = false;
    bool meta = false;
};

enum MicBadge {
    kBadgeNone = 0,
    kBadgeStop,
    kBadgeEllipsis,
    kBadgeCheck,
    kBadgeExclamation,
    kBadgeSlash,
};

struct MicVisual {
    BYTE r;
    BYTE g;
    BYTE b;
    float opacity;
    float hoverOpacity;
    int badge;
};

// Colours and alphas are copied verbatim from ime/shared/ui-spec.json floatingMic.states.
constexpr MicVisual kMicIdle{31, 111, 235, 0.90f, 1.0f, kBadgeNone};
constexpr MicVisual kMicRecording{207, 34, 46, 0.96f, 1.0f, kBadgeStop};
constexpr MicVisual kMicBusy{110, 119, 129, 0.92f, 1.0f, kBadgeEllipsis};
constexpr MicVisual kMicPreview{26, 127, 55, 0.96f, 1.0f, kBadgeCheck};
constexpr MicVisual kMicError{217, 119, 6, 0.96f, 1.0f, kBadgeExclamation};
constexpr MicVisual kMicDisconnected{87, 96, 106, 0.55f, 0.75f, kBadgeSlash};

struct MicPlacement {
    bool hasValue = false;
    int x = 0;
    int y = 0;
};

enum class UiaCaretQuality {
    None = 0,
    ElementBox = 1,
    TextCaret = 2,
};

enum class CaretSource {
    Mouse = 0,
    ElementBox = 1,
    UiaCaret = 2,
    Win32Caret = 3,
};

struct CaretAnchor {
    POINT nextLine{};
    int lineTop = 0;
    bool fromCaret = false;
    CaretSource source = CaretSource::Mouse;
    bool deferShow = false;
    bool holdPrevious = false;
};

struct UiaTarget {
    HWND hwnd = nullptr;
    DWORD pid = 0;
};

struct UiaSnapshotData {
    RECT rect{};
    bool hasRect = false;
    UiaCaretQuality quality = UiaCaretQuality::None;
    HWND foregroundHwnd = nullptr;
    DWORD foregroundPid = 0;
    ULONGLONG stamp = 0;
    HWND queriedHwnd = nullptr;
    DWORD queriedPid = 0;
    bool queryCompleted = false;
    bool queryFound = false;
    int consecutiveMisses = 0;
};

HWND gWindow = nullptr;
HWND gHudWindow = nullptr;
HWND gMicWindow = nullptr;
std::mutex gStateMutex;
std::string gState = "idle";
std::wstring gPreview;
std::wstring gLastError;
std::wstring gProviderName;
std::string gTriggerSource;
bool gHudEnabled = true;
bool gHelperConnected = false;
ULONGLONG gErrorUntil = 0;
HotkeySpec gHotkey;
std::atomic<bool> gRunning{true};
std::atomic<bool> gHotkeyDown{false};
HHOOK gKeyboardHook = nullptr;
NOTIFYICONDATAW gTray{};
UINT gTaskbarCreatedMessage = 0;
PROCESS_INFORMATION gHelperProcess{};
size_t gHelperRetryIndex = 0;
ULONGLONG gHelperStartedAt = 0;
ULONGLONG gHelperNextRetryAt = 0;
std::wstring gConfigDirectory;
std::mutex gQueueMutex;
std::condition_variable gQueueReady;
std::deque<std::string> gPipeQueue;
HANDLE gReaderThread = nullptr;
int gMicLogicalSize = kMicSizeDefault;
bool gMicDragging = false;
bool gMicHover = false;
POINT gMicDragStart{};
POINT gMicDragWindowStart{};
std::string gMicRenderKey;
bool gHudVisible = false;
std::wstring gHudRenderKey;
bool gHudLastRenderValid = false;
int gHudLastX = 0;
int gHudLastY = 0;
bool gHudFirstShowWaiting = false;
ULONGLONG gHudFirstShowAt = 0;
HWND gHudFirstShowTargetHwnd = nullptr;
DWORD gHudFirstShowTargetPid = 0;
bool gHudSwitchGraceActive = false;
ULONGLONG gHudSwitchGraceAt = 0;
HWND gHudSwitchTargetHwnd = nullptr;
DWORD gHudSwitchTargetPid = 0;
ULONG_PTR gGdiplusToken = 0;
bool gGdiplusReady = false;

std::mutex gUiaMutex;
UiaSnapshotData gUiaSnapshot;
std::mutex gUiaRequestMutex;
std::condition_variable gUiaRequestReady;
bool gUiaRequestPending = false;
bool gUiaStop = false;
ULONGLONG gUiaLastRequest = 0;
ULONGLONG gUiaLastCompleted = 0;
UiaTarget gUiaRequestTarget{};
UiaTarget gUiaLastTarget{};

std::string currentState() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gState;
}

HotkeySpec currentHotkey() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gHotkey;
}

std::wstring currentPreview() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gPreview;
}

std::wstring currentProviderName() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gProviderName;
}

std::wstring currentLastError() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gLastError;
}

std::string currentTriggerSource() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gTriggerSource;
}

bool helperConnected() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gHelperConnected;
}

bool hudEnabled() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gHudEnabled;
}

bool errorVisible() {
    std::lock_guard<std::mutex> lock(gStateMutex);
    return gErrorUntil != 0 && GetTickCount64() < gErrorUntil;
}

std::wstring truncateLabel(const std::wstring &value, size_t limit) {
    if (value.size() <= limit) return value;
    size_t cut = limit;
    // Never split a UTF-16 surrogate pair: a lone half renders as a replacement glyph.
    if (cut > 0 && cut < value.size() && value[cut - 1] >= 0xD800 && value[cut - 1] <= 0xDBFF) --cut;
    std::wstring out = value.substr(0, cut);
    while (!out.empty() && (out.back() == L'\r' || out.back() == L'\n' || out.back() == L' ')) out.pop_back();
    out += L"…";
    return out;
}

std::string utf8FromWide(const std::wstring &value) {
    if (value.empty()) return {};
    const int size = WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), nullptr, 0, nullptr, nullptr);
    if (size <= 0) return {};
    std::string out(static_cast<size_t>(size), '\0');
    WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), out.data(), size, nullptr, nullptr);
    return out;
}

std::wstring wideFromUtf8(const std::string &value) {
    if (value.empty()) return {};
    const int size = MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), nullptr, 0);
    if (size <= 0) return {};
    std::wstring out(static_cast<size_t>(size), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), out.data(), size);
    return out;
}

bool writePipeHandle(HANDLE pipe, const std::string &line) {
    const std::string payload = line + "\n";
    DWORD written = 0;
    return WriteFile(pipe, payload.data(), static_cast<DWORD>(payload.size()), &written, nullptr) != 0;
}

// Queue a command line for the dedicated writer connection. The UI thread (floating
// button), keyboard hook and tray menu must never call synchronous WriteFile on the
// handle that pipeReader is blocked in ReadFile on: non-overlapped I/O on one named-pipe
// handle is serialized, which froze the tray on the first click. The writer connection
// has no pending reads and is marked so ImeServer does not broadcast events to it.
void writePipeLine(const std::string &line) {
    {
        std::lock_guard<std::mutex> lock(gQueueMutex);
        gPipeQueue.push_back(line);
    }
    gQueueReady.notify_one();
}

void pipeWriter() {
    HANDLE pipe = INVALID_HANDLE_VALUE;
    for (;;) {
        std::string line;
        {
            std::unique_lock<std::mutex> lock(gQueueMutex);
            gQueueReady.wait(lock, [] { return !gPipeQueue.empty() || !gRunning.load(); });
            if (!gRunning.load()) break;
            line = std::move(gPipeQueue.front());
            gPipeQueue.pop_front();
        }
        for (int attempt = 0; attempt < 2; ++attempt) {
            if (pipe == INVALID_HANDLE_VALUE) {
                for (int wait = 0; wait < 20 && gRunning.load(); ++wait) {
                    pipe = CreateFileW(kPipeName, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr);
                    if (pipe != INVALID_HANDLE_VALUE) break;
                    Sleep(50);
                }
                if (pipe == INVALID_HANDLE_VALUE) break;
                if (!writePipeHandle(pipe, "{\"type\":\"writer\"}")) {
                    CloseHandle(pipe);
                    pipe = INVALID_HANDLE_VALUE;
                    continue;
                }
            }
            if (writePipeHandle(pipe, line)) break;
            CloseHandle(pipe);
            pipe = INVALID_HANDLE_VALUE;
        }
    }
    if (pipe != INVALID_HANDLE_VALUE) CloseHandle(pipe);
}

void sendTrigger(const char *action) {
    writePipeLine(std::string("{\"type\":\"trigger\",\"action\":\"") + action + "\"}");
}

void sendKeyTap(WORD virtualKey) {
    INPUT inputs[2]{};
    inputs[0].type = INPUT_KEYBOARD;
    inputs[0].ki.wVk = virtualKey;
    inputs[1] = inputs[0];
    inputs[1].ki.dwFlags = KEYEVENTF_KEYUP;
    SendInput(2, inputs, sizeof(INPUT));
}

void sendUnicodeText(const std::wstring &text) {
    for (size_t index = 0; index < text.size(); ++index) {
        const wchar_t ch = text[index];
        if (ch == L'\r' || ch == L'\n') {
            // A transcript may carry CRLF. Skip the LF that follows a CR so a line break types
            // exactly one Enter instead of two.
            if (ch == L'\r' && index + 1 < text.size() && text[index + 1] == L'\n') ++index;
            sendKeyTap(VK_RETURN);
            continue;
        }
        INPUT inputs[2]{};
        inputs[0].type = INPUT_KEYBOARD;
        inputs[0].ki.wScan = ch;
        inputs[0].ki.dwFlags = KEYEVENTF_UNICODE;
        inputs[1] = inputs[0];
        inputs[1].ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
        SendInput(2, inputs, sizeof(INPUT));
    }
}

std::string jsonString(const std::string &line, const char *field) {
    const std::string key = std::string("\"") + field + "\":\"";
    const size_t start = line.find(key);
    if (start == std::string::npos) return {};
    size_t cursor = start + key.size();
    std::string out;
    while (cursor < line.size() && line[cursor] != '"') {
        char c = line[cursor++];
        if (c != '\\') {
            out.push_back(c);
            continue;
        }
        if (cursor >= line.size()) break;
        const char escaped = line[cursor++];
        switch (escaped) {
            case 'n': out.push_back('\n'); break;
            case 'r': out.push_back('\r'); break;
            case 't': out.push_back('\t'); break;
            case '"': out.push_back('"'); break;
            case '\\': out.push_back('\\'); break;
            case '/': out.push_back('/'); break;
            case 'u': {
                if (cursor + 4 > line.size()) return out;
                unsigned int code = 0;
                for (int i = 0; i < 4; ++i) {
                    const char h = line[cursor++];
                    code <<= 4;
                    if (h >= '0' && h <= '9') code |= static_cast<unsigned int>(h - '0');
                    else if (h >= 'a' && h <= 'f') code |= static_cast<unsigned int>(h - 'a' + 10);
                    else if (h >= 'A' && h <= 'F') code |= static_cast<unsigned int>(h - 'A' + 10);
                }
                std::wstring combined(1, static_cast<wchar_t>(code));
                // JSON escapes characters outside the BMP as a UTF-16 surrogate pair. Both halves
                // must be decoded together: converting each on its own produced two replacement
                // characters, which is why Emoji and rare CJK arrived as U+FFFD.
                if (code >= 0xD800 && code <= 0xDBFF && cursor + 6 <= line.size()
                    && line[cursor] == '\\' && line[cursor + 1] == 'u') {
                    unsigned int low = 0;
                    bool valid = true;
                    for (size_t i = 0; i < 4; ++i) {
                        const char h = line[cursor + 2 + i];
                        low <<= 4;
                        if (h >= '0' && h <= '9') low |= static_cast<unsigned int>(h - '0');
                        else if (h >= 'a' && h <= 'f') low |= static_cast<unsigned int>(h - 'a' + 10);
                        else if (h >= 'A' && h <= 'F') low |= static_cast<unsigned int>(h - 'A' + 10);
                        else { valid = false; break; }
                    }
                    if (valid && low >= 0xDC00 && low <= 0xDFFF) {
                        combined.push_back(static_cast<wchar_t>(low));
                        cursor += 6;
                    }
                }
                out += utf8FromWide(combined);
                break;
            }
            default: out.push_back(escaped); break;
        }
    }
    return out;
}

bool jsonNumber(const std::string &line, const char *field, int &value) {
    const std::string key = std::string("\"") + field + "\":";
    size_t cursor = line.find(key);
    if (cursor == std::string::npos) return false;
    cursor += key.size();
    const size_t start = cursor;
    while (cursor < line.size() && (line[cursor] == '-' || (line[cursor] >= '0' && line[cursor] <= '9'))) ++cursor;
    if (cursor == start) return false;
    try {
        value = std::stoi(line.substr(start, cursor - start));
    } catch (...) {
        return false;
    }
    return true;
}

bool jsonBoolean(const std::string &line, const char *field, bool &value) {
    const std::string key = std::string("\"") + field + "\":";
    const size_t cursor = line.find(key);
    if (cursor == std::string::npos) return false;
    if (line.compare(cursor + key.size(), 4, "true") == 0) { value = true; return true; }
    if (line.compare(cursor + key.size(), 5, "false") == 0) { value = false; return true; }
    return false;
}

bool jsonBoolValue(const std::string &line, const char *field) {
    bool value = false;
    return jsonBoolean(line, field, value) && value;
}

bool parseHotkeySpec(const std::string &line, HotkeySpec &out) {
    const size_t at = line.find("\"hotkeySpec\":");
    if (at == std::string::npos) return false;
    const size_t colon = line.find(':', at);
    if (colon == std::string::npos || colon + 1 >= line.size() || line[colon + 1] != '{') return false;
    const size_t end = line.find('}', colon);
    if (end == std::string::npos) return false;
    const std::string object = line.substr(colon, end - colon);
    int vk = 0;
    if (!jsonNumber(object, "vk", vk) || vk <= 0 || vk > 0xff) return false;
    HotkeySpec parsed;
    parsed.vk = static_cast<UINT>(vk);
    bool value = false;
    if (jsonBoolean(object, "ctrl", value)) parsed.ctrl = value;
    if (jsonBoolean(object, "alt", value)) parsed.alt = value;
    if (jsonBoolean(object, "shift", value)) parsed.shift = value;
    if (jsonBoolean(object, "meta", value)) parsed.meta = value;
    out = parsed;
    return true;
}

// 1 = object parsed, 0 = field missing or malformed, -1 = explicit null (reset to default).
int parseMicPosition(const std::string &line, int &x, int &y) {
    const std::string key = "\"floatingMicPosition\":";
    const size_t start = line.find(key);
    if (start == std::string::npos) return 0;
    size_t cursor = start + key.size();
    while (cursor < line.size() && (line[cursor] == ' ' || line[cursor] == '\t')) ++cursor;
    if (cursor >= line.size()) return 0;
    if (line.compare(cursor, 4, "null") == 0) return -1;
    if (line[cursor] != '{') return 0;
    const size_t end = line.find('}', cursor);
    if (end == std::string::npos) return 0;
    const std::string object = line.substr(cursor, end - cursor);
    int parsedX = 0;
    int parsedY = 0;
    if (!jsonNumber(object, "x", parsedX) || !jsonNumber(object, "y", parsedY)) return 0;
    x = parsedX;
    y = parsedY;
    return 1;
}

void markHelperConnected(bool connected) {
    std::lock_guard<std::mutex> lock(gStateMutex);
    gHelperConnected = connected;
}

void handleLine(const std::string &line) {
    const std::string type = jsonString(line, "type");
    if (type == "hello" || type == "settings") {
        HotkeySpec parsed;
        if (parseHotkeySpec(line, parsed)) {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gHotkey = parsed;
        }
        int floatingMicSize = 0;
        bool hudEnabledValue = true;
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            if (jsonBoolean(line, "hudEnabled", hudEnabledValue)) gHudEnabled = hudEnabledValue;
            // A settings reload carries the new provider name when the user switches engines in
            // the settings page, so the tray menu must follow it on "settings" too, not only hello.
            const std::string providerName = jsonString(line, "providerName");
            if (!providerName.empty()) gProviderName = wideFromUtf8(providerName);
            if (type == "hello") {
                const std::string state = jsonString(line, "state");
                if (!state.empty()) gState = state;
            }
        }
        if (jsonNumber(line, "floatingMicSize", floatingMicSize)) {
            floatingMicSize = std::clamp(floatingMicSize, kMicSizeMin, kMicSizeMax);
            if (gWindow != nullptr) PostMessageW(gWindow, kMicSizeMessage, static_cast<WPARAM>(floatingMicSize), 0);
        }
        int positionX = 0;
        int positionY = 0;
        const int positionResult = parseMicPosition(line, positionX, positionY);
        if (positionResult != 0 && gWindow != nullptr) {
            auto *placement = new MicPlacement{positionResult > 0, positionX, positionY};
            PostMessageW(gWindow, kMicPositionMessage, 0, reinterpret_cast<LPARAM>(placement));
        }
        if (gWindow != nullptr) PostMessageW(gWindow, kStateMessage, 0, 0);
        return;
    }
    if (type == "state") {
        const std::string state = jsonString(line, "state");
        const std::string triggerSource = jsonString(line, "triggerSource");
        const std::string providerName = jsonString(line, "providerName");
        const bool preserveError = jsonBoolValue(line, "preserveError");
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            if (!state.empty()) gState = state;
            if (!triggerSource.empty()) gTriggerSource = triggerSource;
            if (!providerName.empty()) gProviderName = wideFromUtf8(providerName);
            // The helper reports "idle + preserveError" right after a failure. Keep the error card
            // up for the rest of its window instead of flashing it away; an idle without that flag
            // ends the window immediately.
            if (state == "idle" && !(preserveError && GetTickCount64() < gErrorUntil)) gErrorUntil = 0;
            // Any active state means the user has moved on: without this, a retry started inside
            // the 5 s window kept the button orange and the card stuck on "语音输入失败", because
            // micVisualFor() and buildHudContent() both rank errorActive first.
            const bool activeState = state == "recording" || state == "transcribing"
                || state == "preparing" || state == "loading" || state == "preview";
            if (activeState) gErrorUntil = 0;
        }
        if (gWindow != nullptr) PostMessageW(gWindow, kStateMessage, 0, 0);
        return;
    }
    if (type == "preview") {
        const std::wstring text = wideFromUtf8(jsonString(line, "text"));
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gPreview = text;
            // A finished transcript replaces whatever error card was still ticking down.
            gErrorUntil = 0;
        }
        if (gWindow != nullptr) PostMessageW(gWindow, kPreviewMessage, 0, 0);
        return;
    }
    if (type == "commit") {
        if (jsonString(line, "owner") == "tsf") return; // the TSF text service owns this insertion
        const std::wstring text = wideFromUtf8(jsonString(line, "text"));
        if (gWindow == nullptr) return;
        auto *payload = new std::wstring(text);
        if (PostMessageW(gWindow, kCommitMessage, 0, reinterpret_cast<LPARAM>(payload)) == FALSE) delete payload;
        return;
    }
    if (type == "error") {
        const std::wstring message = wideFromUtf8(jsonString(line, "message"));
        int expiresMs = 0;
        if (!jsonNumber(line, "expiresMs", expiresMs) || expiresMs <= 0) expiresMs = static_cast<int>(kErrorDisplayMs);
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gLastError = message;
            gErrorUntil = GetTickCount64() + static_cast<ULONGLONG>(expiresMs);
        }
        if (gWindow != nullptr) PostMessageW(gWindow, kStateMessage, 0, 0);
    }
}

void pipeReader() {
    while (gRunning) {
        HANDLE pipe = CreateFileW(kPipeName, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr);
        if (pipe == INVALID_HANDLE_VALUE) {
            Sleep(150);
            continue;
        }
        // This handle is dedicated to reading. It sends its one-time hello before any
        // ReadFile is pending; commands use the separate writer connection instead.
        if (!writePipeHandle(pipe, "{\"type\":\"hello\"}")) {
            CloseHandle(pipe);
            Sleep(150);
            continue;
        }
        markHelperConnected(true);
        std::string buffer;
        char chunk[4096];
        for (;;) {
            DWORD read = 0;
            if (!ReadFile(pipe, chunk, sizeof(chunk), &read, nullptr) || read == 0) break;
            buffer.append(chunk, read);
            size_t position = 0;
            while (true) {
                const size_t newline = buffer.find('\n', position);
                if (newline == std::string::npos) break;
                const std::string line = buffer.substr(position, newline - position);
                position = newline + 1;
                if (!line.empty()) handleLine(line);
            }
            buffer.erase(0, position);
        }
        CloseHandle(pipe);
        markHelperConnected(false);
        if (!gRunning) break;
        // A dead helper must never leave a stale recording/transcribing HUD on screen.
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gState = "idle";
            gPreview.clear();
            gTriggerSource.clear();
        }
        // A held trigger must not stay latched across a helper restart, otherwise the next
        // key-down of the hotkey is swallowed as if it were autorepeat.
        gHotkeyDown = false;
        if (gWindow != nullptr) PostMessageW(gWindow, kStateMessage, 0, 0);
        Sleep(150);
    }
    markHelperConnected(false);
}

LRESULT CALLBACK keyboardHook(int code, WPARAM wParam, LPARAM lParam) {
    if (code == HC_ACTION) {
        const auto *event = reinterpret_cast<KBDLLHOOKSTRUCT *>(lParam);
        if (event != nullptr && (event->flags & LLKHF_INJECTED) == 0) {
            const bool release = wParam == WM_KEYUP || wParam == WM_SYSKEYUP;
            const std::string state = currentState();
            const HotkeySpec hotkey = currentHotkey();
            // Only a bare key press is ours: Ctrl+Enter, Alt+Esc or Win+Enter belong to the app.
            const bool plainKey = (GetAsyncKeyState(VK_CONTROL) & 0x8000) == 0
                && (GetAsyncKeyState(VK_MENU) & 0x8000) == 0
                && ((GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000) == 0;
            if (state == "preview" && plainKey && (event->vkCode == VK_RETURN || event->vkCode == VK_ESCAPE)) {
                if (!release) sendTrigger(event->vkCode == VK_RETURN ? "confirm" : "cancel");
                return 1;
            }
            if (state == "recording" && plainKey && event->vkCode == VK_ESCAPE) {
                if (!release) sendTrigger("cancel");
                return 1;
            }
            if (event->vkCode == hotkey.vk) {
                // Windows repeats WM_KEYDOWN every ~33 ms while the key is held. The first event
                // already started the utterance, so eat the repeats before the foreground window
                // sees them; they used to leak into the app as typed characters.
                if (!release && gHotkeyDown) return 1;
                const bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
                const bool alt = (GetAsyncKeyState(VK_MENU) & 0x8000) != 0;
                const bool shift = (GetAsyncKeyState(VK_SHIFT) & 0x8000) != 0;
                const bool meta = ((GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000) != 0;
                if (!release && ctrl == hotkey.ctrl && alt == hotkey.alt && shift == hotkey.shift
                    && meta == hotkey.meta && !gHotkeyDown) {
                    gHotkeyDown = true;
                    sendTrigger("press");
                    return 1;
                }
                if (release && gHotkeyDown) {
                    gHotkeyDown = false;
                    sendTrigger("release");
                    return 1;
                }
            }
        }
    }
    return CallNextHookEx(gKeyboardHook, code, wParam, lParam);
}

using GetDpiForWindowProc = UINT(WINAPI *)(HWND);

UINT windowDpi(HWND window) {
    static GetDpiForWindowProc getDpiForWindow = nullptr;
    static bool resolved = false;
    if (!resolved) {
        resolved = true;
        const HMODULE user32 = GetModuleHandleW(L"user32.dll");
        if (user32 != nullptr) {
            getDpiForWindow = reinterpret_cast<GetDpiForWindowProc>(GetProcAddress(user32, "GetDpiForWindow"));
        }
    }
    if (getDpiForWindow != nullptr && window != nullptr) {
        const UINT dpi = getDpiForWindow(window);
        if (dpi >= 48) return dpi;
    }
    return 96;
}

int scaleForDpi(int value, UINT dpi) {
    if (dpi == 0) return value;
    return MulDiv(value, static_cast<int>(dpi), 96);
}

RECT monitorWorkAreaForRect(const RECT &rect) {
    HMONITOR monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
    MONITORINFO info{};
    info.cbSize = sizeof(info);
    if (monitor != nullptr && GetMonitorInfoW(monitor, &info) != FALSE) return info.rcWork;
    RECT fallback{0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)};
    return fallback;
}

int clampToRange(int value, int minimum, int maximum) {
    if (maximum < minimum) return minimum;
    return std::max(minimum, std::min(maximum, value));
}

POINT clampTopLeft(int x, int y, int width, int height, const RECT &work) {
    POINT point{};
    point.x = clampToRange(x, static_cast<int>(work.left), static_cast<int>(work.right) - width);
    point.y = clampToRange(y, static_cast<int>(work.top), static_cast<int>(work.bottom) - height);
    return point;
}

void enablePerMonitorDpi() {
    const HMODULE user32 = GetModuleHandleW(L"user32.dll");
    if (user32 == nullptr) return;
    // app.manifest already declares PerMonitorV2; this runtime call is the fallback for a build
    // whose manifest resource was stripped. -4 == DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2.
    using SetDpiAwarenessContextProc = BOOL(WINAPI *)(HANDLE);
    const auto setContext = reinterpret_cast<SetDpiAwarenessContextProc>(
        GetProcAddress(user32, "SetProcessDpiAwarenessContext"));
    if (setContext != nullptr && setContext(reinterpret_cast<HANDLE>(static_cast<INT_PTR>(-4))) != FALSE) return;
    // Windows Vista..10 1607 fallback: system DPI awareness still beats bitmap stretching.
    using SetProcessDpiAwareProc = BOOL(WINAPI *)();
    const auto setLegacy = reinterpret_cast<SetProcessDpiAwareProc>(GetProcAddress(user32, "SetProcessDPIAware"));
    if (setLegacy != nullptr) setLegacy();
}

struct LayeredSurface {
    HDC dc = nullptr;
    HBITMAP bitmap = nullptr;
    HGDIOBJ previous = nullptr;
    void *pixels = nullptr;
    int width = 1;
    int height = 1;

    bool create(int surfaceWidth, int surfaceHeight) {
        width = std::max(1, surfaceWidth);
        height = std::max(1, surfaceHeight);
        BITMAPINFO info{};
        info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height; // top-down: GDI+ then uses screen-style coordinates
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        dc = CreateCompatibleDC(nullptr);
        if (dc == nullptr) return false;
        bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
        if (bitmap == nullptr || pixels == nullptr) return false;
        previous = SelectObject(dc, bitmap);
        // Zero-filled premultiplied ARGB is fully transparent: everything the shapes do not cover
        // stays see-through instead of a black or blue rectangle.
        std::memset(pixels, 0, static_cast<size_t>(width) * static_cast<size_t>(height) * 4u);
        return true;
    }

    ~LayeredSurface() {
        if (dc != nullptr) {
            if (previous != nullptr) SelectObject(dc, previous);
            if (bitmap != nullptr) DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }
};

bool presentLayeredWindow(HWND window, HDC sourceDc, int x, int y, int width, int height) {
    if (window == nullptr || sourceDc == nullptr) return false;
    HDC screenDc = GetDC(nullptr);
    if (screenDc == nullptr) return false;
    POINT destination{x, y};
    POINT source{0, 0};
    SIZE size{width, height};
    BLENDFUNCTION blend{};
    blend.BlendOp = AC_SRC_OVER;
    blend.BlendFlags = 0;
    blend.SourceConstantAlpha = 255;
    blend.AlphaFormat = AC_SRC_ALPHA;
    const BOOL updated = UpdateLayeredWindow(window, screenDc, &destination, &size, sourceDc, &source,
                                            0, &blend, ULW_ALPHA);
    ReleaseDC(nullptr, screenDc);
    return updated != FALSE;
}

void addRoundedRect(Gdiplus::GraphicsPath &path, const Gdiplus::RectF &rect, Gdiplus::REAL radius) {
    const Gdiplus::REAL diameter = radius * 2.0f;
    if (diameter <= 1.0f) {
        path.AddRectangle(rect);
        return;
    }
    path.AddArc(rect.X, rect.Y, diameter, diameter, 180.0f, 90.0f);
    path.AddArc(rect.X + rect.Width - diameter, rect.Y, diameter, diameter, 270.0f, 90.0f);
    path.AddArc(rect.X + rect.Width - diameter, rect.Y + rect.Height - diameter, diameter, diameter, 0.0f, 90.0f);
    path.AddArc(rect.X, rect.Y + rect.Height - diameter, diameter, diameter, 90.0f, 90.0f);
    path.CloseFigure();
}

std::unique_ptr<Gdiplus::Font> makeUiFont(Gdiplus::REAL pixelSize, INT style) {
    static const wchar_t *kFamilies[] = {L"Microsoft YaHei UI", L"Segoe UI", L"Microsoft Sans Serif"};
    for (const wchar_t *name : kFamilies) {
        auto family = std::make_unique<Gdiplus::FontFamily>(name);
        if (family->IsAvailable()) {
            auto font = std::make_unique<Gdiplus::Font>(family.get(), pixelSize, style, Gdiplus::UnitPixel);
            if (font->GetLastStatus() == Gdiplus::Ok) return font;
        }
    }
    auto fallback = std::make_unique<Gdiplus::Font>(Gdiplus::FontFamily::GenericSansSerif(), pixelSize, style,
                                                    Gdiplus::UnitPixel);
    if (fallback->GetLastStatus() != Gdiplus::Ok) return nullptr;
    return fallback;
}

void drawMicGlyph(Gdiplus::Graphics &graphics, const Gdiplus::RectF &bounds, const Gdiplus::Color &color) {
    const Gdiplus::REAL unit = bounds.Width;
    const Gdiplus::REAL centerX = bounds.X + unit * 0.5f;
    const Gdiplus::REAL capsuleWidth = unit * 0.20f;
    const Gdiplus::REAL capsuleHeight = unit * 0.36f;
    const Gdiplus::REAL capsuleTop = bounds.Y + unit * 0.20f;
    Gdiplus::SolidBrush brush(color);
    Gdiplus::Pen pen(color, std::max<Gdiplus::REAL>(1.0f, unit * 0.055f));
    pen.SetStartCap(Gdiplus::LineCapRound);
    pen.SetEndCap(Gdiplus::LineCapRound);
    Gdiplus::RectF capsule{centerX - capsuleWidth / 2.0f, capsuleTop, capsuleWidth, capsuleHeight};
    Gdiplus::GraphicsPath capsulePath;
    addRoundedRect(capsulePath, capsule, capsuleWidth / 2.0f);
    graphics.FillPath(&brush, &capsulePath);
    const Gdiplus::REAL arcWidth = unit * 0.44f;
    const Gdiplus::REAL arcHeight = unit * 0.28f;
    const Gdiplus::RectF arcRect{centerX - arcWidth / 2.0f, capsuleTop + capsuleHeight * 0.45f, arcWidth, arcHeight};
    graphics.DrawArc(&pen, arcRect, 0.0f, 180.0f);
    // The holder arc bottoms out at arcTop + arcHeight; the old "+ arcHeight / 2" left the stem
    // starting inside the capsule, so the glyph read as a blob instead of a microphone.
    const Gdiplus::REAL stemTop = capsuleTop + capsuleHeight * 0.45f + arcHeight;
    const Gdiplus::REAL stemBottom = stemTop + unit * 0.08f;
    graphics.DrawLine(&pen, Gdiplus::PointF(centerX, stemTop), Gdiplus::PointF(centerX, stemBottom));
    // Horizontal base, matching the macOS/Linux microphone glyphs.
    graphics.DrawLine(&pen, Gdiplus::PointF(centerX - unit * 0.11f, stemBottom),
                      Gdiplus::PointF(centerX + unit * 0.11f, stemBottom));
}

void drawMicBadge(Gdiplus::Graphics &graphics, const Gdiplus::RectF &bounds, int badge, const Gdiplus::Color &markColor) {
    if (badge == kBadgeNone) return;
    const Gdiplus::REAL unit = bounds.Width;
    const Gdiplus::REAL diameter = unit * 0.34f;
    const Gdiplus::RectF circle{bounds.X + unit - diameter - unit * 0.02f,
                                bounds.Y + unit - diameter - unit * 0.02f, diameter, diameter};
    // The badge disc is white in every state; the glyph on it uses the saturated state colour so
    // a red stop square, grey ellipsis, green check, orange bang or grey slash stay readable
    // (ui-spec's badge colour is the plain white disc for all but the recording state).
    Gdiplus::SolidBrush disc(Gdiplus::Color(255, 255, 255, 255));
    graphics.FillEllipse(&disc, circle);
    const Gdiplus::REAL centerX = circle.X + diameter / 2.0f;
    const Gdiplus::REAL centerY = circle.Y + diameter / 2.0f;
    Gdiplus::SolidBrush mark(markColor);
    Gdiplus::Pen pen(markColor, std::max<Gdiplus::REAL>(1.0f, diameter * 0.14f));
    pen.SetStartCap(Gdiplus::LineCapRound);
    pen.SetEndCap(Gdiplus::LineCapRound);
    switch (badge) {
        case kBadgeStop: {
            const Gdiplus::REAL side = diameter * 0.54f;
            const Gdiplus::RectF square{centerX - side / 2.0f, centerY - side / 2.0f, side, side};
            Gdiplus::GraphicsPath path;
            addRoundedRect(path, square, side * 0.28f);
            graphics.FillPath(&mark, &path);
            break;
        }
        case kBadgeEllipsis: {
            const Gdiplus::REAL dot = diameter * 0.16f;
            for (int index = -1; index <= 1; ++index) {
                const Gdiplus::REAL x = centerX + static_cast<Gdiplus::REAL>(index) * dot * 1.9f;
                graphics.FillEllipse(&mark, Gdiplus::RectF(x - dot / 2.0f, centerY - dot / 2.0f, dot, dot));
            }
            break;
        }
        case kBadgeCheck:
            graphics.DrawLine(&pen, Gdiplus::PointF(centerX - diameter * 0.20f, centerY + diameter * 0.02f),
                              Gdiplus::PointF(centerX - diameter * 0.04f, centerY + diameter * 0.17f));
            graphics.DrawLine(&pen, Gdiplus::PointF(centerX - diameter * 0.04f, centerY + diameter * 0.17f),
                              Gdiplus::PointF(centerX + diameter * 0.20f, centerY - diameter * 0.16f));
            break;
        case kBadgeExclamation:
            graphics.DrawLine(&pen, Gdiplus::PointF(centerX, centerY - diameter * 0.19f),
                              Gdiplus::PointF(centerX, centerY + diameter * 0.05f));
            graphics.FillEllipse(&mark, Gdiplus::RectF(centerX - diameter * 0.075f, centerY + diameter * 0.13f,
                                                      diameter * 0.15f, diameter * 0.15f));
            break;
        case kBadgeSlash:
            graphics.DrawLine(&pen, Gdiplus::PointF(centerX - diameter * 0.17f, centerY - diameter * 0.17f),
                              Gdiplus::PointF(centerX + diameter * 0.17f, centerY + diameter * 0.17f));
            break;
        default:
            break;
    }
}

MicVisual micVisualFor(const std::string &state, bool connected, bool errorActive) {
    if (!connected) return kMicDisconnected;
    if (errorActive) return kMicError;
    if (state == "recording") return kMicRecording;
    if (state == "preview") return kMicPreview;
    if (state == "transcribing" || state == "preparing" || state == "loading") return kMicBusy;
    return kMicIdle;
}

void renderMicWindow() {
    if (gMicWindow == nullptr) return;
    RECT rect{};
    if (GetWindowRect(gMicWindow, &rect) == FALSE) return;
    const int width = std::max(1, static_cast<int>(rect.right - rect.left));
    const int height = std::max(1, static_cast<int>(rect.bottom - rect.top));
    const MicVisual visual = micVisualFor(currentState(), helperConnected(), errorVisible());
    const float opacity = gMicHover ? visual.hoverOpacity : visual.opacity;
    LayeredSurface surface;
    if (!surface.create(width, height)) return;
    {
        Gdiplus::Graphics graphics(surface.dc);
        graphics.SetSmoothingMode(Gdiplus::SmoothingModeAntiAlias);
        graphics.SetPixelOffsetMode(Gdiplus::PixelOffsetModeHalf);
        graphics.SetCompositingMode(Gdiplus::CompositingModeSourceOver);
        const Gdiplus::REAL size = static_cast<Gdiplus::REAL>(std::min(width, height));
        const Gdiplus::RectF bounds{0.0f, 0.0f, size, size};
        Gdiplus::GraphicsPath shape;
        addRoundedRect(shape, bounds, size * kMicCornerRadiusRatio);
        const BYTE alpha = static_cast<BYTE>(std::lround(255.0f * std::clamp(opacity, 0.0f, 1.0f)));
        Gdiplus::SolidBrush background(Gdiplus::Color(alpha, visual.r, visual.g, visual.b));
        graphics.FillPath(&background, &shape);
        const BYTE glyphAlpha = static_cast<BYTE>(std::lround(255.0f * std::clamp(opacity + 0.1f, 0.0f, 1.0f)));
        drawMicGlyph(graphics, bounds, Gdiplus::Color(glyphAlpha, 255, 255, 255));
        drawMicBadge(graphics, bounds, visual.badge, Gdiplus::Color(alpha, visual.r, visual.g, visual.b));
    }
    RECT current{rect.left, rect.top, rect.left + width, rect.top + height};
    const RECT work = monitorWorkAreaForRect(current);
    const POINT topLeft = clampTopLeft(rect.left, rect.top, width, height, work);
    presentLayeredWindow(gMicWindow, surface.dc, topLeft.x, topLeft.y, width, height);
}

void updateMicWindow() {
    if (gMicWindow == nullptr) return;
    char key[160]{};
    std::snprintf(key, sizeof(key), "%s|%d|%d|%d|%d|%u", currentState().c_str(), helperConnected() ? 1 : 0,
                  errorVisible() ? 1 : 0, gMicHover ? 1 : 0, gMicLogicalSize, windowDpi(gMicWindow));
    if (gMicRenderKey == key) return; // nothing visible changed: keep the current layered surface
    gMicRenderKey = key;
    renderMicWindow();
}

int micPhysicalSize(HWND window) {
    const UINT dpi = windowDpi(window);
    return std::max(8, scaleForDpi(gMicLogicalSize, dpi));
}

void applyMicWindowMetrics() {
    if (gMicWindow == nullptr) return;
    const int size = micPhysicalSize(gMicWindow);
    RECT rect{};
    if (GetWindowRect(gMicWindow, &rect) == FALSE) return;
    const int currentWidth = static_cast<int>(rect.right - rect.left);
    const int currentHeight = static_cast<int>(rect.bottom - rect.top);
    if (currentWidth == size && currentHeight == size) {
        updateMicWindow();
        return;
    }
    // Resize around the button's centre so a settings change does not jump it across the screen.
    const int centerX = (rect.left + rect.right) / 2;
    const int centerY = (rect.top + rect.bottom) / 2;
    const int left = centerX - size / 2;
    const int top = centerY - size / 2;
    RECT candidate{left, top, left + size, top + size};
    const RECT work = monitorWorkAreaForRect(candidate);
    const POINT topLeft = clampTopLeft(left, top, size, size, work);
    SetWindowPos(gMicWindow, HWND_TOPMOST, topLeft.x, topLeft.y, size, size, SWP_NOACTIVATE);
    gMicRenderKey.clear();
    updateMicWindow();
}

void applyMicPosition(bool hasValue, int x, int y) {
    if (gMicWindow == nullptr) return;
    const int size = micPhysicalSize(gMicWindow);
    POINT target{};
    if (hasValue) {
        target = {x, y};
    } else {
        // A null floatingMicPosition restores the default: bottom-right, 24 logical px from the
        // work area edge (ui-spec floatingMic.edgeMargin).
        RECT work{};
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
        const int margin = scaleForDpi(kMicEdgeMargin, windowDpi(gMicWindow));
        target = {static_cast<LONG>(work.right - size - margin), static_cast<LONG>(work.bottom - size - margin)};
    }
    RECT candidate{target.x, target.y, target.x + size, target.y + size};
    const RECT work = monitorWorkAreaForRect(candidate);
    const POINT topLeft = clampTopLeft(target.x, target.y, size, size, work);
    SetWindowPos(gMicWindow, HWND_TOPMOST, topLeft.x, topLeft.y, size, size, SWP_NOACTIVATE);
    gMicRenderKey.clear();
    updateMicWindow();
}

bool rectFromTextRange(IUIAutomationTextRange *range, RECT &out) {
    if (range == nullptr) return false;
    SAFEARRAY *rectangles = nullptr;
    if (FAILED(range->GetBoundingRectangles(&rectangles)) || rectangles == nullptr) return false;
    bool found = false;
    double *data = nullptr;
    if (SUCCEEDED(SafeArrayAccessData(rectangles, reinterpret_cast<void **>(&data))) && data != nullptr) {
        long lower = 0;
        long upper = -1;
        if (SUCCEEDED(SafeArrayGetLBound(rectangles, 1, &lower))
            && SUCCEEDED(SafeArrayGetUBound(rectangles, 1, &upper))) {
            for (long index = lower; index + 3 <= upper; index += 4) {
                const double left = data[index];
                const double top = data[index + 1];
                const double width = data[index + 2];
                const double height = data[index + 3];
                if (!std::isfinite(left) || !std::isfinite(top) || !std::isfinite(width) || !std::isfinite(height)) continue;
                if (height <= 0.5 || width < -0.5) continue;
                if (std::fabs(left) > 100000.0 || std::fabs(top) > 100000.0) continue;
                RECT candidate{};
                candidate.left = static_cast<LONG>(std::lround(left));
                candidate.top = static_cast<LONG>(std::lround(top));
                candidate.right = candidate.left + std::max<LONG>(0, static_cast<LONG>(std::lround(width)));
                candidate.bottom = candidate.top + std::max<LONG>(1, static_cast<LONG>(std::lround(height)));
                out = candidate;
                found = true;
                break;
            }
        }
        SafeArrayUnaccessData(rectangles);
    }
    SafeArrayDestroy(rectangles);
    return found;
}

// Runs on the UIA worker thread only. Tries the classic text pattern, then the v2 caret range,
// then the focused element's own rectangle so terminals and custom controls still anchor the HUD.
bool caretRectFromPatterns(IUIAutomationElement *element, RECT &out, UiaCaretQuality &quality) {
    quality = UiaCaretQuality::None;
    if (element == nullptr) return false;
    IUIAutomationTextPattern *textPattern = nullptr;
    if (SUCCEEDED(element->GetCurrentPatternAs(UIA_TextPatternId, IID_IUIAutomationTextPattern,
                                               reinterpret_cast<void **>(&textPattern))) && textPattern != nullptr) {
        IUIAutomationTextRangeArray *selection = nullptr;
        bool found = false;
        if (SUCCEEDED(textPattern->GetSelection(&selection)) && selection != nullptr) {
            int count = 0;
            selection->get_Length(&count);
            for (int index = 0; index < count && !found; ++index) {
                IUIAutomationTextRange *range = nullptr;
                if (SUCCEEDED(selection->GetElement(index, &range)) && range != nullptr) {
                    found = rectFromTextRange(range, out);
                    range->Release();
                }
            }
            selection->Release();
        }
        textPattern->Release();
        if (found) {
            quality = UiaCaretQuality::TextCaret;
            return true;
        }
    }
    IUIAutomationTextPattern2 *textPattern2 = nullptr;
    if (SUCCEEDED(element->GetCurrentPatternAs(UIA_TextPattern2Id, IID_IUIAutomationTextPattern2,
                                               reinterpret_cast<void **>(&textPattern2))) && textPattern2 != nullptr) {
        BOOL active = FALSE;
        IUIAutomationTextRange *caret = nullptr;
        bool found = false;
        if (SUCCEEDED(textPattern2->GetCaretRange(&active, &caret)) && caret != nullptr) {
            found = rectFromTextRange(caret, out);
            caret->Release();
        }
        textPattern2->Release();
        if (found) {
            quality = UiaCaretQuality::TextCaret;
            return true;
        }
    }
    RECT bounds{};
    if (SUCCEEDED(element->get_CurrentBoundingRectangle(&bounds)) && bounds.right > bounds.left
        && bounds.bottom > bounds.top && std::abs(bounds.left) < 100000 && std::abs(bounds.top) < 100000
        && std::abs(bounds.right) < 100000 && std::abs(bounds.bottom) < 100000) {
        out = bounds;
        quality = UiaCaretQuality::ElementBox;
        return true;
    }
    return false;
}

bool uiaElementMatchesTarget(IUIAutomationElement *element, HWND targetHwnd, DWORD targetPid) {
    if (element == nullptr || targetHwnd == nullptr) return false;
    int elementPid = 0;
    if (SUCCEEDED(element->get_CurrentProcessId(&elementPid)) && elementPid > 0
        && static_cast<DWORD>(elementPid) == targetPid) {
        return true;
    }
    UIA_HWND rawHandle = nullptr;
    if (SUCCEEDED(element->get_CurrentNativeWindowHandle(&rawHandle)) && rawHandle != nullptr) {
        const HWND elementHwnd = reinterpret_cast<HWND>(reinterpret_cast<INT_PTR>(rawHandle));
        if (elementHwnd == targetHwnd || IsChild(targetHwnd, elementHwnd) != FALSE) return true;
        const HWND root = GetAncestor(elementHwnd, GA_ROOT);
        if (root != nullptr && root == targetHwnd) return true;
    }
    // UWP / ApplicationFrameHost elements live in a different process from the top-level frame.
    RECT targetRect{};
    if (IsWindow(targetHwnd) && GetWindowRect(targetHwnd, &targetRect) != FALSE
        && targetRect.right > targetRect.left && targetRect.bottom > targetRect.top) {
        RECT elementRect{};
        if (SUCCEEDED(element->get_CurrentBoundingRectangle(&elementRect))
            && elementRect.right > elementRect.left && elementRect.bottom > elementRect.top) {
            RECT intersection{};
            if (IntersectRect(&intersection, &targetRect, &elementRect) != FALSE) return true;
        }
    }
    return false;
}

void uiaWorker() {
    // This thread owns its own COM apartment and IUIAutomation instance: the UIA providers of
    // Chromium/Electron can block for hundreds of milliseconds, which must never happen on the
    // thread that owns the low-level keyboard hook (Windows silently unhooks slow hooks).
    const HRESULT initialized = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    IUIAutomation *automation = nullptr;
    CoCreateInstance(CLSID_CUIAutomation, nullptr, CLSCTX_INPROC_SERVER, IID_IUIAutomation,
                     reinterpret_cast<void **>(&automation));
    for (;;) {
        UiaTarget target{};
        {
            std::unique_lock<std::mutex> lock(gUiaRequestMutex);
            gUiaRequestReady.wait(lock, [] { return gUiaRequestPending || gUiaStop; });
            if (gUiaStop) break;
            target = gUiaRequestTarget;
            gUiaRequestPending = false;
        }
        RECT rect{};
        UiaCaretQuality quality = UiaCaretQuality::None;
        bool found = false;
        bool stillForeground = false;
        if (target.hwnd != nullptr && GetForegroundWindow() == target.hwnd) {
            if (automation != nullptr) {
                IUIAutomationElement *focused = nullptr;
                if (SUCCEEDED(automation->GetFocusedElement(&focused)) && focused != nullptr) {
                    if (GetForegroundWindow() == target.hwnd
                        && uiaElementMatchesTarget(focused, target.hwnd, target.pid)) {
                        found = caretRectFromPatterns(focused, rect, quality);
                    }
                    focused->Release();
                }
            }
            stillForeground = GetForegroundWindow() == target.hwnd;
        }
        if (stillForeground) {
            const ULONGLONG now = GetTickCount64();
            std::lock_guard<std::mutex> lock(gUiaMutex);
            const bool sameWindow = gUiaSnapshot.foregroundHwnd == target.hwnd
                && gUiaSnapshot.foregroundPid == target.pid;
            if (found && (quality == UiaCaretQuality::TextCaret || !sameWindow || !gUiaSnapshot.hasRect
                          || gUiaSnapshot.quality != UiaCaretQuality::TextCaret)) {
                gUiaSnapshot.rect = rect;
                gUiaSnapshot.hasRect = true;
                gUiaSnapshot.quality = quality;
                gUiaSnapshot.foregroundHwnd = target.hwnd;
                gUiaSnapshot.foregroundPid = target.pid;
                gUiaSnapshot.stamp = now;
            } else if (found && sameWindow && gUiaSnapshot.hasRect
                       && gUiaSnapshot.quality == UiaCaretQuality::TextCaret) {
                // Keep the trusted text caret instead of downgrading to a whole-element box.
                gUiaSnapshot.stamp = now;
            }
            gUiaSnapshot.queriedHwnd = target.hwnd;
            gUiaSnapshot.queriedPid = target.pid;
            gUiaSnapshot.queryCompleted = true;
            gUiaSnapshot.queryFound = found;
            if (found) {
                gUiaSnapshot.consecutiveMisses = 0;
            } else if (sameWindow) {
                ++gUiaSnapshot.consecutiveMisses;
            } else {
                gUiaSnapshot.consecutiveMisses = 1;
            }
        }
        bool stopping = false;
        {
            std::lock_guard<std::mutex> lock(gUiaRequestMutex);
            gUiaLastCompleted = GetTickCount64();
            stopping = gUiaStop;
        }
        if (!stopping && stillForeground && gWindow != nullptr) {
            PostMessageW(gWindow, kCaretReadyMessage, 0, 0);
        }
    }
    if (automation != nullptr) automation->Release();
    if (SUCCEEDED(initialized)) CoUninitialize();
}

void requestCaretUpdate(HWND foreground, DWORD pid) {
    {
        std::lock_guard<std::mutex> lock(gUiaRequestMutex);
        if (gUiaStop) return;
        const bool sameAsLast = gUiaLastTarget.hwnd == foreground && gUiaLastTarget.pid == pid;
        if (gUiaRequestPending && gUiaRequestTarget.hwnd == foreground && gUiaRequestTarget.pid == pid) return;
        const ULONGLONG now = GetTickCount64();
        const ULONGLONG lastActivity = std::max(gUiaLastRequest, gUiaLastCompleted);
        if (!gUiaRequestPending && sameAsLast && now - lastActivity < kUiaRequestIntervalMs) return;
        gUiaLastRequest = now;
        gUiaLastTarget = UiaTarget{foreground, pid};
        gUiaRequestTarget = UiaTarget{foreground, pid};
        gUiaRequestPending = true;
    }
    gUiaRequestReady.notify_one();
}

bool uiaSnapshotForWindow(HWND foreground, DWORD pid, ULONGLONG now, RECT &out, UiaCaretQuality &quality,
                          ULONGLONG &ageMs) {
    std::lock_guard<std::mutex> lock(gUiaMutex);
    if (!gUiaSnapshot.hasRect) return false;
    if (gUiaSnapshot.foregroundHwnd != foreground || gUiaSnapshot.foregroundPid != pid) return false;
    out = gUiaSnapshot.rect;
    quality = gUiaSnapshot.quality;
    ageMs = now >= gUiaSnapshot.stamp ? now - gUiaSnapshot.stamp : 0;
    return out.bottom > out.top && out.right >= out.left;
}

bool snapshotIntersectsWindow(HWND foreground, const RECT &snapshot) {
    RECT windowRect{};
    if (foreground == nullptr || GetWindowRect(foreground, &windowRect) == FALSE) return true;
    if (windowRect.right <= windowRect.left || windowRect.bottom <= windowRect.top) return false;
    RECT intersection{};
    return IntersectRect(&intersection, &windowRect, &snapshot) != FALSE;
}

std::wstring compactWindowTitle(const std::wstring &value) {
    std::wstring out;
    out.reserve(value.size());
    bool lastSpace = false;
    for (const wchar_t ch : value) {
        if (ch == L'\r' || ch == L'\n' || ch == L'\t' || ch == L' ') {
            if (!out.empty() && !lastSpace) {
                out.push_back(L' ');
                lastSpace = true;
            }
        } else {
            out.push_back(ch);
            lastSpace = false;
        }
    }
    while (!out.empty() && out.back() == L' ') out.pop_back();
    constexpr size_t kMaxTitle = 42;
    return truncateLabel(out, kMaxTitle);
}

std::wstring foregroundTargetTitle() {
    const HWND foreground = GetForegroundWindow();
    if (foreground == nullptr || foreground == gHudWindow || foreground == gMicWindow) return {};
    wchar_t buffer[256]{};
    const int length = GetWindowTextW(foreground, buffer, 256);
    if (length <= 0) return {};
    return compactWindowTitle(std::wstring(buffer, static_cast<size_t>(length)));
}

void resetHudAnchorWaitState() {
    gHudFirstShowWaiting = false;
    gHudFirstShowAt = 0;
    gHudFirstShowTargetHwnd = nullptr;
    gHudFirstShowTargetPid = 0;
    gHudSwitchGraceActive = false;
    gHudSwitchGraceAt = 0;
    gHudSwitchTargetHwnd = nullptr;
    gHudSwitchTargetPid = 0;
}

const wchar_t *caretSourceName(CaretSource source) {
    switch (source) {
        case CaretSource::Win32Caret: return L"win32";
        case CaretSource::UiaCaret: return L"uia";
        case CaretSource::ElementBox: return L"element";
        default: return L"mouse";
    }
}

void debugLogCaret(const CaretAnchor &anchor) {
    static const bool enabled = [] {
        wchar_t value[16]{};
        const DWORD length = GetEnvironmentVariableW(L"DSH_SPEECH_IME_DEBUG_CARET", value, 16);
        return length > 0 && value[0] == L'1';
    }();
    if (!enabled) return;
    static std::wstring lastLine;
    const wchar_t *tag = anchor.deferShow ? L"defer" : (anchor.holdPrevious ? L"hold" : caretSourceName(anchor.source));
    wchar_t buffer[160]{};
    std::swprintf(buffer, 160, L"DSH Speech IME HUD anchor=%s next=(%ld,%ld) top=%d fromCaret=%d",
                  tag, anchor.nextLine.x, anchor.nextLine.y, anchor.lineTop, anchor.fromCaret ? 1 : 0);
    std::wstring line(buffer);
    if (line == lastLine) return;
    lastLine = line;
    OutputDebugStringW(line.c_str());
    OutputDebugStringW(L"\n");
}

CaretAnchor caretAnchorPoint() {
    const ULONGLONG now = GetTickCount64();
    const HWND foreground = GetForegroundWindow();
    if (foreground != nullptr && foreground != gHudWindow && foreground != gMicWindow) {
        DWORD processId = 0;
        const DWORD threadId = GetWindowThreadProcessId(foreground, &processId);
        GUITHREADINFO info{};
        info.cbSize = sizeof(info);
        bool hasGuiThreadInfo = threadId != 0 && GetGUIThreadInfo(threadId, &info) != FALSE;
        if (hasGuiThreadInfo && info.hwndCaret == nullptr && info.hwndFocus != nullptr) {
            const DWORD focusThread = GetWindowThreadProcessId(info.hwndFocus, nullptr);
            if (focusThread != 0 && focusThread != threadId) {
                GUITHREADINFO focusInfo{};
                focusInfo.cbSize = sizeof(focusInfo);
                if (GetGUIThreadInfo(focusThread, &focusInfo) != FALSE && focusInfo.hwndCaret != nullptr) {
                    info = focusInfo;
                    hasGuiThreadInfo = true;
                }
            }
        }
        if (hasGuiThreadInfo && info.hwndCaret != nullptr
            && (info.rcCaret.right > info.rcCaret.left || info.rcCaret.bottom > info.rcCaret.top)) {
            POINT bottom{info.rcCaret.left, info.rcCaret.bottom};
            POINT top{info.rcCaret.left, info.rcCaret.top};
            if (ClientToScreen(info.hwndCaret, &bottom)) {
                if (!ClientToScreen(info.hwndCaret, &top)) top.y = bottom.y;
                resetHudAnchorWaitState();
                CaretAnchor anchor;
                anchor.nextLine = bottom;
                anchor.lineTop = top.y;
                anchor.fromCaret = true;
                anchor.source = CaretSource::Win32Caret;
                return anchor;
            }
        }
        RECT snapshot{};
        UiaCaretQuality quality = UiaCaretQuality::None;
        ULONGLONG snapshotAgeMs = 0;
        if (uiaSnapshotForWindow(foreground, processId, now, snapshot, quality, snapshotAgeMs)
            && snapshotIntersectsWindow(foreground, snapshot)) {
            // Freshness only decides whether to refresh; a valid same-window rect never falls
            // back to the mouse pointer just because it aged out.
            if (snapshotAgeMs >= kUiaRequestIntervalMs) {
                requestCaretUpdate(foreground, processId);
            }
            resetHudAnchorWaitState();
            CaretAnchor anchor;
            anchor.nextLine = POINT{snapshot.left, snapshot.bottom};
            anchor.lineTop = snapshot.top;
            anchor.fromCaret = true;
            anchor.source = quality == UiaCaretQuality::TextCaret ? CaretSource::UiaCaret : CaretSource::ElementBox;
            return anchor;
        }
        requestCaretUpdate(foreground, processId);
        if (gHudVisible && gHudLastRenderValid) {
            if (!gHudSwitchGraceActive || gHudSwitchTargetHwnd != foreground || gHudSwitchTargetPid != processId) {
                gHudSwitchGraceActive = true;
                gHudSwitchGraceAt = now;
                gHudSwitchTargetHwnd = foreground;
                gHudSwitchTargetPid = processId;
            }
            if (now - gHudSwitchGraceAt < kUiaWindowSwitchGraceMs) {
                CaretAnchor anchor;
                anchor.holdPrevious = true;
                anchor.fromCaret = false;
                anchor.source = CaretSource::Mouse;
                return anchor;
            }
        } else if (!gHudVisible) {
            if (!gHudFirstShowWaiting || gHudFirstShowTargetHwnd != foreground
                || gHudFirstShowTargetPid != processId) {
                gHudFirstShowWaiting = true;
                gHudFirstShowAt = now;
                gHudFirstShowTargetHwnd = foreground;
                gHudFirstShowTargetPid = processId;
            }
            if (now - gHudFirstShowAt < kUiaInitialShowWaitMs) {
                CaretAnchor anchor;
                anchor.deferShow = true;
                anchor.fromCaret = false;
                anchor.source = CaretSource::Mouse;
                return anchor;
            }
        }
    } else {
        resetHudAnchorWaitState();
    }
    POINT cursor{};
    GetCursorPos(&cursor);
    CaretAnchor anchor;
    anchor.nextLine = cursor;
    anchor.lineTop = cursor.y;
    anchor.fromCaret = false;
    anchor.source = CaretSource::Mouse;
    return anchor;
}

struct HudContent {
    bool show = false;
    bool multiline = false;
    std::wstring title;
    std::wstring body;
    Gdiplus::Color accent{255, 245, 245, 245};
};

HudContent buildHudContent(const std::string &state, const std::wstring &preview, const std::wstring &lastError,
                           const std::string &triggerSource, bool showRegularHud, bool errorActive) {
    HudContent content;
    if (errorActive) {
        // The error card outranks hudEnabled: a failed utterance must stay visible for its window.
        content.show = true;
        content.title = L"⚠ 语音输入失败";
        content.body = truncateLabel(lastError, 160);
        content.accent = Gdiplus::Color(255, 255, 138, 128);
        return content;
    }
    if (!showRegularHud) return content;
    if (state == "recording") {
        content.show = true;
        content.title = L"● 录音中…";
        // Same copy as the Linux and macOS overlays (plan 3.2): the Esc hint is appended even
        // though ui-spec only stores the shorter subtitle, so all three ends read identically.
        content.body = triggerSource == "hold-key" ? L"松开快捷键结束 · Esc 取消"
                                                  : L"再次点击或按键结束 · Esc 取消";
        content.accent = Gdiplus::Color(255, 255, 158, 148);
    } else if (state == "transcribing") {
        content.show = true;
        content.title = L"… 识别中";
        content.body = L"正在调用本地语音引擎";
        content.accent = Gdiplus::Color(255, 255, 216, 138);
    } else if (state == "preparing" || state == "loading") {
        content.show = true;
        content.title = L"… 准备模型中";
        content.body = L"正在检查或下载模型资源";
        content.accent = Gdiplus::Color(255, 182, 204, 255);
    } else if (state == "preview" && !preview.empty()) {
        content.show = true;
        content.multiline = true;
        content.title = preview;
        content.body = L"Enter/点击 确认上屏 · Esc 取消";
        content.accent = Gdiplus::Color(255, 245, 245, 245);
    }
    return content;
}

bool measureHud(const HudContent &content, UINT dpi, int &width, int &height) {
    const int paddingX = scaleForDpi(kHudPaddingX, dpi);
    const int paddingY = scaleForDpi(kHudPaddingY, dpi);
    const int maxWidth = scaleForDpi(kHudMaxWidth, dpi);
    const int minWidth = scaleForDpi(kHudMinWidth, dpi);
    const int border = scaleForDpi(kHudBorderWidth, dpi);
    const int contentMaxWidth = std::max(1, maxWidth - paddingX * 2 - border * 2);
    auto titleFont = makeUiFont(static_cast<Gdiplus::REAL>(scaleForDpi(kHudTitlePx, dpi)), Gdiplus::FontStyleBold);
    auto bodyFont = makeUiFont(static_cast<Gdiplus::REAL>(scaleForDpi(kHudSubtitlePx, dpi)), Gdiplus::FontStyleRegular);
    if (titleFont == nullptr) return false;
    HDC screenDc = GetDC(nullptr);
    if (screenDc == nullptr) return false;
    bool ok = true;
    {
        Gdiplus::Graphics graphics(screenDc);
        graphics.SetTextRenderingHint(Gdiplus::TextRenderingHintAntiAlias);
        Gdiplus::StringFormat wrapFormat;
        wrapFormat.SetFormatFlags(Gdiplus::StringFormatFlagsLineLimit);
        wrapFormat.SetTrimming(Gdiplus::StringTrimmingEllipsisCharacter);
        Gdiplus::StringFormat lineFormat;
        lineFormat.SetFormatFlags(Gdiplus::StringFormatFlagsNoWrap | Gdiplus::StringFormatFlagsNoClip);
        lineFormat.SetTrimming(Gdiplus::StringTrimmingEllipsisCharacter);
        const Gdiplus::RectF layout{0.0f, 0.0f, static_cast<Gdiplus::REAL>(contentMaxWidth), 4000.0f};
        Gdiplus::RectF titleBounds{};
        Gdiplus::RectF bodyBounds{};
        if (!content.title.empty()) {
            const Gdiplus::StringFormat *titleFormat = content.multiline ? &wrapFormat : &lineFormat;
            if (graphics.MeasureString(content.title.c_str(), static_cast<INT>(content.title.size()),
                                       titleFont.get(), layout, titleFormat, &titleBounds) != Gdiplus::Ok) {
                ok = false;
            }
        }
        if (ok && bodyFont != nullptr && !content.body.empty()) {
            if (graphics.MeasureString(content.body.c_str(), static_cast<INT>(content.body.size()),
                                       bodyFont.get(), layout, &lineFormat, &bodyBounds) != Gdiplus::Ok) {
                ok = false;
            }
        }
        // Width is driven by BOTH text lines: sizing on the preview only truncated the subtitle,
        // which is exactly what the old 220..420 card did when the preview happened to be short.
        const int textWidth = static_cast<int>(std::ceil(std::max(titleBounds.Width, bodyBounds.Width)));
        width = std::clamp(textWidth + paddingX * 2 + border * 2 + 2, minWidth, maxWidth);
        height = paddingY * 2 + border * 2 + std::max(1, static_cast<int>(std::ceil(titleBounds.Height)));
        if (bodyBounds.Height > 0.0f) {
            height += static_cast<int>(std::ceil(bodyBounds.Height)) + scaleForDpi(2, dpi);
        }
    }
    ReleaseDC(nullptr, screenDc);
    return ok;
}

bool drawHud(const LayeredSurface &surface, const HudContent &content, UINT dpi, int width, int height) {
    Gdiplus::Graphics graphics(surface.dc);
    graphics.SetSmoothingMode(Gdiplus::SmoothingModeAntiAlias);
    graphics.SetPixelOffsetMode(Gdiplus::PixelOffsetModeHalf);
    graphics.SetTextRenderingHint(Gdiplus::TextRenderingHintAntiAlias);
    const Gdiplus::REAL borderWidth = static_cast<Gdiplus::REAL>(scaleForDpi(kHudBorderWidth, dpi));
    const Gdiplus::REAL radius = static_cast<Gdiplus::REAL>(scaleForDpi(kHudCornerRadius, dpi));
    const Gdiplus::RectF card{borderWidth / 2.0f, borderWidth / 2.0f,
                              static_cast<Gdiplus::REAL>(width) - borderWidth,
                              static_cast<Gdiplus::REAL>(height) - borderWidth};
    Gdiplus::GraphicsPath shape;
    addRoundedRect(shape, card, radius);
    // #1C1C20 at 92 % (ui-spec statusHud.bg / bgAlpha).
    Gdiplus::SolidBrush background(Gdiplus::Color(235, 28, 28, 32));
    graphics.FillPath(&background, &shape);
    // 1 px #FFFFFF at 14 % (ui-spec statusHud.border / borderAlpha).
    Gdiplus::Pen borderPen(Gdiplus::Color(36, 255, 255, 255), borderWidth);
    graphics.DrawPath(&borderPen, &shape);

    const int paddingX = scaleForDpi(kHudPaddingX, dpi);
    const int paddingY = scaleForDpi(kHudPaddingY, dpi);
    const int contentWidth = std::max(1, width - paddingX * 2);
    const Gdiplus::REAL contentLeft = static_cast<Gdiplus::REAL>(paddingX);
    const Gdiplus::REAL contentTop = static_cast<Gdiplus::REAL>(paddingY);
    auto titleFont = makeUiFont(static_cast<Gdiplus::REAL>(scaleForDpi(kHudTitlePx, dpi)), Gdiplus::FontStyleBold);
    auto bodyFont = makeUiFont(static_cast<Gdiplus::REAL>(scaleForDpi(kHudSubtitlePx, dpi)), Gdiplus::FontStyleRegular);
    if (titleFont == nullptr) return false;
    Gdiplus::StringFormat wrapFormat;
    wrapFormat.SetFormatFlags(Gdiplus::StringFormatFlagsLineLimit);
    wrapFormat.SetTrimming(Gdiplus::StringTrimmingEllipsisCharacter);
    Gdiplus::StringFormat lineFormat;
    lineFormat.SetFormatFlags(Gdiplus::StringFormatFlagsNoWrap | Gdiplus::StringFormatFlagsNoClip);
    lineFormat.SetTrimming(Gdiplus::StringTrimmingEllipsisCharacter);
    const Gdiplus::StringFormat *titleFormat = content.multiline ? &wrapFormat : &lineFormat;
    Gdiplus::RectF titleLayout{contentLeft, contentTop, static_cast<Gdiplus::REAL>(contentWidth),
                               static_cast<Gdiplus::REAL>(height) - contentTop};
    Gdiplus::RectF titleBounds{};
    graphics.MeasureString(content.title.c_str(), static_cast<INT>(content.title.size()), titleFont.get(),
                           titleLayout, titleFormat, &titleBounds);
    Gdiplus::SolidBrush titleBrush(content.accent);
    graphics.DrawString(content.title.c_str(), static_cast<INT>(content.title.size()), titleFont.get(),
                        titleLayout, titleFormat, &titleBrush);
    if (bodyFont != nullptr && !content.body.empty()) {
        const Gdiplus::REAL bodyTop = contentTop + titleBounds.Height + 2.0f;
        Gdiplus::RectF bodyLayout{contentLeft, bodyTop, static_cast<Gdiplus::REAL>(contentWidth),
                                  static_cast<Gdiplus::REAL>(height) - bodyTop};
        Gdiplus::SolidBrush bodyBrush(Gdiplus::Color(255, 190, 190, 198));
        graphics.DrawString(content.body.c_str(), static_cast<INT>(content.body.size()), bodyFont.get(),
                            bodyLayout, &lineFormat, &bodyBrush);
    }
    return true;
}

void updatePreviewWindow() {
    if (gHudWindow == nullptr) return;
    std::string state;
    std::wstring preview;
    std::wstring lastError;
    std::string triggerSource;
    bool regularHudEnabled = true;
    {
        std::lock_guard<std::mutex> lock(gStateMutex);
        state = gState;
        preview = gPreview;
        lastError = gLastError;
        triggerSource = gTriggerSource;
        regularHudEnabled = gHudEnabled;
    }
    HudContent content = buildHudContent(state, preview, lastError, triggerSource, regularHudEnabled, errorVisible());
    if (content.show) {
        const std::wstring targetTitle = foregroundTargetTitle();
        if (!targetTitle.empty()) {
            content.body = content.body.empty() ? (L"输入到：" + targetTitle) : (content.body + L" · 输入到：" + targetTitle);
        }
    }
    if (!content.show) {
        if (IsWindowVisible(gHudWindow)) ShowWindow(gHudWindow, SW_HIDE);
        gHudVisible = false;
        gHudRenderKey.clear();
        gHudLastRenderValid = false;
        resetHudAnchorWaitState();
        return;
    }
    const UINT dpi = windowDpi(gHudWindow);
    int width = 0;
    int height = 0;
    if (!measureHud(content, dpi, width, height)) return;
    const CaretAnchor anchor = caretAnchorPoint();
    debugLogCaret(anchor);
    if (anchor.deferShow) return;
    int x = 0;
    int y = 0;
    if (anchor.holdPrevious && gHudLastRenderValid) {
        // Foreground changed while the HUD is visible: stay at the previous position for the
        // short UIA refresh grace period instead of flashing old-window coordinates or the mouse.
        x = gHudLastX;
        y = gHudLastY;
        RECT candidate{x, y, x + width, y + height};
        const RECT work = monitorWorkAreaForRect(candidate);
        x = clampToRange(x, static_cast<int>(work.left) + 8, static_cast<int>(work.right) - width - 8);
        y = clampToRange(y, static_cast<int>(work.top) + 8, static_cast<int>(work.bottom) - height - 8);
    } else {
        x = anchor.fromCaret ? anchor.nextLine.x : anchor.nextLine.x + 16;
        y = anchor.fromCaret ? anchor.nextLine.y : anchor.nextLine.y + 20;
        RECT candidate{x, y, x + width, y + height};
        const RECT work = monitorWorkAreaForRect(candidate);
        if (x + width > work.right - 8) x = work.right - width - 8;
        if (x < work.left + 8) x = work.left + 8;
        if (anchor.fromCaret) {
            if (y + height > work.bottom - 8) y = anchor.lineTop - height - 4;
        } else if (y + height > work.bottom - 8) {
            y = anchor.nextLine.y - height - 14;
        }
        if (y < work.top + 8) y = work.top + 8;
        if (y + height > work.bottom - 8) y = work.bottom - height - 8;
    }
    // Re-render only when the visible text, geometry or DPI actually changed. The HUD timer ticks
    // every 300 ms so the card can follow the caret; a full GDI+ rebuild was wasted work.
    const std::wstring renderKey = content.title + L'\x1f' + content.body + L'\x1f'
        + std::to_wstring(x) + L'\x1f' + std::to_wstring(y) + L'\x1f'
        + std::to_wstring(width) + L'\x1f' + std::to_wstring(height) + L'\x1f' + std::to_wstring(dpi);
    if (gHudVisible && renderKey == gHudRenderKey) return;
    LayeredSurface surface;
    if (!surface.create(width, height)) return;
    if (!drawHud(surface, content, dpi, width, height)) return;
    if (!presentLayeredWindow(gHudWindow, surface.dc, x, y, width, height)) return;
    if (!gHudVisible) {
        ShowWindow(gHudWindow, SW_SHOWNOACTIVATE);
        gHudVisible = true;
    }
    gHudRenderKey = renderKey;
    gHudLastX = x;
    gHudLastY = y;
    gHudLastRenderValid = true;
}

std::wstring executableDirectory() {
    wchar_t path[MAX_PATH]{};
    GetModuleFileNameW(nullptr, path, MAX_PATH);
    std::wstring value(path);
    const size_t slash = value.find_last_of(L"\\/");
    return slash == std::wstring::npos ? L"." : value.substr(0, slash);
}

std::wstring configDirectory() {
    wchar_t appData[32768]{};
    const DWORD length = GetEnvironmentVariableW(L"APPDATA", appData, 32768);
    std::wstring result = length > 0 && length < 32768 ? std::wstring(appData, length) : L".";
    result += L"\\dsh-speech-ime";
    return result;
}

void startHelper(const std::wstring &directory) {
    // A helper that already serves the control pipe is reused: the tray, the TSF service and the
    // Start Menu shortcut all race at logon, and a blind spawn stacked duplicate helper processes.
    if (WaitNamedPipeW(kPipeName, 50) != FALSE) return;
    const std::wstring helper = directory + L"\\dsh-speech-ime-helper.exe";
    const std::wstring engine = directory + L"\\dsh-speech-engine.exe";
    const std::wstring remote = directory + L"\\app\\native\\g9n9n-helper.exe";
    SetEnvironmentVariableW(L"DSH_SPEECH_IME_SOCKET", kPipeName);
    // The helper resolves its engine through DSH_SPEECH_ENGINE_BIN; it falls back to its own
    // executable when unset, so point it at the sibling engine before spawning it.
    SetEnvironmentVariableW(L"DSH_SPEECH_ENGINE_BIN", engine.c_str());
    if (GetFileAttributesW(remote.c_str()) != INVALID_FILE_ATTRIBUTES) {
        SetEnvironmentVariableW(L"G9N9N_HELPER_PATH", remote.c_str());
    }
    std::wstring command = L"\"" + helper + L"\" serve --socket \"" + kPipeName + L"\"";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    gHelperProcess = {};
    gHelperStartedAt = 0;
    // CreateProcessW may write into the command line, so it needs a mutable buffer. Casting the
    // const literal pointer away was undefined behaviour and is gone for good.
    if (CreateProcessW(nullptr, command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr,
                       directory.c_str(), &startup, &gHelperProcess) != 0) {
        CloseHandle(gHelperProcess.hThread);
        gHelperStartedAt = GetTickCount64();
    }
}

void superviseHelper() {
    if (!gRunning) return;
    const ULONGLONG now = GetTickCount64();
    if (gHelperProcess.hProcess != nullptr) {
        if (WaitForSingleObject(gHelperProcess.hProcess, 0) == WAIT_TIMEOUT) {
            if (gHelperStartedAt != 0 && now - gHelperStartedAt >= kHelperHealthyMs) {
                gHelperRetryIndex = 0;
                gHelperNextRetryAt = 0;
            }
            return;
        }
        CloseHandle(gHelperProcess.hProcess);
        gHelperProcess = {};
        gHelperStartedAt = 0;
        const size_t delayIndex = gHelperRetryIndex < 3 ? gHelperRetryIndex : 3;
        gHelperNextRetryAt = now + kHelperRetryDelaysMs[delayIndex];
        if (gHelperRetryIndex < 3) ++gHelperRetryIndex;
        return;
    }
    if (gHelperNextRetryAt != 0 && now < gHelperNextRetryAt) return;
    startHelper(executableDirectory());
    if (gHelperProcess.hProcess == nullptr) {
        const size_t delayIndex = gHelperRetryIndex < 3 ? gHelperRetryIndex : 3;
        gHelperNextRetryAt = now + kHelperRetryDelaysMs[delayIndex];
        if (gHelperRetryIndex < 3) ++gHelperRetryIndex;
    } else {
        gHelperNextRetryAt = 0;
    }
}

// Open the shared IME web settings page. commandSettingsWeb() reuses the server the running
// helper already exposes and opens it in the default browser, so this path needs no PowerShell
// dialog; CREATE_NO_WINDOW keeps the native helper's window hidden.
void openSettingsPage(const std::wstring &directory) {
    const std::wstring helper = directory + L"\\dsh-speech-ime-helper.exe";
    const std::wstring engine = directory + L"\\dsh-speech-engine.exe";
    const std::wstring remote = directory + L"\\app\\native\\g9n9n-helper.exe";
    if (GetFileAttributesW(helper.c_str()) == INVALID_FILE_ATTRIBUTES) {
        MessageBoxW(gWindow, L"找不到语音输入设置页的 helper。", L"DSH 语音输入", MB_OK | MB_ICONERROR);
        return;
    }
    SetEnvironmentVariableW(L"DSH_SPEECH_ENGINE_BIN", engine.c_str());
    if (GetFileAttributesW(remote.c_str()) != INVALID_FILE_ATTRIBUTES) {
        SetEnvironmentVariableW(L"G9N9N_HELPER_PATH", remote.c_str());
    }
    std::wstring command = L"\"" + helper + L"\" settings-web";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    if (CreateProcessW(nullptr, command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr,
                       directory.c_str(), &startup, &process) == 0) {
        MessageBoxW(gWindow, L"无法启动语音输入设置页。", L"DSH 语音输入", MB_OK | MB_ICONERROR);
        return;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
}

HICON trayIconForState(const std::string &state) {
    int id = IDI_APP_ICON;
    if (state == "recording") id = IDI_APP_ICON_RECORDING;
    else if (state == "preview") id = IDI_APP_ICON_PREVIEW;
    else if (state == "transcribing" || state == "preparing" || state == "loading") id = IDI_APP_ICON_BUSY;
    return LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(id));
}

void copyTip(const wchar_t *text) {
    const size_t capacity = sizeof(gTray.szTip) / sizeof(gTray.szTip[0]);
    std::wcsncpy(gTray.szTip, text, capacity - 1);
    gTray.szTip[capacity - 1] = L'\0';
}

std::wstring trayTooltip() {
    std::wstring label = L"DSH 语音输入";
    if (!helperConnected()) return label + L" — 助手未连接";
    if (errorVisible()) {
        const std::wstring error = currentLastError();
        return error.empty() ? (label + L" — 语音输入失败")
                             : (label + L" — " + truncateLabel(error, kTooltipSummaryChars));
    }
    const std::string state = currentState();
    if (state == "preview") {
        const std::wstring preview = currentPreview();
        return preview.empty() ? (label + L" — 预览")
                               : (label + L" — " + truncateLabel(preview, kTooltipSummaryChars));
    }
    if (state == "recording") return label + L" — 录音中";
    if (state == "transcribing") return label + L" — 识别中";
    if (state == "preparing" || state == "loading") return label + L" — 准备中";
    return label;
}

// Every Shell_NotifyIconW call happens here, on the UI thread. The pipe reader thread used to
// call it directly, which deadlocked the tray against Explorer's message loop.
void addTrayIcon() {
    if (gWindow == nullptr) return;
    gTray.cbSize = sizeof(gTray);
    gTray.hWnd = gWindow;
    gTray.uID = 1;
    gTray.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    gTray.uCallbackMessage = kTrayMessage;
    gTray.hIcon = trayIconForState(currentState());
    copyTip(L"DSH 语音输入");
    Shell_NotifyIconW(NIM_ADD, &gTray);
}

void refreshTray() {
    if (gWindow == nullptr) return;
    gTray.cbSize = sizeof(gTray);
    gTray.hWnd = gWindow;
    gTray.uID = 1;
    gTray.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    gTray.uCallbackMessage = kTrayMessage;
    gTray.hIcon = trayIconForState(currentState());
    copyTip(trayTooltip().c_str());
    Shell_NotifyIconW(NIM_MODIFY, &gTray);
}

std::wstring statusLabel() {
    if (!helperConnected()) return L"助手未连接";
    if (errorVisible()) return L"语音输入失败";
    const std::string state = currentState();
    if (state == "recording") return L"录音中";
    if (state == "transcribing") return L"识别中";
    if (state == "preparing" || state == "loading") return L"准备中";
    if (state == "preview") return L"预览";
    return L"待机";
}

constexpr UINT kMenuSettings = 1;
constexpr UINT kMenuToggleMic = 2;
constexpr UINT kMenuOpenConfig = 3;
constexpr UINT kMenuExit = 4;
constexpr UINT kMenuCancel = 10;
constexpr UINT kMenuConfirm = 11;

void toggleMicWindowVisibility() {
    if (gMicWindow == nullptr) return;
    if (IsWindowVisible(gMicWindow) != FALSE) {
        ShowWindow(gMicWindow, SW_HIDE);
    } else {
        ShowWindow(gMicWindow, SW_SHOWNOACTIVATE);
        gMicRenderKey.clear();
        updateMicWindow();
    }
}

void runMenuChoice(int choice) {
    if (choice == kMenuSettings) {
        openSettingsPage(executableDirectory());
    } else if (choice == kMenuToggleMic) {
        toggleMicWindowVisibility();
    } else if (choice == kMenuOpenConfig) {
        ShellExecuteW(nullptr, L"open", gConfigDirectory.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
    } else if (choice == kMenuExit) {
        if (gWindow != nullptr) PostMessageW(gWindow, WM_CLOSE, 0, 0);
    } else if (choice == kMenuConfirm) {
        writePipeLine("{\"type\":\"trigger\",\"action\":\"confirm\"}");
    } else if (choice == kMenuCancel) {
        writePipeLine("{\"type\":\"trigger\",\"action\":\"cancel\"}");
    }
}

// One menu for the tray and the floating microphone, in the order and with the exact labels the
// shared spec defines (ime/shared/ui-spec.json menu + plan 3.3).
void showPopupMenu(HWND owner) {
    HMENU menu = CreatePopupMenu();
    if (menu == nullptr) return;
    const std::string state = currentState();
    const std::wstring engine = currentProviderName();
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, (L"状态：" + statusLabel()).c_str());
    if (!engine.empty()) AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, (L"引擎：" + engine).c_str());
    // Only a still-live error is worth showing: the row used to resurrect an error that had
    // already expired, which made the menu look like the last attempt failed right now.
    const std::wstring lastError = errorVisible() ? currentLastError() : std::wstring();
    if (!lastError.empty()) {
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0,
                    (L"最近错误：" + truncateLabel(lastError, kTooltipSummaryChars)).c_str());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    if (state == "recording") {
        AppendMenuW(menu, MF_STRING, kMenuCancel, L"取消录音");
        AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    } else if (state == "preview") {
        AppendMenuW(menu, MF_STRING, kMenuConfirm, L"确认上屏");
        AppendMenuW(menu, MF_STRING, kMenuCancel, L"取消预览");
        AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    }
    AppendMenuW(menu, MF_STRING, kMenuSettings, L"打开设置…");
    const bool micVisible = gMicWindow != nullptr && IsWindowVisible(gMicWindow) != FALSE;
    AppendMenuW(menu, MF_STRING, kMenuToggleMic, micVisible ? L"隐藏麦克风悬浮窗" : L"显示麦克风悬浮窗");
    AppendMenuW(menu, MF_STRING, kMenuOpenConfig, L"打开配置目录");
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING, kMenuExit, L"退出");
    POINT point{};
    GetCursorPos(&point);
    SetForegroundWindow(owner);
    const int choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, owner, nullptr);
    DestroyMenu(menu);
    // Documented Win32 workaround: the owner must process a posted message after the menu
    // returns, otherwise the menu can stay on screen when the user clicks elsewhere.
    if (owner != nullptr) PostMessageW(owner, WM_NULL, 0, 0);
    if (choice != 0) runMenuChoice(choice);
}

LRESULT CALLBACK micWindowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    switch (message) {
        case WM_MOUSEACTIVATE:
            return MA_NOACTIVATE;
        case WM_MOUSEMOVE: {
            if (!gMicHover) {
                gMicHover = true;
                updateMicWindow();
            }
            TRACKMOUSEEVENT tracking{};
            tracking.cbSize = sizeof(tracking);
            tracking.dwFlags = TME_LEAVE;
            tracking.hwndTrack = window;
            TrackMouseEvent(&tracking);
            if (GetCapture() == window) {
                POINT point{};
                GetCursorPos(&point);
                const int threshold = std::max(1, scaleForDpi(kMicDragThresholdPx, windowDpi(window)));
                const int dx = point.x - gMicDragStart.x;
                const int dy = point.y - gMicDragStart.y;
                if (!gMicDragging && (std::abs(dx) > threshold || std::abs(dy) > threshold)) gMicDragging = true;
                if (gMicDragging) {
                    RECT rect{};
                    if (GetWindowRect(window, &rect) != FALSE) {
                        const int width = static_cast<int>(rect.right - rect.left);
                        const int height = static_cast<int>(rect.bottom - rect.top);
                        const int left = gMicDragWindowStart.x + dx;
                        const int top = gMicDragWindowStart.y + dy;
                        RECT candidate{left, top, left + width, top + height};
                        const RECT work = monitorWorkAreaForRect(candidate);
                        const POINT clamped = clampTopLeft(left, top, width, height, work);
                        SetWindowPos(window, HWND_TOPMOST, clamped.x, clamped.y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                    }
                }
            }
            return 0;
        }
        case WM_MOUSELEAVE:
            if (gMicHover) {
                gMicHover = false;
                updateMicWindow();
            }
            return 0;
        case WM_LBUTTONDOWN: {
            SetCapture(window);
            GetCursorPos(&gMicDragStart);
            RECT rect{};
            GetWindowRect(window, &rect);
            gMicDragWindowStart = POINT{rect.left, rect.top};
            gMicDragging = false;
            return 0;
        }
        case WM_LBUTTONUP: {
            const bool dragged = gMicDragging;
            if (GetCapture() == window) ReleaseCapture();
            gMicDragging = false;
            if (dragged) {
                RECT rect{};
                if (GetWindowRect(window, &rect) != FALSE) {
                    writePipeLine("{\"type\":\"set-mic-position\",\"x\":" + std::to_string(rect.left)
                                  + ",\"y\":" + std::to_string(rect.top) + "}");
                }
            } else if (helperConnected()) {
                // A disconnected button must not queue a trigger: the helper would replay it when
                // the next connection comes up.
                writePipeLine("{\"type\":\"toggle-dictation\"}");
            }
            return 0;
        }
        case WM_RBUTTONUP:
            showPopupMenu(window);
            return 0;
        case WM_CAPTURECHANGED:
            gMicDragging = false;
            return 0;
        case WM_DPICHANGED: {
            const RECT *suggested = reinterpret_cast<const RECT *>(lParam);
            if (suggested != nullptr) {
                const int width = static_cast<int>(suggested->right - suggested->left);
                const int height = static_cast<int>(suggested->bottom - suggested->top);
                const RECT work = monitorWorkAreaForRect(*suggested);
                const POINT clamped = clampTopLeft(suggested->left, suggested->top, width, height, work);
                SetWindowPos(window, HWND_TOPMOST, clamped.x, clamped.y, width, height, SWP_NOACTIVATE);
            }
            gMicRenderKey.clear();
            updateMicWindow();
            return 0;
        }
        case WM_ERASEBKGND:
            return 1;
        default:
            break;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

void createMicWindow(HINSTANCE instance) {
    WNDCLASSW windowClass{};
    windowClass.lpfnWndProc = micWindowProc;
    windowClass.hInstance = instance;
    windowClass.lpszClassName = kMicClass;
    windowClass.hCursor = LoadCursorW(nullptr, IDC_HAND);
    RegisterClassW(&windowClass);
    RECT workArea{};
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &workArea, 0);
    const int size = gMicLogicalSize;
    const int x = static_cast<int>(workArea.right - size - kMicEdgeMargin);
    const int y = static_cast<int>(workArea.bottom - size - kMicEdgeMargin);
    gMicWindow = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                                 kMicClass, L"DSH 语音输入 — 悬浮麦克风", WS_POPUP,
                                 x, y, size, size, nullptr, nullptr, instance, nullptr);
    if (gMicWindow == nullptr) return;
    // The physical size and the 24 logical px edge margin both need the monitor DPI, which is
    // only known once the handle exists. applyMicPosition(false, ...) recomputes both and clamps
    // the default bottom-right anchor inside the work area.
    applyMicPosition(false, 0, 0);
    ShowWindow(gMicWindow, SW_SHOWNOACTIVATE);
    updateMicWindow();
}

LRESULT CALLBACK hudWindowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_TIMER && wParam == kHudTimerId) {
        // Repaint on a timer so the card can follow the caret and the 5 s error window expires
        // even when no helper event arrives.
        updatePreviewWindow();
        updateMicWindow();
        return 0;
    }
    if (message == WM_ERASEBKGND) return 1;
    return DefWindowProcW(window, message, wParam, lParam);
}

void createHudWindow(HINSTANCE instance) {
    WNDCLASSW windowClass{};
    windowClass.lpfnWndProc = hudWindowProc;
    windowClass.hInstance = instance;
    windowClass.lpszClassName = kHudClass;
    windowClass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    RegisterClassW(&windowClass);
    // WS_EX_LAYERED + WS_EX_TRANSPARENT is what makes the card genuinely click-through; the old
    // window only had WS_EX_TRANSPARENT, so clicks were swallowed without being painted through.
    gHudWindow = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE
                                     | WS_EX_TOOLWINDOW,
                                 kHudClass, L"DSH 语音输入 — 状态", WS_POPUP, 0, 0, 10, 10,
                                 nullptr, nullptr, instance, nullptr);
    if (gHudWindow != nullptr) SetTimer(gHudWindow, kHudTimerId, kHudTickMs, nullptr);
}

LRESULT CALLBACK windowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (gTaskbarCreatedMessage != 0 && message == gTaskbarCreatedMessage) {
        // Explorer restarted (crash, logoff/logon, or a shell reload): every notification icon
        // must be added again or the tray entry silently disappears for the rest of the session.
        addTrayIcon();
        refreshTray();
        return 0;
    }
    if (message == WM_TIMER && wParam == kHelperWatchdogTimerId) {
        superviseHelper();
        return 0;
    }
    if (message == kCommitMessage) {
        auto *text = reinterpret_cast<std::wstring *>(lParam);
        if (text != nullptr) {
            sendUnicodeText(*text);
            delete text;
        }
        return 0;
    }
    if (message == kMicSizeMessage) {
        gMicLogicalSize = std::clamp(static_cast<int>(wParam), kMicSizeMin, kMicSizeMax);
        applyMicWindowMetrics();
        return 0;
    }
    if (message == kMicPositionMessage) {
        auto *placement = reinterpret_cast<MicPlacement *>(lParam);
        if (placement != nullptr) {
            applyMicPosition(placement->hasValue, placement->x, placement->y);
            delete placement;
        }
        return 0;
    }
    if (message == kCaretReadyMessage) {
        updatePreviewWindow();
        return 0;
    }
    if (message == kStateMessage || message == kPreviewMessage) {
        refreshTray();
        updatePreviewWindow();
        updateMicWindow();
        return 0;
    }
    if (message == kTrayMessage) {
        const UINT event = LOWORD(lParam);
        if (event == WM_RBUTTONUP || event == WM_CONTEXTMENU) showPopupMenu(window);
        return 0;
    }
    if (message == WM_QUERYENDSESSION) return TRUE;
    if (message == WM_DESTROY) {
        gRunning = false;
        KillTimer(window, kHelperWatchdogTimerId);
        Shell_NotifyIconW(NIM_DELETE, &gTray);
        if (gHudWindow != nullptr) {
            KillTimer(gHudWindow, kHudTimerId);
            DestroyWindow(gHudWindow);
            gHudWindow = nullptr;
        }
        if (gMicWindow != nullptr) {
            DestroyWindow(gMicWindow);
            gMicWindow = nullptr;
        }
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

} // namespace

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR commandLine, int) {
    // The Start Menu shortcut and the TSF "open settings" path call us with --open-settings.
    // Handle it before the single-instance mutex and before any window, so it neither flashes a
    // console nor counts as a second tray instance.
    if (commandLine != nullptr && std::wcsstr(commandLine, L"--open-settings") != nullptr) {
        openSettingsPage(executableDirectory());
        return 0;
    }
    enablePerMonitorDpi();

    HANDLE singleInstance = CreateMutexW(nullptr, TRUE, L"Local\\DshSpeechImeTray");
    if (singleInstance != nullptr && GetLastError() == ERROR_ALREADY_EXISTS) {
        CloseHandle(singleInstance);
        return 0;
    }
    Gdiplus::GdiplusStartupInput gdiplusInput;
    gGdiplusReady = Gdiplus::GdiplusStartup(&gGdiplusToken, &gdiplusInput, nullptr) == Gdiplus::Ok;

    gTaskbarCreatedMessage = RegisterWindowMessageW(kTaskbarCreatedName);
    const std::wstring directory = executableDirectory();
    gConfigDirectory = configDirectory();
    startHelper(directory);
    if (gHelperProcess.hProcess == nullptr) {
        gHelperNextRetryAt = GetTickCount64() + kHelperRetryDelaysMs[0];
        gHelperRetryIndex = 1;
    }

    WNDCLASSW windowClass{};
    windowClass.lpfnWndProc = windowProc;
    windowClass.hInstance = instance;
    windowClass.lpszClassName = L"DshSpeechImeTray";
    windowClass.hIcon = LoadIconW(instance, MAKEINTRESOURCEW(IDI_APP_ICON));
    RegisterClassW(&windowClass);
    gWindow = CreateWindowW(windowClass.lpszClassName, L"DSH Speech Input", 0, 0, 0, 0, 0,
                            nullptr, nullptr, instance, nullptr);
    if (gWindow != nullptr) {
        SetTimer(gWindow, kHelperWatchdogTimerId, kHelperWatchdogTickMs, nullptr);
        addTrayIcon();
    }
    createMicWindow(instance);
    createHudWindow(instance);
    refreshTray();

    gKeyboardHook = SetWindowsHookExW(WH_KEYBOARD_LL, keyboardHook, instance, 0);
    std::thread writer(pipeWriter);
    std::thread reader(pipeReader);
    gReaderThread = reinterpret_cast<HANDLE>(reader.native_handle());
    std::thread uia(uiaWorker);

    MSG msg{};
    while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    // 1. Ask the helper to shut down on its own terms. The control protocol message is
    //    {"type":"shutdown"}: it lets the helper dispose the recorder, flush settings and close the
    //    backend, then give it up to 2 s before falling back to TerminateProcess. This write is
    //    deliberately synchronous on its own connection: the queue writer has already been
    //    told to stop, and a queued line would be dropped exactly when it matters most.
    {
        HANDLE shutdownPipe = CreateFileW(kPipeName, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr);
        if (shutdownPipe != INVALID_HANDLE_VALUE) {
            writePipeHandle(shutdownPipe, "{\"type\":\"shutdown\"}");
            CloseHandle(shutdownPipe);
        }
    }
    if (gHelperProcess.hProcess != nullptr) {
        if (WaitForSingleObject(gHelperProcess.hProcess, 2000) != WAIT_OBJECT_0) {
            TerminateProcess(gHelperProcess.hProcess, 0);
            WaitForSingleObject(gHelperProcess.hProcess, 500);
        }
        CloseHandle(gHelperProcess.hProcess);
        gHelperProcess = {};
    }
    // 2. Stop the hook and the writer, then unblock the reader that is parked in ReadFile.
    //    Without CancelSynchronousIo the join below could hang for ever on a live pipe.
    if (gKeyboardHook != nullptr) {
        UnhookWindowsHookEx(gKeyboardHook);
        gKeyboardHook = nullptr;
    }
    gRunning = false;
    gQueueReady.notify_all();
    if (gReaderThread != nullptr) CancelSynchronousIo(gReaderThread);
    reader.join();
    writer.join();
    // 3. Stop the UIA worker and release GDI+.
    {
        std::lock_guard<std::mutex> lock(gUiaRequestMutex);
        gUiaStop = true;
    }
    gUiaRequestReady.notify_all();
    uia.join();
    if (gHudWindow != nullptr) {
        DestroyWindow(gHudWindow);
        gHudWindow = nullptr;
    }
    if (gMicWindow != nullptr) {
        DestroyWindow(gMicWindow);
        gMicWindow = nullptr;
    }
    if (gWindow != nullptr && IsWindow(gWindow)) DestroyWindow(gWindow);
    gWindow = nullptr;
    if (gGdiplusReady) {
        Gdiplus::GdiplusShutdown(gGdiplusToken);
        gGdiplusReady = false;
    }
    if (singleInstance != nullptr) CloseHandle(singleInstance);
    return 0;
}
