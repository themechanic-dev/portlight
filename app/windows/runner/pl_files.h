#ifndef RUNNER_PL_FILES_H_
#define RUNNER_PL_FILES_H_

#include <flutter/encodable_value.h>
#include <flutter/method_channel.h>
#include <windows.h>

#include <memory>

// The owner's files (M12), the Windows side of linux/runner/pl_files.cc, on Dart's "portlight/view" channel:
// files dropped on the window (Explorer), "pickFiles", "downloads", "showFile".
// `view` is the Flutter view's own window (the drop lands there); `top` the app's window (dialogs over it).
void PlFilesRegister(HWND view, HWND top, flutter::MethodChannel<flutter::EncodableValue>* channel);

// Before the channel goes away.
void PlFilesUnregister();

// Whether the call was one of the above (it is then answered).
bool PlFilesOnCall(const flutter::MethodCall<flutter::EncodableValue>& call,
                   std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>& result);

#endif  // RUNNER_PL_FILES_H_
