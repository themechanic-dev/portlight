// The remote screens on the graphics card, on Windows (M8, 20/11/2026): what linux/runner/pl_view.cc does
// with OpenGL, here with Direct3D 11.
//
// The app core (Rust, pl_client.dll) decodes each remote screen into YUV 4:2:0 planes. Each screen is a
// Flutter texture: when Flutter asks for it, the three planes go up to the graphics card as they are and a
// shader turns them into colour (BT.709, full range: the agent's encoder) in a texture of the screen's size,
// shared with Flutter's own Direct3D device (ANGLE) on the same graphics adapter. Two such textures take
// turns, so Flutter never reads the one being drawn. Where Flutter draws without the graphics card (no
// adapter: its software renderer), the colour is made on the processor instead.
//
// Full screen takes every key, as on Linux (his decision, 20/11/2026: «Όλα τα πλήκτρα μέσα»): the keys
// Windows keeps for itself (Win, Alt+Tab, Ctrl+Esc, Alt+Esc, Alt+F4) are caught by a low-level keyboard hook while
// the full-screen window is the one in use, and handed to Dart for the remote computer.

#include "pl_view.h"

#include "pl_files.h"

#include <d3d11.h>
#include <d3dcompiler.h>
#include <dwmapi.h>
#include <dxgi.h>
#include <flutter/encodable_value.h>
#include <flutter/method_channel.h>
#include <flutter/plugin_registrar_windows.h>
#include <flutter/standard_method_codec.h>
#include <flutter/texture_registrar.h>
#include <wrl/client.h>

#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <vector>

using Microsoft::WRL::ComPtr;

// What the app asked of the title bar ("darkFrame"): 1 dark, 0 light, -1 not asked (Windows' own theme).
static std::atomic<int> g_frame_dark{-1};

int PlViewFrameDark() {
  return g_frame_dark.load();
}

namespace {

// --- pl_client.dll (the same instance Dart uses: Windows loads a DLL once per process) -------------------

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
    // Next to the executable, by its full path.
    wchar_t exe[MAX_PATH] = {0};
    DWORD n = GetModuleFileNameW(nullptr, exe, MAX_PATH);
    std::wstring dir(exe, n);
    dir = dir.substr(0, dir.find_last_of(L'\\'));
    HMODULE lib = LoadLibraryW((dir + L"\\pl_client.dll").c_str());
    if (lib == nullptr) {
      OutputDebugStringW(L"portlight: pl_client.dll not found\n");
      return out;
    }
    out.frame_acquire = reinterpret_cast<FrameAcquireFn>(GetProcAddress(lib, "pl_frame_acquire"));
    out.on_picture = reinterpret_cast<OnPictureFn>(GetProcAddress(lib, "pl_session_on_picture"));
    return out;
  }();
  return c;
}

// --- Direct3D ------------------------------------------------------------------------------------------

// A triangle that covers the whole target from the vertex number alone, and BT.709 full range (the agent's
// encoder): the same sums as the Linux shader and the core's yuv.rs.
const char kShader[] = R"(
Texture2D plane_y : register(t0);
Texture2D plane_u : register(t1);
Texture2D plane_v : register(t2);
SamplerState linear_clamp : register(s0);
struct Out {
  float4 position : SV_Position;
  float2 uv : TEXCOORD0;
};
Out vs_main(uint id : SV_VertexID) {
  Out o;
  float2 p = float2(float((id & 1) << 2), float((id & 2) << 1)) - 1.0;
  o.position = float4(p, 0.0, 1.0);
  o.uv = float2((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
  return o;
}
float4 ps_main(Out i) : SV_Target {
  float y = plane_y.Sample(linear_clamp, i.uv).r;
  float u = plane_u.Sample(linear_clamp, i.uv).r - 0.501961;
  float v = plane_v.Sample(linear_clamp, i.uv).r - 0.501961;
  return float4(y + 1.5748 * v, y - 0.1873 * u - 0.4681 * v, y + 1.8556 * u, 1.0);
}
)";

void Log(const std::string& s) {
  std::string line = "portlight: " + s + "\n";
  OutputDebugStringA(line.c_str());
  fputs(line.c_str(), stderr);
  fflush(stderr);
}


// One device for every screen, on the adapter Flutter draws with. Made on the platform thread, then used
// only on Flutter's raster thread (where textures are asked for).
struct Gpu {
  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11DeviceContext> context;
  ComPtr<ID3D11VertexShader> vs;
  ComPtr<ID3D11PixelShader> ps;
  ComPtr<ID3D11SamplerState> sampler;
  ComPtr<ID3D11RasterizerState> raster;
  ComPtr<ID3D11Query> done;

  static std::unique_ptr<Gpu> Create(IDXGIAdapter* adapter) {
    auto g = std::make_unique<Gpu>();
    const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0};
    HRESULT hr = D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT, levels,
                                   ARRAYSIZE(levels), D3D11_SDK_VERSION, &g->device, nullptr, &g->context);
    if (FAILED(hr)) {
      Log("Direct3D 11 device: " + std::to_string(hr));
      return nullptr;
    }
    ComPtr<ID3DBlob> code, errors;
    auto compile = [&](const char* entry, const char* target) -> bool {
      code.Reset();
      errors.Reset();
      hr = D3DCompile(kShader, sizeof(kShader) - 1, "pl_view", nullptr, nullptr, entry, target,
                      D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors);
      if (FAILED(hr)) {
        Log(std::string("shader ") + entry + ": " +
            (errors ? std::string(static_cast<const char*>(errors->GetBufferPointer()), errors->GetBufferSize())
                    : std::to_string(hr)));
        return false;
      }
      return true;
    };
    if (!compile("vs_main", "vs_4_0") ||
        FAILED(g->device->CreateVertexShader(code->GetBufferPointer(), code->GetBufferSize(), nullptr, &g->vs))) {
      return nullptr;
    }
    if (!compile("ps_main", "ps_4_0") ||
        FAILED(g->device->CreatePixelShader(code->GetBufferPointer(), code->GetBufferSize(), nullptr, &g->ps))) {
      return nullptr;
    }
    D3D11_SAMPLER_DESC s = {};
    s.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    s.AddressU = s.AddressV = s.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    s.MaxLOD = D3D11_FLOAT32_MAX;
    // Nothing culled: Direct3D's default drops triangles facing away, and which way ours faces is not its
    // business (OpenGL culls nothing by default; the first picture here stayed black, 20/11/2026).
    D3D11_RASTERIZER_DESC rd = {};
    rd.FillMode = D3D11_FILL_SOLID;
    rd.CullMode = D3D11_CULL_NONE;
    rd.DepthClipEnable = TRUE;
    D3D11_QUERY_DESC q = {D3D11_QUERY_EVENT, 0};
    if (FAILED(g->device->CreateSamplerState(&s, &g->sampler)) || FAILED(g->device->CreateRasterizerState(&rd, &g->raster)) ||
        FAILED(g->device->CreateQuery(&q, &g->done))) {
      return nullptr;
    }
    return g;
  }
};

// The colour on the processor, for Flutter's software renderer: RGBA, 4 bytes a pixel.
void ToRgba(const PlFrame& f, std::vector<uint8_t>& out) {
  out.resize(static_cast<size_t>(f.width) * f.height * 4);
  auto clamp = [](float c) { return static_cast<uint8_t>(std::min(255.0f, std::max(0.0f, c + 0.5f))); };
  for (uint32_t row = 0; row < f.height; row++) {
    const uint8_t* y = f.y + static_cast<size_t>(row) * f.y_stride;
    const uint8_t* u = f.u + static_cast<size_t>(row / 2) * f.uv_stride;
    const uint8_t* v = f.v + static_cast<size_t>(row / 2) * f.uv_stride;
    uint8_t* px = out.data() + static_cast<size_t>(row) * f.width * 4;
    for (uint32_t col = 0; col < f.width; col++) {
      float yy = y[col], uu = u[col / 2] - 128.0f, vv = v[col / 2] - 128.0f;
      px[0] = clamp(yy + 1.5748f * vv);
      px[1] = clamp(yy - 0.1873f * uu - 0.4681f * vv);
      px[2] = clamp(yy + 1.8556f * uu);
      px[3] = 255;
      px += 4;
    }
  }
}

// --- One remote screen's texture ---------------------------------------------------------------------

class ScreenTexture {
 public:
  ScreenTexture(uint64_t session, uint16_t surface, Gpu* gpu) : session_(session), surface_(surface), gpu_(gpu) {
    if (gpu_ != nullptr) {
      variant_ = std::make_unique<flutter::TextureVariant>(flutter::GpuSurfaceTexture(
          kFlutterDesktopGpuSurfaceTypeDxgiSharedHandle,
          [this](size_t, size_t) -> const FlutterDesktopGpuSurfaceDescriptor* { return Surface(); }));
    } else {
      variant_ = std::make_unique<flutter::TextureVariant>(
          flutter::PixelBufferTexture([this](size_t, size_t) -> const FlutterDesktopPixelBuffer* { return Pixels(); }));
    }
  }

  flutter::TextureVariant* variant() { return variant_.get(); }
  std::atomic<bool> announced{false};  // a new picture already announced, not yet taken
  int64_t id = -1;

 private:
  // Flutter's raster thread: the newest picture in one of the two shared textures.
  const FlutterDesktopGpuSurfaceDescriptor* Surface() {
    announced.store(false);
    if (core().frame_acquire == nullptr) return nullptr;
    PlFrame f = {};
    int32_t fresh = core().frame_acquire(session_, surface_, &f);
    if (fresh < 0 || (fresh == 0 && width_ != 0)) return width_ != 0 ? &descriptors_[current_] : nullptr;
    if ((f.width != width_ || f.height != height_) && !Resize(f.width, f.height)) return nullptr;
    ID3D11DeviceContext* c = gpu_->context.Get();
    c->UpdateSubresource(planes_[0].Get(), 0, nullptr, f.y, f.y_stride, 0);
    c->UpdateSubresource(planes_[1].Get(), 0, nullptr, f.u, f.uv_stride, 0);
    c->UpdateSubresource(planes_[2].Get(), 0, nullptr, f.v, f.uv_stride, 0);
    int next = 1 - current_;
    ID3D11RenderTargetView* target = targets_[next].Get();
    c->OMSetRenderTargets(1, &target, nullptr);
    D3D11_VIEWPORT viewport = {0, 0, static_cast<float>(width_), static_cast<float>(height_), 0, 1};
    c->RSSetViewports(1, &viewport);
    c->RSSetState(gpu_->raster.Get());
    c->IASetInputLayout(nullptr);
    c->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    c->VSSetShader(gpu_->vs.Get(), nullptr, 0);
    c->PSSetShader(gpu_->ps.Get(), nullptr, 0);
    ID3D11ShaderResourceView* views[3] = {views_[0].Get(), views_[1].Get(), views_[2].Get()};
    c->PSSetShaderResources(0, 3, views);
    ID3D11SamplerState* sampler = gpu_->sampler.Get();
    c->PSSetSamplers(0, 1, &sampler);
    static const bool flat = [] {
      char mode[16] = {0};
      GetEnvironmentVariableA("PORTLIGHT_TEXTURE", mode, sizeof(mode));
      return strcmp(mode, "flat") == 0;
    }();
    if (flat) {
      // PORTLIGHT_TEXTURE=flat (tests): the shared texture in one colour, to see whether Flutter shows it.
      const float magenta[4] = {1.0f, 0.0f, 1.0f, 1.0f};
      c->ClearRenderTargetView(target, magenta);
    } else {
      c->Draw(3, 0);
    }
    ID3D11ShaderResourceView* none[3] = {nullptr, nullptr, nullptr};
    c->PSSetShaderResources(0, 3, none);
    c->OMSetRenderTargets(0, nullptr, nullptr);
    // Flutter reads the texture on its own device: the picture must be finished on the card first.
    c->End(gpu_->done.Get());
    c->Flush();
    for (int i = 0; i < 2000 && c->GetData(gpu_->done.Get(), nullptr, 0, 0) == S_FALSE; i++) {
      Sleep(0);
    }
    current_ = next;
    return &descriptors_[current_];
  }

  bool Resize(uint32_t w, uint32_t h) {
    ID3D11Device* d = gpu_->device.Get();
    for (int i = 0; i < 3; i++) {
      D3D11_TEXTURE2D_DESC t = {};
      t.Width = i == 0 ? w : (w + 1) / 2;
      t.Height = i == 0 ? h : (h + 1) / 2;
      t.MipLevels = 1;
      t.ArraySize = 1;
      t.Format = DXGI_FORMAT_R8_UNORM;
      t.SampleDesc.Count = 1;
      t.Usage = D3D11_USAGE_DEFAULT;
      t.BindFlags = D3D11_BIND_SHADER_RESOURCE;
      planes_[i].Reset();
      views_[i].Reset();
      if (FAILED(d->CreateTexture2D(&t, nullptr, &planes_[i])) ||
          FAILED(d->CreateShaderResourceView(planes_[i].Get(), nullptr, &views_[i]))) {
        Log("the planes' textures");
        return false;
      }
    }
    for (int i = 0; i < 2; i++) {
      D3D11_TEXTURE2D_DESC t = {};
      t.Width = w;
      t.Height = h;
      t.MipLevels = 1;
      t.ArraySize = 1;
      t.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
      t.SampleDesc.Count = 1;
      t.Usage = D3D11_USAGE_DEFAULT;
      t.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
      t.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
      outputs_[i].Reset();
      targets_[i].Reset();
      ComPtr<IDXGIResource> shared;
      HANDLE handle = nullptr;
      if (FAILED(d->CreateTexture2D(&t, nullptr, &outputs_[i])) ||
          FAILED(d->CreateRenderTargetView(outputs_[i].Get(), nullptr, &targets_[i])) ||
          FAILED(outputs_[i].As(&shared)) || FAILED(shared->GetSharedHandle(&handle))) {
        Log("the shared textures");
        return false;
      }
      FlutterDesktopGpuSurfaceDescriptor& desc = descriptors_[i];
      desc = {};
      desc.struct_size = sizeof(desc);
      desc.handle = handle;
      desc.width = desc.visible_width = w;
      desc.height = desc.visible_height = h;
      desc.format = kFlutterDesktopPixelFormatBGRA8888;
    }
    width_ = w;
    height_ = h;
    return true;
  }

  // Flutter's raster thread, software renderer.
  const FlutterDesktopPixelBuffer* Pixels() {
    announced.store(false);
    if (core().frame_acquire == nullptr) return nullptr;
    PlFrame f = {};
    int32_t fresh = core().frame_acquire(session_, surface_, &f);
    if (fresh == 1 || (fresh == 0 && rgba_.empty())) {
      ToRgba(f, rgba_);
      pixels_.buffer = rgba_.data();
      pixels_.width = f.width;
      pixels_.height = f.height;
    }
    return rgba_.empty() ? nullptr : &pixels_;
  }

  uint64_t session_;
  uint16_t surface_;
  Gpu* gpu_;
  std::unique_ptr<flutter::TextureVariant> variant_;
  ComPtr<ID3D11Texture2D> planes_[3];
  ComPtr<ID3D11ShaderResourceView> views_[3];
  ComPtr<ID3D11Texture2D> outputs_[2];
  ComPtr<ID3D11RenderTargetView> targets_[2];
  FlutterDesktopGpuSurfaceDescriptor descriptors_[2] = {};
  int current_ = 0;
  uint32_t width_ = 0, height_ = 0;
  std::vector<uint8_t> rgba_;
  FlutterDesktopPixelBuffer pixels_ = {};
};

// --- Sessions, the window, the channel -----------------------------------------------------------------

// A new picture is announced on the platform thread, as on Linux (g_idle_add there).
constexpr UINT kAnnounce = WM_APP + 0x50;

struct Registry {
  std::mutex lock;
  HWND window = nullptr;
  flutter::TextureRegistrar* textures = nullptr;
  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel;
  std::unique_ptr<Gpu> gpu;
  bool gpu_tried = false;
  ComPtr<IDXGIAdapter> adapter;
  // session -> surface -> texture
  std::map<uint64_t, std::map<uint16_t, std::shared_ptr<ScreenTexture>>> screens;
  std::set<int64_t> live;  // texture ids still registered
  // Full screen.
  bool full = false;
  LONG style = 0;
  WINDOWPLACEMENT placement = {sizeof(WINDOWPLACEMENT)};
  HHOOK hook = nullptr;
  std::set<DWORD> caught;  // keys whose press the hook took (their release goes the same way)
};

Registry& registry() {
  static Registry r;
  return r;
}

// From a decoder's thread: a new picture for (session, surface).
void OnPicture(void*, uint64_t session, uint16_t surface) {
  Registry& r = registry();
  std::lock_guard<std::mutex> guard(r.lock);
  auto s = r.screens.find(session);
  if (s == r.screens.end()) return;
  auto t = s->second.find(surface);
  if (t == s->second.end() || t->second->id < 0) return;
  if (t->second->announced.exchange(true)) return;  // Flutter has not taken the last one yet
  PostMessage(r.window, kAnnounce, static_cast<WPARAM>(t->second->id), 0);
}

int64_t TextureFor(uint64_t session, uint16_t surface) {
  Registry& r = registry();
  if (!r.gpu_tried) {
    r.gpu_tried = true;
    // PORTLIGHT_TEXTURE=cpu: colour on the processor even with a graphics card (tests, and a way out).
    char mode[16] = {0};
    GetEnvironmentVariableA("PORTLIGHT_TEXTURE", mode, sizeof(mode));
    if (r.adapter && strcmp(mode, "cpu") != 0) r.gpu = Gpu::Create(r.adapter.Get());
    Log(r.gpu ? "remote screens drawn by the graphics card (Direct3D 11)" : "remote screens coloured on the processor");
  }
  std::shared_ptr<ScreenTexture> texture;
  bool first;
  {
    std::lock_guard<std::mutex> guard(r.lock);
    auto& by_surface = r.screens[session];
    first = by_surface.empty();
    auto found = by_surface.find(surface);
    if (found != by_surface.end()) return found->second->id;
    texture = std::make_shared<ScreenTexture>(session, surface, r.gpu.get());
    by_surface[surface] = texture;
  }
  int64_t id = r.textures->RegisterTexture(texture->variant());
  {
    std::lock_guard<std::mutex> guard(r.lock);
    texture->id = id;
    r.live.insert(id);
  }
  if (first && core().on_picture != nullptr) core().on_picture(session, OnPicture, nullptr);
  r.textures->MarkTextureFrameAvailable(id);  // a picture may already be there
  return id;
}

void Release(uint64_t session) {
  Registry& r = registry();
  if (core().on_picture != nullptr) core().on_picture(session, nullptr, nullptr);
  std::map<uint16_t, std::shared_ptr<ScreenTexture>> gone;
  {
    std::lock_guard<std::mutex> guard(r.lock);
    auto s = r.screens.find(session);
    if (s == r.screens.end()) return;
    gone = std::move(s->second);
    r.screens.erase(s);
    for (auto& [surface, texture] : gone) r.live.erase(texture->id);
  }
  for (auto& [surface, texture] : gone) {
    // The texture lives until Flutter has let it go.
    std::shared_ptr<ScreenTexture> keep = texture;
    r.textures->UnregisterTexture(texture->id, [keep]() {});
  }
}

// --- Keys Windows keeps for itself, in full screen ------------------------------------------------------

void SendKey(int64_t usage, bool down) {
  Registry& r = registry();
  if (!r.channel) return;
  flutter::EncodableMap args = {{flutter::EncodableValue("usage"), flutter::EncodableValue(usage)},
                                {flutter::EncodableValue("down"), flutter::EncodableValue(down)}};
  r.channel->InvokeMethod("key", std::make_unique<flutter::EncodableValue>(args));
}

// The remote computer's key (USB HID usage) for a key the hook takes.
int64_t HookedUsage(DWORD vk) {
  switch (vk) {
    case VK_LWIN: return 0x700E3;
    case VK_RWIN: return 0x700E7;
    case VK_TAB: return 0x7002B;
    case VK_ESCAPE: return 0x70029;
    case VK_F4: return 0x7003D;
  }
  return 0;
}

LRESULT CALLBACK KeyHook(int code, WPARAM wparam, LPARAM lparam) {
  Registry& r = registry();
  if (code == HC_ACTION && r.full && GetForegroundWindow() == r.window) {
    const auto* k = reinterpret_cast<const KBDLLHOOKSTRUCT*>(lparam);
    const bool down = wparam == WM_KEYDOWN || wparam == WM_SYSKEYDOWN;
    if ((k->flags & LLKHF_INJECTED) == 0) {
      int64_t usage = 0;
      const bool alt = (k->flags & LLKHF_ALTDOWN) != 0;
      const bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
      switch (k->vkCode) {
        case VK_LWIN:
        case VK_RWIN: usage = HookedUsage(k->vkCode); break;
        case VK_TAB: usage = alt ? 0x7002B : 0; break;
        case VK_ESCAPE: usage = (alt || ctrl) ? 0x70029 : 0; break;
        // Flutter gives every key pressed with Alt to Windows too, so Alt+F4 went to the computer and also
        // closed Portlight (29/11/2026, VM 300): here Windows never sees it.
        case VK_F4: usage = alt ? 0x7003D : 0; break;
      }
      // A release goes where its press went, whatever is held now.
      if (!down && r.caught.erase(k->vkCode) > 0) {
        usage = HookedUsage(k->vkCode);
      } else if (!down) {
        usage = 0;
      } else if (usage != 0) {
        r.caught.insert(k->vkCode);
      }
      if (usage != 0) {
        SendKey(usage, down);
        return 1;
      }
    }
  }
  return CallNextHookEx(nullptr, code, wparam, lparam);
}

void UpdateHook() {
  Registry& r = registry();
  const bool want = r.full && GetForegroundWindow() == r.window;
  if (want && r.hook == nullptr) {
    r.hook = SetWindowsHookExW(WH_KEYBOARD_LL, KeyHook, GetModuleHandleW(nullptr), 0);
    if (r.hook == nullptr) Log("full screen: the keyboard hook: " + std::to_string(GetLastError()));
  } else if (!want && r.hook != nullptr) {
    UnhookWindowsHookEx(r.hook);
    r.hook = nullptr;
    r.caught.clear();
  }
}

void SetFullscreen(bool on) {
  Registry& r = registry();
  HWND w = r.window;
  if (w == nullptr || on == r.full) return;
  if (on) {
    r.style = GetWindowLongW(w, GWL_STYLE);
    r.placement.length = sizeof(r.placement);
    GetWindowPlacement(w, &r.placement);
    MONITORINFO mi = {sizeof(mi)};
    GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mi);
    SetWindowLongW(w, GWL_STYLE, r.style & ~WS_OVERLAPPEDWINDOW);
    SetWindowPos(w, HWND_TOP, mi.rcMonitor.left, mi.rcMonitor.top, mi.rcMonitor.right - mi.rcMonitor.left,
                 mi.rcMonitor.bottom - mi.rcMonitor.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
  } else {
    SetWindowLongW(w, GWL_STYLE, r.style);
    SetWindowPlacement(w, &r.placement);
    SetWindowPos(w, nullptr, 0, 0, 0, 0,
                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
  }
  r.full = on;
  UpdateHook();
}

int64_t ArgInt(const flutter::EncodableValue* args, const char* key) {
  const auto* map = std::get_if<flutter::EncodableMap>(args);
  if (map == nullptr) return -1;
  auto it = map->find(flutter::EncodableValue(key));
  if (it == map->end()) return -1;
  if (const auto* i = std::get_if<int32_t>(&it->second)) return *i;
  if (const auto* l = std::get_if<int64_t>(&it->second)) return *l;
  return -1;
}

void OnCall(const flutter::MethodCall<flutter::EncodableValue>& call,
            std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result) {
  const std::string& method = call.method_name();
  if (method == "texture") {
    int64_t session = ArgInt(call.arguments(), "session"), surface = ArgInt(call.arguments(), "surface");
    if (session <= 0 || surface < 0 || surface > 0xFFFF) {
      result->Error("args", "session and surface");
      return;
    }
    result->Success(flutter::EncodableValue(TextureFor(static_cast<uint64_t>(session), static_cast<uint16_t>(surface))));
  } else if (method == "fullscreen") {
    const auto* map = std::get_if<flutter::EncodableMap>(call.arguments());
    if (map != nullptr) {
      auto it = map->find(flutter::EncodableValue("on"));
      if (it != map->end() && std::holds_alternative<bool>(it->second)) SetFullscreen(std::get<bool>(it->second));
    }
    result->Success();
  } else if (method == "darkFrame") {
    // The window's title bar as dark as the app (Settings → Appearance), not only as Windows' own theme.
    const auto* map = std::get_if<flutter::EncodableMap>(call.arguments());
    if (map != nullptr) {
      auto it = map->find(flutter::EncodableValue("on"));
      if (it != map->end() && std::holds_alternative<bool>(it->second)) {
        const bool dark = std::get<bool>(it->second);
        g_frame_dark = dark ? 1 : 0;
        HWND w = registry().window;
        if (w != nullptr) {
          BOOL value = dark ? TRUE : FALSE;
          // 20 from Windows 10 2004 on; 19 before (1809 to 1909).
          if (FAILED(DwmSetWindowAttribute(w, 20 /* DWMWA_USE_IMMERSIVE_DARK_MODE */, &value, sizeof(value)))) {
            DwmSetWindowAttribute(w, 19, &value, sizeof(value));
          }
          // Windows 10 draws the title bar again only when the window's focus changes (Windows 11 at once): it
          // stayed light in the dark theme until another window was clicked (Windows 10 22H2, 28/11/2026). The
          // same focus, said twice, draws it now.
          const BOOL active = GetActiveWindow() == w ? TRUE : FALSE;
          SendMessage(w, WM_NCACTIVATE, !active, 0);
          SendMessage(w, WM_NCACTIVATE, active, 0);
        }
      }
    }
    result->Success();
  } else if (method == "present") {
    // Claude asks for approval: the window comes to the front (Windows may only flash it in the taskbar).
    HWND w = registry().window;
    if (w != nullptr) {
      if (IsIconic(w)) ShowWindow(w, SW_RESTORE);
      if (!SetForegroundWindow(w)) {
        FLASHWINFO flash = {sizeof(flash), w, FLASHW_ALL | FLASHW_TIMERNOFG, 0, 0};
        FlashWindowEx(&flash);
      }
    }
    result->Success();
  } else if (method == "release") {
    int64_t session = ArgInt(call.arguments(), "session");
    if (session > 0) Release(static_cast<uint64_t>(session));
    result->Success();
  } else if (PlFilesOnCall(call, result)) {
    // the owner's files (M12) answered it
  } else {
    result->NotImplemented();
  }
}

}  // namespace

void PlViewRegister(flutter::FlutterViewController* controller, HWND window) {
  Registry& r = registry();
  r.window = window;
  auto* registrar = flutter::PluginRegistrarManager::GetInstance()->GetRegistrar<flutter::PluginRegistrarWindows>(
      controller->engine()->GetRegistrarForPlugin("PortlightView"));
  r.textures = registrar->texture_registrar();
  // The adapter Flutter draws with (none when it draws in software).
  r.adapter.Attach(controller->view()->GetGraphicsAdapter());
  r.channel = std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
      controller->engine()->messenger(), "portlight/view", &flutter::StandardMethodCodec::GetInstance());
  r.channel->SetMethodCallHandler(OnCall);
  // Files dropped land on the Flutter view's own window; dialogs open over the app's.
  PlFilesRegister(controller->view()->GetNativeWindow(), window, r.channel.get());
}

void PlViewOnMessage(HWND window, UINT message, WPARAM wparam, LPARAM) {
  Registry& r = registry();
  if (message == kAnnounce) {
    int64_t id = static_cast<int64_t>(wparam);
    bool live;
    {
      std::lock_guard<std::mutex> guard(r.lock);
      live = r.live.count(id) > 0;
    }
    if (live && r.textures != nullptr) r.textures->MarkTextureFrameAvailable(id);
  } else if (message == WM_ACTIVATE && window == r.window) {
    // The window became (or stopped being) the one in use: Dart lets go of keys held on the remote computer.
    const bool active = LOWORD(wparam) != WA_INACTIVE;
    UpdateHook();
    if (r.channel) r.channel->InvokeMethod("active", std::make_unique<flutter::EncodableValue>(active));
  }
}

void PlViewUnregister() {
  PlFilesUnregister();
  Registry& r = registry();
  if (r.hook != nullptr) {
    UnhookWindowsHookEx(r.hook);
    r.hook = nullptr;
  }
  r.channel.reset();
}
