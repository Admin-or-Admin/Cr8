cmake_minimum_required(VERSION 3.22)
project(BetterDockerWindow LANGUAGES CXX)
if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
  set(CMAKE_BUILD_TYPE Release)
endif()
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
find_package(Qt6 6.8 REQUIRED COMPONENTS Widgets Network) # 6.8 brought HTTP over local sockets and pipes

qt_add_executable(BetterDocker WIN32 MACOSX_BUNDLE main.cpp)
target_link_libraries(BetterDocker PRIVATE Qt6::Widgets Qt6::Network)
# Next to bd, where `bd ui` and `bd install` look for it. The $<1:> keeps Visual Studio from adding a folder.
set_target_properties(BetterDocker PROPERTIES RUNTIME_OUTPUT_DIRECTORY "$<1:${CMAKE_CURRENT_SOURCE_DIR}/../target/release/window>")
if(WIN32)
  add_custom_command(TARGET BetterDocker POST_BUILD COMMAND Qt6::windeployqt --no-translations "$<TARGET_FILE:BetterDocker>")
endif()

enable_testing()
qt_add_executable(window-test test.cpp)
target_link_libraries(window-test PRIVATE Qt6::Widgets Qt6::Network)
add_test(NAME window COMMAND window-test)
set_tests_properties(window PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")
if(WIN32) # other programs often leave another version of Qt in the PATH
  set_tests_properties(window PROPERTIES ENVIRONMENT_MODIFICATION "PATH=path_list_prepend:$<TARGET_FILE_DIR:Qt6::Core>")
endif()
