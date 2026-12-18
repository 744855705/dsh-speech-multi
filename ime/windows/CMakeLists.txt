cmake_minimum_required(VERSION 3.16)
project(dsh-speech-ime-windows LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

if(MSVC)
  add_compile_options(/utf-8 /EHsc)
  add_compile_definitions(UNICODE _UNICODE)
endif()

add_executable(wasapi-recorder src/wasapi-recorder.cpp)
target_link_libraries(wasapi-recorder PRIVATE ole32 oleaut32 uuid shell32)

add_executable(dsh-speech-ime-windows WIN32 src/tray-helper.cpp app.rc)

# Installer-only helper: terminates only processes whose executable is under {app}.
add_executable(dsh-speech-ime-install-cleanup src/install-cleanup.cpp)
target_link_libraries(dsh-speech-ime-install-cleanup PRIVATE advapi32)
target_link_libraries(dsh-speech-ime-windows PRIVATE user32 shell32 gdi32 advapi32 winmm)

# The Windows remote backend is the copied dsh-g9n9n-remote helper (GATT voice,
# firmware-based HID/ETW key routing) plus the IME-only `inject` mode used by
# remote-bound shortcuts and media keys.
add_executable(g9n9n-helper ../remote/host/platform/win32/helper/main.cpp)
target_compile_features(g9n9n-helper PRIVATE cxx_std_20)
target_link_libraries(g9n9n-helper PRIVATE user32 setupapi hid tdh advapi32 ole32 windowsapp)

if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/tsf/CMakeLists.txt")
  add_subdirectory(tsf)
endif()
