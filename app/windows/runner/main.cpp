#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>
#include <ole2.h>

#include "flutter_window.h"
#include "utils.h"

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command) {
  // Where stdout and stderr already go (a file, when started with "> log 2>&1"): attaching to the parent's
  // console points the standard handles at that console, and the app core (Rust) writes through them, so
  // its lines missed the file (20/11/2026). They are put back after.
  const HANDLE given_out = ::GetStdHandle(STD_OUTPUT_HANDLE);
  const HANDLE given_err = ::GetStdHandle(STD_ERROR_HANDLE);
  const auto redirected = [](HANDLE h) {
    return h != nullptr && h != INVALID_HANDLE_VALUE && ::GetFileType(h) != FILE_TYPE_CHAR;
  };
  // Attach to console when present (e.g., 'flutter run') or create a
  // new console when running with a debugger.
  if (!::AttachConsole(ATTACH_PARENT_PROCESS) && ::IsDebuggerPresent()) {
    CreateAndAttachConsole();
  }
  if (redirected(given_out)) {
    ::SetStdHandle(STD_OUTPUT_HANDLE, given_out);
  }
  if (redirected(given_err)) {
    ::SetStdHandle(STD_ERROR_HANDLE, given_err);
  }

  // COM for the library and the plugins, and OLE on top (an apartment of this thread, as before): files
  // dropped from Explorer (M12) need it.
  ::OleInitialize(nullptr);

  flutter::DartProject project(L"data");

  std::vector<std::string> command_line_arguments =
      GetCommandLineArguments();

  project.set_dart_entrypoint_arguments(std::move(command_line_arguments));

  FlutterWindow window(project);
  Win32Window::Point origin(10, 10);
  Win32Window::Size size(1280, 800);
  if (!window.Create(L"Portlight", origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessage(&msg, nullptr, 0, 0)) {
    ::TranslateMessage(&msg);
    ::DispatchMessage(&msg);
  }

  ::OleUninitialize();
  return EXIT_SUCCESS;
}
