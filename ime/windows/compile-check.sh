#!/bin/sh
# Compile the Windows sources against Wine's Win32 headers on a Linux host.
#
# This is a compile/link check only: Wine's wineg++ emits Unix ELF wrappers, not Windows PE binaries,
# so a successful run proves the C++ source still matches the Win32/WASAPI/GDI+/TSF declarations here
# but does not replace a Visual Studio build or a Windows runtime test.
set -eu
root="$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)"
build="${1:-$root/.dsh/.tmp/win-compile}"
mkdir -p "$build"
wineg++ -w -std=c++20 "$root/ime/windows/src/wasapi-recorder.cpp" -o "$build/wasapi-recorder.exe" -lole32 -loleaut32 -luuid -lshell32
wineg++ -w -std=c++20 -municode -DUNICODE -D_UNICODE "$root/ime/windows/src/tray-helper.cpp" -o "$build/dsh-speech-ime-windows.exe" -luser32 -lshell32 -lgdi32 -lgdiplus -ladvapi32 -lole32 -loleaut32 -luuid
wineg++ -w -std=c++20 -shared "$root/ime/windows/tsf/tsf-service.cpp" -o "$build/dsh-speech-ime-tsf.dll" -luuid -lole32 -ladvapi32 -luser32
wineg++ -w -std=c++20 -municode -DUNICODE -D_UNICODE "$root/ime/windows/src/install-cleanup.cpp" -o "$build/dsh-speech-ime-install-cleanup.exe" -ladvapi32
echo "Windows route C sources compiled against Wine Win32 headers in $build"
