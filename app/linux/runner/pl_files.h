#ifndef PL_FILES_H_
#define PL_FILES_H_

#include <flutter_linux/flutter_linux.h>

// The owner's files (M12), the Linux side of Dart's "portlight/view" channel:
// - files dropped on the window (from Files, a browser…): "dragEnter", "dragLeave", then "drop" with their paths;
// - "pickFiles": the desktop's own window to choose files, answered with their paths (none: cancelled);
// - "downloads": this user's Downloads folder (XDG, in their language);
// - "showFile": a file or folder shown in the file manager, selected.
void pl_files_attach(GtkWindow* window, FlMethodChannel* channel);

// Whether the call was one of the above (it is then answered, now or when the user has chosen).
bool pl_files_on_call(FlMethodCall* call);

#endif  // PL_FILES_H_
