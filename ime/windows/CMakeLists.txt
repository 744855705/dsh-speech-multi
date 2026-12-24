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

# The tray is the only Win32 UI process: user32 for the windows and the low-level hook,
# gdi32 + gdiplus for the layered GDI+ rendering, shell32 for the notification icon and
# ShellExecute, ole32/oleaut32/uuid for the background UIA caret thread, advapi32 for the
# registry fallbacks.
#
# app.manifest is embedded by app.rc (CREATEPROCESS_MANIFEST_RESOURCE_ID RT_MANIFEST), so it must
# NOT also be listed as a source: CMake would hand it to the linker as a /MANIFESTINPUT and the
# extra id-1 RT_MANIFEST collides with the .rc one (CVTRES CVT1100: duplicate resource).
# OBJECT_DEPENDS keeps the rebuild-on-manifest-change behaviour the source listing used to give.
add_executable(dsh-speech-ime-windows WIN32 src/tray-helper.cpp app.rc)
target_link_libraries(dsh-speech-ime-windows PRIVATE user32 shell32 gdi32 gdiplus advapi32 ole32 oleaut32 uuid)
set_source_files_properties(app.rc PROPERTIES OBJECT_DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/app.manifest")
if(MSVC)
  # Belt and braces: even if some generator still tries to auto-embed a manifest, the linker must
  # not add a second one next to the resource-compiled copy.
  target_link_options(dsh-speech-ime-windows PRIVATE /MANIFEST:NO)
endif()

# Installer-only helper: terminates only processes whose executable is under {app}.
add_executable(dsh-speech-ime-install-cleanup src/install-cleanup.cpp)
target_link_libraries(dsh-speech-ime-install-cleanup PRIVATE advapi32)

# The Windows remote backend is the copied dsh-g9n9n-remote helper (GATT voice,
# firmware-based HID/ETW key routing) plus the IME-only `inject` mode used by
# remote-bound shortcuts and media keys.
add_executable(g9n9n-helper ../remote/host/platform/win32/helper/main.cpp)
target_compile_features(g9n9n-helper PRIVATE cxx_std_20)
target_link_libraries(g9n9n-helper PRIVATE user32 setupapi hid tdh advapi32 ole32 windowsapp)

if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/tsf/CMakeLists.txt")
  add_subdirectory(tsf)
endif()
