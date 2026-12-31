cmake_minimum_required(VERSION 3.22)
project(Cr8Window LANGUAGES CXX)
if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
  set(CMAKE_BUILD_TYPE Release)
endif()
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
find_package(Qt6 6.8 REQUIRED COMPONENTS Widgets Network Test) # 6.8 brought HTTP over local sockets and pipes

qt_add_executable(Cr8 WIN32 MACOSX_BUNDLE main.cpp)
target_link_libraries(Cr8 PRIVATE Qt6::Widgets Qt6::Network)
if(WIN32)
  set(system windows)
elseif(APPLE)
  set(system macos)
else()
  set(system linux)
endif()
# Next to this system's cr8, where `cr8 ui` and `cr8 install` look for it. The $<1:> keeps Visual Studio from adding a folder.
set_target_properties(Cr8 PROPERTIES RUNTIME_OUTPUT_DIRECTORY "$<1:${CMAKE_CURRENT_SOURCE_DIR}/../${system}/target/release/window>")
if(WIN32)
  add_custom_command(TARGET Cr8 POST_BUILD COMMAND Qt6::windeployqt --no-translations "$<TARGET_FILE:Cr8>")
endif()


# The logo: on the program itself, or on Linux next to it for the menu entry that `cr8 install` makes.
set(logo ${CMAKE_CURRENT_SOURCE_DIR}/../logo)
if(WIN32)
  file(WRITE ${CMAKE_CURRENT_BINARY_DIR}/icon.rc "1 ICON \"${logo}/cr8.ico\"\n")
  enable_language(RC)
  target_sources(Cr8 PRIVATE ${CMAKE_CURRENT_BINARY_DIR}/icon.rc)
elseif(APPLE)
  target_sources(Cr8 PRIVATE ${logo}/cr8.icns)
  set_source_files_properties(${logo}/cr8.icns PROPERTIES MACOSX_PACKAGE_LOCATION Resources)
  set_target_properties(Cr8 PROPERTIES MACOSX_BUNDLE_ICON_FILE cr8.icns MACOSX_BUNDLE_BUNDLE_NAME Cr8 MACOSX_BUNDLE_GUI_IDENTIFIER io.github.admin-or-admin.cr8)
else()
  add_custom_command(TARGET Cr8 POST_BUILD COMMAND ${CMAKE_COMMAND} -E copy ${logo}/cr8.png $<TARGET_FILE_DIR:Cr8>)
endif()

enable_testing()
foreach(name parse window real)
  qt_add_executable(${name}-test tests/${name}_test.cpp)
  set_target_properties(${name}-test PROPERTIES AUTOMOC ON)
  target_link_libraries(${name}-test PRIVATE Qt6::Widgets Qt6::Network Qt6::Test)
  target_compile_options(${name}-test PRIVATE $<IF:$<CXX_COMPILER_ID:MSVC>,/Od;/bigobj,-O0>) # nobody waits for a test, but for its compiler
  if(name STREQUAL "real") # needs an engine: linux/tests/e2e.sh runs it
    continue()
  endif()
  add_test(NAME ${name} COMMAND ${name}-test)
  set_tests_properties(${name} PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen;QT_FORCE_STDERR_LOGGING=1")
  if(WIN32) # other programs often leave another version of Qt in the PATH
    set_tests_properties(${name} PROPERTIES ENVIRONMENT_MODIFICATION "PATH=path_list_prepend:$<TARGET_FILE_DIR:Qt6::Core>")
  endif()
endforeach()
