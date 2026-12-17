// Flutter's Linux engine and the texture unit it draws from (ΓΝΩΣΤΑ-BUG 04/12/2026, «Send files here»).
//
// Where glBlitFramebuffer is not used (NVIDIA's drivers, Vivante's and ARM's: fl_opengl_manager.cc), the engine
// puts each frame in the window by drawing the frame's texture with a shader (fl_compositor_opengl.cc,
// composite_layer). It binds that texture to whichever texture unit is active, but its shader reads unit 0. It
// does this on the context Skia has just drawn the frame on, and Skia leaves its last unit active after an upload
// (GrGLGpu::bindTextureToScratchUnit) when the textures drawn after it are already bound where they are needed.
// On such a frame the window showed a texture of Skia's instead, stretched over all of it: on 04/12/2026 the two
// buttons of the Files panel filled the whole window as soon as the pointer was over «Send files here» (NVIDIA
// RTX 3060, GNOME on Wayland; Flutter master 7a76e165, and the same code upstream on 17/12/2026). The engine also
// draws with the sampler object Skia left on unit 0 (measured on 17/12/2026), whose settings then apply instead
// of the frame texture's own: one asking for mipmaps the frame does not have draws it black.
//
// pl_gl_draw_from_unit_zero() puts our glDrawArrays in libepoxy's place, which the engine calls OpenGL through
// (Skia does not). With another unit active and a texture bound there, that texture is drawn from unit 0; and
// unit 0 draws with no sampler object, so a texture's own settings apply. Unit 0, its sampler and the active unit
// are put back as they were afterwards. GTK and our own drawing (pl_view.cc) draw from unit 0 already.

#include "pl_gl.h"

#include <dlfcn.h>
#include <epoxy/egl.h>
#include <epoxy/gl.h>

#include <atomic>
#include <initializer_list>

namespace {

using DrawArrays = void(EPOXY_CALLSPEC*)(GLenum mode, GLint first, GLsizei count);

std::atomic<DrawArrays> real{nullptr};

// The driver's own glDrawArrays: libepoxy's would be this function again once it is replaced.
DrawArrays real_draw_arrays() {
  DrawArrays draw = real.load(std::memory_order_acquire);
  if (draw != nullptr) return draw;
  draw = reinterpret_cast<DrawArrays>(eglGetProcAddress("glDrawArrays"));
  for (const char* lib : {"libGLESv2.so.2", "libOpenGL.so.0", "libGL.so.1"}) {
    if (draw != nullptr) break;
    void* handle = dlopen(lib, RTLD_LAZY | RTLD_NOLOAD);
    if (handle != nullptr) draw = reinterpret_cast<DrawArrays>(dlsym(handle, "glDrawArrays"));
  }
  real.store(draw, std::memory_order_release);
  return draw;
}

void EPOXY_CALLSPEC draw_arrays(GLenum mode, GLint first, GLsizei count) {
  DrawArrays draw = real_draw_arrays();
  if (draw == nullptr) return;
  GLint unit = GL_TEXTURE0;
  glGetIntegerv(GL_ACTIVE_TEXTURE, &unit);
  GLint texture = 0, before = 0;
  if (unit != GL_TEXTURE0) {
    glGetIntegerv(GL_TEXTURE_BINDING_2D, &texture);
    if (texture == 0) {
      // Nothing bound where it was meant to be drawn from: drawn as before.
      draw(mode, first, count);
      return;
    }
    glActiveTexture(GL_TEXTURE0);
    glGetIntegerv(GL_TEXTURE_BINDING_2D, &before);
    glBindTexture(GL_TEXTURE_2D, static_cast<GLuint>(texture));
  }
  GLint sampler = 0;
  if (pl_gl_has_samplers()) {
    glGetIntegerv(GL_SAMPLER_BINDING, &sampler);
    if (sampler != 0) glBindSampler(0, 0);
  }
  draw(mode, first, count);
  if (sampler != 0) glBindSampler(0, static_cast<GLuint>(sampler));
  if (unit != GL_TEXTURE0) {
    glBindTexture(GL_TEXTURE_2D, static_cast<GLuint>(before));
    glActiveTexture(static_cast<GLenum>(unit));
  }
}

}  // namespace

bool pl_gl_has_samplers() {
  return epoxy_is_desktop_gl() ? epoxy_gl_version() >= 33 : epoxy_gl_version() >= 30;
}

void pl_gl_draw_from_unit_zero() {
  epoxy_glDrawArrays = draw_arrays;
}
