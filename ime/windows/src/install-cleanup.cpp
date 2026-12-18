// Installer helper: stop ONLY processes whose executable lives under the input method's
// own install directory. It never matches by image name, so unrelated tools such as
// DeepSeek Harness, its node helpers, or a DSH plugin's g9n9n-helper.exe are left alone.
#include <windows.h>
#include <tlhelp32.h>

#include <string>
#include <vector>

namespace {

std::wstring normalizedRoot(std::wstring value) {
    while (!value.empty() && (value.back() == L'\\' || value.back() == L'/')) value.pop_back();
    for (wchar_t &ch : value) {
        if (ch == L'/') ch = L'\\';
    }
    return value;
}

bool isInsideRoot(const std::wstring &path, const std::wstring &root) {
    if (path.size() <= root.size()) return false;
    if (_wcsnicmp(path.c_str(), root.c_str(), root.size()) != 0) return false;
    return path[root.size()] == L'\\';
}

} // namespace

int wmain(int argc, wchar_t **argv) {
    if (argc < 2) return 2;
    const std::wstring root = normalizedRoot(argv[1]);
    if (root.empty()) return 2;
    const DWORD self = GetCurrentProcessId();
    for (int pass = 0; pass < 40; ++pass) {
        std::vector<DWORD> victims;
        HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if (snapshot == INVALID_HANDLE_VALUE) return 3;
        PROCESSENTRY32W entry{};
        entry.dwSize = sizeof(entry);
        if (Process32FirstW(snapshot, &entry)) {
            do {
                if (entry.th32ProcessID <= 4 || entry.th32ProcessID == self) continue;
                HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, entry.th32ProcessID);
                if (process == nullptr) continue;
                wchar_t image[32768]{};
                DWORD size = static_cast<DWORD>(sizeof(image) / sizeof(image[0]));
                if (QueryFullProcessImageNameW(process, 0, image, &size) && isInsideRoot(image, root)) {
                    victims.push_back(entry.th32ProcessID);
                }
                CloseHandle(process);
            } while (Process32NextW(snapshot, &entry));
        }
        CloseHandle(snapshot);
        if (victims.empty()) return 0;
        for (const DWORD pid : victims) {
            HANDLE process = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, FALSE, pid);
            if (process == nullptr) continue;
            TerminateProcess(process, 1);
            WaitForSingleObject(process, 2000);
            CloseHandle(process);
        }
        Sleep(150);
    }
    return 1;
}
