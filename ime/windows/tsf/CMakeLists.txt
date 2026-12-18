add_library(dsh-speech-ime-tsf SHARED tsf-service.cpp tsf.def)
set_target_properties(dsh-speech-ime-tsf PROPERTIES PREFIX "" OUTPUT_NAME "dsh-speech-ime-tsf")
target_link_libraries(dsh-speech-ime-tsf PRIVATE ole32 oleaut32 uuid advapi32 user32)
target_compile_definitions(dsh-speech-ime-tsf PRIVATE _WIN32_WINNT=0x0600)
