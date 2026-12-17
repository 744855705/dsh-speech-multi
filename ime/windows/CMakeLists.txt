cmake_minimum_required(VERSION 3.16)
project(dsh-speech-ime-windows LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_executable(wasapi-recorder src/wasapi-recorder.cpp)
target_link_libraries(wasapi-recorder PRIVATE ole32 oleaut32 uuid shell32)

add_executable(dsh-speech-ime-windows WIN32 src/tray-helper.cpp)
target_link_libraries(dsh-speech-ime-windows PRIVATE user32 shell32 gdi32 advapi32 winmm)

add_executable(dsh-speech-ime-remote-helper src/remote-helper.cpp)
target_compile_features(dsh-speech-ime-remote-helper PRIVATE cxx_std_20)
target_link_libraries(dsh-speech-ime-remote-helper PRIVATE user32 setupapi hid ole32 windowsapp)

if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/tsf/CMakeLists.txt")
  add_subdirectory(tsf)
endif()
