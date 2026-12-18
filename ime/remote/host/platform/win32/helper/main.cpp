// The Windows helper for the G9N9N remote.
//
// Node cannot call Bluetooth GATT or read the BthPort ETW stream, so a small
// C++/WinRT helper owns those. It speaks the same newline-delimited protocol as
// the macOS helper: stdout carries JSON events, stdin carries `write <hex>` for
// voice and `quit` to stop. Only transport facts come out of here — framing,
// decoding and reconnection stay in the shared TypeScript layers.
//
// Modes:
//   list           consumer HID collections belonging to a G9N9N
//   voice <addr>   ATVV audio + control notifications over GATT
//   keys <addr>    raw key reports from BthPort ETW event 402
//   firmware <addr> the DIS firmware string
//   inject <vk>...  IME-only: SendInput a shortcut/media chord (virtual keys)

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <objbase.h>
#include <setupapi.h>
#include <hidsdi.h>
#include <hidpi.h>
#include <evntrace.h>
#include <tdh.h>

#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Devices.Bluetooth.h>
#include <winrt/Windows.Devices.Bluetooth.GenericAttributeProfile.h>
#include <winrt/Windows.Devices.Enumeration.h>
#include <winrt/Windows.Storage.Streams.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwctype>
#include <iostream>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "setupapi.lib")
#pragma comment(lib, "hid.lib")
#pragma comment(lib, "tdh.lib")
#pragma comment(lib, "windowsapp.lib")

using namespace winrt::Windows::Devices::Bluetooth;
using namespace winrt::Windows::Devices::Bluetooth::GenericAttributeProfile;
using namespace winrt::Windows::Storage::Streams;

namespace {

constexpr wchar_t kEtwProvider[] = L"BthPort";
const GUID kEtwProviderGuid = {0x8a1f9517, 0x3a8c, 0x4a9e,
                               {0xa0, 0x18, 0x4f, 0x17, 0xa2, 0x00, 0xf2, 0x77}};
const GUID kHidInterfaceGuid = {0x4d1e55b2, 0xf16f, 0x11cf,
                                {0x88, 0xcb, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30}};

constexpr winrt::guid kAtvvService{0xab5e0001, 0x5a21, 0x4f05,
                                   {0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64}};
constexpr winrt::guid kAtvvTransmit{0xab5e0002, 0x5a21, 0x4f05,
                                    {0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64}};
constexpr winrt::guid kAtvvAudio{0xab5e0003, 0x5a21, 0x4f05,
                                 {0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64}};
constexpr winrt::guid kAtvvControl{0xab5e0004, 0x5a21, 0x4f05,
                                   {0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64}};
constexpr winrt::guid kDeviceInformation{0x0000180a, 0x0000, 0x1000,
                                         {0x80, 0x00, 0x00, 0x80, 0x5f, 0x9b, 0x34, 0xfb}};

std::mutex gOutputMutex;
std::chrono::steady_clock::time_point const gProcessStart = std::chrono::steady_clock::now();
std::atomic<bool> gBindActive{false};
std::atomic<uint16_t> gBindWriteHandle{0};
std::atomic<uint16_t> gBindHandle{0};
std::atomic<uint16_t> gEtwSelectedHandle{0};
std::string gEtwError;

bool startEtw(std::string const& addressText, wchar_t const* role);
void stopEtw();
std::string readFirmwareValue(BluetoothLEDevice const& device);

long elapsedMs() {
    return static_cast<long>(std::chrono::duration_cast<std::chrono::milliseconds>(
                                 std::chrono::steady_clock::now() - gProcessStart)
                                 .count());
}

void emit(std::string const& line) {
    std::lock_guard<std::mutex> lock(gOutputMutex);
    std::cout << line << '\n' << std::flush;
}

void emitError(std::string const& reason) {
    emit("{\"event\":\"error\",\"reason\":\"" + [&] {
        std::string out;
        for (char ch : reason) {
            switch (ch) {
                case '"': out += "\\\""; break;
                case '\\': out += "\\\\"; break;
                case '\n': out += "\\n"; break;
                case '\r': out += "\\r"; break;
                case '\t': out += "\\t"; break;
                default:
                    if (static_cast<unsigned char>(ch) < 0x20) out += ' ';
                    else out += ch;
            }
        }
        return out;
    }() + "\"}");
}

std::string jsonEscape(std::string const& value) {
    std::string out;
    for (char ch : value) {
        switch (ch) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (static_cast<unsigned char>(ch) < 0x20) out += ' ';
                else out += ch;
        }
    }
    return out;
}

std::string quote(std::string const& value) { return "\"" + jsonEscape(value) + "\""; }

std::string hexOf(std::vector<uint8_t> const& bytes) {
    static const char* digits = "0123456789abcdef";
    std::string out;
    out.reserve(bytes.size() * 2);
    for (uint8_t byte : bytes) {
        out.push_back(digits[byte >> 4]);
        out.push_back(digits[byte & 15]);
    }
    return out;
}

std::string lowerAscii(std::string text) {
    for (char& c : text) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    return text;
}

bool isHex(char c) {
    return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}

bool parseHex(std::string const& text, std::vector<uint8_t>& out) {
    out.clear();
    if (text.size() % 2 != 0) return false;
    for (size_t i = 0; i < text.size(); i += 2) {
        char a = text[i], b = text[i + 1];
        if (!isHex(a) || !isHex(b)) return false;
        auto nibble = [](char c) -> int {
            if (c >= '0' && c <= '9') return c - '0';
            if (c >= 'a' && c <= 'f') return c - 'a' + 10;
            return c - 'A' + 10;
        };
        out.push_back(static_cast<uint8_t>((nibble(a) << 4) | nibble(b)));
    }
    return true;
}

std::string toUtf8(std::wstring const& wide) {
    if (wide.empty()) return {};
    int n = WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), nullptr, 0,
                                nullptr, nullptr);
    if (n <= 0) return {};
    std::string out(static_cast<size_t>(n), '\0');
    WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), out.data(), n, nullptr,
                        nullptr);
    return out;
}

std::string toUtf8(winrt::hstring const& text) { return toUtf8(std::wstring(text.c_str())); }

std::wstring toWide(std::string const& text) {
    if (text.empty()) return {};
    int n = MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0);
    if (n <= 0) return {};
    std::wstring out(static_cast<size_t>(n), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), out.data(), n);
    return out;
}

uint64_t parseAddress(std::string text) {
    std::string hex;
    for (char c : text)
        if (c != ':' && c != '-') hex.push_back(c);
    if (hex.size() != 12) throw std::runtime_error("invalid Bluetooth address");
    for (char c : hex)
        if (!isHex(c)) throw std::runtime_error("invalid Bluetooth address");
    return std::stoull(hex, nullptr, 16);
}

std::string formatAddress(uint64_t value) {
    char buf[18];
    std::snprintf(buf, sizeof(buf), "%02X:%02X:%02X:%02X:%02X:%02X",
                  static_cast<unsigned>((value >> 40) & 0xFF),
                  static_cast<unsigned>((value >> 32) & 0xFF),
                  static_cast<unsigned>((value >> 24) & 0xFF),
                  static_cast<unsigned>((value >> 16) & 0xFF),
                  static_cast<unsigned>((value >> 8) & 0xFF),
                  static_cast<unsigned>(value & 0xFF));
    return buf;
}

uint16_t u16le(uint8_t const* p) {
    return static_cast<uint16_t>(p[0] | (static_cast<uint16_t>(p[1]) << 8));
}

std::vector<uint8_t> bufferBytes(IBuffer const& buffer) {
    DataReader reader = DataReader::FromBuffer(buffer);
    std::vector<uint8_t> bytes(reader.UnconsumedBufferLength());
    if (!bytes.empty()) reader.ReadBytes(bytes);
    return bytes;
}

bool sameUuid(winrt::guid const& a, winrt::guid const& b) {
    return std::memcmp(&a, &b, sizeof(GUID)) == 0;
}

struct HidInterface {
    std::wstring path;
    std::string address;
    unsigned usagePage = 0;
    unsigned usage = 0;
    unsigned inputLength = 0;
    std::string name;
};

/** Pull the Bluetooth address out of a Windows HID interface path. */
std::string addressFromHidPath(std::string path) {
    path = lowerAscii(path);
    size_t at = path.find("_rev&");
    if (at == std::string::npos) return {};
    at += 5;  // past "_rev&"
    at = path.find('_', at);
    if (at == std::string::npos || at + 13 > path.size()) return {};
    std::string hex = path.substr(at + 1, 12);
    for (char c : hex)
        if (!isHex(c)) return {};
    uint64_t value = std::stoull(hex, nullptr, 16);
    return formatAddress(value);
}

std::vector<HidInterface> enumerateHidInterfaces() {
    std::vector<HidInterface> found;
    HDEVINFO set = SetupDiGetClassDevsW(&kHidInterfaceGuid, nullptr, nullptr,
                                        DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (set == INVALID_HANDLE_VALUE) return found;
    for (DWORD index = 0;; ++index) {
        SP_DEVICE_INTERFACE_DATA data{};
        data.cbSize = sizeof(data);
        if (!SetupDiEnumDeviceInterfaces(set, nullptr, &kHidInterfaceGuid, index, &data)) break;
        DWORD needed = 0;
        SetupDiGetDeviceInterfaceDetailW(set, &data, nullptr, 0, &needed, nullptr);
        if (needed == 0) continue;
        std::vector<BYTE> detailBuffer(needed);
        auto* detail = reinterpret_cast<PSP_DEVICE_INTERFACE_DETAIL_DATA_W>(detailBuffer.data());
        detail->cbSize = sizeof(SP_DEVICE_INTERFACE_DETAIL_DATA_W);
        if (!SetupDiGetDeviceInterfaceDetailW(set, &data, detail, needed, nullptr, nullptr)) continue;
        std::wstring path = detail->DevicePath;
        std::string lowerPath = lowerAscii(toUtf8(path));
        if (lowerPath.find("18d1") == std::string::npos ||
            lowerPath.find("pid&9450") == std::string::npos)
            continue;
        std::string address = addressFromHidPath(lowerPath);
        if (address.empty()) continue;
        HANDLE handle = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                    nullptr, OPEN_EXISTING, 0, nullptr);
        if (handle == INVALID_HANDLE_VALUE) continue;
        HIDP_CAPS caps{};
        PHIDP_PREPARSED_DATA preparsed = nullptr;
        bool haveCaps = false;
        if (HidD_GetPreparsedData(handle, &preparsed)) {
            if (HidP_GetCaps(preparsed, &caps) >= 0) haveCaps = true;
            HidD_FreePreparsedData(preparsed);
        }
        if (haveCaps && caps.UsagePage == 0x000C && caps.Usage == 0x0001) {
            wchar_t product[256] = {};
            std::string name;
            if (HidD_GetProductString(handle, product, sizeof(product)))
                name = toUtf8(std::wstring(product));
            HidInterface item;
            item.path = path;
            item.address = address;
            item.usagePage = caps.UsagePage;
            item.usage = caps.Usage;
            item.inputLength = caps.InputReportByteLength;
            item.name = name;
            found.push_back(std::move(item));
        }
        CloseHandle(handle);
    }
    SetupDiDestroyDeviceInfoList(set);
    return found;
}

int runList() {
    auto found = enumerateHidInterfaces();
    for (auto const& item : found) {
        emit("{\"event\":\"candidate\",\"address\":" + quote(item.address) +
             ",\"path\":" + quote(toUtf8(item.path)) +
             ",\"name\":" + quote(item.name) +
             ",\"usagePage\":" + std::to_string(item.usagePage) +
             ",\"usage\":" + std::to_string(item.usage) +
             ",\"inputLength\":" + std::to_string(item.inputLength) + "}");
    }
    emit("{\"event\":\"listed\"}");
    return 0;
}

/* ── Voice over WinRT GATT ─────────────────────────────────────────────── */

int runVoice(std::string const& addressText) {
    try {
        winrt::init_apartment();
        BluetoothLEDevice device =
            BluetoothLEDevice::FromBluetoothAddressAsync(parseAddress(addressText)).get();
        if (!device) {
            emitError("the Windows Bluetooth device could not be opened");
            return 1;
        }
        auto services = device.GetGattServicesForUuidAsync(kAtvvService, BluetoothCacheMode::Uncached).get();
        if (services.Status() != GattCommunicationStatus::Success || services.Services().Size() == 0) {
            emitError("the remote's ATVV service is not present; wake the remote and retry");
            return 2;
        }
        auto service = services.Services().GetAt(0);
        auto chars = service.GetCharacteristicsAsync(BluetoothCacheMode::Uncached).get();
        if (chars.Status() != GattCommunicationStatus::Success) {
            emitError("the ATVV characteristics could not be read");
            return 3;
        }
        GattCharacteristic transmit{nullptr}, audio{nullptr}, control{nullptr};
        for (auto const& c : chars.Characteristics()) {
            if (sameUuid(c.Uuid(), kAtvvTransmit)) transmit = c;
            if (sameUuid(c.Uuid(), kAtvvAudio)) audio = c;
            if (sameUuid(c.Uuid(), kAtvvControl)) control = c;
        }
        if (!transmit || !audio || !control) {
            emitError("the ATVV endpoints are incomplete");
            return 4;
        }

        auto subscribe = [](GattCharacteristic const& c) -> bool {
            auto props = static_cast<unsigned>(c.CharacteristicProperties());
            GattClientCharacteristicConfigurationDescriptorValue value{
                GattClientCharacteristicConfigurationDescriptorValue::None};
            if (props & static_cast<unsigned>(GattCharacteristicProperties::Notify))
                value = GattClientCharacteristicConfigurationDescriptorValue::Notify;
            else if (props & static_cast<unsigned>(GattCharacteristicProperties::Indicate))
                value = GattClientCharacteristicConfigurationDescriptorValue::Indicate;
            else
                return false;
            return c.WriteClientCharacteristicConfigurationDescriptorAsync(value).get() ==
                   GattCommunicationStatus::Success;
        };

        auto onAudio = [](GattCharacteristic const&, GattValueChangedEventArgs const& args) {
            try {
                auto bytes = bufferBytes(args.CharacteristicValue());
                emit("{\"event\":\"frame\",\"data\":\"" + hexOf(bytes) + "\",\"channel\":\"audio\"}");
            } catch (...) {
            }
        };
        auto onControl = [](GattCharacteristic const&, GattValueChangedEventArgs const& args) {
            try {
                auto bytes = bufferBytes(args.CharacteristicValue());
                emit("{\"event\":\"frame\",\"data\":\"" + hexOf(bytes) +
                     "\",\"channel\":\"control\"}");
            } catch (...) {
            }
        };

        // Start the trace and send one harmless GET_CAPS command on this GATT
        // link. A Write Without Response always leaves the stack (unlike cached
        // discovery, reads or a repeated CCCD subscription), so observing this
        // exact ATT Write Command in ETW proves which HCI connection handle is
        // the selected physical remote's. Its control response arrives before
        // the notification handlers are subscribed and so is not delivered.
        bool bindKeys = false;
        // WinRT's AttributeHandle here is the characteristic declaration; the
        // ATT Write Command carries the value attribute, which follows it.
        gBindWriteHandle.store(static_cast<uint16_t>(transmit.AttributeHandle() + 1));
        if (std::getenv("G9N9N_WIN32_DEBUG") != nullptr) {
            emit("{\"event\":\"log\",\"message\":\"bind-handle@" +
                 std::to_string(gBindWriteHandle.load()) + "\"}");
        }
        gBindHandle.store(0);
        gBindActive.store(true);
            bindKeys = startEtw(addressText, L"Voice");
        if (!bindKeys) {
            gBindActive.store(false);
            emit("{\"event\":\"log\",\"message\":\"" +
                 jsonEscape(gEtwError.empty() ? "the Bluetooth key trace could not start"
                                               : gEtwError) +
                 "\"}");
        } else {
            if (std::getenv("G9N9N_WIN32_DEBUG") != nullptr) {
                emit("{\"event\":\"log\",\"message\":\"etw-started@" +
                     std::to_string(elapsedMs()) + "\"}");
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(300));
            DataWriter preflight;
            preflight.WriteBytes(std::vector<uint8_t>{0x0a, 0x01, 0x00, 0x00, 0x03, 0x03});
            auto preflightStatus = transmit
                                       .WriteValueAsync(preflight.DetachBuffer(),
                                                        GattWriteOption::WriteWithoutResponse)
                                       .get();
            if (std::getenv("G9N9N_WIN32_DEBUG") != nullptr) {
                emit("{\"event\":\"log\",\"message\":\"preflight@" +
                     std::to_string(elapsedMs()) + " status=" +
                     std::to_string(static_cast<int>(preflightStatus)) + "\"}");
            }
            // Give the preflight capability response time to arrive while the
            // control notification is not yet subscribed by this process. The
            // trace callback may deliver the bind event a little later; that is
            // fine, the waiter resolves whenever the handle appears.
            std::this_thread::sleep_for(std::chrono::milliseconds(300));
        }
        auto audioToken = audio.ValueChanged(onAudio);
        auto controlToken = control.ValueChanged(onControl);
        if (!subscribe(audio) || !subscribe(control)) {
            if (bindKeys) stopEtw();
            emitError("the ATVV indications could not be enabled; press the key again or wake the remote");
            return 5;
        }

        emit("{\"event\":\"ready\"}");

        // A disconnect after ready is an ordinary end. Watch the device state
        // without touching the characteristics again: polling data was the old
        // defect, checking whether the link still exists is not.
        std::atomic<bool> running{true};
        std::thread watcher([device, &running, bindKeys]() mutable {
            winrt::init_apartment(winrt::apartment_type::multi_threaded);
            while (running.load()) {
                std::this_thread::sleep_for(std::chrono::milliseconds(1000));
                if (!running.load()) break;
                try {
                    if (device.ConnectionStatus() != BluetoothConnectionStatus::Connected) {
                        emit("{\"event\":\"ended\",\"reason\":\"the remote disconnected\"}");
                        if (bindKeys) stopEtw();
                        std::_Exit(0);
                    }
                } catch (...) {
                }
            }
        });
        watcher.detach();

        std::string line;
        while (std::getline(std::cin, line)) {
            if (line == "quit") break;
            if (line.rfind("write ", 0) != 0) continue;
            std::vector<uint8_t> payload;
            if (!parseHex(line.substr(6), payload)) continue;
            try {
                DataWriter writer;
                writer.WriteBytes(payload);
                auto status = transmit
                                  .WriteValueAsync(writer.DetachBuffer(),
                                                   GattWriteOption::WriteWithoutResponse)
                                  .get();
                if (status != GattCommunicationStatus::Success) {
                    emit("{\"event\":\"ended\",\"reason\":\"the ATVV write was refused\"}");
                    break;
                }
            } catch (winrt::hresult_error const&) {
                emit("{\"event\":\"ended\",\"reason\":\"the ATVV write failed\"}");
                break;
            }
        }
        running.store(false);
        if (bindKeys) stopEtw();
        (void)audioToken;
        (void)controlToken;
        std::_Exit(0);
    } catch (winrt::hresult_error const& error) {
        stopEtw();
        emitError("Bluetooth GATT failed: " + toUtf8(error.message()));
        return 1;
    } catch (std::exception const& error) {
        stopEtw();
        emitError(error.what());
        return 1;
    }
}

/* ── Keys over BthPort ETW ─────────────────────────────────────────────── */

std::atomic<bool> gEtwStopping{false};
std::wstring gEtwSessionName;
GUID gEtwGuid{};
std::vector<BYTE> gEtwProperties;
TRACEHANDLE gEtwSession{};
TRACEHANDLE gEtwTrace{};

std::vector<uint8_t> etwProperty(PEVENT_RECORD record, LPCWSTR name) {
    PROPERTY_DATA_DESCRIPTOR descriptor{};
    descriptor.PropertyName = reinterpret_cast<ULONGLONG>(name);
    descriptor.ArrayIndex = 0xFFFFFFFF;
    ULONG size = 0;
    if (TdhGetPropertySize(record, 0, nullptr, 1, &descriptor, &size) != 0 || size == 0 ||
        size > 65536)
        return {};
    std::vector<uint8_t> out(size);
    if (TdhGetProperty(record, 0, nullptr, 1, &descriptor, size, out.data()) != 0) return {};
    return out;
}

void stopEtw() {
    static std::atomic<bool> stopped{false};
    if (stopped.exchange(true)) return;
    gEtwStopping.store(true);
    if (gEtwSession != 0 && !gEtwProperties.empty()) {
        ControlTraceW(gEtwSession, gEtwSessionName.c_str(),
                      reinterpret_cast<PEVENT_TRACE_PROPERTIES>(gEtwProperties.data()),
                      EVENT_TRACE_CONTROL_STOP);
    }
}

bool readAcl(std::vector<uint8_t> const& packet, uint16_t& connection,
             std::vector<uint8_t>& att) {
    if (packet.size() < 8) return false;
    uint16_t header = u16le(packet.data());
    connection = static_cast<uint16_t>(header & 0x0FFF);
    if (connection > 0x0EFF || (header & 0xD000) != 0) return false;
    int aclLength = u16le(packet.data() + 2);
    int l2capLength = u16le(packet.data() + 4);
    if (aclLength != l2capLength + 4) return false;
    if (u16le(packet.data() + 6) != 4) return false;
    size_t available = packet.size() - 8;
    size_t take = std::min<size_t>(static_cast<size_t>(l2capLength), available);
    att.assign(packet.begin() + 8, packet.begin() + 8 + take);
    return !att.empty();
}

void onEtwEvent(PEVENT_RECORD record) {
    if (record == nullptr) return;
    const auto& header = record->EventHeader;
    if (header.ProviderId != kEtwProviderGuid || header.EventDescriptor.Id != 402) return;
    if (std::getenv("G9N9N_WIN32_DEBUG") != nullptr) {
        // Counted only while diagnosing binding; normal runs print no ETW notes.
        static std::atomic<int> debugEvents{0};
        int number = ++debugEvents;
        if (number <= 12) {
            emit("{\"event\":\"log\",\"message\":\"etw402@" + std::to_string(elapsedMs()) +
                 " n=" + std::to_string(number) + "\"}");
        }
    }
    auto kindValue = etwProperty(record, L"BIP_Type");
    auto packet = etwProperty(record, L"BIP_Data");
    if (kindValue.size() != 1 || packet.empty()) return;
    uint8_t kind = kindValue[0];
    uint16_t connection = 0;
    std::vector<uint8_t> att;
    if (!readAcl(packet, connection, att)) return;
    if (kind == 4) {
        if (std::getenv("G9N9N_WIN32_DEBUG") != nullptr) {
            emit("{\"event\":\"log\",\"message\":\"sent@" + std::to_string(elapsedMs()) + " " +
                 hexOf(att) + "\"}");
        }
        static const uint8_t kCaps[6] = {0x0a, 0x01, 0x00, 0x00, 0x03, 0x03};
        if (gBindActive.load() && att.size() == 9 && (att[0] == 0x52 || att[0] == 0x12) &&
            u16le(att.data() + 1) == gBindWriteHandle.load() &&
            std::equal(std::begin(kCaps), std::end(kCaps), att.begin() + 3)) {
            uint16_t zero = 0;
            if (gBindHandle.compare_exchange_strong(zero, connection)) {
                gBindActive.store(false);
                emit("{\"event\":\"bound\",\"handle\":" + std::to_string(connection) + "}");
            }
        }
        return;
    }
    if (kind != 3) return;
    if (gEtwSelectedHandle.load() != 0 && connection != gEtwSelectedHandle.load()) return;
    if (att.size() < 3) return;
    if (att[0] != 0x1B && att[0] != 0x1D) return;
    uint16_t attribute = u16le(att.data() + 1);
    if (attribute != 0x0029 && attribute != 0x0046) return;
    std::vector<uint8_t> report(att.begin() + 3, att.end());
    // The 26.2/A0 batch's HID notification is an eight-byte index snapshot:
    // [index, 0, 0, 0, 0, 0, 0, 0]. It is the only batch sent down this ETW
    // path; an ordinary 3-byte HID report from the other remote is ignored.
    if (report.size() != 8) return;
    if (report[0] > 17) return;
    for (size_t i = 1; i < report.size(); ++i)
        if (report[i] != 0) return;
    emit("{\"event\":\"report\",\"data\":\"" + hexOf(report) + "\",\"channel\":\"etw\"}");
}

std::string readFirmwareValue(BluetoothLEDevice const& device) {
    try {
        auto services = device
                            .GetGattServicesForUuidAsync(kDeviceInformation,
                                                        BluetoothCacheMode::Uncached)
                            .get();
        if (services.Status() != GattCommunicationStatus::Success ||
            services.Services().Size() == 0)
            return {};
        auto chars = services.Services()
                         .GetAt(0)
                         .GetCharacteristicsAsync(BluetoothCacheMode::Uncached)
                         .get();
        if (chars.Status() != GattCommunicationStatus::Success) return {};
        for (auto const& c : chars.Characteristics()) {
            if (c.Uuid().Data1 != 0x2a26) continue;
            auto read = c.ReadValueAsync(BluetoothCacheMode::Uncached).get();
            if (read.Status() != GattCommunicationStatus::Success) return {};
            auto bytes = bufferBytes(read.Value());
            std::string value(bytes.begin(), bytes.end());
            while (!value.empty() &&
                   (value.back() == '\0' || value.back() == '\r' || value.back() == '\n' ||
                    value.back() == ' '))
                value.pop_back();
            while (!value.empty() && (value.front() == '\0' || value.front() == ' '))
                value.erase(value.begin());
            return value;
        }
    } catch (...) {
    }
    return {};
}

HANDLE openHidConsumer(std::string const& addressText) {
    try {
        std::string wanted = formatAddress(parseAddress(addressText));
        for (auto const& item : enumerateHidInterfaces()) {
            if (item.address != wanted) continue;
            HANDLE handle = CreateFileW(item.path.c_str(), GENERIC_READ,
                                        FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, 0,
                                        nullptr);
            if (handle == INVALID_HANDLE_VALUE) {
                handle = CreateFileW(item.path.c_str(), GENERIC_READ | GENERIC_WRITE,
                                     FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, 0,
                                     nullptr);
            }
            if (handle != INVALID_HANDLE_VALUE) return handle;
        }
    } catch (...) {
    }
    return INVALID_HANDLE_VALUE;
}

bool startEtw(std::string const& addressText, wchar_t const* role) {
    // Stable per address and role: if a previous helper was killed before it
    // could stop its trace, the same name identifies the orphan so StartTrace
    // can stop it and take it over instead of leaving two sessions competing.
    std::wstring compact;
    for (char c : addressText) {
        if (c == ':' || c == '-') continue;
        compact.push_back(static_cast<wchar_t>(std::towupper(static_cast<wint_t>(c))));
    }
    gEtwSessionName = std::wstring(L"G9N9N-Win32-") + role + L"-" + compact;
    // StartTraceW wants the properties block plus room for the session name;
    // the 256-character tail is the same shape the standalone probe used.
    size_t size = sizeof(EVENT_TRACE_PROPERTIES) + 256 * sizeof(wchar_t);
    gEtwProperties.assign(size, 0);
    auto* props = reinterpret_cast<EVENT_TRACE_PROPERTIES*>(gEtwProperties.data());
    props->Wnode.BufferSize = static_cast<ULONG>(size);
    props->Wnode.Flags = 0x00020000;
    CoCreateGuid(&gEtwGuid);
    props->Wnode.Guid = gEtwGuid;
    props->Wnode.ClientContext = 2;
    props->BufferSize = 64;
    props->MinimumBuffers = 4;
    props->MaximumBuffers = 16;
    props->LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    props->FlushTimer = 1;
    props->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
    wcscpy_s(reinterpret_cast<wchar_t*>(gEtwProperties.data() + props->LoggerNameOffset), 256,
             gEtwSessionName.c_str());
    ULONG status = StartTraceW(&gEtwSession, gEtwSessionName.c_str(), props);
    if (status == ERROR_ALREADY_EXISTS) {
        ControlTraceW(0, gEtwSessionName.c_str(), props, EVENT_TRACE_CONTROL_STOP);
        status = StartTraceW(&gEtwSession, gEtwSessionName.c_str(), props);
    }
    if (status != ERROR_SUCCESS) {
        gEtwError = "the BthPort ETW session could not start (Win32 error " +
                    std::to_string(status) + ")";
        return false;
    }
    GUID provider = kEtwProviderGuid;
    status = EnableTraceEx2(gEtwSession, &provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                            TRACE_LEVEL_INFORMATION, 0x8000000000000000ULL, 0, 0, nullptr);
    if (status != ERROR_SUCCESS) {
        gEtwError = "the BthPort ETW provider could not be enabled (Win32 error " +
                    std::to_string(status) + ")";
        stopEtw();
        return false;
    }
    auto* logfile = new EVENT_TRACE_LOGFILEW{};
    logfile->LoggerName = gEtwSessionName.data();
    logfile->ProcessTraceMode = PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_REAL_TIME;
    logfile->EventRecordCallback = onEtwEvent;
    gEtwTrace = OpenTraceW(logfile);
    if (gEtwTrace == INVALID_PROCESSTRACE_HANDLE) {
        gEtwError = "the BthPort ETW trace could not be opened (Win32 error " +
                    std::to_string(GetLastError()) + ")";
        delete logfile;
        stopEtw();
        return false;
    }
    std::thread([trace = gEtwTrace]() mutable {
        ULONG rc = ProcessTrace(&trace, 1, nullptr, nullptr);
        if (!gEtwStopping.load()) {
            if (rc != ERROR_SUCCESS && rc != ERROR_CANCELLED) {
                emitError("the BthPort ETW trace stopped (Win32 error " + std::to_string(rc) + ")");
            } else {
                emit("{\"event\":\"ended\",\"reason\":\"the Bluetooth ETW trace finished\"}");
            }
            std::_Exit(2);
        }
    }).detach();
    // ETW's automatic real-time flush timer has one-second granularity. Without
    // an explicit flush a key press (and its release) waits for the next timer:
    // the host sees the press more than a second late, and if the release falls
    // into the next tick the shared key-repeat timer sees a phantom long hold.
    // Flush the session frequently so a press and its release arrive together in
    // tens of milliseconds.
    std::thread([]() {
        const size_t flushSize = sizeof(EVENT_TRACE_PROPERTIES) + 256 * sizeof(wchar_t);
        std::vector<BYTE> buffer(flushSize);
        auto* properties = reinterpret_cast<EVENT_TRACE_PROPERTIES*>(buffer.data());
        while (!gEtwStopping.load()) {
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
            if (gEtwStopping.load()) break;
            std::fill(buffer.begin(), buffer.end(), 0);
            properties->Wnode.BufferSize = static_cast<ULONG>(flushSize);
            properties->Wnode.Guid = gEtwGuid;
            properties->LoggerNameOffset = sizeof(EVENT_TRACE_PROPERTIES);
            ControlTraceW(gEtwSession, nullptr, properties, EVENT_TRACE_CONTROL_FLUSH);
        }
    }).detach();
    return true;
}

int runFirmware(std::string const& addressText) {
    try {
        winrt::init_apartment();
        auto device = BluetoothLEDevice::FromBluetoothAddressAsync(parseAddress(addressText)).get();
        if (!device) {
            emitError("the Windows Bluetooth device could not be opened");
            return 1;
        }
        std::string value = readFirmwareValue(device);
        emit("{\"event\":\"firmware\",\"value\":" + (value.empty() ? std::string("null") : quote(value)) + "}");
        return 0;
    } catch (winrt::hresult_error const& error) {
        emit("{\"event\":\"firmware\",\"value\":null}");
        (void)error;
        return 0;
    } catch (...) {
        emit("{\"event\":\"firmware\",\"value\":null}");
        return 0;
    }
}

void watchConnection(BluetoothLEDevice device, std::atomic<bool>& running) {
    std::thread([device, &running]() mutable {
        winrt::init_apartment(winrt::apartment_type::multi_threaded);
        while (running.load()) {
            std::this_thread::sleep_for(std::chrono::milliseconds(1000));
            if (!running.load()) break;
            try {
                if (device.ConnectionStatus() != BluetoothConnectionStatus::Connected) {
                    emit("{\"event\":\"ended\",\"reason\":\"the remote disconnected\"}");
                    stopEtw();
                    std::_Exit(0);
                }
            } catch (...) {
            }
        }
    }).detach();
}

int runKeys(std::string const& addressText, std::string const& mode, uint16_t handle) {
    try {
        winrt::init_apartment();
        auto device = BluetoothLEDevice::FromBluetoothAddressAsync(parseAddress(addressText)).get();
        if (!device) {
            emitError("the Windows Bluetooth device could not be opened");
            return 1;
        }
        std::atomic<bool> running{true};
        if (mode == "etw") {
            if (handle == 0) {
                emitError("no Bluetooth connection handle was supplied for the ETW key stream");
                return 3;
            }
            gEtwSelectedHandle.store(handle);
            if (!startEtw(addressText, L"Keys")) {
                emitError(gEtwError.empty() ? "the Bluetooth key trace could not start" : gEtwError);
                return 4;
            }
            emit("{\"event\":\"ready\"}");
            watchConnection(device, running);
            std::string line;
            while (std::getline(std::cin, line)) {
                if (line == "quit") break;
            }
            running.store(false);
            stopEtw();
            std::_Exit(0);
        }
        if (mode != "hid") {
            emitError("unknown key transport mode");
            return 3;
        }
        HANDLE hid = openHidConsumer(addressText);
        if (hid == INVALID_HANDLE_VALUE) {
            emitError("the remote's consumer HID report stream could not be opened");
            return 3;
        }
        std::thread([hid]() {
            std::vector<uint8_t> buffer(64);
            while (true) {
                DWORD read = 0;
                if (!ReadFile(hid, buffer.data(), static_cast<DWORD>(buffer.size()), &read, nullptr))
                    return;
                if (read == 0) continue;
                std::vector<uint8_t> report(buffer.begin(), buffer.begin() + read);
                emit("{\"event\":\"report\",\"data\":\"" + hexOf(report) +
                     "\",\"channel\":\"hid\"}");
            }
        }).detach();
        emit("{\"event\":\"ready\"}");
        watchConnection(device, running);
        std::string line;
        while (std::getline(std::cin, line)) {
            if (line == "quit") break;
        }
        running.store(false);
        std::_Exit(0);
    } catch (winrt::hresult_error const& error) {
        emitError("Windows Bluetooth failed: " + toUtf8(error.message()));
        stopEtw();
        return 1;
    } catch (std::exception const& error) {
        emitError(error.what());
        stopEtw();
        return 1;
    }
}

// IME-only extension: the DSH remote plugin has no OS-level shortcut actions, but the
// input method's Windows action adapter still injects remote-bound shortcuts and media
// keys with SendInput. The original IME remote helper did this in its own `inject` mode;
// keep that mode here instead of shipping a second native helper.
int runInject(const std::vector<int> &codes) {
    if (codes.empty()) {
        emit("{\"event\":\"error\",\"reason\":\"no virtual-key codes were supplied\"}");
        return 1;
    }
    std::vector<INPUT> inputs;
    inputs.reserve(codes.size());
    for (int code : codes) {
        INPUT input{};
        input.type = INPUT_KEYBOARD;
        input.ki.wVk = static_cast<WORD>(code);
        input.ki.wScan = static_cast<WORD>(MapVirtualKeyW(static_cast<UINT>(code), MAPVK_VK_TO_VSC));
        input.ki.dwFlags = 0;
        inputs.push_back(input);
    }
    if (SendInput(static_cast<UINT>(inputs.size()), inputs.data(), sizeof(INPUT)) != inputs.size()) {
        emit("{\"event\":\"error\",\"reason\":\"SendInput failed for the key-down sequence\"}");
        return 1;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(25));
    std::vector<INPUT> releases;
    releases.reserve(codes.size());
    for (auto it = codes.rbegin(); it != codes.rend(); ++it) {
        INPUT input{};
        input.type = INPUT_KEYBOARD;
        input.ki.wVk = static_cast<WORD>(*it);
        input.ki.wScan = static_cast<WORD>(MapVirtualKeyW(static_cast<UINT>(*it), MAPVK_VK_TO_VSC));
        input.ki.dwFlags = KEYEVENTF_KEYUP;
        releases.push_back(input);
    }
    SendInput(static_cast<UINT>(releases.size()), releases.data(), sizeof(INPUT));
    emit("{\"event\":\"done\"}");
    return 0;
}

}  // namespace

int wmain(int argc, wchar_t** argv) {
    if (argc < 2) {
        std::wcerr << L"usage: g9n9n-helper <list|voice|keys|firmware|inject> [args]\n";
        return 2;
    }
    std::wstring mode = argv[1];
    std::string utf8 = toUtf8(mode);
    if (utf8 == "list") return runList();
    if (utf8 == "inject") {
        std::vector<int> codes;
        for (int index = 2; index < argc; ++index) codes.push_back(std::atoi(toUtf8(std::wstring(argv[index])).c_str()));
        return runInject(codes);
    }
    if (argc < 3) {
        std::wcerr << L"an address is required\n";
        return 2;
    }
    std::string address = toUtf8(std::wstring(argv[2]));
    if (utf8 == "voice") return runVoice(address);
    if (utf8 == "keys") {
        if (argc < 4) {
            std::wcerr << L"keys requires a mode (hid or etw)\n";
            return 2;
        }
        std::string keyMode = toUtf8(std::wstring(argv[3]));
        if (keyMode == "etw") {
            if (argc < 5) {
                std::wcerr << L"etw mode requires a connection handle\n";
                return 2;
            }
            unsigned long handle = std::stoul(toUtf8(std::wstring(argv[4])));
            return runKeys(address, keyMode, static_cast<uint16_t>(handle & 0x0FFF));
        }
        return runKeys(address, keyMode, 0);
    }
    if (utf8 == "firmware") return runFirmware(address);
    std::wcerr << L"unknown mode\n";
    return 2;
}
