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
#include <shellapi.h>

#include <atomic>
#include <cwchar>
#include <cstdio>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace {

constexpr UINT kTrayMessage = WM_APP + 4;
constexpr UINT kStateMessage = WM_APP + 1;
constexpr UINT kCommitMessage = WM_APP + 2;
constexpr UINT kPreviewMessage = WM_APP + 3;
const wchar_t *kPipeName = L"\\\\.\\pipe\\dsh-speech-ime-control";

HWND gWindow = nullptr;
HANDLE gPipe = INVALID_HANDLE_VALUE;
std::mutex gPipeMutex;
std::string gState = "idle";
std::atomic<bool> gRunning{true};
HHOOK gKeyboardHook = nullptr;
bool gHotkeyDown = false;
NOTIFYICONDATAW gTray{};
PROCESS_INFORMATION gHelperProcess{};
std::wstring gConfigDirectory;
std::wstring gPreview;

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

bool writePipeLine(const std::string &line) {
    std::lock_guard<std::mutex> lock(gPipeMutex);
    if (gPipe == INVALID_HANDLE_VALUE) return false;
    const std::string payload = line + "\n";
    DWORD written = 0;
    return WriteFile(gPipe, payload.data(), static_cast<DWORD>(payload.size()), &written, nullptr) != 0;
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
    if (type == "state") {
        gState = jsonString(line, "state");
        std::wstring label = L"DSH 语音输入";
        if (gState == "recording") label += L" — 录音中";
        else if (gState == "transcribing") label += L" — 识别中";
        else if (gState == "preparing" || gState == "loading") label += L" — 准备中";
        else if (gState == "preview") label += L" — 预览";
        updateTooltip(label);
        PostMessageW(gWindow, kStateMessage, 0, 0);
        return;
    }
    if (type == "preview") {
        gPreview = wideFromUtf8(jsonString(line, "text"));
        updateTooltip(L"DSH 语音输入 — " + gPreview.substr(0, 40));
        return;
    }
    if (type == "commit") {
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
        {
            std::lock_guard<std::mutex> lock(gPipeMutex);
            gPipe = pipe;
        }
        writePipeLine("{\"type\":\"hello\"}");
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
        {
            std::lock_guard<std::mutex> lock(gPipeMutex);
            if (gPipe == pipe) gPipe = INVALID_HANDLE_VALUE;
        }
        CloseHandle(pipe);
        if (!gRunning) break;
        Sleep(150);
    }
}

LRESULT CALLBACK keyboardHook(int code, WPARAM wParam, LPARAM lParam) {
    if (code == HC_ACTION) {
        const auto *event = reinterpret_cast<KBDLLHOOKSTRUCT *>(lParam);
        if ((event->flags & LLKHF_INJECTED) == 0) {
            const bool release = wParam == WM_KEYUP || wParam == WM_SYSKEYUP;
            const bool preview = gState == "preview";
            if (preview && (event->vkCode == VK_RETURN || event->vkCode == VK_ESCAPE)) {
                if (!release) sendTrigger(event->vkCode == VK_RETURN ? "confirm" : "cancel");
                return 1;
            }
            if (gState == "recording" && event->vkCode == VK_ESCAPE) {
                if (!release) sendTrigger("cancel");
                return 1;
            }
            if (event->vkCode == VK_SPACE) {
                const bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
                const bool alt = (GetAsyncKeyState(VK_MENU) & 0x8000) != 0;
                if (!release && ctrl && alt && !gHotkeyDown) {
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
    if (CreateProcessW(nullptr, const_cast<wchar_t *>(command.c_str()), nullptr, nullptr, FALSE,
                       CREATE_NO_WINDOW, nullptr, directory.c_str(), &startup, &gHelperProcess) != 0) {
        CloseHandle(gHelperProcess.hThread);
    }
}

LRESULT CALLBACK windowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == kCommitMessage) {
        std::wstring *text = reinterpret_cast<std::wstring *>(lParam);
        if (text != nullptr) {
            sendUnicodeText(*text);
            delete text;
        }
        return 0;
    }
    if (message == kStateMessage) {
        gPreview.clear();
        return 0;
    }
    if (message == kTrayMessage) {
        if (lParam == WM_RBUTTONUP) {
            HMENU menu = CreatePopupMenu();
            AppendMenuW(menu, MF_STRING, 1, L"设置...");
            AppendMenuW(menu, MF_STRING, 2, L"打开配置目录");
            AppendMenuW(menu, MF_STRING, 3, L"退出");
            POINT point{};
            GetCursorPos(&point);
            SetForegroundWindow(window);
            const int choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, window, nullptr);
            DestroyMenu(menu);
            if (choice == 1) {
                const std::wstring script = executableDirectory() + L"\\app\\settings.ps1";
                std::wstring arguments = L"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"" + script + L"\"";
                ShellExecuteW(nullptr, L"open", L"powershell.exe", arguments.c_str(), nullptr, SW_SHOWNORMAL);
            } else if (choice == 2) {
                ShellExecuteW(nullptr, L"open", gConfigDirectory.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
            } else if (choice == 3) {
                DestroyWindow(window);
            }
        }
        return 0;
    }
    if (message == WM_DESTROY) {
        gRunning = false;
        Shell_NotifyIconW(NIM_DELETE, &gTray);
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

} // namespace

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int) {
    const std::wstring directory = executableDirectory();
    gConfigDirectory = configDirectory();
    startHelper(directory);

    WNDCLASSW windowClass{};
    windowClass.lpfnWndProc = windowProc;
    windowClass.hInstance = instance;
    windowClass.lpszClassName = L"DshSpeechImeTray";
    RegisterClassW(&windowClass);
    gWindow = CreateWindowW(windowClass.lpszClassName, L"DSH Speech Input", 0, 0, 0, 0, 0, nullptr, nullptr, instance, nullptr);

    gTray.cbSize = sizeof(gTray);
    gTray.hWnd = gWindow;
    gTray.uID = 1;
    gTray.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    gTray.uCallbackMessage = kTrayMessage;
    gTray.hIcon = LoadIconW(nullptr, IDI_APPLICATION);
    copyTip(L"DSH 语音输入");
    Shell_NotifyIconW(NIM_ADD, &gTray);

    gKeyboardHook = SetWindowsHookExW(WH_KEYBOARD_LL, keyboardHook, instance, 0);
    std::thread reader(pipeReader);
    MSG msg{};
    while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    gRunning = false;
    if (gKeyboardHook != nullptr) UnhookWindowsHookEx(gKeyboardHook);
    if (gHelperProcess.hProcess != nullptr) {
        TerminateProcess(gHelperProcess.hProcess, 0);
        CloseHandle(gHelperProcess.hProcess);
    }
    reader.join();
    if (gPipe != INVALID_HANDLE_VALUE) {
        CloseHandle(gPipe);
    }
    return 0;
}
