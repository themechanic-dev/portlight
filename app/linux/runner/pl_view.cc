// The remote screens on the graphics card (M3, 19/11/2026).
//
// The app core (Rust, libpl_client.so) decodes each remote screen into YUV 4:2:0 planes. Here each screen
// is an FlTextureGL: when Flutter draws it, the three planes go up to the graphics card as they are (half
// the bytes of RGBA, no conversion on the processor) and a shader turns them into colour (BT.709, full
// range: the agent's encoder) in a texture of the screen's size, which Flutter then draws scaled.
//
// New pictures are announced from the decoders' threads; Flutter is told on the main thread, at most once
// per texture until it has drawn it.

#include "pl_view.h"

#include "pl_files.h"
#include "pl_gl.h"

#include <dlfcn.h>
#include <epoxy/gl.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <climits>
#include <cstdint>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <utility>
#include <vector>

namespace {

// --- libpl_client.so (the same instance Dart uses: one file, loaded once) --------------------------------

struct PlFrame {
  uint32_t width;
  uint32_t height;
  const uint8_t* y;
  const uint8_t* u;
  const uint8_t* v;
  uint32_t y_stride;
  uint32_t uv_stride;
  uint64_t seq;
};

using PictureCallback = void (*)(void* user, uint64_t session, uint16_t surface);
using FrameAcquireFn = int32_t (*)(uint64_t session, uint16_t surface, PlFrame* frame);
using OnPictureFn = void (*)(uint64_t session, PictureCallback callback, void* user);

struct Core {
  FrameAcquireFn frame_acquire = nullptr;
  OnPictureFn on_picture = nullptr;
};

const Core& core() {
  static Core c = [] {
    Core out;
    // Next to the executable, in the bundle's lib/ (as Dart finds it).
    char exe[PATH_MAX] = {0};
    ssize_t n = readlink("/proc/self/exe", exe, sizeof(exe) - 1);
    std::string dir = n > 0 ? std::string(exe, static_cast<size_t>(n)) : std::string();
    dir = dir.substr(0, dir.find_last_of('/'));
    void* lib = dlopen((dir + "/lib/libpl_client.so").c_str(), RTLD_NOW | RTLD_GLOBAL);
    if (lib == nullptr) lib = dlopen("libpl_client.so", RTLD_NOW | RTLD_GLOBAL);
    if (lib == nullptr) {
      g_warning("portlight: libpl_client.so not found: %s", dlerror());
      return out;
    }
    out.frame_acquire = reinterpret_cast<FrameAcquireFn>(dlsym(lib, "pl_frame_acquire"));
    out.on_picture = reinterpret_cast<OnPictureFn>(dlsym(lib, "pl_session_on_picture"));
    return out;
  }();
  return c;
}

// --- GL ------------------------------------------------------------------------------------------------

// Whatever Flutter had bound comes back as it was: its own drawing goes on right after ours. Skia's sampler
// objects are taken off units 0-2 meanwhile (one was on unit 0 during our drawing, measured 17/12/2026): with
// one bound, its settings apply instead of our planes' own.
class SavedGl {
 public:
  SavedGl() {
    glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &draw_fb_);
    glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &read_fb_);
    glGetIntegerv(GL_VIEWPORT, viewport_);
    glGetIntegerv(GL_CURRENT_PROGRAM, &program_);
    glGetIntegerv(GL_ACTIVE_TEXTURE, &active_);
    samplers_on_ = pl_gl_has_samplers();
    for (int i = 0; i < 3; i++) {
      glActiveTexture(GL_TEXTURE0 + i);
      glGetIntegerv(GL_TEXTURE_BINDING_2D, &textures_[i]);
      if (samplers_on_) {
        glGetIntegerv(GL_SAMPLER_BINDING, &samplers_[i]);
        if (samplers_[i] != 0) glBindSampler(i, 0);
      }
    }
    glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &vao_);
    glGetIntegerv(GL_ARRAY_BUFFER_BINDING, &array_buffer_);
    glGetIntegerv(GL_PIXEL_UNPACK_BUFFER_BINDING, &unpack_buffer_);
    glGetIntegerv(GL_UNPACK_ALIGNMENT, &unpack_alignment_);
    glGetIntegerv(GL_UNPACK_ROW_LENGTH, &unpack_row_length_);
    blend_ = glIsEnabled(GL_BLEND);
    scissor_ = glIsEnabled(GL_SCISSOR_TEST);
    glGetIntegerv(GL_SCISSOR_BOX, scissor_box_);
    depth_ = glIsEnabled(GL_DEPTH_TEST);
    stencil_ = glIsEnabled(GL_STENCIL_TEST);
    cull_ = glIsEnabled(GL_CULL_FACE);
  }

  ~SavedGl() {
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, draw_fb_);
    glBindFramebuffer(GL_READ_FRAMEBUFFER, read_fb_);
    glViewport(viewport_[0], viewport_[1], viewport_[2], viewport_[3]);
    glScissor(scissor_box_[0], scissor_box_[1], scissor_box_[2], scissor_box_[3]);
    glUseProgram(program_);
    for (int i = 0; i < 3; i++) {
      glActiveTexture(GL_TEXTURE0 + i);
      glBindTexture(GL_TEXTURE_2D, textures_[i]);
      if (samplers_[i] != 0) glBindSampler(i, static_cast<GLuint>(samplers_[i]));
    }
    glActiveTexture(active_);
    glBindVertexArray(vao_);
    glBindBuffer(GL_ARRAY_BUFFER, array_buffer_);
    glBindBuffer(GL_PIXEL_UNPACK_BUFFER, unpack_buffer_);
    glPixelStorei(GL_UNPACK_ALIGNMENT, unpack_alignment_);
    glPixelStorei(GL_UNPACK_ROW_LENGTH, unpack_row_length_);
    set(GL_BLEND, blend_);
    set(GL_SCISSOR_TEST, scissor_);
    set(GL_DEPTH_TEST, depth_);
    set(GL_STENCIL_TEST, stencil_);
    set(GL_CULL_FACE, cull_);
  }

 private:
  static void set(GLenum cap, GLboolean on) { on ? glEnable(cap) : glDisable(cap); }

  GLint draw_fb_ = 0, read_fb_ = 0, viewport_[4] = {0, 0, 0, 0}, program_ = 0, active_ = GL_TEXTURE0;
  GLint textures_[3] = {0, 0, 0}, samplers_[3] = {0, 0, 0}, vao_ = 0, array_buffer_ = 0, unpack_buffer_ = 0;
  bool samplers_on_ = false;
  GLint unpack_alignment_ = 4, unpack_row_length_ = 0;
  GLboolean blend_ = GL_FALSE, scissor_ = GL_FALSE, depth_ = GL_FALSE, stencil_ = GL_FALSE, cull_ = GL_FALSE;
  GLint scissor_box_[4] = {0, 0, 0, 0};
};

// A triangle that covers the whole target, from the vertex number alone (no vertex buffer).
const char* kVertex = R"(
out vec2 uv;
void main() {
  vec2 p = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
  uv = (p + 1.0) * 0.5;
  gl_Position = vec4(p, 0.0, 1.0);
}
)";

// BT.709, full range (the agent's encoder): the same sum as the core's yuv.rs.
const char* kFragment = R"(
uniform sampler2D plane_y;
uniform sampler2D plane_u;
uniform sampler2D plane_v;
in vec2 uv;
out vec4 colour;
void main() {
  float y = texture(plane_y, uv).r;
  float u = texture(plane_u, uv).r - 0.501961;
  float v = texture(plane_v, uv).r - 0.501961;
  colour = vec4(y + 1.5748 * v, y - 0.1873 * u - 0.4681 * v, y + 1.8556 * u, 1.0);
}
)";

GLuint compile(GLenum kind, const char* body) {
  // OpenGL ES 3 or desktop OpenGL 3.2+, whichever Flutter's context is.
  std::string src = epoxy_is_desktop_gl() ? "#version 150\n" : "#version 300 es\nprecision highp float;\n";
  src += body;
  const char* s = src.c_str();
  GLuint shader = glCreateShader(kind);
  glShaderSource(shader, 1, &s, nullptr);
  glCompileShader(shader);
  GLint ok = 0;
  glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
  if (!ok) {
    char log[1024] = {0};
    glGetShaderInfoLog(shader, sizeof(log), nullptr, log);
    g_warning("portlight: shader: %s", log);
    glDeleteShader(shader);
    return 0;
  }
  return shader;
}

}  // namespace

// --- The texture -----------------------------------------------------------------------------------------

G_DECLARE_FINAL_TYPE(PlScreenTexture, pl_screen_texture, PL, SCREEN_TEXTURE, FlTextureGL)

struct _PlScreenTexture {
  FlTextureGL parent_instance;
  uint64_t session;
  uint16_t surface;
  FlTextureRegistrar* registrar;  // not owned
  std::atomic<bool>* announced;   // a new picture already announced, not yet drawn
  std::atomic<bool>* registered;
  GLuint program, vao, planes[3], rgba, framebuffer;
  uint32_t width, height;
  bool failed;
  // The last picture's planes (packed): only the rows that changed go up and through the shader again.
  std::vector<uint8_t>* last[3];
};

G_DEFINE_TYPE(PlScreenTexture, pl_screen_texture, fl_texture_gl_get_type())

// The rows [first, last] of a plane that differ from the copy kept (which then becomes this plane); none:
// first > last. A new size: every row.
static void changed_rows(std::vector<uint8_t>& kept, uint32_t w, uint32_t h, const uint8_t* data, uint32_t stride,
                         uint32_t* first, uint32_t* last) {
  *first = UINT32_MAX;
  *last = 0;
  const size_t size = static_cast<size_t>(w) * h;
  const bool fresh = kept.size() != size;
  if (fresh) kept.resize(size);
  for (uint32_t row = 0; row < h; row++) {
    const uint8_t* now = data + static_cast<size_t>(row) * stride;
    uint8_t* before = kept.data() + static_cast<size_t>(row) * w;
    if (fresh || memcmp(now, before, w) != 0) {
      memcpy(before, now, w);
      if (*first == UINT32_MAX) *first = row;
      *last = row;
    }
  }
}

// Rows [first, last] of a plane go up (all of it on a new size).
static void upload(GLuint texture, GLint unit, uint32_t w, uint32_t h, const uint8_t* data, uint32_t stride,
                   bool resized, uint32_t first = 0, uint32_t last = UINT32_MAX) {
  glActiveTexture(GL_TEXTURE0 + unit);
  glBindTexture(GL_TEXTURE_2D, texture);
  glPixelStorei(GL_UNPACK_ROW_LENGTH, static_cast<GLint>(stride));
  if (!resized && (first > 0 || last < h - 1)) {
    if (first > last || first >= h) return;
    glTexSubImage2D(GL_TEXTURE_2D, 0, 0, static_cast<GLint>(first), static_cast<GLsizei>(w),
                    static_cast<GLsizei>(last - first + 1), GL_RED, GL_UNSIGNED_BYTE,
                    data + static_cast<size_t>(first) * stride);
    return;
  }
  if (resized) {
    glTexImage2D(GL_TEXTURE_2D, 0, GL_R8, static_cast<GLsizei>(w), static_cast<GLsizei>(h), 0, GL_RED,
                 GL_UNSIGNED_BYTE, data);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  } else {
    glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, static_cast<GLsizei>(w), static_cast<GLsizei>(h), GL_RED,
                    GL_UNSIGNED_BYTE, data);
  }
}

// Whether Flutter draws without a graphics card (Mesa's llvmpipe or softpipe): -1 not known yet. The screen view
// then scales the pictures without mipmaps, which on the processor cost more than the rest of the drawing
// (ΓΝΩΣΤΑ-BUG 26/11/2026, measured with perf 28/11/2026).
std::atomic<int> g_software_gl{-1};

static bool set_up(PlScreenTexture* self) {
  const char* renderer = reinterpret_cast<const char*>(glGetString(GL_RENDERER));
  g_software_gl.store(renderer != nullptr && (strstr(renderer, "llvmpipe") != nullptr ||
                                              strstr(renderer, "softpipe") != nullptr) ? 1 : 0);
  GLuint vs = compile(GL_VERTEX_SHADER, kVertex);
  GLuint fs = compile(GL_FRAGMENT_SHADER, kFragment);
  if (vs == 0 || fs == 0) return false;
  self->program = glCreateProgram();
  glAttachShader(self->program, vs);
  glAttachShader(self->program, fs);
  glLinkProgram(self->program);
  glDeleteShader(vs);
  glDeleteShader(fs);
  GLint ok = 0;
  glGetProgramiv(self->program, GL_LINK_STATUS, &ok);
  if (!ok) {
    g_warning("portlight: shader program does not link");
    return false;
  }
  glUseProgram(self->program);
  glUniform1i(glGetUniformLocation(self->program, "plane_y"), 0);
  glUniform1i(glGetUniformLocation(self->program, "plane_u"), 1);
  glUniform1i(glGetUniformLocation(self->program, "plane_v"), 2);
  glGenVertexArrays(1, &self->vao);
  glGenTextures(3, self->planes);
  glGenTextures(1, &self->rgba);
  glGenFramebuffers(1, &self->framebuffer);
  return true;
}

static gboolean pl_screen_texture_populate(FlTextureGL* texture, uint32_t* target, uint32_t* name,
                                           uint32_t* width, uint32_t* height, GError** error) {
  PlScreenTexture* self = PL_SCREEN_TEXTURE(texture);
  self->announced->store(false);
  if (self->failed || core().frame_acquire == nullptr) {
    g_set_error(error, g_quark_from_static_string("portlight"), 1, "no picture path");
    return FALSE;
  }
  PlFrame frame = {};
  int32_t fresh = core().frame_acquire(self->session, self->surface, &frame);
  if (fresh < 0 && self->rgba == 0) {
    g_set_error(error, g_quark_from_static_string("portlight"), 2, "no picture yet");
    return FALSE;
  }
  if (fresh >= 0 && (fresh == 1 || self->width == 0)) {
    SavedGl saved;
    if (self->program == 0 && !set_up(self)) {
      self->failed = true;
      g_set_error(error, g_quark_from_static_string("portlight"), 3, "no shader");
      return FALSE;
    }
    bool resized = frame.width != self->width || frame.height != self->height;
    glBindBuffer(GL_PIXEL_UNPACK_BUFFER, 0);
    glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
    uint32_t cw = (frame.width + 1) / 2, ch = (frame.height + 1) / 2;
    // Only the rows that changed (ΓΝΩΣΤΑ-BUG 26/11/2026: a blinking cursor redrew the whole screen; without a
    // graphics card every row costs the processor). In luma rows: a chroma row covers two.
    uint32_t f[3], l[3];
    changed_rows(*self->last[0], frame.width, frame.height, frame.y, frame.y_stride, &f[0], &l[0]);
    changed_rows(*self->last[1], cw, ch, frame.u, frame.uv_stride, &f[1], &l[1]);
    changed_rows(*self->last[2], cw, ch, frame.v, frame.uv_stride, &f[2], &l[2]);
    uint32_t first = f[0], last = l[0];
    for (int i = 1; i < 3; i++) {
      if (f[i] <= l[i]) {
        first = std::min(first, f[i] * 2);
        last = std::max(last, std::min(l[i] * 2 + 1, frame.height - 1));
      }
    }
    if (resized) {
      first = 0;
      last = frame.height - 1;
    }
    if (first > last) {
      // The same picture again: nothing to do.
      *target = GL_TEXTURE_2D;
      *name = self->rgba;
      *width = self->width;
      *height = self->height;
      return TRUE;
    }
    upload(self->planes[0], 0, frame.width, frame.height, frame.y, frame.y_stride, resized, first, last);
    upload(self->planes[1], 1, cw, ch, frame.u, frame.uv_stride, resized, first / 2, last / 2);
    upload(self->planes[2], 2, cw, ch, frame.v, frame.uv_stride, resized, first / 2, last / 2);
    if (resized) {
      glActiveTexture(GL_TEXTURE0);
      glBindTexture(GL_TEXTURE_2D, self->rgba);
      glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, static_cast<GLsizei>(frame.width),
                   static_cast<GLsizei>(frame.height), 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
      glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
      glBindFramebuffer(GL_DRAW_FRAMEBUFFER, self->framebuffer);
      glFramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, self->rgba, 0);
      self->width = frame.width;
      self->height = frame.height;
    }
    for (int i = 0; i < 3; i++) {
      glActiveTexture(GL_TEXTURE0 + i);
      glBindTexture(GL_TEXTURE_2D, self->planes[i]);
    }
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, self->framebuffer);
    glViewport(0, 0, static_cast<GLsizei>(self->width), static_cast<GLsizei>(self->height));
    glDisable(GL_BLEND);
    // The shader runs over the changed rows only; the rest of the colour texture stays as it was.
    glEnable(GL_SCISSOR_TEST);
    glScissor(0, static_cast<GLint>(first), static_cast<GLsizei>(self->width), static_cast<GLsizei>(last - first + 1));
    glDisable(GL_DEPTH_TEST);
    glDisable(GL_STENCIL_TEST);
    glDisable(GL_CULL_FACE);
    glUseProgram(self->program);
    glBindVertexArray(self->vao);
    // Unit 0 active: the planes are on units 0-2, each named by its sampler uniform, and pl_gl.cc's glDrawArrays
    // would move the texture of any other active unit to unit 0.
    glActiveTexture(GL_TEXTURE0);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    glDisable(GL_SCISSOR_TEST);
  }
  *target = GL_TEXTURE_2D;
  *name = self->rgba;
  *width = self->width;
  *height = self->height;
  return TRUE;
}

static void pl_screen_texture_dispose(GObject* object) {
  PlScreenTexture* self = PL_SCREEN_TEXTURE(object);
  // GL names are left to the context's end: dispose may run without Flutter's context current.
  delete self->announced;
  self->announced = nullptr;
  delete self->registered;
  self->registered = nullptr;
  for (auto& plane : self->last) {
    delete plane;
    plane = nullptr;
  }
  G_OBJECT_CLASS(pl_screen_texture_parent_class)->dispose(object);
}

static void pl_screen_texture_class_init(PlScreenTextureClass* klass) {
  FL_TEXTURE_GL_CLASS(klass)->populate = pl_screen_texture_populate;
  G_OBJECT_CLASS(klass)->dispose = pl_screen_texture_dispose;
}

static void pl_screen_texture_init(PlScreenTexture* self) {
  self->announced = new std::atomic<bool>(false);
  self->registered = new std::atomic<bool>(false);
  for (auto& plane : self->last) plane = new std::vector<uint8_t>();
}

// --- Sessions and their textures -------------------------------------------------------------------------

namespace {

struct Registry {
  std::mutex lock;
  FlTextureRegistrar* registrar = nullptr;
  GtkWindow* window = nullptr;  // for full screen
  FlMethodChannel* channel = nullptr;  // to tell Dart when the window becomes the active one
  // session -> surface -> texture (one reference held here)
  std::map<uint64_t, std::map<uint16_t, PlScreenTexture*>> textures;
};

Registry& registry() {
  static Registry r;
  return r;
}

gboolean announce_on_main(gpointer data) {
  auto* t = static_cast<PlScreenTexture*>(data);
  if (t->registered != nullptr && t->registered->load()) {
    fl_texture_registrar_mark_texture_frame_available(t->registrar, FL_TEXTURE(t));
  }
  g_object_unref(t);
  return G_SOURCE_REMOVE;
}

// From a decoder's thread: a new picture for (session, surface).
void on_picture(void* /*user*/, uint64_t session, uint16_t surface) {
  Registry& r = registry();
  std::lock_guard<std::mutex> guard(r.lock);
  auto s = r.textures.find(session);
  if (s == r.textures.end()) return;
  auto t = s->second.find(surface);
  if (t == s->second.end()) return;
  PlScreenTexture* texture = t->second;
  if (texture->announced->exchange(true)) return;  // Flutter has not drawn the last one yet
  g_object_ref(texture);
  g_idle_add(announce_on_main, texture);
}

int64_t texture_for(uint64_t session, uint16_t surface) {
  Registry& r = registry();
  bool first;
  PlScreenTexture* texture;
  {
    std::lock_guard<std::mutex> guard(r.lock);
    auto& by_surface = r.textures[session];
    first = by_surface.empty();
    auto found = by_surface.find(surface);
    if (found != by_surface.end()) return fl_texture_get_id(FL_TEXTURE(found->second));
    texture = PL_SCREEN_TEXTURE(g_object_new(pl_screen_texture_get_type(), nullptr));
    texture->session = session;
    texture->surface = surface;
    texture->registrar = r.registrar;
    by_surface[surface] = texture;
  }
  fl_texture_registrar_register_texture(r.registrar, FL_TEXTURE(texture));
  texture->registered->store(true);
  if (first && core().on_picture != nullptr) core().on_picture(session, on_picture, nullptr);
  // A picture may already be there.
  fl_texture_registrar_mark_texture_frame_available(r.registrar, FL_TEXTURE(texture));
  return fl_texture_get_id(FL_TEXTURE(texture));
}

void release(uint64_t session) {
  Registry& r = registry();
  std::map<uint16_t, PlScreenTexture*> gone;
  if (core().on_picture != nullptr) core().on_picture(session, nullptr, nullptr);
  {
    std::lock_guard<std::mutex> guard(r.lock);
    auto s = r.textures.find(session);
    if (s == r.textures.end()) return;
    gone = std::move(s->second);
    r.textures.erase(s);
  }
  for (auto& [surface, texture] : gone) {
    texture->registered->store(false);
    fl_texture_registrar_unregister_texture(r.registrar, FL_TEXTURE(texture));
    g_object_unref(texture);
  }
}

// A dark theme's light twin, by its name: "Yaru-dark" → "Yaru", "Breeze-Dark" → "Breeze", "Adwaita-dark" →
// "Adwaita"; nullptr for a theme that is not a "-dark" one. (A twin that is not installed: GTK takes Adwaita, light
// too.)
gchar* light_twin(const gchar* theme) {
  static const char kDark[] = "-dark";
  const size_t k = sizeof(kDark) - 1;
  const size_t n = theme == nullptr ? 0 : strlen(theme);
  if (n <= k || g_ascii_strcasecmp(theme + n - k, kDark) != 0) return nullptr;
  return g_strndup(theme, n - k);
}

// Full screen takes every key, the desktop's own shortcuts too (20/11/2026, his «Όλα τα πλήκτρα μέσα»), as
// GNOME Boxes and Remmina do: the Win key alone, Alt+Tab and the rest go to the remote computer. On Wayland a
// keyboard grab asks the compositor to inhibit its shortcuts (GNOME asks the user once; Super+Esc gives them
// back). Not on X11: there it is a real grab, with no way out from the keyboard. Dictation tools that read
// the keyboard device itself (Spokenly does) still hear their shortcuts.
void all_keys_here(GtkWindow* window, bool on) {
  GdkDisplay* display = gtk_widget_get_display(GTK_WIDGET(window));
  if (g_strcmp0(G_OBJECT_TYPE_NAME(display), "GdkWaylandDisplay") != 0) return;
  GdkSeat* seat = gdk_display_get_default_seat(display);
  GdkWindow* gdk_window = gtk_widget_get_window(GTK_WIDGET(window));
  if (seat == nullptr || gdk_window == nullptr) return;
  if (!on) {
    gdk_seat_ungrab(seat);
    return;
  }
  GdkGrabStatus status =
      gdk_seat_grab(seat, gdk_window, GDK_SEAT_CAPABILITY_KEYBOARD, FALSE, nullptr, nullptr, nullptr, nullptr);
  if (status != GDK_GRAB_SUCCESS) g_warning("full screen: the desktop's shortcuts stay (grab %d)", status);
}

void on_call(FlMethodChannel* /*channel*/, FlMethodCall* call, gpointer /*user*/) {
  const gchar* method = fl_method_call_get_name(call);
  FlValue* args = fl_method_call_get_args(call);
  g_autoptr(FlMethodResponse) response = nullptr;
  auto arg = [&](const char* key) -> int64_t {
    if (args == nullptr || fl_value_get_type(args) != FL_VALUE_TYPE_MAP) return -1;
    FlValue* v = fl_value_lookup_string(args, key);
    return v != nullptr && fl_value_get_type(v) == FL_VALUE_TYPE_INT ? fl_value_get_int(v) : -1;
  };
  if (strcmp(method, "texture") == 0) {
    int64_t session = arg("session"), surface = arg("surface");
    if (session <= 0 || surface < 0 || surface > 0xFFFF) {
      response = FL_METHOD_RESPONSE(fl_method_error_response_new("args", "session and surface", nullptr));
    } else {
      int64_t id = texture_for(static_cast<uint64_t>(session), static_cast<uint16_t>(surface));
      response = FL_METHOD_RESPONSE(fl_method_success_response_new(fl_value_new_int(id)));
    }
  } else if (strcmp(method, "fullscreen") == 0) {
    FlValue* on = args != nullptr && fl_value_get_type(args) == FL_VALUE_TYPE_MAP ? fl_value_lookup_string(args, "on") : nullptr;
    GtkWindow* window = registry().window;
    if (window != nullptr && on != nullptr && fl_value_get_type(on) == FL_VALUE_TYPE_BOOL) {
      const bool full = fl_value_get_bool(on);
      full ? gtk_window_fullscreen(window) : gtk_window_unfullscreen(window);
      all_keys_here(window, full);
    }
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(nullptr));
  } else if (strcmp(method, "softwareGl") == 0) {
    const int soft = g_software_gl.load();
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(soft < 0 ? nullptr : fl_value_new_bool(soft == 1)));
  } else if (strcmp(method, "darkFrame") == 0) {
    // The window's own title bar as dark, or as light, as the app (Settings → Appearance), not only as the
    // system's theme. "Prefer dark" off does not lighten a theme that is dark itself (29/11/2026, Ubuntu in its
    // dark style, "Yaru-dark": the title bar stayed dark with the app Light): Light then takes the theme's
    // light twin ("Yaru"), for this app only; Dark (or the system's choice) gives the system's theme back.
    FlValue* on = args != nullptr && fl_value_get_type(args) == FL_VALUE_TYPE_MAP ? fl_value_lookup_string(args, "on") : nullptr;
    if (on != nullptr && fl_value_get_type(on) == FL_VALUE_TYPE_BOOL) {
      GtkSettings* settings = gtk_settings_get_default();
      static gchar* system_theme = nullptr;  // the theme the system gave, before any change here
      if (system_theme == nullptr) g_object_get(settings, "gtk-theme-name", &system_theme, nullptr);
      const bool dark = fl_value_get_bool(on);
      g_autofree gchar* light = light_twin(system_theme);
      const gchar* wanted = !dark && light != nullptr ? light : system_theme;
      g_autofree gchar* now = nullptr;
      g_object_get(settings, "gtk-theme-name", &now, nullptr);
      if (wanted != nullptr && g_strcmp0(now, wanted) != 0) g_object_set(settings, "gtk-theme-name", wanted, nullptr);
      g_object_set(settings, "gtk-application-prefer-dark-theme", dark ? TRUE : FALSE, nullptr);
    }
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(nullptr));
  } else if (strcmp(method, "present") == 0) {
    // Claude asks for approval: the window comes to the front (Wayland may only flash it in the dock).
    if (registry().window != nullptr) gtk_window_present(registry().window);
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(nullptr));
  } else if (strcmp(method, "release") == 0) {
    int64_t session = arg("session");
    if (session > 0) release(static_cast<uint64_t>(session));
    response = FL_METHOD_RESPONSE(fl_method_success_response_new(nullptr));
  } else if (pl_files_on_call(call)) {
    return;  // the owner's files (M12) answer it themselves
  } else {
    response = FL_METHOD_RESPONSE(fl_method_not_implemented_response_new());
  }
  fl_method_call_respond(call, response, nullptr);
}

}  // namespace

// The window became (or stopped being) the one in use. Dart then puts a copy from the remote computer on the
// clipboard: Wayland takes a new clipboard only from the window in use, and Flutter's own app lifecycle on
// Linux does not change with it (19/11/2026, measured on GNOME 50).
void on_active_changed(GObject* window, GParamSpec*, gpointer) {
  FlMethodChannel* channel = registry().channel;
  if (channel == nullptr) return;
  g_autoptr(FlValue) active = fl_value_new_bool(gtk_window_is_active(GTK_WINDOW(window)));
  fl_method_channel_invoke_method(channel, "active", active, nullptr, nullptr, nullptr);
}

void pl_view_register(FlPluginRegistrar* registrar) {
  registry().registrar = fl_plugin_registrar_get_texture_registrar(registrar);
  FlView* view = fl_plugin_registrar_get_view(registrar);
  if (view != nullptr) registry().window = GTK_WINDOW(gtk_widget_get_toplevel(GTK_WIDGET(view)));
  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  FlMethodChannel* channel =
      fl_method_channel_new(fl_plugin_registrar_get_messenger(registrar), "portlight/view", FL_METHOD_CODEC(codec));
  fl_method_channel_set_method_call_handler(channel, on_call, nullptr, nullptr);
  registry().channel = channel;
  if (registry().window != nullptr) {
    g_signal_connect(registry().window, "notify::is-active", G_CALLBACK(on_active_changed), nullptr);
  }
  pl_files_attach(registry().window, channel);
}
