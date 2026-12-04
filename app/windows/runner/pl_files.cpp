#include "pl_files.h"

#include <knownfolders.h>
#include <ole2.h>
#include <shellapi.h>
#include <shlobj.h>
#include <shobjidl.h>

#include <cstdio>
#include <string>
#include <vector>

#include "utils.h"

namespace {

std::wstring Wide(const std::string& s) {
  if (s.empty()) return std::wstring();
  const int n = MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), nullptr, 0);
  std::wstring w(static_cast<size_t>(n), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), w.data(), n);
  return w;
}

struct Files {
  HWND view = nullptr;
  HWND top = nullptr;
  flutter::MethodChannel<flutter::EncodableValue>* channel = nullptr;
};

Files& files() {
  static Files f;
  return f;
}

void Tell(const char* method, std::unique_ptr<flutter::EncodableValue> args = nullptr) {
  if (files().channel != nullptr) files().channel->InvokeMethod(method, std::move(args));
}

// Explorer's drag: files only (CF_HDROP), copied, never moved.
class DropTarget : public IDropTarget {
 public:
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** out) override {
    if (riid == IID_IUnknown || riid == IID_IDropTarget) {
      *out = static_cast<IDropTarget*>(this);
      AddRef();
      return S_OK;
    }
    *out = nullptr;
    return E_NOINTERFACE;
  }
  ULONG STDMETHODCALLTYPE AddRef() override { return InterlockedIncrement(&refs_); }
  ULONG STDMETHODCALLTYPE Release() override {
    const ULONG n = InterlockedDecrement(&refs_);
    if (n == 0) delete this;
    return n;
  }

  HRESULT STDMETHODCALLTYPE DragEnter(IDataObject* data, DWORD, POINTL, DWORD* effect) override {
    FORMATETC format = {CF_HDROP, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
    files_ = data != nullptr && data->QueryGetData(&format) == S_OK;
    *effect = files_ ? DROPEFFECT_COPY : DROPEFFECT_NONE;
    if (files_) Tell("dragEnter");
    return S_OK;
  }
  HRESULT STDMETHODCALLTYPE DragOver(DWORD, POINTL, DWORD* effect) override {
    *effect = files_ ? DROPEFFECT_COPY : DROPEFFECT_NONE;
    return S_OK;
  }
  HRESULT STDMETHODCALLTYPE DragLeave() override {
    if (files_) Tell("dragLeave");
    files_ = false;
    return S_OK;
  }
  HRESULT STDMETHODCALLTYPE Drop(IDataObject* data, DWORD, POINTL, DWORD* effect) override {
    *effect = DROPEFFECT_NONE;
    if (!files_) return S_OK;
    files_ = false;
    Tell("dragLeave");
    FORMATETC format = {CF_HDROP, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
    STGMEDIUM medium = {};
    if (data == nullptr || data->GetData(&format, &medium) != S_OK) return S_OK;
    flutter::EncodableList paths;
    HDROP drop = static_cast<HDROP>(GlobalLock(medium.hGlobal));
    if (drop != nullptr) {
      const UINT count = DragQueryFileW(drop, 0xFFFFFFFF, nullptr, 0);
      for (UINT i = 0; i < count; i++) {
        const UINT len = DragQueryFileW(drop, i, nullptr, 0);
        std::vector<wchar_t> path(len + 1, L'\0');
        DragQueryFileW(drop, i, path.data(), len + 1);
        paths.emplace_back(Utf8FromUtf16(path.data()));
      }
      GlobalUnlock(medium.hGlobal);
    }
    ReleaseStgMedium(&medium);
    if (!paths.empty()) {
      *effect = DROPEFFECT_COPY;
      Tell("drop", std::make_unique<flutter::EncodableValue>(paths));
    }
    return S_OK;
  }

 private:
  LONG refs_ = 1;
  bool files_ = false;
};

const std::string* StringArg(const flutter::EncodableValue* args, const char* key) {
  const auto* map = std::get_if<flutter::EncodableMap>(args);
  if (map == nullptr) return nullptr;
  auto it = map->find(flutter::EncodableValue(key));
  return it == map->end() ? nullptr : std::get_if<std::string>(&it->second);
}

// The system's own window to choose files (several at once), over the app's.
flutter::EncodableList Pick() {
  flutter::EncodableList paths;
  IFileOpenDialog* dialog = nullptr;
  if (FAILED(CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&dialog)))) return paths;
  FILEOPENDIALOGOPTIONS options = 0;
  dialog->GetOptions(&options);
  dialog->SetOptions(options | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST);
  dialog->SetTitle(L"Send files");
  dialog->SetOkButtonLabel(L"Send");
  IShellItemArray* chosen = nullptr;
  if (SUCCEEDED(dialog->Show(files().top)) && SUCCEEDED(dialog->GetResults(&chosen))) {
    DWORD count = 0;
    chosen->GetCount(&count);
    for (DWORD i = 0; i < count; i++) {
      IShellItem* item = nullptr;
      if (FAILED(chosen->GetItemAt(i, &item))) continue;
      PWSTR path = nullptr;
      if (SUCCEEDED(item->GetDisplayName(SIGDN_FILESYSPATH, &path))) {
        paths.emplace_back(Utf8FromUtf16(path));
        CoTaskMemFree(path);
      }
      item->Release();
    }
    chosen->Release();
  }
  dialog->Release();
  return paths;
}

std::string KnownFolder(REFKNOWNFOLDERID id) {
  PWSTR path = nullptr;
  std::string out;
  if (SUCCEEDED(SHGetKnownFolderPath(id, 0, nullptr, &path))) out = Utf8FromUtf16(path);
  CoTaskMemFree(path);
  return out;
}

std::string Downloads() {
  return KnownFolder(FOLDERID_Downloads);
}

// Explorer, at the file's folder, the file selected.
void Show(const std::string& path) {
  PIDLIST_ABSOLUTE item = ILCreateFromPathW(Wide(path).c_str());
  if (item == nullptr) return;
  SHOpenFolderAndSelectItems(item, 0, nullptr, 0);
  ILFree(item);
}

}  // namespace

void PlFilesRegister(HWND view, HWND top, flutter::MethodChannel<flutter::EncodableValue>* channel) {
  files().view = view;
  files().top = top;
  files().channel = channel;
  if (view == nullptr) return;
  DropTarget* target = new DropTarget();
  // OLE keeps its own reference while it is registered.
  const HRESULT hr = RegisterDragDrop(view, target);
  if (FAILED(hr)) fprintf(stderr, "portlight: files cannot be dropped here (RegisterDragDrop 0x%08lx)\n", hr);
  target->Release();
}

void PlFilesUnregister() {
  if (files().view != nullptr) RevokeDragDrop(files().view);
  files().view = nullptr;
  files().channel = nullptr;
}

bool PlFilesOnCall(const flutter::MethodCall<flutter::EncodableValue>& call,
                   std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>& result) {
  const std::string& method = call.method_name();
  if (method == "pickFiles") {
    result->Success(flutter::EncodableValue(Pick()));
    return true;
  }
  if (method == "downloads") {
    result->Success(flutter::EncodableValue(Downloads()));
    return true;
  }
  // The user's Videos folder: recordings go into Portlight in it (M14).
  if (method == "videos") {
    result->Success(flutter::EncodableValue(KnownFolder(FOLDERID_Videos)));
    return true;
  }
  if (method == "showFile") {
    const std::string* path = StringArg(call.arguments(), "path");
    if (path != nullptr) Show(*path);
    result->Success();
    return true;
  }
  return false;
}
