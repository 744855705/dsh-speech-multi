/*
 * Windows TSF text service for the DSH speech input method.
 *
 * The tray helper owns the global hotkey and starts the shared Node IME helper.
 * This COM in-proc service is the text input processor: it mirrors helper state
 * into an ITfComposition (recording/transcribing states and the optional preview)
 * and inserts the final transcript through the focused TSF context. It consumes
 * no keys; the tray low-level hook is the single hotkey source, and the helper
 * marks events sent to the TSF connection that currently owns the focused context.
 */
#define NOMINMAX
#define _WIN32_WINNT 0x0600
#include <windows.h>
#include <msctf.h>
#include <objbase.h>

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <functional>
#include <string>
#include <utility>

namespace {

const wchar_t *kPipeName = L"\\\\.\\pipe\\dsh-speech-ime-control";
const wchar_t *kWindowClass = L"DshSpeechTextServiceWindow";
const wchar_t *kDescription = L"DSH 语音输入";
constexpr LANGID kLanguage = 0x0804; // zh-CN

// Stable identity of this text service and its language profile. Keep these in sync with any
// future installer or uninstaller; they are ours, not values from the Windows SDK.
const GUID kServiceClsid = {0x4f0d7a2b, 0x2c71, 0x4e5a, {0x9b, 0x4c, 0x3a, 0x1f, 0x8e, 0x76, 0x2d, 0x41}};
const GUID kProfileGuid = {0x8a3f1c64, 0x7b90, 0x4d12, {0xa4, 0x1e, 0x5c, 0x9d, 0x63, 0xb2, 0x0f, 0x58}};

// TSF class identifiers (documented coclass identities; linking CLSID_TF_* through Wine's
// import libraries was not portable for the cross-platform compile check).
const CLSID kClsidInputProcessorProfiles = {0x33c53a50, 0xf456, 0x4884, {0xb0, 0x49, 0x85, 0xfd, 0x64, 0x3e, 0xcf, 0xed}};
const CLSID kClsidCategoryMgr = {0xa4b544a1, 0x438d, 0x4b41, {0x93, 0x25, 0x86, 0x95, 0x23, 0xe2, 0xd6, 0xc7}};
const GUID kGuidTfcatTipKeyboard = {0x34745c63, 0xb2f0, 0x4784, {0x8b, 0x67, 0x5e, 0x12, 0xc8, 0x70, 0x1a, 0x31}};
// Category GUIDs that older SDK/Wine header sets do not define. Registering the immersive
// (UWP / modern application) and systray support categories is what makes this text service
// usable in WinUI/UWP hosts and visible in the language bar; keybd category alone is desktop-only.
const GUID kGuidTfcatTipcapImmersiveSupport = {0x13a016df, 0x560b, 0x46cd, {0x94, 0x7a, 0x4c, 0x3a, 0xf1, 0xe0, 0xe3, 0x5d}};
const GUID kGuidTfcatTipcapSystraySupport = {0x25504fb4, 0x7bab, 0x4bc1, {0x9c, 0x69, 0xcf, 0x81, 0x89, 0x0f, 0x0e, 0xf5}};

HINSTANCE gInstance = nullptr;
volatile LONG gObjectCount = 0;

// The tray helper is started on demand when the user switches to this input method
// (Activate), or manually from the Start Menu. Switching away deliberately leaves it
// running so voice input keeps working without re-selecting the input method.
void ensureTrayRunning() {
    HANDLE existing = OpenMutexW(SYNCHRONIZE, FALSE, L"Local\\DshSpeechImeTray");
    if (existing != nullptr) {
        CloseHandle(existing);
        return;
    }
    wchar_t modulePath[MAX_PATH]{};
    if (GetModuleFileNameW(gInstance, modulePath, MAX_PATH) == 0) return;
    std::wstring directory(modulePath);
    const size_t slash = directory.find_last_of(L"\\/");
    if (slash == std::wstring::npos) return;
    directory.resize(slash);
    const std::wstring executable = directory + L"\\dsh-speech-ime-windows.exe";
    if (GetFileAttributesW(executable.c_str()) == INVALID_FILE_ATTRIBUTES) return;
    std::wstring commandLine = L"\"" + executable + L"\"";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    if (CreateProcessW(executable.c_str(), commandLine.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr,
                       directory.c_str(), &startup, &process) == 0) {
        return;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
}

std::wstring wideFromUtf8(const std::string &value) {
    if (value.empty()) return {};
    const int size = MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), nullptr, 0);
    if (size <= 0) return {};
    std::wstring out(static_cast<size_t>(size), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), out.data(), size);
    return out;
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
                const int size = WideCharToMultiByte(CP_UTF8, 0, wide, 1, nullptr, 0, nullptr, nullptr);
                std::string utf8(static_cast<size_t>(size), '\0');
                WideCharToMultiByte(CP_UTF8, 0, wide, 1, utf8.data(), size, nullptr, nullptr);
                out += utf8;
                break;
            }
            default: out.push_back(escaped); break;
        }
    }
    return out;
}

bool jsonBool(const std::string &line, const char *field) {
    return line.find(std::string("\"") + field + "\":true") != std::string::npos;
}

/** One edit session that runs a lambda on the thread that owns the focused context. */
class EditSession final : public ITfEditSession {
public:
    using Body = std::function<HRESULT(ITfContext *, TfEditCookie)>;

    EditSession(ITfContext *context, Body body) : context_(context), body_(std::move(body)) {
        if (context_ != nullptr) context_->AddRef();
    }

    ~EditSession() {
        if (context_ != nullptr) context_->Release();
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (ppv == nullptr) return E_POINTER;
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfEditSession)) {
            *ppv = static_cast<ITfEditSession *>(this);
            AddRef();
            return S_OK;
        }
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&references_));
    }

    ULONG STDMETHODCALLTYPE Release() override {
        const LONG remaining = InterlockedDecrement(&references_);
        if (remaining == 0) delete this;
        return static_cast<ULONG>(remaining);
    }

    HRESULT STDMETHODCALLTYPE DoEditSession(TfEditCookie ec) override {
        return body_ ? body_(context_, ec) : S_OK;
    }

private:
    LONG references_ = 1;
    ITfContext *context_;
    Body body_;
};

class DshTextService final : public ITfTextInputProcessor,
                             public ITfThreadMgrEventSink,
                             public ITfCompositionSink {
public:
    DshTextService() {
        InterlockedIncrement(&gObjectCount);
    }

    ~DshTextService() {
        deactivate();
        InterlockedDecrement(&gObjectCount);
    }

    // IUnknown
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (ppv == nullptr) return E_POINTER;
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfTextInputProcessor)) {
            *ppv = static_cast<ITfTextInputProcessor *>(this);
        } else if (IsEqualIID(riid, IID_ITfThreadMgrEventSink)) {
            *ppv = static_cast<ITfThreadMgrEventSink *>(this);
        } else if (IsEqualIID(riid, IID_ITfCompositionSink)) {
            *ppv = static_cast<ITfCompositionSink *>(this);
        } else {
            return E_NOINTERFACE;
        }
        AddRef();
        return S_OK;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&references_));
    }

    ULONG STDMETHODCALLTYPE Release() override {
        const LONG remaining = InterlockedDecrement(&references_);
        if (remaining == 0) delete this;
        return static_cast<ULONG>(remaining);
    }

    // ITfTextInputProcessor
    HRESULT STDMETHODCALLTYPE Activate(ITfThreadMgr *threadMgr, TfClientId clientId) override {
        if (threadMgr == nullptr) return E_INVALIDARG;
        if (threadMgr_ != nullptr) return S_OK;
        threadMgr_ = threadMgr;
        threadMgr_->AddRef();
        clientId_ = clientId;

        ITfSource *source = nullptr;
        if (SUCCEEDED(threadMgr_->QueryInterface(IID_ITfSource, reinterpret_cast<void **>(&source))) && source != nullptr) {
            source->AdviseSink(IID_ITfThreadMgrEventSink, static_cast<ITfThreadMgrEventSink *>(this), &threadSinkCookie_);
            source->Release();
        }

        WNDCLASSW windowClass{};
        windowClass.lpfnWndProc = &DshTextService::windowProc;
        windowClass.hInstance = gInstance;
        windowClass.lpszClassName = kWindowClass;
        RegisterClassW(&windowClass);
        window_ = CreateWindowExW(0, kWindowClass, L"", WS_POPUP, 0, 0, 0, 0, nullptr, nullptr, gInstance, nullptr);
        if (window_ != nullptr) {
            SetWindowLongPtrW(window_, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(this));
            SetTimer(window_, 1, 100, nullptr);
        }
        ensureTrayRunning();
        refreshFocus();
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE Deactivate() override {
        // Do not stop the tray/helper here: switching away from this input method leaves
        // voice input available until the user explicitly exits it.
        deactivate();
        return S_OK;
    }

    // ITfThreadMgrEventSink
    HRESULT STDMETHODCALLTYPE OnInitDocumentMgr(ITfDocumentMgr *) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnUninitDocumentMgr(ITfDocumentMgr *) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnSetFocus(ITfDocumentMgr *, ITfDocumentMgr *) override {
        refreshFocus();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE OnPushContext(ITfContext *) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnPopContext(ITfContext *) override { return S_OK; }

    // ITfCompositionSink
    HRESULT STDMETHODCALLTYPE OnCompositionTerminated(TfEditCookie, ITfComposition *composition) override {
        if (composition_ != nullptr && composition == composition_) {
            composition_->Release();
            composition_ = nullptr;
        }
        if (compositionContext_ != nullptr) {
            compositionContext_->Release();
            compositionContext_ = nullptr;
        }
        return S_OK;
    }

private:
    static LRESULT CALLBACK windowProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
        if (message == WM_TIMER) {
            auto *self = reinterpret_cast<DshTextService *>(GetWindowLongPtrW(window, GWLP_USERDATA));
            if (self != nullptr) self->pollHelper();
            return 0;
        }
        return DefWindowProcW(window, message, wParam, lParam);
    }

    void deactivate() {
        if (window_ != nullptr) {
            KillTimer(window_, 1);
            DestroyWindow(window_);
            window_ = nullptr;
        }
        cancelComposition();
        if (threadMgr_ != nullptr) {
            if (threadSinkCookie_ != 0) {
                ITfSource *source = nullptr;
                if (SUCCEEDED(threadMgr_->QueryInterface(IID_ITfSource, reinterpret_cast<void **>(&source))) && source != nullptr) {
                    source->UnadviseSink(threadSinkCookie_);
                    source->Release();
                }
                threadSinkCookie_ = 0;
            }
            sendFocus(false);
            threadMgr_->Release();
            threadMgr_ = nullptr;
        }
        clientId_ = 0;
        state_ = "idle";
        closePipe();
    }

    void tryConnect() {
        if (pipe_ != INVALID_HANDLE_VALUE || connecting_) return;
        // Re-entrancy guard: connecting reports focus, which writes a line, which used to call
        // back into tryConnect(). Together with the "never connect from writeLine()" rule below
        // this breaks the tryConnect -> refreshFocus -> sendFocus -> writeLine -> tryConnect cycle.
        connecting_ = true;
        HANDLE pipe = CreateFileW(kPipeName, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr);
        if (pipe != INVALID_HANDLE_VALUE) {
            pipe_ = pipe;
            buffer_.clear();
            // A fresh connection must re-announce the focus state after the hello handshake.
            reportedFocus_ = false;
            writeLine("{\"type\":\"hello\"}");
            refreshFocus();
        }
        connecting_ = false;
    }

    void closePipe() {
        if (pipe_ != INVALID_HANDLE_VALUE) {
            CloseHandle(pipe_);
            pipe_ = INVALID_HANDLE_VALUE;
        }
        buffer_.clear();
        reportedFocus_ = false;
    }

    void writeLine(const std::string &line) {
        // Never connect here: a failed write must not restart the whole focus handshake.
        if (pipe_ == INVALID_HANDLE_VALUE) return;
        const std::string payload = line + "\n";
        DWORD written = 0;
        if (!WriteFile(pipe_, payload.data(), static_cast<DWORD>(payload.size()), &written, nullptr)) {
            closePipe();
        }
    }

    void sendFocus(bool focused) {
        writeLine(std::string("{\"type\":\"tsf-focus\",\"focused\":") + (focused ? "true" : "false") + "}");
    }

    void refreshFocus() {
        bool focused = false;
        if (threadMgr_ != nullptr) {
            ITfDocumentMgr *document = nullptr;
            if (SUCCEEDED(threadMgr_->GetFocus(&document)) && document != nullptr) {
                focused = true;
                document->Release();
            }
        }
        // Thread focus alone is not enough: another app may have the foreground while
        // this thread still retains its focused document. Only claim when this TSF
        // thread also owns the foreground window, otherwise the tray would skip
        // SendInput for a commit this service then never inserts.
        if (focused) {
            HWND foreground = GetForegroundWindow();
            if (foreground == nullptr) {
                focused = false;
            } else {
                DWORD processId = 0;
                focused = GetWindowThreadProcessId(foreground, &processId) == GetCurrentThreadId();
            }
        }
        // A rejected commit suppresses the claim for a while: re-reporting "focused" on the very
        // next 100 ms poll would take the transcript straight back from the tray's SendInput
        // fallback, so the failure would look fixed while the text is still lost.
        if (focused && GetTickCount64() < focusSuppressedUntil_) focused = false;
        if (focused == reportedFocus_) return;
        reportedFocus_ = focused;
        sendFocus(focused);
    }

    bool requestEdit(const EditSession::Body &body) {
        if (threadMgr_ == nullptr) return false;
        ITfDocumentMgr *document = nullptr;
        if (FAILED(threadMgr_->GetFocus(&document)) || document == nullptr) return false;
        ITfContext *context = nullptr;
        const HRESULT contextResult = document->GetTop(&context);
        document->Release();
        if (FAILED(contextResult) || context == nullptr) return false;
        auto *session = new EditSession(context, body);
        HRESULT editResult = E_FAIL;
        const HRESULT requested = context->RequestEditSession(clientId_, session, TF_ES_SYNC | TF_ES_READWRITE, &editResult);
        session->Release();
        context->Release();
        return SUCCEEDED(requested) && SUCCEEDED(editResult);
    }

    HRESULT startComposition(TfEditCookie ec, ITfContext *context, const std::wstring &text) {
        ITfInsertAtSelection *insert = nullptr;
        HRESULT hr = context->QueryInterface(IID_ITfInsertAtSelection, reinterpret_cast<void **>(&insert));
        if (FAILED(hr) || insert == nullptr) return hr;
        ITfRange *range = nullptr;
        hr = insert->InsertTextAtSelection(ec, TF_IAS_QUERYONLY, nullptr, 0, &range);
        insert->Release();
        if (FAILED(hr) || range == nullptr) {
            if (range != nullptr) range->Release();
            return hr;
        }
        ITfContextComposition *contextComposition = nullptr;
        hr = context->QueryInterface(IID_ITfContextComposition, reinterpret_cast<void **>(&contextComposition));
        if (FAILED(hr) || contextComposition == nullptr) {
            range->Release();
            return hr;
        }
        ITfComposition *composition = nullptr;
        hr = contextComposition->StartComposition(ec, range, static_cast<ITfCompositionSink *>(this), &composition);
        contextComposition->Release();
        range->Release();
        if (FAILED(hr) || composition == nullptr) return hr;

        composition_ = composition;
        context->AddRef();
        compositionContext_ = context;

        ITfRange *compositionRange = nullptr;
        hr = composition_->GetRange(&compositionRange);
        if (SUCCEEDED(hr) && compositionRange != nullptr) {
            if (!text.empty()) {
                hr = compositionRange->SetText(ec, 0, text.c_str(), static_cast<LONG>(text.size()));
                if (SUCCEEDED(hr)) compositionRange->Collapse(ec, TF_ANCHOR_END);
            }
            compositionRange->Release();
        }
        return hr;
    }

    // The tray HUD is the single status/preview surface for every input method. Keep an
    // invisible, zero-length composition only as the edit target so commitText still replaces
    // and ends the same composition the host has already accepted.
    void ensureEmptyComposition() {
        if (composition_ != nullptr) return;
        requestEdit([this](ITfContext *context, TfEditCookie ec) -> HRESULT {
            if (composition_ != nullptr) return S_OK;
            return startComposition(ec, context, std::wstring());
        });
    }

    /** Move the caret to the end of the committed text so the next edit starts after it. */
    static void placeCaretAtEnd(TfEditCookie ec, ITfContext *context) {
        if (context == nullptr) return;
        TF_SELECTION selection{};
        ULONG fetched = 0;
        if (SUCCEEDED(context->GetSelection(ec, TF_DEFAULT_SELECTION, 1, &selection, &fetched))
            && fetched == 1 && selection.range != nullptr) {
            if (SUCCEEDED(selection.range->Collapse(ec, TF_ANCHOR_END))) {
                context->SetSelection(ec, 1, &selection);
            }
            selection.range->Release();
        }
    }

    HRESULT insertAtSelection(TfEditCookie ec, ITfContext *context, const std::wstring &text) {
        ITfInsertAtSelection *insert = nullptr;
        HRESULT hr = context->QueryInterface(IID_ITfInsertAtSelection, reinterpret_cast<void **>(&insert));
        if (SUCCEEDED(hr) && insert != nullptr) {
            ITfRange *range = nullptr;
            hr = insert->InsertTextAtSelection(ec, 0, text.c_str(), static_cast<LONG>(text.size()), &range);
            if (range != nullptr) range->Release();
            insert->Release();
            if (SUCCEEDED(hr)) {
                placeCaretAtEnd(ec, context);
                return hr;
            }
        }
        TF_SELECTION selection{};
        ULONG fetched = 0;
        hr = context->GetSelection(ec, TF_DEFAULT_SELECTION, 1, &selection, &fetched);
        if (SUCCEEDED(hr) && fetched == 1 && selection.range != nullptr) {
            hr = selection.range->SetText(ec, 0, text.c_str(), static_cast<LONG>(text.size()));
            if (SUCCEEDED(hr)) {
                selection.range->Collapse(ec, TF_ANCHOR_END);
                context->SetSelection(ec, 1, &selection);
            }
            selection.range->Release();
        }
        return hr;
    }

    void commitText(const std::wstring &text) {
        if (text.empty()) {
            cancelComposition();
            return;
        }
        const bool inserted = requestEdit([this, text](ITfContext *context, TfEditCookie ec) -> HRESULT {
            if (composition_ != nullptr && compositionContext_ == context) {
                HRESULT hr = S_OK;
                ITfRange *range = nullptr;
                if (SUCCEEDED(composition_->GetRange(&range)) && range != nullptr) {
                    hr = range->SetText(ec, 0, text.c_str(), static_cast<LONG>(text.size()));
                    if (SUCCEEDED(hr)) range->Collapse(ec, TF_ANCHOR_END);
                    range->Release();
                }
                ITfComposition *composition = composition_;
                composition_ = nullptr;
                if (compositionContext_ != nullptr) {
                    compositionContext_->Release();
                    compositionContext_ = nullptr;
                }
                const HRESULT ended = composition->EndComposition(ec);
                composition->Release();
                if (FAILED(hr)) return hr;
                if (FAILED(ended)) return ended;
                placeCaretAtEnd(ec, context);
                return S_OK;
            }
            return insertAtSelection(ec, context, text);
        });
        if (!inserted) {
            // The host rejected the edit (read-only field, focus changed between the poll and
            // the commit, the composition was terminated...). Drop the TSF claim so the tray
            // falls back to SendInput instead of silently losing the transcript.
            reportedFocus_ = false;
            focusSuppressedUntil_ = GetTickCount64() + 3000;
            sendFocus(false);
            closePipe();
        }
    }

    void cancelComposition() {
        if (composition_ == nullptr) return;
        requestEdit([this](ITfContext *context, TfEditCookie ec) -> HRESULT {
            if (composition_ == nullptr || compositionContext_ != context) return S_OK;
            ITfRange *range = nullptr;
            if (SUCCEEDED(composition_->GetRange(&range)) && range != nullptr) {
                range->SetText(ec, 0, L"", 0);
                range->Collapse(ec, TF_ANCHOR_END);
                range->Release();
            }
            ITfComposition *composition = composition_;
            composition_ = nullptr;
            if (compositionContext_ != nullptr) {
                compositionContext_->Release();
                compositionContext_ = nullptr;
            }
            const HRESULT hr = composition->EndComposition(ec);
            composition->Release();
            return hr;
        });
    }

    void showState(const std::string &state) {
        if (state == "recording" || state == "transcribing" || state == "loading"
            || state == "preparing" || state == "preview") {
            ensureEmptyComposition();
        } else if (state == "idle") {
            cancelComposition();
        }
    }

    void handleLine(const std::string &line) {
        const std::string type = jsonString(line, "type");
        if (type != "state" && type != "preview" && type != "commit") return;
        // Only the TSF connection that reported the focused context acts on the
        // text-bearing events; the helper sends it with tsfOwner:true.
        if (!jsonBool(line, "tsfOwner")) return;
        if (type == "state") {
            state_ = jsonString(line, "state");
            showState(state_);
        } else if (type == "preview") {
            state_ = "preview";
            ensureEmptyComposition();
        } else if (type == "commit") {
            const bool keepCapture = state_ == "recording" || state_ == "transcribing";
            commitText(wideFromUtf8(jsonString(line, "text")));
            if (keepCapture) {
                // A queued transcript can commit while the next utterance is still in
                // flight; recreate the invisible edit target and keep the state.
                ensureEmptyComposition();
            } else {
                state_ = "idle";
            }
        }
    }

    void pollHelper() {
        if (pipe_ == INVALID_HANDLE_VALUE) tryConnect();
        if (pipe_ == INVALID_HANDLE_VALUE) return;
        refreshFocus();
        DWORD available = 0;
        if (!PeekNamedPipe(pipe_, nullptr, 0, nullptr, &available, nullptr)) {
            closePipe();
            return;
        }
        if (available == 0) return;
        char chunk[4096];
        DWORD want = available < sizeof(chunk) ? available : static_cast<DWORD>(sizeof(chunk));
        DWORD read = 0;
        if (!ReadFile(pipe_, chunk, want, &read, nullptr) || read == 0) {
            closePipe();
            return;
        }
        buffer_.append(chunk, read);
        size_t position = 0;
        while (true) {
            const size_t newline = buffer_.find('\n', position);
            if (newline == std::string::npos) break;
            const std::string line = buffer_.substr(position, newline - position);
            position = newline + 1;
            if (!line.empty()) handleLine(line);
        }
        buffer_.erase(0, position);
    }

    LONG references_ = 1;
    ITfThreadMgr *threadMgr_ = nullptr;
    TfClientId clientId_ = 0;
    DWORD threadSinkCookie_ = 0;
    HWND window_ = nullptr;
    HANDLE pipe_ = INVALID_HANDLE_VALUE;
    std::string buffer_;
    std::string state_ = "idle";
    bool reportedFocus_ = false;
    bool connecting_ = false;
    ULONGLONG focusSuppressedUntil_ = 0;
    ITfComposition *composition_ = nullptr;
    ITfContext *compositionContext_ = nullptr;
};

class DshClassFactory final : public IClassFactory {
public:
    DshClassFactory() {
        InterlockedIncrement(&gObjectCount);
    }

    ~DshClassFactory() {
        InterlockedDecrement(&gObjectCount);
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (ppv == nullptr) return E_POINTER;
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IClassFactory)) {
            *ppv = static_cast<IClassFactory *>(this);
            AddRef();
            return S_OK;
        }
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&references_));
    }

    ULONG STDMETHODCALLTYPE Release() override {
        const LONG remaining = InterlockedDecrement(&references_);
        if (remaining == 0) delete this;
        return static_cast<ULONG>(remaining);
    }

    HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown *outer, REFIID riid, void **ppv) override {
        if (outer != nullptr) return CLASS_E_NOAGGREGATION;
        if (ppv == nullptr) return E_POINTER;
        *ppv = nullptr;
        auto *service = new DshTextService();
        if (service == nullptr) return E_OUTOFMEMORY;
        const HRESULT hr = service->QueryInterface(riid, ppv);
        service->Release();
        return hr;
    }

    HRESULT STDMETHODCALLTYPE LockServer(BOOL) override { return S_OK; }

private:
    LONG references_ = 1;
};

std::wstring guidToString(REFGUID guid) {
    wchar_t buffer[64]{};
    StringFromGUID2(guid, buffer, static_cast<int>(sizeof(buffer) / sizeof(buffer[0])));
    return buffer;
}

HRESULT writeRegistryString(HKEY root, const std::wstring &keyPath, const wchar_t *name, const std::wstring &value) {
    HKEY key = nullptr;
    const LONG created = RegCreateKeyExW(root, keyPath.c_str(), 0, nullptr, 0, KEY_WRITE, nullptr, &key, nullptr);
    if (created != ERROR_SUCCESS) return HRESULT_FROM_WIN32(created);
    const DWORD bytes = static_cast<DWORD>((value.size() + 1) * sizeof(wchar_t));
    const LONG written = RegSetValueExW(key, name, 0, REG_SZ, reinterpret_cast<const BYTE *>(value.c_str()), bytes);
    RegCloseKey(key);
    return written == ERROR_SUCCESS ? S_OK : HRESULT_FROM_WIN32(written);
}

HRESULT registerService() {
    const HRESULT initialized = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    wchar_t modulePath[MAX_PATH]{};
    if (GetModuleFileNameW(gInstance, modulePath, MAX_PATH) == 0) return HRESULT_FROM_WIN32(GetLastError());
    std::wstring profileIcon(modulePath);
    const size_t moduleSlash = profileIcon.find_last_of(L"\\/");
    if (moduleSlash != std::wstring::npos) profileIcon.resize(moduleSlash + 1);
    profileIcon += L"dsh-speech-ime.ico";
    const std::wstring clsid = guidToString(kServiceClsid);
    const std::wstring clsidKey = L"CLSID\\" + clsid;
    HRESULT hr = writeRegistryString(HKEY_CLASSES_ROOT, clsidKey, nullptr, kDescription);
    if (SUCCEEDED(hr)) hr = writeRegistryString(HKEY_CLASSES_ROOT, clsidKey + L"\\InprocServer32", nullptr, modulePath);
    if (SUCCEEDED(hr)) hr = writeRegistryString(HKEY_CLASSES_ROOT, clsidKey + L"\\InprocServer32", L"ThreadingModel", L"Apartment");

    // ITfInputProcessorProfiles::Register tells the input processor registry about the class;
    // the profile manager adds the zh-CN keyboard profile itself.
    ITfInputProcessorProfiles *legacy = nullptr;
    HRESULT legacyResult = E_FAIL;
    if (SUCCEEDED(CoCreateInstance(kClsidInputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_ITfInputProcessorProfiles, reinterpret_cast<void **>(&legacy))) && legacy != nullptr) {
        legacyResult = legacy->Register(kServiceClsid);
        const HRESULT added = legacy->AddLanguageProfile(kServiceClsid, kLanguage, kProfileGuid, kDescription,
                                                          static_cast<ULONG>(wcslen(kDescription)), profileIcon.c_str(), static_cast<ULONG>(profileIcon.size()), 0);
        if (SUCCEEDED(added) || SUCCEEDED(legacyResult)) legacyResult = S_OK;
        legacy->Release();
    }

    HRESULT profileResult = E_FAIL;
    ITfInputProcessorProfileMgr *profiles = nullptr;
    if (SUCCEEDED(CoCreateInstance(kClsidInputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_ITfInputProcessorProfileMgr, reinterpret_cast<void **>(&profiles))) && profiles != nullptr) {
        profileResult = profiles->RegisterProfile(kServiceClsid, kLanguage, kProfileGuid, kDescription,
                                                   static_cast<ULONG>(wcslen(kDescription)), profileIcon.c_str(), static_cast<ULONG>(profileIcon.size()), 0, nullptr, 0, TRUE, 0);
        profiles->Release();
    }
    if (SUCCEEDED(hr) && FAILED(profileResult) && FAILED(legacyResult)) hr = profileResult;
    ITfCategoryMgr *categories = nullptr;
    if (SUCCEEDED(hr) && SUCCEEDED(CoCreateInstance(kClsidCategoryMgr, nullptr, CLSCTX_INPROC_SERVER,
                                                    IID_ITfCategoryMgr, reinterpret_cast<void **>(&categories))) && categories != nullptr) {
        categories->RegisterCategory(kServiceClsid, kGuidTfcatTipKeyboard, kServiceClsid);
        // Immersive support is what lets UWP / WinUI / packaged applications accept this TIP;
        // systray support keeps the language-bar entry visible next to the tray.
        categories->RegisterCategory(kServiceClsid, kGuidTfcatTipcapImmersiveSupport, kServiceClsid);
        categories->RegisterCategory(kServiceClsid, kGuidTfcatTipcapSystraySupport, kServiceClsid);
        categories->Release();
    }
    if (initialized == S_OK || initialized == S_FALSE) CoUninitialize();
    return hr;
}

HRESULT unregisterService() {
    const HRESULT initialized = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    ITfInputProcessorProfileMgr *profiles = nullptr;
    if (SUCCEEDED(CoCreateInstance(kClsidInputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_ITfInputProcessorProfileMgr, reinterpret_cast<void **>(&profiles))) && profiles != nullptr) {
        profiles->UnregisterProfile(kServiceClsid, kLanguage, kProfileGuid, 0);
        profiles->Release();
    }
    ITfInputProcessorProfiles *legacy = nullptr;
    if (SUCCEEDED(CoCreateInstance(kClsidInputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_ITfInputProcessorProfiles, reinterpret_cast<void **>(&legacy))) && legacy != nullptr) {
        legacy->RemoveLanguageProfile(kServiceClsid, kLanguage, kProfileGuid);
        legacy->Unregister(kServiceClsid);
        legacy->Release();
    }
    ITfCategoryMgr *categories = nullptr;
    if (SUCCEEDED(CoCreateInstance(kClsidCategoryMgr, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_ITfCategoryMgr, reinterpret_cast<void **>(&categories))) && categories != nullptr) {
        categories->UnregisterCategory(kServiceClsid, kGuidTfcatTipKeyboard, kServiceClsid);
        categories->UnregisterCategory(kServiceClsid, kGuidTfcatTipcapImmersiveSupport, kServiceClsid);
        categories->UnregisterCategory(kServiceClsid, kGuidTfcatTipcapSystraySupport, kServiceClsid);
        categories->Release();
    }
    const std::wstring clsidKey = L"CLSID\\" + guidToString(kServiceClsid);
    RegDeleteTreeW(HKEY_CLASSES_ROOT, clsidKey.c_str());
    if (initialized == S_OK || initialized == S_FALSE) CoUninitialize();
    return S_OK;
}

} // namespace

BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        gInstance = instance;
        DisableThreadLibraryCalls(instance);
    }
    return TRUE;
}

extern "C" HRESULT STDAPICALLTYPE DllGetClassObject(REFCLSID clsid, REFIID riid, void **ppv) {
    if (ppv == nullptr) return E_POINTER;
    *ppv = nullptr;
    if (!IsEqualCLSID(clsid, kServiceClsid)) return CLASS_E_CLASSNOTAVAILABLE;
    auto *factory = new DshClassFactory();
    if (factory == nullptr) return E_OUTOFMEMORY;
    const HRESULT hr = factory->QueryInterface(riid, ppv);
    factory->Release();
    return hr;
}

extern "C" HRESULT STDAPICALLTYPE DllCanUnloadNow() {
    return gObjectCount == 0 ? S_OK : S_FALSE;
}

extern "C" HRESULT STDAPICALLTYPE DllRegisterServer() {
    return registerService();
}

extern "C" HRESULT STDAPICALLTYPE DllUnregisterServer() {
    return unregisterService();
}
