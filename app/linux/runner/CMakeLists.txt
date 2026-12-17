cmake_minimum_required(VERSION 3.13)
project(runner LANGUAGES CXX)

# Define the application target. To change its name, change BINARY_NAME in the
# top-level CMakeLists.txt, not the value here, or `flutter run` will no longer
# work.
#
# Any new source files that you add to the application should be added here.
add_executable(${BINARY_NAME}
  "main.cc"
  "my_application.cc"
  "pl_view.cc"
  "pl_files.cc"
  "pl_gl.cc"
  "${FLUTTER_MANAGED_DIR}/generated_plugin_registrant.cc"
)

# Apply the standard set of build settings. This can be removed for applications
# that need different build settings.
apply_standard_settings(${BINARY_NAME})

# Add preprocessor definitions for the application ID.
add_definitions(-DAPPLICATION_ID="${APPLICATION_ID}")

# The oldest GLib we run on: Ubuntu 22.04's 2.72 (Debian 12 has 2.74). Built on a newer system without
# these, GLib's own macros (G_DEFINE_TYPE) call g_once_init_enter_pointer, new in 2.80, and the app does not
# start on 22.04 ("undefined symbol", 19/11/2026, VM 303).
target_compile_definitions(${BINARY_NAME} PRIVATE
  GLIB_VERSION_MIN_REQUIRED=GLIB_VERSION_2_72
  GLIB_VERSION_MAX_ALLOWED=GLIB_VERSION_2_72)

# Add dependency libraries. Add any application-specific dependencies here.
target_link_libraries(${BINARY_NAME} PRIVATE flutter)
target_link_libraries(${BINARY_NAME} PRIVATE PkgConfig::GTK)
# The remote screens' textures (pl_view.cc): OpenGL through libepoxy (GTK's own), libpl_client.so by dlopen.
pkg_check_modules(EPOXY REQUIRED IMPORTED_TARGET epoxy)
target_link_libraries(${BINARY_NAME} PRIVATE PkgConfig::EPOXY ${CMAKE_DL_LIBS})

target_include_directories(${BINARY_NAME} PRIVATE "${CMAKE_SOURCE_DIR}")
