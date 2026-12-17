#include <stdio.h>
#include <unistd.h>

#include "my_application.h"
#include "pl_gl.h"

int main(int argc, char** argv) {
  // Before any OpenGL: the window's picture is drawn from the right texture unit (pl_gl.cc).
  pl_gl_draw_from_unit_zero();
  int status;
  {
    g_autoptr(MyApplication) app = my_application_new();
    status = g_application_run(G_APPLICATION(app), argc, argv);
  }
  // Out without the exit handlers. Mesa's handler frees its state while a Flutter engine thread can still be
  // inside EGL, and the heap broke on close: "corrupted double-linked list", SIGABRT and Ubuntu's "closed
  // unexpectedly" window (30/11/2026, VM 301, Mesa's software rendering, 1 close in 2; the core dump had the main
  // thread in libgallium's exit handler and an engine thread in libEGL_mesa). Nothing of ours waits for them:
  // the settings and the tailnet's state are on disk already.
  fflush(nullptr);
  _exit(status);
}
