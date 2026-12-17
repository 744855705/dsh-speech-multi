/*
 * WASAPI recorder for the Windows IME helper.
 *
 * Captures the default capture endpoint in shared mode, asking Windows for 16 kHz mono PCM16
 * (AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM does the device-format conversion), and writes a standard
 * RIFF/WAVE file. The Node helper stops it by writing "stop\n" on stdin so the file is always
 * finalized before the process exits.
 */
#define NOMINMAX
#include <windows.h>
#include <shellapi.h>
#include <mmdeviceapi.h>
#include <audioclient.h>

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
    if (position < 8) return;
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

} // namespace

int main() {
    int argc = 0;
    LPWSTR *arguments = CommandLineToArgvW(GetCommandLineW(), &argc);
    std::wstring output;
    for (int i = 1; i + 1 < argc; ++i) {
        if (std::wstring(arguments[i]) == L"--output") {
            output = arguments[i + 1];
            ++i;
        }
    }
    if (arguments != nullptr) LocalFree(arguments);
    if (output.empty()) return fail("usage: wasapi-recorder --output <file.wav>");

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
        hr = enumerator->GetDefaultAudioEndpoint(eCapture, eConsole, &device);
        if (FAILED(hr)) { exitCode = fail("no default capture endpoint"); break; }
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
            if (FAILED(hr)) break;
            if (packet == 0) {
                Sleep(10);
                continue;
            }
            BYTE *data = nullptr;
            UINT32 frames = 0;
            DWORD flags = 0;
            hr = capture->GetBuffer(&data, &frames, &flags, nullptr, nullptr);
            if (FAILED(hr)) break;
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT) {
                std::vector<unsigned char> silence(static_cast<size_t>(frames) * 2, 0);
                std::fwrite(silence.data(), 1, silence.size(), file);
            } else if (data != nullptr && frames > 0) {
                std::fwrite(data, 1, static_cast<size_t>(frames) * 2, file);
            }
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
