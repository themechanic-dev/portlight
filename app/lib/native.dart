// Bindings to the Portlight native libraries shipped next to the app:
// libpl_client.so / pl_client.dll (Rust core) and libpltsnet.so / pltsnet.dll (Tailscale).

import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

import 'places.dart';

typedef _VersionC = Pointer<Utf8> Function();
typedef _LogStartC = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _LogLineC = Void Function(Pointer<Utf8>);
typedef _LogLineD = void Function(Pointer<Utf8>);
typedef _OpenC = Uint64 Function(Pointer<Utf8>);
typedef _OpenD = int Function(Pointer<Utf8>);
typedef _JsonC = Pointer<Utf8> Function(Uint64);
typedef _JsonD = Pointer<Utf8> Function(int);
typedef _FreeC = Void Function(Pointer<Utf8>);
typedef _FreeD = void Function(Pointer<Utf8>);
typedef _CloseC = Void Function(Uint64);
typedef _CloseD = void Function(int);
typedef _AudioC = Void Function(Uint64, Int32, Int32);
typedef _AudioD = void Function(int, int, int);
typedef _DisplayC = Void Function(Uint64, Int32);
typedef _DisplayD = void Function(int, int);
typedef _MoveC = Void Function(Uint64, Uint16, Uint16);
typedef _MoveD = void Function(int, int, int);
typedef _ButtonC = Void Function(Uint64, Int32, Int32, Uint16, Uint16);
typedef _ButtonD = void Function(int, int, int, int, int);
typedef _WheelC = Void Function(Uint64, Int32, Int32, Uint16, Uint16);
typedef _WheelD = void Function(int, int, int, int, int);
typedef _KeyC = Int32 Function(Uint64, Uint32, Int32);

typedef _KeyD = int Function(int, int, int);
typedef _OfferC = Void Function(Uint64, Pointer<Utf8>);
typedef _OfferD = void Function(int, Pointer<Utf8>);
typedef _PointerC = Int32 Function(Uint64, Pointer<PlPointer>);
typedef _PointerD = int Function(int, Pointer<PlPointer>);
typedef _StartC = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _NoArgJson = Pointer<Utf8> Function();
typedef _ScanC = Int32 Function();
typedef _ScanD = int Function();
typedef _SnapC = Pointer<Utf8> Function(Uint64, Int32, Int32, Uint32, Uint32, Uint32, Uint32);
typedef _SnapD = Pointer<Utf8> Function(int, int, int, int, int, int, int);
typedef _StrArgJson = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _IdStrC = Void Function(Uint64, Pointer<Utf8>);
typedef _IdStrD = void Function(int, Pointer<Utf8>);
typedef _StrC = Void Function(Pointer<Utf8>);
typedef _StrD = void Function(Pointer<Utf8>);
typedef _SyncBeginC = Int32 Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _SyncBeginD = int Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _TwoStrJson = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>);
typedef _SyncListenC = Pointer<Utf8> Function(Int32);
typedef _SyncListenD = Pointer<Utf8> Function(int);
typedef _StrIntC = Int32 Function(Pointer<Utf8>);
typedef _StrIntD = int Function(Pointer<Utf8>);
typedef _IdC = Void Function(Uint64);
typedef _IdD = void Function(int);
typedef _IdStrJsonC = Pointer<Utf8> Function(Uint64, Pointer<Utf8>);
typedef _IdStrJsonD = Pointer<Utf8> Function(int, Pointer<Utf8>);

/// The remote pointer, as `pl_pointer_get` fills it.
final class PlPointer extends Struct {
  @Uint16()
  external int width;
  @Uint16()
  external int height;
  @Uint16()
  external int hotspotX;
  @Uint16()
  external int hotspotY;
  external Pointer<Uint8> rgba;
  @Int32()
  external int visible;
  @Uint64()
  external int seq;
}

/// The remote pointer's picture (RGBA, straight alpha) and its hotspot; no picture for the default arrow.
class RemotePointer {
  const RemotePointer(this.seq, this.visible, this.width, this.height, this.hotspotX, this.hotspotY, this.rgba);

  final int seq;
  final bool visible;
  final int width, height, hotspotX, hotspotY;
  final Uint8List? rgba;
}

/// A line for the app's log file (`Native.load(log: true)`): through the core once the log started (Windows needs
/// it: the app's own error output there was fixed before), otherwise the error output.
void logLine(String line) {
  final f = Native._logLine;
  if (f != null) {
    f(line);
  } else {
    stderr.writeln(line);
  }
}

class Native {
  Native._(this.client, this.tsnet);

  final DynamicLibrary? client;
  final DynamicLibrary? tsnet;

  /// The app's parts. With [log] (the app itself, not a one-shot command), its output goes into its log file
  /// first, before the tailnet library loads, so that library writes there too (Windows: it takes the
  /// process's output handle as it loads).
  static Native load({bool log = false}) {
    DynamicLibrary? open(String name) {
      try {
        return DynamicLibrary.open(name);
      } on ArgumentError {
        return null;
      }
    }

    final client = open(Places.clientLib);
    if (log && client != null && !Platform.isAndroid) {
      logFile = _startLog(client);
      // Windows: the app's own output was fixed before the log started; its lines go through the core.
      if (logFile != null) {
        try {
          final line = client.lookupFunction<_LogLineC, _LogLineD>('pl_log_line');
          _logLine = (text) {
            final p = text.toNativeUtf8();
            line(p);
            malloc.free(p);
          };
        } on Object {
          // An older core: stderr, as before.
        }
      }
    }
    return Native._(client, open(Platform.isWindows || Platform.isAndroid ? Places.tsnetLib : 'libpltsnet.so'));
  }

  static void Function(String)? _logLine;

  /// The log file, once [load] started it (03/12/2026: there was none, and a tab said "Connecting…" forever
  /// with nothing written anywhere).
  static String? logFile;

  static String? _startLog(DynamicLibrary lib) {
    try {
      final start = lib.lookupFunction<_LogStartC, _LogStartC>('pl_log_start');
      final free = lib.lookupFunction<_FreeC, _FreeD>('pl_string_free');
      final dir = Places.logs.toNativeUtf8();
      final p = start(dir);
      malloc.free(dir);
      if (p == nullptr) return null;
      final answer = jsonDecode(p.toDartString()) as Map<String, dynamic>;
      free(p);
      return answer['file'] as String?;
    } on Object {
      // An older core without it: the app works as before.
      return null;
    }
  }

  /// Version of the Rust core, or null when the library is missing.
  String? get coreVersion {
    final lib = client;
    if (lib == null) return null;
    final f = lib.lookupFunction<_VersionC, _VersionC>('pl_client_version');
    return f().toDartString();
  }

  bool get hasTailscale => tsnet != null;

  /// The app core's sessions, or null when the library is missing.
  Core? get core => client == null ? null : Core._(client!);
}

/// One remote computer's connection, through the Rust core (see libpl_client's `pl_session_*`).
class Core {
  Core._(DynamicLibrary lib)
      : _open = lib.lookupFunction<_OpenC, _OpenD>('pl_session_open'),
        _events = lib.lookupFunction<_JsonC, _JsonD>('pl_session_events'),
        _screens = lib.lookupFunction<_JsonC, _JsonD>('pl_session_screens'),
        _free = lib.lookupFunction<_FreeC, _FreeD>('pl_string_free'),
        _close = lib.lookupFunction<_CloseC, _CloseD>('pl_session_close'),
        _audio = lib.lookupFunction<_AudioC, _AudioD>('pl_session_audio'),
        _display = lib.lookupFunction<_DisplayC, _DisplayD>('pl_session_display'),
        _move = lib.lookupFunction<_MoveC, _MoveD>('pl_mouse_move'),
        _button = lib.lookupFunction<_ButtonC, _ButtonD>('pl_mouse_button'),
        _wheel = lib.lookupFunction<_WheelC, _WheelD>('pl_mouse_wheel'),
        _key = lib.lookupFunction<_KeyC, _KeyD>('pl_key'),
        _offer = lib.lookupFunction<_OfferC, _OfferD>('pl_clipboard_offer'),
        _pointer = lib.lookupFunction<_PointerC, _PointerD>('pl_pointer_get'),
        _tailnetStart = lib.lookupFunction<_StartC, _StartC>('pl_tailnet_start'),
        _tailnetStatus = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_tailnet_status'),
        _tailnetLogout = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_tailnet_logout'),
        _scan = lib.lookupFunction<_ScanC, _ScanD>('pl_agents_scan'),
        _agents = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_agents'),
        _snapshot = lib.lookupFunction<_SnapC, _SnapD>('pl_session_snapshot'),
        _claudeStart = lib.lookupFunction<_StrArgJson, _StrArgJson>('pl_claude_start'),
        _claudeCalls = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_claude_calls'),
        _claudeAnswer = lib.lookupFunction<_IdStrC, _IdStrD>('pl_claude_answer'),
        _claudeWork = lib.lookupFunction<_IdStrC, _IdStrD>('pl_claude_work'),
        _claudeStop = lib.lookupFunction<_StrC, _StrD>('pl_claude_stop'),
        _claudeWorking = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_claude_working'),
        _syncBegin = lib.lookupFunction<_SyncBeginC, _SyncBeginD>('pl_sync_begin'),
        _syncResult = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_sync_result'),
        _syncMerge = lib.lookupFunction<_TwoStrJson, _TwoStrJson>('pl_sync_merge'),
        _syncListen = lib.lookupFunction<_SyncListenC, _SyncListenD>('pl_sync_listen'),
        _updateStatus = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_update_status'),
        _updateAgent = lib.lookupFunction<_StrIntC, _StrIntD>('pl_update_agent'),
        _updateCheck = lib.lookupFunction<_ScanC, _ScanD>('pl_update_check'),
        _bridgeRequest = lib.lookupFunction<_TwoStrJson, _TwoStrJson>('pl_bridge_request'),
        _bridgeResult = lib.lookupFunction<_JsonC, _JsonD>('pl_bridge_result'),
        _filesAsk = lib.lookupFunction<_TwoStrJson, _TwoStrJson>('pl_files_ask'),
        _filesAnswer = lib.lookupFunction<_JsonC, _JsonD>('pl_files_answer'),
        _filesSend = lib.lookupFunction<_TwoStrJson, _TwoStrJson>('pl_files_send'),
        _filesReceive = lib.lookupFunction<_TwoStrJson, _TwoStrJson>('pl_files_receive'),
        _filesTransfers = lib.lookupFunction<_NoArgJson, _NoArgJson>('pl_files_transfers'),
        _filesCancel = lib.lookupFunction<_IdC, _IdD>('pl_files_cancel'),
        _filesForget = lib.lookupFunction<_IdC, _IdD>('pl_files_forget'),
        _record = lib.lookupFunction<_IdStrJsonC, _IdStrJsonD>('pl_session_record'),
        _recordStop = lib.lookupFunction<_JsonC, _JsonD>('pl_session_record_stop'),
        _decode = lib.lookupFunction<_DisplayC, _DisplayD>('pl_session_decode'),
        _play = lib.lookupFunction<_DisplayC, _DisplayD>('pl_session_play');

  final _OpenD _open;
  final _JsonD _events;
  final _JsonD _screens;
  final _FreeD _free;
  final _CloseD _close;
  final _AudioD _audio;
  final _DisplayD _display;
  final _IdStrJsonD _record;
  final _JsonD _recordStop;
  final _DisplayD _decode;
  final _DisplayD _play;
  final _MoveD _move;
  final _ButtonD _button;
  final _WheelD _wheel;
  final _KeyD _key;
  final _OfferD _offer;
  final _PointerD _pointer;
  final _StartC _tailnetStart;
  final _NoArgJson _tailnetStatus;
  final _NoArgJson _tailnetLogout;
  final _ScanD _scan;
  final _NoArgJson _agents;
  final _SnapD _snapshot;
  final _StrArgJson _claudeStart;
  final _NoArgJson _claudeCalls;
  final _IdStrD _claudeAnswer;
  final _IdStrD _claudeWork;
  final _StrD _claudeStop;
  final _NoArgJson _claudeWorking;
  final _SyncBeginD _syncBegin;
  final _NoArgJson _syncResult;
  final _TwoStrJson _syncMerge;
  final _SyncListenD _syncListen;
  final _NoArgJson _updateStatus;
  final _StrIntD _updateAgent;
  final _ScanD _updateCheck;
  final _TwoStrJson _bridgeRequest;
  final _JsonD _bridgeResult;
  final _TwoStrJson _filesAsk;
  final _JsonD _filesAnswer;
  final _TwoStrJson _filesSend;
  final _TwoStrJson _filesReceive;
  final _NoArgJson _filesTransfers;
  final _IdD _filesCancel;
  final _IdD _filesForget;

  /// "tailnet:HOST:PORT" or "tcp:ADDRESS:PORT"; 0 for a target the core cannot read.
  int open(String target) {
    final t = target.toNativeUtf8();
    try {
      return _open(t);
    } finally {
      malloc.free(t);
    }
  }

  dynamic _json(Pointer<Utf8> p) {
    if (p == nullptr) return null;
    try {
      return jsonDecode(p.toDartString());
    } finally {
      _free(p);
    }
  }

  /// Everything that happened since the last call: connected, screens, pointer, closed.
  List<Map<String, dynamic>> events(int session) =>
      ((_json(_events(session)) as List?) ?? const []).cast<Map<String, dynamic>>();

  Map<String, dynamic>? screens(int session) => _json(_screens(session)) as Map<String, dynamic>?;

  void close(int session) => _close(session);

  /// The computer's sound on or muted, this device's microphone to it on or off; "audio" events follow.
  void audio(int session, {required bool sound, required bool mic}) => _audio(session, sound ? 1 : 0, mic ? 1 : 0);

  /// The app shows the session's screens now, or not (Android: in the background). Hidden, the computer sends
  /// no pictures; shown again, it sends whole ones.
  void display(int session, bool on) => _display(session, on ? 1 : 0);

  /// Start recording the session (M14) into [dir], the files named [name] (.mp4): {"ok"} or {"ok": false, "error"}.
  Map<String, dynamic> record(int session, String dir, String name) => _withString(jsonEncode({'dir': dir, 'name': name}),
      (a) => (_json(_record(session, a)) as Map<String, dynamic>?) ?? const {'ok': false, 'error': 'no answer'});

  /// End the recording: {"ok", "files", "seconds", "bytes", "error"}, or null when there was none.
  Map<String, dynamic>? recordStop(int session) => _json(_recordStop(session)) as Map<String, dynamic>?;

  /// Decode the pictures, or let only the recording have them (a tab behind that records).
  void decode(int session, bool on) => _decode(session, on ? 1 : 0);

  /// The computer's sound plays here, or comes unheard (for the recording).
  void play(int session, bool on) => _play(session, on ? 1 : 0);

  void mouseMove(int session, int x, int y) => _move(session, x, y);

  /// 1 left, 2 right, 3 middle, 4 back, 5 forward.
  void mouseButton(int session, int button, bool down, int x, int y) => _button(session, button, down ? 1 : 0, x, y);

  /// 120 a notch, positive up (or right).
  void wheel(int session, int units, bool horizontal, int x, int y) =>
      _wheel(session, units, horizontal ? 1 : 0, x, y);

  /// A key by its USB HID usage; false for a key the remote computer has no scancode for.
  bool key(int session, int usage, bool down) => _key(session, usage, down ? 1 : 0) == 0;

  /// The app's clipboard now holds [text]: the remote computer can paste it.
  void offerClipboard(int session, String text) {
    final t = text.toNativeUtf8();
    try {
      _offer(session, t);
    } finally {
      malloc.free(t);
    }
  }

  /// The remote pointer; its picture is copied out (it is small).
  RemotePointer? pointer(int session) {
    final p = calloc<PlPointer>();
    try {
      if (_pointer(session, p) != 0) return null;
      final v = p.ref;
      final bytes = v.rgba == nullptr ? null : Uint8List.fromList(v.rgba.asTypedList(v.width * v.height * 4));
      return RemotePointer(v.seq, v.visible != 0, v.width, v.height, v.hotspotX, v.hotspotY, bytes);
    } finally {
      calloc.free(p);
    }
  }

  /// Join the tailnet as [hostname], the state kept in [stateDir], with the library at [libPath].
  Map<String, dynamic> tailnetStart(String libPath, String stateDir, String hostname) {
    final a = libPath.toNativeUtf8(), b = stateDir.toNativeUtf8(), c = hostname.toNativeUtf8();
    try {
      return (_json(_tailnetStart(a, b, c)) as Map<String, dynamic>?) ?? const {};
    } finally {
      malloc.free(a);
      malloc.free(b);
      malloc.free(c);
    }
  }

  /// State ("Running", "NeedsLogin", …), the sign-in link while one is needed, this device, its peers.
  Map<String, dynamic> tailnetStatus() => (_json(_tailnetStatus()) as Map<String, dynamic>?) ?? const {};

  /// Take this device out of the tailnet now; start again with [tailnetStart] for a new sign-in.
  Map<String, dynamic> tailnetLogout() => (_json(_tailnetLogout()) as Map<String, dynamic>?) ?? const {};

  /// Ask every device of the tailnet "who are you", in the background; [agents] gives the answers.
  bool scanAgents() => _scan() == 0;

  Map<String, dynamic> agents() => (_json(_agents()) as Map<String, dynamic>?) ?? const {};

  /// A screenshot for Claude: the box ([x], [y], [w], [h]) of the remote desktop, fitted within
  /// [maxW]×[maxH]: {"ok", "width", "height", "png" (base64)}.
  Map<String, dynamic> snapshot(int session, int x, int y, int w, int h, int maxW, int maxH) =>
      (_json(_snapshot(session, x, y, w, h, maxW, maxH)) as Map<String, dynamic>?) ?? const {'ok': false};

  T _withString<T>(String s, T Function(Pointer<Utf8>) f) {
    final p = s.toNativeUtf8();
    try {
      return f(p);
    } finally {
      malloc.free(p);
    }
  }

  /// Start answering Claude (its bridge, `portlight-mcp`): {"ok", "path"} or {"ok": false, "error"}.
  Map<String, dynamic> claudeStart() => (_json(_claudeStart(nullptr)) as Map<String, dynamic>?) ?? const {};

  /// Claude's new requests: [{"id", "tool", "args"}].
  List<Map<String, dynamic>> claudeCalls() =>
      ((_json(_claudeCalls()) as List?) ?? const []).cast<Map<String, dynamic>>();

  /// The answer to request [id]: an MCP tool result.
  void claudeAnswer(int id, Map<String, dynamic> result) => _withString(jsonEncode(result), (p) => _claudeAnswer(id, p));

  /// Request [id] (commands, files) goes ahead on the computer at [address].
  void claudeWork(int id, String computer, String address) =>
      _withString(jsonEncode({'computer': computer, 'address': address}), (p) => _claudeWork(id, p));

  /// The user stopped Claude on [computer]: its commands and transfers end.
  void claudeStop(String computer) => _withString(computer, _claudeStop);

  /// The commands and transfers going on: [{"id", "computer", "tool", "seconds"}].
  List<Map<String, dynamic>> claudeWorking() =>
      ((_json(_claudeWorking()) as List?) ?? const []).cast<Map<String, dynamic>>();

  /// Sync (Phase 3): give [bundle] ({"items": […]}, all this device shares) to each of [addresses], in the
  /// background; [syncResult] gives the merge. False while a round is still on its way.
  bool syncBegin(List<String> addresses, Map<String, dynamic> bundle) {
    final a = jsonEncode(addresses).toNativeUtf8(), b = jsonEncode(bundle).toNativeUtf8();
    try {
      return _syncBegin(a, b) == 0;
    } finally {
      malloc.free(a);
      malloc.free(b);
    }
  }

  /// {"running": true}, or {"running": false, "bundle": {…}, "peers": [{"address", "ok", "error"?}]}.
  Map<String, dynamic> syncResult() => (_json(_syncResult()) as Map<String, dynamic>?) ?? const {'running': false};

  /// Two bundles as one (the same merge as the agents').
  Map<String, dynamic> syncMerge(Map<String, dynamic> a, Map<String, dynamic> b) {
    final x = jsonEncode(a).toNativeUtf8(), y = jsonEncode(b).toNativeUtf8();
    try {
      return (_json(_syncMerge(x, y)) as Map<String, dynamic>?) ?? const {'items': []};
    } finally {
      malloc.free(x);
      malloc.free(y);
    }
  }

  /// The owner's other apps reach this one on the tailnet's sync port, through [localPort] of 127.0.0.1.
  Map<String, dynamic> syncListen(int localPort) => (_json(_syncListen(localPort)) as Map<String, dynamic>?) ?? const {};

  /// Updates (Phase 3): {"version", "system" (the system's updater, Linux and Windows), "android", "agents"}.
  Map<String, dynamic> updateStatus() => (_json(_updateStatus()) as Map<String, dynamic>?) ?? const {};

  /// The owner's "Update now" for the agent at [address], in the background ([updateStatus] → "agents").
  void updateAgent(String address) => _withString(address, _updateAgent);

  /// Android: the feed read in the background ([updateStatus] → "android": a newer version's file, for the browser).
  void updateCheck() => _updateCheck();

  /// The bridge (M11): [request] (a work request for the bridge) to the agent at [address], in the background.
  /// Its number, or null when the core could not read it ([bridgeResult] gives the answer).
  int? bridgeRequest(String address, Map<String, dynamic> request) {
    final a = address.toNativeUtf8(), r = jsonEncode(request).toNativeUtf8();
    try {
      final answer = _json(_bridgeRequest(a, r)) as Map<String, dynamic>?;
      return (answer?['id'] as num?)?.toInt();
    } finally {
      malloc.free(a);
      malloc.free(r);
    }
  }

  /// Request [id]'s answer ({"ok", "error"?, "data"?}), once there; null while it is on its way.
  Map<String, dynamic>? bridgeResult(int id) => _json(_bridgeResult(id)) as Map<String, dynamic>?;

  Map<String, dynamic>? _twoStrings(_TwoStrJson f, String a, Map<String, dynamic> b) {
    final x = a.toNativeUtf8(), y = jsonEncode(b).toNativeUtf8();
    try {
      return _json(f(x, y)) as Map<String, dynamic>?;
    } finally {
      malloc.free(x);
      malloc.free(y);
    }
  }

  /// The owner's files (M12): a question about files ({"op": "list", "path"} or {"op": "places"}) to the agent at
  /// [address], in the background. {"id"} ([filesAnswer] gives the answer) or {"error"}.
  Map<String, dynamic> filesAsk(String address, Map<String, dynamic> request) =>
      _twoStrings(_filesAsk, address, request) ?? const {'error': 'no answer from the core'};

  /// Question [id]'s answer (a work reply: "ok", "error", "entries", "path", "data"), once there; null before.
  Map<String, dynamic>? filesAnswer(int id) => _json(_filesAnswer(id)) as Map<String, dynamic>?;

  /// Send to [address]: {"to", "items": [{"path"} | {"fd", "name", "size"}]}. {"id"} or {"error"}.
  Map<String, dynamic> filesSend(String address, Map<String, dynamic> plan) =>
      _twoStrings(_filesSend, address, plan) ?? const {'error': 'no answer from the core'};

  /// Take from [address]: {"to", "items": [{"path", "kind", "size"}]}. {"id"} or {"error"}.
  Map<String, dynamic> filesReceive(String address, Map<String, dynamic> plan) =>
      _twoStrings(_filesReceive, address, plan) ?? const {'error': 'no answer from the core'};

  /// Every transfer: [{"id", "sending", "phase", "bytes", "total", "files", "done", "current", "placed",
  /// "failed", "failed_count", "error"}].
  List<Map<String, dynamic>> filesTransfers() =>
      ((_json(_filesTransfers()) as List?) ?? const []).cast<Map<String, dynamic>>();

  void filesCancel(int id) => _filesCancel(id);

  void filesForget(int id) => _filesForget(id);
}
