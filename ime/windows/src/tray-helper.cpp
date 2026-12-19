/*
 * Windows tray helper for route C (global hotkey + SendInput).
 *
 * It only owns the Windows-facing edges: it registers a low-level keyboard hook for the trigger
 * key and preview keys, starts the shared Node helper, and injects committed text with SendInput.
 * Provider selection, recording (through wasapi-recorder.exe) and engine IPC all stay in the Node
 * helper, the same one the Linux fcitx5 addon talks to.
 */
#define NOMINMAX
#include <windows.h>
#include <objbase.h>
#include <UIAutomationClient.h>
#include <shellapi.h>

#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "uuid.lib")

#include "../resource.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <condition_variable>
#include <cwchar>
#include <cstdio>
#include <deque>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace {

constexpr UINT kTrayMessage = WM_APP + 4;
constexpr UINT kStateMessage = WM_APP + 1;
constexpr UINT kCommitMessage = WM_APP + 2;
constexpr UINT kPreviewMessage = WM_APP + 3;
constexpr UINT kMicSizeMessage = WM_APP + 5;
constexpr UINT_PTR kHelperWatchdogTimerId = 2;
constexpr UINT kHelperWatchdogTickMs = 1000;
constexpr ULONGLONG kHelperHealthyMs = 15000;
constexpr ULONGLONG kHelperRetryDelaysMs[] = {2000, 4000, 8000, 15000};
constexpr int kMicSizeMin = 20;
constexpr int kMicSizeMax = 64;
constexpr int kMicSizeDefault = 30;
const wchar_t *kPipeName = L"\\\\.\\pipe\\dsh-speech-ime-control";

HWND gWindow = nullptr;
std::mutex gQueueMutex;
std::condition_variable gQueueReady;
std::deque<std::string> gPipeQueue;
std::string gState = "idle";
std::string gTriggerMode = "hold";
std::atomic<bool> gRunning{true};
HHOOK gKeyboardHook = nullptr;
bool gHotkeyDown = false;
NOTIFYICONDATAW gTray{};
PROCESS_INFORMATION gHelperProcess{};
size_t gHelperRetryIndex = 0;
ULONGLONG gHelperStartedAt = 0;
ULONGLONG gHelperNextRetryAt = 0;
std::wstring gConfigDirectory;
std::wstring gPreview;
std::mutex gStateMutex;
bool gOwnerTsf = false;
HWND gPreviewWindow = nullptr;
HWND gMicWindow = nullptr;
IUIAutomation *gUia = nullptr;
std::wstring gHudMain;
std::wstring gHudTarget;
std::wstring gHudDetail;
std::wstring gHudWindowTitle;
bool gHudPreview = false;
COLORREF gHudMainColor = RGB(245, 245, 245);
int gMicWindowSize = kMicSizeDefault;
bool gMicDragging = false;
POINT gMicDragStart{};
POINT gMicDragWindowStart{};

struct HotkeySpec {
    UINT vk = VK_SPACE;
    bool ctrl = true;
    bool alt = true;
    bool shift = false;
    bool meta = false;
};
HotkeySpec gHotkey;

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

std::string utf8FromWide(const std::wstring &value) {
    if (value.empty()) return {};
    const int size = WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), nullptr, 0, nullptr, nullptr);
    std::string out(static_cast<size_t>(size), '\0');
    WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), out.data(), size, nullptr, nullptr);
    return out;
}

std::wstring wideFromUtf8(const std::string &value) {
    if (value.empty()) return {};
    const int size = MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), nullptr, 0);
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

void sendUnicodeText(const std::wstring &text) {
    for (const wchar_t ch : text) {
        INPUT inputs[2]{};
        if (ch == L'\n' || ch == L'\r') {
            inputs[0].type = INPUT_KEYBOARD;
            inputs[0].ki.wVk = VK_RETURN;
            inputs[1] = inputs[0];
            inputs[1].ki.dwFlags = KEYEVENTF_KEYUP;
            SendInput(2, inputs, sizeof(INPUT));
            continue;
        }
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
                const wchar_t wide[1] = {static_cast<wchar_t>(code)};
                out += utf8FromWide(std::wstring(wide, 1));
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

void copyTip(const wchar_t *text) {
    const size_t capacity = sizeof(gTray.szTip) / sizeof(gTray.szTip[0]);
    std::wcsncpy(gTray.szTip, text, capacity - 1);
    gTray.szTip[capacity - 1] = L'\0';
}

void updateTooltip(const std::wstring &text) {
    copyTip(text.c_str());
    Shell_NotifyIconW(NIM_MODIFY, &gTray);
}

void handleLine(const std::string &line) {
    const std::string type = jsonString(line, "type");
    if (type == "hello" || type == "settings") {
        HotkeySpec parsed;
        if (parseHotkeySpec(line, parsed)) {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gHotkey = parsed;
        }
        const std::string triggerMode = jsonString(line, "triggerMode");
        if (triggerMode == "hold" || triggerMode == "toggle") {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gTriggerMode = triggerMode;
        }
        int floatingMicSize = 0;
        if (jsonNumber(line, "floatingMicSize", floatingMicSize)) {
            if (floatingMicSize < kMicSizeMin) floatingMicSize = kMicSizeMin;
            else if (floatingMicSize > kMicSizeMax) floatingMicSize = kMicSizeMax;
            PostMessageW(gWindow, kMicSizeMessage, static_cast<WPARAM>(floatingMicSize), 0);
        }
        if (type == "hello") {
            const std::string state = jsonString(line, "state");
            if (!state.empty()) {
                std::lock_guard<std::mutex> lock(gStateMutex);
                gState = state;
            }
            PostMessageW(gWindow, kStateMessage, 0, 0);
        }
        return;
    }
    if (type == "state") {
        const std::string state = jsonString(line, "state");
        const bool ownerTsf = jsonString(line, "owner") == "tsf";
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gState = state;
            gOwnerTsf = ownerTsf;
        }
        std::wstring label = L"DSH 语音输入";
        if (state == "recording") label += L" — 录音中";
        else if (state == "transcribing") label += L" — 识别中";
        else if (state == "preparing" || state == "loading") label += L" — 准备中";
        else if (state == "preview") label += L" — 预览";
        updateTooltip(label);
        PostMessageW(gWindow, kStateMessage, 0, 0);
        return;
    }
    if (type == "preview") {
        const std::wstring text = wideFromUtf8(jsonString(line, "text"));
        const bool ownerTsf = jsonString(line, "owner") == "tsf";
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gPreview = text;
            gOwnerTsf = ownerTsf;
        }
        updateTooltip(L"DSH 语音输入 — " + text.substr(0, 40));
        PostMessageW(gWindow, kPreviewMessage, 0, 0);
        return;
    }
    if (type == "commit") {
        const bool ownerTsf = jsonString(line, "owner") == "tsf";
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            gOwnerTsf = ownerTsf;
        }
        if (ownerTsf) return; // the TSF text service owns this insertion
        const std::wstring text = wideFromUtf8(jsonString(line, "text"));
        auto *payload = new std::wstring(text);
        PostMessageW(gWindow, kCommitMessage, 0, reinterpret_cast<LPARAM>(payload));
        return;
    }
    if (type == "error") {
        const std::wstring message = wideFromUtf8(jsonString(line, "message"));
        updateTooltip(L"DSH 语音输入 — " + message.substr(0, 40));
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
        if (!gRunning) break;
        // A dead helper must never leave a stale recording/transcribing HUD on screen.
        bool resetState = false;
        {
            std::lock_guard<std::mutex> lock(gStateMutex);
            if (gState != "idle" || !gPreview.empty() || gOwnerTsf) {
                gState = "idle";
                gPreview.clear();
                gOwnerTsf = false;
                resetState = true;
            }
        }
        if (resetState && gRunning.load() && gWindow != nullptr) {
            updateTooltip(L"DSH 语音输入");
            PostMessageW(gWindow, kStateMessage, 0, 0);
        }
        Sleep(150);
    }
}

LRESULT CALLBACK keyboardHook(int code, WPARAM wParam, LPARAM lParam) {
    if (code == HC_ACTION) {
        const auto *event = reinterpret_cast<KBDLLHOOKSTRUCT *>(lParam);
        if ((event->flags & LLKHF_INJECTED) == 0) {
            const bool release = wParam == WM_KEYUP || wParam == WM_SYSKEYUP;
            const std::string state = currentState();
            const bool preview = state == "preview";
            if (preview && (event->vkCode == VK_RETURN || event->vkCode == VK_ESCAPE)) {
                if (!release) sendTrigger(event->vkCode == VK_RETURN ? "confirm" : "cancel");
                return 1;
            }
            if (state == "recording" && event->vkCode == VK_ESCAPE) {
                if (!release) sendTrigger("cancel");
                return 1;
            }
            const HotkeySpec hotkey = currentHotkey();
            if (event->vkCode == hotkey.vk) {
                const bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
                const bool alt = (GetAsyncKeyState(VK_MENU) & 0x8000) != 0;
                const bool shift = (GetAsyncKeyState(VK_SHIFT) & 0x8000) != 0;
                const bool meta = ((GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000) != 0;
                if (!release && ctrl == hotkey.ctrl && alt == hotkey.alt && shift == hotkey.shift && meta == hotkey.meta && !gHotkeyDown) {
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
    const std::wstring node = directory + L"\\node.exe";
    const std::wstring entry = directory + L"\\app\\lib\\ime\\helper\\entry.js";
    const std::wstring recorder = directory + L"\\wasapi-recorder.exe";
    SetEnvironmentVariableW(L"DSH_SPEECH_IME_RECORDER", recorder.c_str());
    SetEnvironmentVariableW(L"DSH_SPEECH_IME_SOCKET", kPipeName);
    const std::wstring command = L"\"" + node + L"\" \"" + entry + L"\" serve --socket \"" + kPipeName + L"\"";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    gHelperProcess = {};
    gHelperStartedAt = 0;
    if (CreateProcessW(nullptr, const_cast<wchar_t *>(command.c_str()), nullptr, nullptr, FALSE,
                       CREATE_NO_WINDOW, nullptr, directory.c_str(), &startup, &gHelperProcess) != 0) {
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


// Open the shared IME web settings page. commandSettingsWeb() reuses the server the
// running helper already exposes and opens it in the default browser, so this path
// needs no PowerShell dialog and no visible console window.
void openSettingsPage(const std::wstring &directory) {
    const std::wstring node = directory + L"\\node.exe";
    const std::wstring entry = directory + L"\\app\\lib\\ime\\helper\\entry.js";
    if (GetFileAttributesW(node.c_str()) == INVALID_FILE_ATTRIBUTES
        || GetFileAttributesW(entry.c_str()) == INVALID_FILE_ATTRIBUTES) {
        MessageBoxW(gWindow, L"找不到语音输入设置页的 helper。", L"DSH 语音输入", MB_OK | MB_ICONERROR);
        return;
    }
    const std::wstring command = L"\"" + node + L"\" \"" + entry + L"\" settings-web";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    if (CreateProcessW(nullptr, const_cast<wchar_t *>(command.c_str()), nullptr, nullptr, FALSE,
                       CREATE_NO_WINDOW, nullptr, directory.c_str(), &startup, &process) == 0) {
        MessageBoxW(gWindow, L"无法启动语音输入设置页。", L"DSH 语音输入", MB_OK | MB_ICONERROR);
        return;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
}

const wchar_t *kPreviewClass = L"DshSpeechImePreview";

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
    if (out.size() > kMaxTitle) {
        out.resize(kMaxTitle);
        out += L"…";
    }
    return out;
}

std::wstring foregroundTargetTitle() {
    const HWND foreground = GetForegroundWindow();
    if (foreground == nullptr || foreground == gPreviewWindow || foreground == gMicWindow) return {};
    wchar_t buffer[256]{};
    const int length = GetWindowTextW(foreground, buffer, 256);
    if (length <= 0) return {};
    return compactWindowTitle(std::wstring(buffer, static_cast<size_t>(length)));
}

struct CaretAnchor {
    POINT nextLine{};
    int lineTop = 0;
    bool fromCaret = false;
};

bool rectFromUiaTextPattern(IUIAutomationElement *element, RECT &out) {
    if (element == nullptr) return false;
    IUIAutomationTextPattern *pattern = nullptr;
    HRESULT hr = element->GetCurrentPatternAs(UIA_TextPatternId, IID_IUIAutomationTextPattern,
                                              reinterpret_cast<void **>(&pattern));
    if (FAILED(hr) || pattern == nullptr) return false;
    bool found = false;
    IUIAutomationTextRangeArray *selection = nullptr;
    hr = pattern->GetSelection(&selection);
    if (SUCCEEDED(hr) && selection != nullptr) {
        int count = 0;
        selection->get_Length(&count);
        for (int index = 0; index < count && !found; ++index) {
            IUIAutomationTextRange *range = nullptr;
            if (SUCCEEDED(selection->GetElement(index, &range)) && range != nullptr) {
                SAFEARRAY *rects = nullptr;
                if (SUCCEEDED(range->GetBoundingRectangles(&rects)) && rects != nullptr) {
                    double *data = nullptr;
                    if (SUCCEEDED(SafeArrayAccessData(rects, reinterpret_cast<void **>(&data))) && data != nullptr) {
                        long lower = 0;
                        long upper = -1;
                        if (SUCCEEDED(SafeArrayGetLBound(rects, 1, &lower))
                            && SUCCEEDED(SafeArrayGetUBound(rects, 1, &upper))) {
                            for (long i = lower; i + 3 <= upper; i += 4) {
                                const double left = data[i];
                                const double top = data[i + 1];
                                const double width = data[i + 2];
                                const double height = data[i + 3];
                                if (!std::isfinite(left) || !std::isfinite(top) || !std::isfinite(width)
                                    || !std::isfinite(height) || height <= 0.5 || width < -0.5
                                    || std::fabs(left) > 100000.0 || std::fabs(top) > 100000.0) {
                                    continue;
                                }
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
                        SafeArrayUnaccessData(rects);
                    }
                    SafeArrayDestroy(rects);
                }
                range->Release();
            }
        }
        selection->Release();
    }
    pattern->Release();
    return found;
}

bool getUiaCaretRect(RECT &out) {
    if (gUia == nullptr) {
        if (FAILED(CoCreateInstance(CLSID_CUIAutomation, nullptr, CLSCTX_INPROC_SERVER,
                                    IID_IUIAutomation, reinterpret_cast<void **>(&gUia)))
            || gUia == nullptr) {
            return false;
        }
    }
    IUIAutomationElement *focused = nullptr;
    if (FAILED(gUia->GetFocusedElement(&focused)) || focused == nullptr) return false;
    const bool found = rectFromUiaTextPattern(focused, out);
    focused->Release();
    return found;
}

CaretAnchor caretAnchorPoint() {
    const HWND foreground = GetForegroundWindow();
    if (foreground != nullptr) {
        DWORD processId = 0;
        const DWORD threadId = GetWindowThreadProcessId(foreground, &processId);
        GUITHREADINFO info{};
        info.cbSize = sizeof(info);
        if (threadId != 0 && GetGUIThreadInfo(threadId, &info) && info.hwndCaret != nullptr
            && (info.rcCaret.right > info.rcCaret.left || info.rcCaret.bottom > info.rcCaret.top)) {
            POINT bottom{info.rcCaret.left, info.rcCaret.bottom};
            POINT top{info.rcCaret.left, info.rcCaret.top};
            if (ClientToScreen(info.hwndCaret, &bottom)) {
                if (!ClientToScreen(info.hwndCaret, &top)) top.y = bottom.y;
                CaretAnchor anchor;
                anchor.nextLine = bottom;
                anchor.lineTop = top.y;
                anchor.fromCaret = true;
                return anchor;
            }
        }
        if (foreground != gPreviewWindow && foreground != gMicWindow) {
            RECT uiaRect{};
            if (getUiaCaretRect(uiaRect) && uiaRect.bottom > uiaRect.top) {
                CaretAnchor anchor;
                anchor.nextLine = {uiaRect.left, uiaRect.bottom};
                anchor.lineTop = uiaRect.top;
                anchor.fromCaret = true;
                return anchor;
            }
        }
    }
    POINT cursor{};
    GetCursorPos(&cursor);
    CaretAnchor anchor;
    anchor.nextLine = cursor;
    anchor.lineTop = cursor.y;
    anchor.fromCaret = false;
    return anchor;
}

void updatePreviewWindow();

LRESULT CALLBACK previewWindowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_PAINT) {
        PAINTSTRUCT ps{};
        HDC hdc = BeginPaint(window, &ps);
        RECT rc{};
        GetClientRect(window, &rc);
        HBRUSH background = CreateSolidBrush(RGB(28, 28, 32));
        FillRect(hdc, &rc, background);
        DeleteObject(background);
        HFONT mainFont = CreateFontW(-19, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                     OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                                     DEFAULT_PITCH | FF_DONTCARE, L"Microsoft YaHei UI");
        HFONT smallFont = CreateFontW(-14, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                      OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                                      DEFAULT_PITCH | FF_DONTCARE, L"Microsoft YaHei UI");
        SetBkMode(hdc, TRANSPARENT);
        const UINT mainFormat = (gHudPreview ? DT_WORDBREAK : DT_SINGLELINE) | DT_LEFT | DT_NOPREFIX | DT_EDITCONTROL;
        const int contentLeft = 14;
        const int contentRight = static_cast<int>(rc.right) - 14;
        RECT mainCalc{contentLeft, 12, contentRight, 1000};
        HGDIOBJ old = SelectObject(hdc, mainFont);
        DrawTextW(hdc, gHudMain.c_str(), -1, &mainCalc, mainFormat | DT_CALCRECT);
        const int mainHeight = std::max(1, static_cast<int>(mainCalc.bottom - mainCalc.top));
        SetTextColor(hdc, gHudMainColor);
        RECT mainRect{contentLeft, 12, contentRight, 12 + mainHeight + 2};
        DrawTextW(hdc, gHudMain.c_str(), -1, &mainRect, mainFormat);
        int y = 12 + mainHeight + 6;
        SelectObject(hdc, smallFont);
        SetTextColor(hdc, RGB(190, 190, 198));
        if (!gHudTarget.empty()) {
            RECT targetRect{contentLeft, y, contentRight, y + 20};
            DrawTextW(hdc, gHudTarget.c_str(), -1, &targetRect, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            y += 20;
        }
        if (!gHudDetail.empty()) {
            RECT detailRect{contentLeft, y, contentRight, y + 20};
            DrawTextW(hdc, gHudDetail.c_str(), -1, &detailRect, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
        }
        SelectObject(hdc, old);
        DeleteObject(mainFont);
        DeleteObject(smallFont);
        EndPaint(window, &ps);
        return 0;
    }
    if (message == WM_TIMER && wParam == 1) {
        if (IsWindowVisible(window)) updatePreviewWindow();
        return 0;
    }
    if (message == WM_ERASEBKGND) return 1;
    return DefWindowProcW(window, message, wParam, lParam);
}

void updatePreviewWindow() {
    std::string state;
    std::wstring preview;
    std::string triggerMode;
    {
        std::lock_guard<std::mutex> lock(gStateMutex);
        state = gState;
        preview = gPreview;
        triggerMode = gTriggerMode;
    }
    bool show = false;
    bool isPreview = false;
    std::wstring mainText;
    std::wstring detail;
    std::wstring title;
    COLORREF mainColor = RGB(245, 245, 245);
    if (state == "preview" && !preview.empty()) {
            show = true;
            isPreview = true;
            mainText = preview;
            detail = L"Enter 上屏 · Esc 取消";
            title = L"DSH 语音输入 — 预览";
    } else if (state == "recording") {
            show = true;
            mainText = L"● 录音中…";
            detail = triggerMode == "toggle" ? L"再按一次结束 · Esc 取消" : L"松开结束 · Esc 取消";
            title = L"DSH 语音输入 — 录音中";
            mainColor = RGB(255, 190, 180);
    } else if (state == "transcribing") {
            show = true;
            mainText = L"… 识别中";
            detail = L"正在把语音转换为文字…";
            title = L"DSH 语音输入 — 识别中";
            mainColor = RGB(255, 225, 160);
    } else if (state == "preparing" || state == "loading") {
            show = true;
            mainText = L"… 准备中";
            detail = L"正在加载语音模型…";
            title = L"DSH 语音输入 — 准备中";
            mainColor = RGB(210, 220, 255);
    }
    const std::wstring targetTitle = show ? foregroundTargetTitle() : std::wstring();
    const std::wstring targetText = targetTitle.empty() ? std::wstring() : (L"输入到：" + targetTitle);
    if (gPreviewWindow == nullptr) {
        WNDCLASSW previewClass{};
        previewClass.lpfnWndProc = previewWindowProc;
        previewClass.hInstance = GetModuleHandleW(nullptr);
        previewClass.lpszClassName = kPreviewClass;
        previewClass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
        RegisterClassW(&previewClass);
        gPreviewWindow = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                                         kPreviewClass, L"", WS_POPUP, 0, 0, 10, 10,
                                         nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
        if (gPreviewWindow != nullptr) SetTimer(gPreviewWindow, 1, 300, nullptr);
    }
    if (gPreviewWindow == nullptr) return;
    if (!show) {
        if (IsWindowVisible(gPreviewWindow)) ShowWindow(gPreviewWindow, SW_HIDE);
        if (!gHudWindowTitle.empty()) {
            gHudWindowTitle.clear();
            SetWindowTextW(gPreviewWindow, L"");
        }
        return;
    }
    gHudMain = mainText;
    gHudTarget = targetText;
    gHudDetail = detail;
    gHudPreview = isPreview;
    gHudMainColor = mainColor;
    const std::wstring windowTitle = targetText.empty() ? title : (title + L" — " + targetText);
    if (gHudWindowTitle != windowTitle) {
        gHudWindowTitle = windowTitle;
        SetWindowTextW(gPreviewWindow, windowTitle.c_str());
    }
    HDC hdc = GetDC(gPreviewWindow);
    HFONT mainFont = CreateFontW(-19, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                 OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                                 DEFAULT_PITCH | FF_DONTCARE, L"Microsoft YaHei UI");
    HFONT smallFont = CreateFontW(-14, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                  OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                                  DEFAULT_PITCH | FF_DONTCARE, L"Microsoft YaHei UI");
    const UINT mainFormat = (isPreview ? DT_WORDBREAK : DT_SINGLELINE) | DT_LEFT | DT_NOPREFIX | DT_EDITCONTROL;
    HGDIOBJ old = SelectObject(hdc, mainFont);
    RECT measure{0, 0, isPreview ? 432 : 4096, 0};
    DrawTextW(hdc, mainText.c_str(), -1, &measure, mainFormat | DT_CALCRECT);
    const int mainWidth = std::max(1, static_cast<int>(measure.right - measure.left));
    SelectObject(hdc, smallFont);
    RECT targetMeasure{0, 0, 4096, 0};
    DrawTextW(hdc, targetText.c_str(), -1, &targetMeasure, DT_LEFT | DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX);
    RECT detailMeasure{0, 0, 4096, 0};
    DrawTextW(hdc, detail.c_str(), -1, &detailMeasure, DT_LEFT | DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX);
    const int smallWidth = std::max(static_cast<int>(targetMeasure.right - targetMeasure.left), static_cast<int>(detailMeasure.right - detailMeasure.left));
    const int width = isPreview
        ? std::min(480, std::max(260, mainWidth + 28))
        : std::min(520, std::max(240, std::max(mainWidth, smallWidth) + 28));
    SelectObject(hdc, mainFont);
    RECT wrapped{0, 0, width - 28, 0};
    DrawTextW(hdc, mainText.c_str(), -1, &wrapped, mainFormat | DT_CALCRECT);
    const int mainHeight = std::max(1, static_cast<int>(wrapped.bottom - wrapped.top));
    SelectObject(hdc, old);
    DeleteObject(mainFont);
    DeleteObject(smallFont);
    ReleaseDC(gPreviewWindow, hdc);
    int height = 12 + mainHeight + 8;
    if (!targetText.empty() || !detail.empty()) height += 6;
    if (!targetText.empty()) height += 20;
    if (!detail.empty()) height += 20;
    const CaretAnchor anchor = caretAnchorPoint();
    int x = anchor.fromCaret ? anchor.nextLine.x : anchor.nextLine.x + 16;
    int y = anchor.fromCaret ? anchor.nextLine.y : anchor.nextLine.y + 20;
    HMONITOR monitor = MonitorFromPoint(anchor.nextLine, MONITOR_DEFAULTTONEAREST);
    MONITORINFO monitorInfo{};
    monitorInfo.cbSize = sizeof(monitorInfo);
    RECT work{0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)};
    if (monitor != nullptr && GetMonitorInfoW(monitor, &monitorInfo)) work = monitorInfo.rcWork;
    if (x + width > work.right - 8) x = work.right - width - 8;
    if (x < work.left + 8) x = work.left + 8;
    if (anchor.fromCaret) {
        if (y + height > work.bottom - 8) y = anchor.lineTop - height - 4;
    } else if (y + height > work.bottom - 8) {
        y = anchor.nextLine.y - height - 14;
    }
    if (y < work.top + 8) y = work.top + 8;
    if (y + height > work.bottom - 8) y = work.bottom - height - 8;
    SetWindowPos(gPreviewWindow, HWND_TOPMOST, x, y, width, height,
                 SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(gPreviewWindow, nullptr, TRUE);
    UpdateWindow(gPreviewWindow);
}
const wchar_t *kMicWindowClass = L"DshSpeechImeMicFloat";

HICON micWindowIcon() {
    const std::string state = currentState();
    int id = IDI_APP_ICON;
    if (state == "recording") id = IDI_APP_ICON_RECORDING;
    else if (state == "preview") id = IDI_APP_ICON_PREVIEW;
    else if (state == "transcribing" || state == "preparing" || state == "loading") id = IDI_APP_ICON_BUSY;
    return LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(id));
}

void updateMicWindow() {
    if (gMicWindow != nullptr) InvalidateRect(gMicWindow, nullptr, TRUE);
}

constexpr UINT kMenuSettings = 1;
constexpr UINT kMenuToggleMic = 2;
constexpr UINT kMenuOpenConfig = 3;
constexpr UINT kMenuExit = 4;
constexpr UINT kMenuCancel = 10;
constexpr UINT kMenuConfirm = 11;

void toggleMicWindowVisibility() {
    if (gMicWindow == nullptr) return;
    if (IsWindowVisible(gMicWindow) == TRUE) {
        ShowWindow(gMicWindow, SW_HIDE);
    } else {
        ShowWindow(gMicWindow, SW_SHOWNOACTIVATE);
        SetWindowPos(gMicWindow, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        InvalidateRect(gMicWindow, nullptr, TRUE);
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

void showPopupMenu(HWND owner, bool fromFloatingButton) {
    HMENU menu = CreatePopupMenu();
    if (menu == nullptr) return;
    if (fromFloatingButton) {
        const std::string state = currentState();
        if (state == "recording") {
            AppendMenuW(menu, MF_STRING, kMenuCancel, L"取消录音");
            AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
        } else if (state == "preview") {
            AppendMenuW(menu, MF_STRING, kMenuConfirm, L"确认上屏");
            AppendMenuW(menu, MF_STRING, kMenuCancel, L"取消预览");
            AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
        }
    }
    const bool micVisible = gMicWindow != nullptr && IsWindowVisible(gMicWindow) == TRUE;
    AppendMenuW(menu, MF_STRING, kMenuSettings, L"设置...");
    AppendMenuW(menu, MF_STRING, kMenuToggleMic, micVisible ? L"隐藏麦克风悬浮窗" : L"显示麦克风悬浮窗");
    AppendMenuW(menu, MF_STRING, kMenuOpenConfig, L"打开配置目录");
    AppendMenuW(menu, MF_STRING, kMenuExit, L"退出");
    POINT point{};
    GetCursorPos(&point);
    if (!fromFloatingButton) SetForegroundWindow(owner);
    const int choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, owner, nullptr);
    DestroyMenu(menu);
    if (choice != 0) runMenuChoice(choice);
}
LRESULT CALLBACK micWindowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    switch (message) {
    case WM_MOUSEACTIVATE:
        return MA_NOACTIVATE;
    case WM_LBUTTONDOWN: {
        SetCapture(window);
        GetCursorPos(&gMicDragStart);
        RECT rect{};
        GetWindowRect(window, &rect);
        gMicDragWindowStart = {rect.left, rect.top};
        gMicDragging = false;
        return 0;
    }
    case WM_MOUSEMOVE:
        if (GetCapture() == window) {
            POINT point{};
            GetCursorPos(&point);
            const int dx = point.x - gMicDragStart.x;
            const int dy = point.y - gMicDragStart.y;
            if (!gMicDragging && (dx > 4 || dx < -4 || dy > 4 || dy < -4)) gMicDragging = true;
            if (gMicDragging) {
                SetWindowPos(window, HWND_TOPMOST, gMicDragWindowStart.x + dx, gMicDragWindowStart.y + dy, 0, 0,
                             SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        return 0;
    case WM_LBUTTONUP: {
        const bool dragged = gMicDragging;
        if (GetCapture() == window) ReleaseCapture();
        gMicDragging = false;
        if (!dragged) writePipeLine("{\"type\":\"toggle-dictation\"}");
        return 0;
    }
    case WM_RBUTTONUP:
        showPopupMenu(window, true);
        return 0;
    case WM_CAPTURECHANGED:
        gMicDragging = false;
        return 0;
    case WM_PAINT: {
        PAINTSTRUCT ps{};
        HDC hdc = BeginPaint(window, &ps);
        RECT rect{};
        GetClientRect(window, &rect);
        HBRUSH background = CreateSolidBrush(RGB(31, 111, 235));
        FillRect(hdc, &rect, background);
        DeleteObject(background);
        HICON icon = micWindowIcon();
        if (icon != nullptr) DrawIconEx(hdc, 0, 0, icon, rect.right, rect.bottom, 0, nullptr, DI_NORMAL);
        EndPaint(window, &ps);
        return 0;
    }
    case WM_ERASEBKGND:
        return 1;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

void applyMicWindowSize(int size) {
    if (size < kMicSizeMin) size = kMicSizeMin;
    else if (size > kMicSizeMax) size = kMicSizeMax;
    if (gMicWindow == nullptr) {
        gMicWindowSize = size;
        return;
    }
    if (size == gMicWindowSize) return;
    RECT rect{};
    if (GetWindowRect(gMicWindow, &rect) == 0) return;
    const int oldWidth = rect.right - rect.left;
    const int oldHeight = rect.bottom - rect.top;
    const int x = rect.left + (oldWidth - size) / 2;
    const int y = rect.top + (oldHeight - size) / 2;
    gMicWindowSize = size;
    HRGN region = CreateRoundRectRgn(0, 0, size + 1, size + 1, size * 41 / 100, size * 41 / 100);
    if (region != nullptr) SetWindowRgn(gMicWindow, region, TRUE);
    SetWindowPos(gMicWindow, HWND_TOPMOST, x, y, size, size, SWP_NOACTIVATE);
    InvalidateRect(gMicWindow, nullptr, TRUE);
}

void createMicWindow(HINSTANCE instance) {
    WNDCLASSW windowClass{};
    windowClass.lpfnWndProc = micWindowProc;
    windowClass.hInstance = instance;
    windowClass.lpszClassName = kMicWindowClass;
    windowClass.hCursor = LoadCursorW(nullptr, IDC_HAND);
    RegisterClassW(&windowClass);
    RECT workArea{};
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &workArea, 0);
    const int size = gMicWindowSize;
    const int x = workArea.right - size - 24;
    const int y = workArea.bottom - size - 24;
    gMicWindow = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, kMicWindowClass,
                                 L"DSH 语音输入 — 悬浮麦克风", WS_POPUP, x, y, size, size,
                                 nullptr, nullptr, instance, nullptr);
    if (gMicWindow == nullptr) return;
    HRGN region = CreateRoundRectRgn(0, 0, size + 1, size + 1, size * 41 / 100, size * 41 / 100);
    if (region != nullptr) SetWindowRgn(gMicWindow, region, TRUE);
    ShowWindow(gMicWindow, SW_SHOWNOACTIVATE);
}

LRESULT CALLBACK windowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_TIMER && wParam == kHelperWatchdogTimerId) {
        superviseHelper();
        return 0;
    }
    if (message == kCommitMessage) {
        std::wstring *text = reinterpret_cast<std::wstring *>(lParam);
        if (text != nullptr) {
            sendUnicodeText(*text);
            delete text;
        }
        return 0;
    }
    if (message == kMicSizeMessage) {
        applyMicWindowSize(static_cast<int>(wParam));
        return 0;
    }
    if (message == kStateMessage || message == kPreviewMessage) {
        updatePreviewWindow();
        updateMicWindow();
        return 0;
    }
    if (message == kTrayMessage) {
        if (lParam == WM_RBUTTONUP) {
            showPopupMenu(window, false);
        }
        return 0;
    }
    if (message == WM_DESTROY) {
        gRunning = false;
        KillTimer(window, kHelperWatchdogTimerId);
        Shell_NotifyIconW(NIM_DELETE, &gTray);
        if (gPreviewWindow != nullptr) {
            DestroyWindow(gPreviewWindow);
            gPreviewWindow = nullptr;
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

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int) {
    HANDLE singleInstance = CreateMutexW(nullptr, TRUE, L"Local\\DshSpeechImeTray");
    if (singleInstance != nullptr && GetLastError() == ERROR_ALREADY_EXISTS) {
        CloseHandle(singleInstance);
        return 0;
    }
    const bool comInitialized = SUCCEEDED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED));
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
    gWindow = CreateWindowW(windowClass.lpszClassName, L"DSH Speech Input", 0, 0, 0, 0, 0, nullptr, nullptr, instance, nullptr);
    if (gWindow != nullptr) SetTimer(gWindow, kHelperWatchdogTimerId, kHelperWatchdogTickMs, nullptr);

    gTray.cbSize = sizeof(gTray);
    gTray.hWnd = gWindow;
    gTray.uID = 1;
    gTray.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    gTray.uCallbackMessage = kTrayMessage;
    gTray.hIcon = LoadIconW(instance, MAKEINTRESOURCEW(IDI_APP_ICON));
    copyTip(L"DSH 语音输入");
    Shell_NotifyIconW(NIM_ADD, &gTray);

    createMicWindow(instance);
    if (comInitialized) {
        // Warm UIA accessibility once per tray start so Chromium/Electron exposes its text
        // selection range by the time the first recording HUD appears.
        RECT warmup{};
        (void)getUiaCaretRect(warmup);
    }

    gKeyboardHook = SetWindowsHookExW(WH_KEYBOARD_LL, keyboardHook, instance, 0);
    std::thread writer(pipeWriter);
    std::thread reader(pipeReader);
    MSG msg{};
    while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    gRunning = false;
    gQueueReady.notify_all();
    if (gKeyboardHook != nullptr) UnhookWindowsHookEx(gKeyboardHook);
    if (gHelperProcess.hProcess != nullptr) {
        TerminateProcess(gHelperProcess.hProcess, 0);
        CloseHandle(gHelperProcess.hProcess);
    }
    reader.join();
    writer.join();
    if (gUia != nullptr) {
        gUia->Release();
        gUia = nullptr;
    }
    if (comInitialized) CoUninitialize();
    if (singleInstance != nullptr) CloseHandle(singleInstance);
    return 0;
}
