/*
 * WASAPI recorder for the Windows IME helper.
 *
 * Captures a capture endpoint in shared mode, asking Windows for 16 kHz mono PCM16
 * (AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM does the device-format conversion), and writes a
 * standard RIFF/WAVE file. The Node helper stops it by writing "stop" + newline on stdin so the
 * file is always finalized before the process exits.
 *
 * Two extra command lines back the shared settings page: --list-devices prints the active capture
 * endpoints as JSON so the user can pick a microphone, and --device <id> opens that endpoint
 * instead of the system default.
 */
#define NOMINMAX
#include <windows.h>
#include <shellapi.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <propidl.h>
#include <propsys.h>
#include <initguid.h>
#include <functiondiscoverykeys_devpkey.h>

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

namespace {

std::atomic<bool> stopRequested{false};

void writeU32(FILE *file, uint32_t value) {
    unsigned char bytes[4] = {
        static_cast<unsigned char>(value & 0xff),
        static_cast<unsigned char>((value >> 8) & 0xff),
        static_cast<unsigned char>((value >> 16) & 0xff),
        static_cast<unsigned char>((value >> 24) & 0xff),
    };
    std::fwrite(bytes, 1, 4, file);
}

void writeU16(FILE *file, uint16_t value) {
    unsigned char bytes[2] = {
        static_cast<unsigned char>(value & 0xff),
        static_cast<unsigned char>((value >> 8) & 0xff),
    };
    std::fwrite(bytes, 1, 2, file);
}

void writeHeader(FILE *file) {
    std::fwrite("RIFF", 1, 4, file);
    writeU32(file, 0);
    std::fwrite("WAVE", 1, 4, file);
    std::fwrite("fmt ", 1, 4, file);
    writeU32(file, 16);
    writeU16(file, 1);       // PCM
    writeU16(file, 1);       // mono
    writeU32(file, 16000);   // sample rate
    writeU32(file, 32000);   // byte rate
    writeU16(file, 2);       // block align
    writeU16(file, 16);      // bits per sample
    std::fwrite("data", 1, 4, file);
    writeU32(file, 0);
}

void finalizeHeader(FILE *file) {
    const long position = std::ftell(file);
    // The data chunk starts at byte 44. A file shorter than the header never got a single packet,
    // and the old "< 8" guard let "position - 44" wrap around into a huge unsigned data size.
    if (position < 44) return;
    const uint32_t dataBytes = static_cast<uint32_t>(position - 44);
    std::fseek(file, 4, SEEK_SET);
    writeU32(file, dataBytes + 36);
    std::fseek(file, 40, SEEK_SET);
    writeU32(file, dataBytes);
    std::fseek(file, position, SEEK_SET);
    std::fflush(file);
}

std::wstring wideArgument(const char *argument) {
    const int size = MultiByteToWideChar(CP_UTF8, 0, argument, -1, nullptr, 0);
    if (size <= 0) return {};
    std::wstring value(static_cast<size_t>(size), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, argument, -1, value.data(), size);
    value.resize(static_cast<size_t>(size - 1));
    return value;
}

std::string utf8FromWide(const std::wstring &value) {
    if (value.empty()) return {};
    const int size = WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()),
                                        nullptr, 0, nullptr, nullptr);
    if (size <= 0) return {};
    std::string out(static_cast<size_t>(size), '\0');
    WideCharToMultiByte(CP_UTF8, 0, value.data(), static_cast<int>(value.size()), out.data(), size,
                        nullptr, nullptr);
    return out;
}

/** Escape one UTF-8 string for a JSON string literal (the device list is parsed by JSON.parse). */
std::string jsonEscape(const std::string &value) {
    std::string out;
    out.reserve(value.size() + 8);
    for (const char raw : value) {
        const unsigned char code = static_cast<unsigned char>(raw);
        switch (code) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\b': out += "\\b"; break;
            case '\f': out += "\\f"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (code < 0x20) {
                    char escaped[8]{};
                    std::snprintf(escaped, sizeof(escaped), "\\u%04x", static_cast<unsigned int>(code));
                    out += escaped;
                } else {
                    out.push_back(raw);
                }
                break;
        }
    }
    return out;
}

void readStdin() {
    char buffer[64];
    const HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    std::string line;
    for (;;) {
        DWORD read = 0;
        if (!ReadFile(input, buffer, sizeof(buffer), &read, nullptr) || read == 0) {
            stopRequested = true;
            return;
        }
        for (DWORD i = 0; i < read; ++i) {
            if (buffer[i] == '\n') {
                if (line.find("stop") != std::string::npos) {
                    stopRequested = true;
                    return;
                }
                line.clear();
            } else {
                line.push_back(buffer[i]);
            }
        }
    }
}

int fail(const char *message) {
    std::fprintf(stderr, "%s\n", message);
    return 1;
}

FILE *openOutput(const std::wstring &path) {
#ifdef _MSC_VER
    return _wfopen(path.c_str(), L"wb");
#else
    // Non-MSVC builds (Wine/MinGW compile checks) do not expose _wfopen; UTF-8 is enough for the
    // temporary path the Node helper hands us, while MSVC keeps the wide-character Win32 path.
    const int size = WideCharToMultiByte(CP_UTF8, 0, path.c_str(), static_cast<int>(path.size()), nullptr, 0, nullptr, nullptr);
    if (size <= 0) return nullptr;
    std::string utf8(static_cast<size_t>(size), '\0');
    WideCharToMultiByte(CP_UTF8, 0, path.c_str(), static_cast<int>(path.size()), utf8.data(), size, nullptr, nullptr);
    return std::fopen(utf8.c_str(), "wb");
#endif
}

/** Friendly name from the endpoint property store; empty when the device does not expose one. */
std::string friendlyName(IMMDevice *device) {
    if (device == nullptr) return {};
    IPropertyStore *store = nullptr;
    if (FAILED(device->OpenPropertyStore(STGM_READ, &store)) || store == nullptr) return {};
    PROPVARIANT value{};   // zero-initialised == PropVariantInit()
    std::string label;
    if (SUCCEEDED(store->GetValue(PKEY_Device_FriendlyName, &value))
        && value.vt == VT_LPWSTR && value.pwszVal != nullptr) {
        label = utf8FromWide(std::wstring(value.pwszVal));
    }
    PropVariantClear(&value);
    store->Release();
    return label;
}

/** Print the active capture endpoints as a JSON array, default endpoint flagged. */
int listDevices() {
    IMMDeviceEnumerator *enumerator = nullptr;
    HRESULT hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                                 IID_PPV_ARGS(&enumerator));
    if (FAILED(hr) || enumerator == nullptr) return fail("cannot create the audio device enumerator");

    std::string defaultId;
    IMMDevice *defaultDevice = nullptr;
    if (SUCCEEDED(enumerator->GetDefaultAudioEndpoint(eCapture, eConsole, &defaultDevice))
        && defaultDevice != nullptr) {
        LPWSTR wideId = nullptr;
        if (SUCCEEDED(defaultDevice->GetId(&wideId)) && wideId != nullptr) {
            defaultId = utf8FromWide(std::wstring(wideId));
            CoTaskMemFree(wideId);
        }
        defaultDevice->Release();
    }

    IMMDeviceCollection *collection = nullptr;
    hr = enumerator->EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE, &collection);
    if (FAILED(hr) || collection == nullptr) {
        enumerator->Release();
        return fail("cannot enumerate the active capture endpoints");
    }
    UINT count = 0;
    if (FAILED(collection->GetCount(&count))) count = 0;

    std::string json = "[";
    for (UINT index = 0; index < count; ++index) {
        IMMDevice *device = nullptr;
        if (FAILED(collection->Item(index, &device)) || device == nullptr) continue;
        std::string id;
        LPWSTR wideId = nullptr;
        if (SUCCEEDED(device->GetId(&wideId)) && wideId != nullptr) {
            id = utf8FromWide(std::wstring(wideId));
            CoTaskMemFree(wideId);
        }
        if (!id.empty()) {
            std::string label = friendlyName(device);
            if (label.empty()) label = "麦克风 " + std::to_string(static_cast<unsigned long long>(index) + 1ULL);
            if (json.size() > 1) json += ",";
            json += "{\"id\":\"" + jsonEscape(id) + "\",\"label\":\"" + jsonEscape(label)
                + "\",\"isDefault\":" + (id == defaultId ? "true" : "false") + "}";
        }
        device->Release();
    }
    collection->Release();
    enumerator->Release();

    json += "]\n";
    std::fwrite(json.data(), 1, json.size(), stdout);
    std::fflush(stdout);
    return 0;
}

} // namespace

int main() {
    int argc = 0;
    LPWSTR *arguments = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (arguments == nullptr) return fail("cannot read the command line");
    std::wstring output;
    std::wstring deviceId;
    bool listRequested = false;
    for (int i = 1; i < argc; ++i) {
        const std::wstring argument(arguments[i]);
        if (argument == L"--output" && i + 1 < argc) {
            output = arguments[++i];
        } else if (argument == L"--device" && i + 1 < argc) {
            deviceId = arguments[++i];
        } else if (argument == L"--list-devices") {
            listRequested = true;
        }
    }
    LocalFree(arguments);

    if (listRequested) {
        const HRESULT initialized = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        const int code = listDevices();
        if (SUCCEEDED(initialized)) CoUninitialize();
        return code;
    }
    if (output.empty()) return fail("usage: wasapi-recorder [--device <id>] --output <file.wav>");

    FILE *file = openOutput(output);
    if (file == nullptr) return fail("cannot open output WAV");
    writeHeader(file);
    std::thread stdinThread(readStdin);
    stdinThread.detach();

    HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(hr)) {
        std::fclose(file);
        return fail("CoInitializeEx failed");
    }

    IMMDeviceEnumerator *enumerator = nullptr;
    IMMDevice *device = nullptr;
    IAudioClient *client = nullptr;
    IAudioCaptureClient *capture = nullptr;
    int exitCode = 0;
    do {
        hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, IID_PPV_ARGS(&enumerator));
        if (FAILED(hr)) { exitCode = fail("CoCreateInstance(MMDeviceEnumerator) failed"); break; }
        if (!deviceId.empty()) {
            hr = enumerator->GetDevice(deviceId.c_str(), &device);
            if (FAILED(hr) || device == nullptr) {
                exitCode = fail("cannot open the capture device requested by --device");
                break;
            }
        } else {
            hr = enumerator->GetDefaultAudioEndpoint(eCapture, eConsole, &device);
            if (FAILED(hr) || device == nullptr) { exitCode = fail("no default capture endpoint"); break; }
        }
        hr = device->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, reinterpret_cast<void **>(&client));
        if (FAILED(hr)) { exitCode = fail("IAudioClient activation failed"); break; }

        WAVEFORMATEX format{};
        format.wFormatTag = WAVE_FORMAT_PCM;
        format.nChannels = 1;
        format.nSamplesPerSec = 16000;
        format.wBitsPerSample = 16;
        format.nBlockAlign = 2;
        format.nAvgBytesPerSec = 32000;
        format.cbSize = 0;
        hr = client->Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &format,
            nullptr);
        if (FAILED(hr)) { exitCode = fail("IAudioClient::Initialize rejected 16 kHz mono PCM16"); break; }
        hr = client->GetService(IID_PPV_ARGS(&capture));
        if (FAILED(hr)) { exitCode = fail("IAudioClient::GetService(IAudioCaptureClient) failed"); break; }
        hr = client->Start();
        if (FAILED(hr)) { exitCode = fail("IAudioClient::Start failed"); break; }

        while (!stopRequested) {
            UINT32 packet = 0;
            hr = capture->GetNextPacketSize(&packet);
            if (FAILED(hr)) { exitCode = fail("IAudioCaptureClient::GetNextPacketSize failed"); break; }
            if (packet == 0) {
                Sleep(10);
                continue;
            }
            BYTE *data = nullptr;
            UINT32 frames = 0;
            DWORD flags = 0;
            hr = capture->GetBuffer(&data, &frames, &flags, nullptr, nullptr);
            if (FAILED(hr)) { exitCode = fail("IAudioCaptureClient::GetBuffer failed"); break; }
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT) {
                std::vector<unsigned char> silence(static_cast<size_t>(frames) * 2, 0);
                std::fwrite(silence.data(), 1, silence.size(), file);
            } else if (data != nullptr && frames > 0) {
                std::fwrite(data, 1, static_cast<size_t>(frames) * 2, file);
            }
            // The Node helper watches the growing WAV for vadAutoStop, so every packet must reach
            // the disk now instead of waiting for the stdio buffer to fill up.
            std::fflush(file);
            capture->ReleaseBuffer(frames);
        }
        stopRequested = true;
        client->Stop();
    } while (false);

    if (capture != nullptr) capture->Release();
    if (client != nullptr) client->Release();
    if (device != nullptr) device->Release();
    if (enumerator != nullptr) enumerator->Release();
    CoUninitialize();
    finalizeHeader(file);
    std::fclose(file);
    return exitCode;
}
