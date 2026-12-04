# Windows builds: C built from sources by CMake (libopus) takes the C runtime linked into the program, as
# Rust does with crt-static (.cargo/config.toml). Otherwise it takes the DLL one: LNK4098, and the program
# would need VCRUNTIME140.dll again on a clean Windows (20/11/2026).
# Passed by scripts/build-windows.ps1 as cmake-rs's CMAKE_TOOLCHAIN_FILE for the MSVC target.
set(OPUS_STATIC_RUNTIME ON CACHE BOOL "libopus with the static C runtime" FORCE)
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded" CACHE STRING "the static C runtime" FORCE)
