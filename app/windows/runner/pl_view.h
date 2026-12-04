#ifndef RUNNER_PL_VIEW_H_
#define RUNNER_PL_VIEW_H_

#include <flutter/flutter_view_controller.h>
#include <windows.h>

// The remote screens as textures, full screen and the window's state, for Dart's "portlight/view" channel
// (the Windows side of linux/runner/pl_view.cc).
void PlViewRegister(flutter::FlutterViewController* controller, HWND window);

// The window's messages it needs to see (it never takes one away from Flutter).
void PlViewOnMessage(HWND window, UINT message, WPARAM wparam, LPARAM lparam);

// The title bar's look the app asked for ("darkFrame"): 1 dark, 0 light, -1 not asked (Windows' own theme).
int PlViewFrameDark();

// Before the Flutter view goes away.
void PlViewUnregister();

#endif  // RUNNER_PL_VIEW_H_
