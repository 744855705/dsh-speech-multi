/*
 * Windows remote-helper for the G9N9N remote.
 *
 * The Node IME helper owns the G9N9N protocol and the IME session. This native
 * process owns only what Node cannot call on Windows:
 *
 *   list                  enumerate paired Chromecast remotes (JSON)
 *   access [address]      report whether Bluetooth is reachable (JSON)
 *   voice <address>       ATVV microphone over Bluetooth LE GATT
 *   keys <address>        raw HID input reports for the remote's keys
 *   inject <vk>...        SendInput a chord (virtual-key codes)
 *
 * Voice and keys use a newline-delimited protocol on stdin/stdout:
 *   helper -> host: {"event":"ready"} / {"event":"frame","data":"<hex>"}
 *                   {"event":"report","data":"<hex>"} / {"event":"error","reason":"..."}
 *   host -> helper: "write <hex>" / "quit"
 *
 * This is the Windows branch first version: it is compiled with the Windows
 * IME's CMake toolchain, not on the Linux development host. GATT characteristic
 * UUIDs and the ATVV frames remain defined in the shared TypeScript protocol.
 */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <setupapi.h>
#include <hidsdi.h>
#include <winuser.h>

#include <winrt/Windows.Devices.Bluetooth.h>
#include <winrt/Windows.Devices.Bluetooth.GenericAttributeProfile.h>
#include <winrt/Windows.Devices.Enumeration.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Security.Cryptography.h>
#include <winrt/Windows.Storage.Streams.h>

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdint>
#include <cstdlib>
#include <cwctype>
#include <iomanip>
#include <iterator>
#include <iostream>
#include <mutex>
#include <optional>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#pragma comment(lib, "windowsapp.lib")
#pragma comment(lib, "setupapi.lib")
#pragma comment(lib, "hid.lib")
#pragma comment(lib, "user32.lib")

using namespace winrt;
using namespace Windows::Devices::Bluetooth;
using namespace Windows::Devices::Bluetooth::GenericAttributeProfile;
using namespace Windows::Devices::Enumeration;
using namespace Windows::Foundation;
using namespace Windows::Security::Cryptography;
using namespace Windows::Storage::Streams;

namespace {

std::mutex gOutputMutex;

void emit(const std::string &line) {
    std::lock_guard<std::mutex> lock(gOutputMutex);
    std::cout << line << '\n' << std::flush;
}

std::string jsonEscape(const std::string &value) {
    std::string out;
    for (unsigned char ch : value) {
        switch (ch) {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\n': out += "\\n"; break;
        case '\r': out += "\\r"; break;
        case '\t': out += "\\t"; break;
        default:
            if (ch < 0x20) {
                std::ostringstream escaped;
                escaped << "\\u" << std::hex << std::setw(4) << std::setfill('0') << static_cast<int>(ch);
                out += escaped.str();
            } else {
                out.push_back(static_cast<char>(ch));
            }
        }
    }
    return out;
}

std::string quote(const std::string &value) {
    return "\"" + jsonEscape(value) + "\"";
}

std::string hexOf(const uint8_t *data, size_t size) {
    std::ostringstream out;
    out << std::hex << std::setfill('0');
    for (size_t i = 0; i < size; ++i) out << std::setw(2) << static_cast<int>(data[i]);
    return out.str();
}

std::vector<uint8_t> bytesOfHex(const std::string &text) {
    std::vector<uint8_t> bytes;
    if (text.size() % 2 != 0) return bytes;
    for (size_t i = 0; i < text.size(); i += 2) {
        unsigned int byte = 0;
        std::istringstream input(text.substr(i, 2));
        input >> std::hex >> byte;
        if (input.fail()) return {};
        bytes.push_back(static_cast<uint8_t>(byte));
    }
    return bytes;
}

std::optional<uint64_t> parseAddress(std::string text) {
    std::string hex;
    for (char ch : text) {
        if (ch == ':' || ch == '-' || ch == ' ') continue;
        if (!std::isxdigit(static_cast<unsigned char>(ch))) return std::nullopt;
        hex.push_back(ch);
    }
    if (hex.size() != 12) return std::nullopt;
    try {
        return std::stoull(hex, nullptr, 16);
    } catch (...) {
        return std::nullopt;
    }
}

std::string formatAddress(uint64_t address) {
    std::ostringstream out;
    out << std::hex << std::uppercase << std::setfill('0');
    for (int shift = 40; shift >= 0; shift -= 8) {
        if (shift != 40) out << ':';
        out << std::setw(2) << ((address >> shift) & 0xff);
    }
    return out.str();
}

std::string addressHex(uint64_t address) {
    std::ostringstream out;
    out << std::hex << std::uppercase << std::setfill('0') << std::setw(12) << address;
    return out.str();
}

std::string lowerAscii(std::string text) {
    std::transform(text.begin(), text.end(), text.begin(), [](unsigned char ch) {
        return static_cast<char>(std::tolower(ch));
    });
    return text;
}

void failBeforeReady(const std::string &reason) {
    emit("{\"event\":\"error\",\"reason\":" + quote(reason) + "}");
}

void emitFrame(const std::vector<uint8_t> &bytes) {
    emit("{\"event\":\"frame\",\"data\":\"" + hexOf(bytes.data(), bytes.size()) + "\"}");
}

void emitReport(const std::vector<uint8_t> &bytes) {
    emit("{\"event\":\"report\",\"data\":\"" + hexOf(bytes.data(), bytes.size()) + "\"}");
}

std::vector<uint8_t> dataReaderBytes(const IBuffer &buffer) {
    DataReader reader = DataReader::FromBuffer(buffer);
    const uint32_t length = reader.UnconsumedBufferLength();
    std::vector<uint8_t> bytes(length);
    if (length > 0) reader.ReadBytes(array_view<uint8_t>(bytes.data(), length));
    return bytes;
}

constexpr winrt::guid kAtvvService = { 0xab5e0001, 0x5a21, 0x4f05, { 0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64 } };
constexpr winrt::guid kAtvvTransmit = { 0xab5e0002, 0x5a21, 0x4f05, { 0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64 } };
constexpr winrt::guid kAtvvAudio = { 0xab5e0003, 0x5a21, 0x4f05, { 0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64 } };
constexpr winrt::guid kAtvvControl = { 0xab5e0004, 0x5a21, 0x4f05, { 0xbc, 0x7d, 0xaf, 0x01, 0xf6, 0x17, 0xb6, 0x64 } };

bool sameGuid(const winrt::guid &left, const winrt::guid &right) {
    return left.Data1 == right.Data1 && left.Data2 == right.Data2 && left.Data3 == right.Data3
        && std::equal(std::begin(left.Data4), std::end(left.Data4), std::begin(right.Data4));
}

void runVoice(const std::string &addressText) {
    const auto address = parseAddress(addressText);
    if (!address.has_value()) {
        failBeforeReady("invalid Bluetooth address");
        return;
    }
    try {
        init_apartment(apartment_type::multi_threaded);
        BluetoothLEDevice device = BluetoothLEDevice::FromBluetoothAddressAsync(*address).get();
        if (!device) {
            failBeforeReady("the Bluetooth LE device was not found");
            return;
        }
        GattDeviceServicesResult servicesResult = device.GetGattServicesForUuidAsync(kAtvvService).get();
        if (servicesResult.Status() != GattCommunicationStatus::Success || servicesResult.Services().Size() == 0) {
            failBeforeReady("the ATVV GATT service is not available");
            return;
        }
        GattDeviceService service = servicesResult.Services().GetAt(0);
        GattCharacteristicsResult characteristicsResult = service.GetCharacteristicsAsync().get();
        if (characteristicsResult.Status() != GattCommunicationStatus::Success) {
            failBeforeReady("the ATVV characteristics could not be enumerated");
            return;
        }
        GattCharacteristic transmit{ nullptr };
        GattCharacteristic audio{ nullptr };
        GattCharacteristic control{ nullptr };
        for (const auto &candidate : characteristicsResult.Characteristics()) {
            if (sameGuid(candidate.Uuid(), kAtvvTransmit)) transmit = candidate;
            else if (sameGuid(candidate.Uuid(), kAtvvAudio)) audio = candidate;
            else if (sameGuid(candidate.Uuid(), kAtvvControl)) control = candidate;
        }
        if (!transmit || !audio || !control) {
            failBeforeReady("one of the ATVV characteristics is missing");
            return;
        }
        auto subscribe = [](const GattCharacteristic &characteristic) {
            return characteristic.WriteClientCharacteristicConfigurationDescriptorAsync(
                GattClientCharacteristicConfigurationDescriptorValue::Notify).get();
        };
        if (subscribe(audio) != GattCommunicationStatus::Success || subscribe(control) != GattCommunicationStatus::Success) {
            failBeforeReady("the ATVV notifications could not be enabled");
            return;
        }
        auto audioHandler = TypedEventHandler<GattCharacteristic, GattValueChangedEventArgs>(
            [](const GattCharacteristic &, const GattValueChangedEventArgs &args) {
                try {
                    emitFrame(dataReaderBytes(args.CharacteristicValue()));
                } catch (...) {
                    // A single broken notification is not a reason to tear down the link.
                }
            });
        auto controlHandler = TypedEventHandler<GattCharacteristic, GattValueChangedEventArgs>(
            [](const GattCharacteristic &, const GattValueChangedEventArgs &args) {
                try {
                    emitFrame(dataReaderBytes(args.CharacteristicValue()));
                } catch (...) {
                    // Same rule as audio notifications.
                }
            });
        const auto audioToken = audio.ValueChanged(audioHandler);
        const auto controlToken = control.ValueChanged(controlHandler);
        emit("{\"event\":\"ready\"}");

        std::string line;
        while (std::getline(std::cin, line)) {
            if (line == "quit") break;
            const std::string prefix = "write ";
            if (line.rfind(prefix, 0) != 0) continue;
            const std::vector<uint8_t> bytes = bytesOfHex(line.substr(prefix.size()));
            if (bytes.empty()) continue;
            try {
                DataWriter writer;
                writer.WriteBytes(array_view<uint8_t const>(
                    bytes.data(), static_cast<uint32_t>(bytes.size())));
                IBuffer buffer = writer.DetachBuffer();
                transmit.WriteValueAsync(buffer, GattWriteOption::WriteWithoutResponse).get();
            } catch (const hresult_error &error) {
                emit("{\"event\":\"error\",\"reason\":" + quote(to_string(error.message())) + "}");
                break;
            }
        }
        // Explicitly release the event registrations before the handles go away.
        try { audio.ValueChanged(audioToken); } catch (...) {}
        try { control.ValueChanged(controlToken); } catch (...) {}
    } catch (const hresult_error &error) {
        failBeforeReady(to_string(error.message()));
    } catch (const std::exception &error) {
        failBeforeReady(error.what());
    }
}

struct HidCandidate {
    std::wstring path;
    std::string address;
};

std::vector<HidCandidate> findHidRemotes() {
    std::vector<HidCandidate> found;
    static const GUID kHidInterface = {
        0x4d1e55b2, 0xf16f, 0x11cf, { 0x88, 0xcb, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30 }
    };
    HDEVINFO devices = SetupDiGetClassDevsW(&kHidInterface, nullptr, nullptr, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (devices == INVALID_HANDLE_VALUE) return found;
    SP_DEVICE_INTERFACE_DATA interfaceData{};
    interfaceData.cbSize = sizeof(interfaceData);
    for (DWORD index = 0; SetupDiEnumDeviceInterfaces(devices, nullptr, &kHidInterface, index, &interfaceData); ++index) {
        DWORD required = 0;
        SetupDiGetDeviceInterfaceDetailW(devices, &interfaceData, nullptr, 0, &required, nullptr);
        if (required == 0) continue;
        std::vector<BYTE> detailBuffer(required);
        auto *detail = reinterpret_cast<PSP_DEVICE_INTERFACE_DETAIL_DATA_W>(detailBuffer.data());
        detail->cbSize = sizeof(*detail);
        if (!SetupDiGetDeviceInterfaceDetailW(devices, &interfaceData, detail, required, nullptr, nullptr)) continue;
        HANDLE handle = CreateFileW(detail->DevicePath, GENERIC_READ | GENERIC_WRITE,
                                    FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, 0, nullptr);
        if (handle == INVALID_HANDLE_VALUE) continue;
        HIDD_ATTRIBUTES attributes{};
        attributes.Size = sizeof(attributes);
        const bool isRemote = HidD_GetAttributes(handle, &attributes)
            && attributes.VendorID == 0x18d1 && attributes.ProductID == 0x9450;
        CloseHandle(handle);
        if (isRemote) found.push_back({ std::wstring(detail->DevicePath), "" });
    }
    SetupDiDestroyDeviceInfoList(devices);
    return found;
}

void runKeys(const std::string &addressText) {
    const auto address = parseAddress(addressText);
    if (!address.has_value()) {
        failBeforeReady("invalid Bluetooth address");
        return;
    }
    const std::vector<HidCandidate> candidates = findHidRemotes();
    if (candidates.empty()) {
        failBeforeReady("no G9N9N HID interface is present");
        return;
    }
    const std::string wanted = addressHex(*address);
    std::wstring chosen;
    for (const auto &candidate : candidates) {
        std::wstring upper = candidate.path;
        std::transform(upper.begin(), upper.end(), upper.begin(), [](wchar_t ch) { return static_cast<wchar_t>(towupper(ch)); });
        std::wstring wantedWide(wanted.begin(), wanted.end());
        if (upper.find(wantedWide) != std::wstring::npos) {
            chosen = candidate.path;
            break;
        }
    }
    if (chosen.empty()) {
        if (candidates.size() != 1) {
            failBeforeReady("multiple G9N9N HID interfaces are present and none carries the selected Bluetooth address");
            return;
        }
        chosen = candidates.front().path;
    }
    HANDLE handle = CreateFileW(chosen.c_str(), GENERIC_READ | GENERIC_WRITE,
                                FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, 0, nullptr);
    if (handle == INVALID_HANDLE_VALUE) {
        failBeforeReady("the G9N9N HID interface could not be opened");
        return;
    }
    emit("{\"event\":\"ready\"}");
    std::vector<uint8_t> buffer(64);
    for (;;) {
        DWORD read = 0;
        if (!ReadFile(handle, buffer.data(), static_cast<DWORD>(buffer.size()), &read, nullptr) || read == 0) {
            emit("{\"event\":\"ended\"}");
            break;
        }
        emitReport(std::vector<uint8_t>(buffer.begin(), buffer.begin() + read));
    }
    CloseHandle(handle);
}

void runList() {
    try {
        init_apartment(apartment_type::multi_threaded);
        const hstring selector = BluetoothLEDevice::GetDeviceSelector();
        const DeviceInformationCollection devices = DeviceInformation::FindAllAsync(selector).get();
        std::vector<std::string> entries;
        for (const auto &info : devices) {
            const std::string name = to_string(info.Name());
            if (lowerAscii(name).find("chromecast") == std::string::npos) continue;
            BluetoothLEDevice device = BluetoothLEDevice::FromIdAsync(info.Id()).get();
            if (!device) continue;
            entries.push_back("{\"address\":" + quote(formatAddress(device.BluetoothAddress()))
                              + ",\"name\":" + quote(name) + ",\"path\":\"ble\"}");
        }
        std::ostringstream out;
        out << '[';
        for (size_t i = 0; i < entries.size(); ++i) {
            if (i > 0) out << ',';
            out << entries[i];
        }
        out << ']';
        std::cout << out.str() << '\n';
        std::cout.flush();
    } catch (const hresult_error &error) {
        std::cerr << to_string(error.message()) << '\n';
        std::cout << "[]\n";
        std::cout.flush();
    }
}

void runAccess() {
    try {
        init_apartment(apartment_type::multi_threaded);
        BluetoothAdapter adapter = BluetoothAdapter::GetDefaultAsync().get();
        if (!adapter) {
            emit("{\"state\":\"needs\",\"detail\":\"no Bluetooth adapter is available\",\"steps\":[{\"label\":\"Enable Bluetooth in Windows settings, then check again\"}]}");
            return;
        }
        emit("{\"state\":\"ready\"}");
    } catch (const hresult_error &error) {
        emit("{\"state\":\"unknown\",\"detail\":" + quote(to_string(error.message())) + "}");
    }
}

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

} // namespace

int main(int argc, char **argv) {
    if (argc < 2) {
        std::cerr << "usage: remote-helper <list|access|voice|keys|inject> [args]\n";
        return 2;
    }
    const std::string mode = argv[1];
    if (mode == "list") {
        runList();
        return 0;
    }
    if (mode == "access") {
        runAccess();
        return 0;
    }
    if (mode == "voice" && argc >= 3) {
        runVoice(argv[2]);
        return 0;
    }
    if (mode == "keys" && argc >= 3) {
        runKeys(argv[2]);
        return 0;
    }
    if (mode == "inject") {
        std::vector<int> codes;
        for (int index = 2; index < argc; ++index) codes.push_back(std::atoi(argv[index]));
        return runInject(codes);
    }
    std::cerr << "unknown remote-helper mode\n";
    return 2;
}
