cmake_minimum_required(VERSION 3.16)
project(dshspeechime LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

find_package(Fcitx5Core REQUIRED)
find_package(Fcitx5Utils REQUIRED)

add_library(dshspeechime MODULE src/addon.cpp)
target_include_directories(dshspeechime PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/src)
target_link_libraries(dshspeechime PRIVATE Fcitx5::Core Fcitx5::Utils)
target_compile_options(dshspeechime PRIVATE -Wall -Wextra)

include(GNUInstallDirs)
install(TARGETS dshspeechime LIBRARY DESTINATION ${CMAKE_INSTALL_LIBDIR}/fcitx5)
install(FILES data/dshspeechime.conf DESTINATION ${CMAKE_INSTALL_DATADIR}/fcitx5/addon)
install(FILES data/dshspeechime-im.conf DESTINATION ${CMAKE_INSTALL_DATADIR}/fcitx5/inputmethod)
install(FILES data/dsh-speech-ime-settings.desktop DESTINATION ${CMAKE_INSTALL_DATADIR}/applications)
