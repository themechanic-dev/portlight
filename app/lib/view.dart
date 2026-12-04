// A remote computer, live (M3/M4): each remote screen is a texture the graphics card fills from the decoder's
// pictures (linux/runner/pl_view.cc). All screens at their places, or one of them (his choice, 19/11/2026:
// «Όλες μαζί + επιλογή»), scaled to fit. The remote pointer is drawn at its own size where the mouse is;
// mouse, keyboard and the clipboard (text) go both ways. Claude (M6) uses the same screen: its pointer, with
// its name on it, moves there and clicks where the user can see it.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'claude.dart';
import 'keys.dart';
import 'native.dart';
import 'files.dart';
import 'help.dart';
import 'recordings.dart';
import 'shortcuts.dart';
import 'softkeys.dart';
import 'tabs.dart';
import 'thumbnails.dart';
import 'touch.dart';
import 'tailnet.dart';

const _view = MethodChannel('portlight/view');

/// Whether this window is the one in use (the runner tells, see pl_view.cc `on_active_changed`).
final windowActive = ValueNotifier<bool>(true);
bool _listening = false;

/// Keys the system would take for itself (Windows, full screen: Win, Alt+Tab, Ctrl+Esc): the runner's
/// keyboard hook catches them and hands them here, as (USB HID usage, down), for the remote computer.
final _systemKeys = StreamController<(int, bool)>.broadcast();

/// Android: «Disconnect» in the notification (the app may be in the background).
final _disconnects = StreamController<void>.broadcast();

/// What the runner tells the app (the window in use, keys, Android's notification, files dropped or shared): once,
/// from the start.
void listenToWindow() {
  if (_listening) return;
  _listening = true;
  _view.setMethodCallHandler((call) async {
    switch (call.method) {
      case 'active':
        windowActive.value = call.arguments == true;
      case 'key':
        final a = call.arguments as Map;
        _systemKeys.add((a['usage'] as int, a['down'] as bool));
      case 'disconnect':
        _disconnects.add(null);
      // The owner's files (M12): dragged over the window, dropped on it, shared from another app.
      case 'dragEnter':
        FileDrops.over.value = true;
      case 'dragLeave':
        FileDrops.over.value = false;
      case 'drop':
        FileDrops.over.value = false;
        FileDrops.dropped.add([for (final p in (call.arguments as List?) ?? const []) '$p']);
      case 'shared':
        FileDrops.shared.add(null);
    }
  });
}

/// Pixels Flutter scrolls for one notch of a mouse wheel (its Linux and Windows embedders: 53).
const _notch = 53.0;

/// USB HID usages of the keys Ctrl+Alt+Del is made of.
const _leftCtrl = 0xE0, _leftAlt = 0xE2, _delete = 0x4C;

class RemoteScreen {
  const RemoteScreen(this.surface, this.x, this.y, this.width, this.height);

  final int surface;
  final int x, y, width, height;
}

/// What the page's toolbar can ask of the view, and what it shows of it.

/// After a lost connection the screen tries again by itself, this often and this many times (about a minute and
/// more: an agent that restarts is back in seconds; one that does not come back leaves the message and Reconnect).
const retryAfter = Duration(seconds: 4);
const maxRetries = 15;

class RemoteController extends ChangeNotifier {
  List<RemoteScreen> screens = const [];

  /// The screen shown alone, or null for all of them.
  int? only;
  String state = 'Connecting…';
  bool connected = false;
  void Function()? ctrlAltDel;

  // Sound (20/11/2026): the computer's sound here, this device's microphone there.
  /// The sound's own connection is up.
  bool audioConnected = false;
  bool muted = false;
  bool micOn = false;
  String? soundError;
  String? micError;
  String? micName;

  /// The computer never takes a microphone (Windows): nothing is opened or asked here, only its "why" said.
  bool noMic = false;
  void Function({required bool sound, required bool mic})? setAudio;

  /// The page fills the screen: the Win key goes to the remote computer then.
  bool fullscreen = false;

  /// Its tab is the one in front (M13); behind, it gets no pictures, plays no sound and takes no keys.
  bool front = true;

  /// Connect again after the connection ended (the page makes a new view).
  void Function()? reconnect;

  /// The connection was lost (not closed here, not taken by another device): the page tries again by itself
  /// (ΓΝΩΣΤΑ-BUG 23/11/2026: an agent that restarted came back only with the user's Reconnect).
  void Function()? lost;

  /// Tries since the connection was lost (0: none going on).
  int retries = 0;

  /// End the connection now, before the page closes (in the background it closes only at the next frame).
  void Function()? hangUp;

  // Recording (M14).
  /// Since when this connection is being recorded; null: it is not.
  DateTime? recordingSince;

  /// Claude's work started it: it ends a minute after Claude's last step. The user's own goes on until stopped.
  bool recordingByClaude = false;
  bool get recording => recordingSince != null;

  /// Start recording, or stop and save.
  void Function()? toggleRecording;

  /// Back to "connecting", for a new connection.
  void startOver() {
    state = 'Connecting…';
    connected = false;
    screens = const [];
    only = null;
    audioConnected = false;
    micOn = false;
    soundError = null;
    micError = null;
    micName = null;
    noMic = false;
    recordingSince = null;
    recordingByClaude = false;
    notifyListeners();
  }

  /// Android: what a finger does (his choice for the first one, 20/11/2026: «Σαν touchpad»).
  TouchMode touchMode = Settings.touchMode;

  /// Android: the keys of the phone's keyboard and of the row above it.
  void Function(int usage, bool down)? keyRaw;
  void Function(String text)? typeText;

  void show(int? surface) {
    only = surface;
    notifyListeners();
  }

  void changed() => notifyListeners();
}

class RemoteView extends StatefulWidget {
  const RemoteView({super.key, required this.core, required this.target, required this.controller, this.viewOnly = false,
      this.hub, this.computer, this.keepAs, this.title});

  final Core core;
  final String target;
  final RemoteController controller;

  /// Its last picture goes to the list's card under this name when the connection ends (M13).
  final String? keepAs;

  /// The computer's name as the list shows it: its recordings are named after it (M14).
  final String? title;

  /// Claude's requests for this computer come here once it shows (M6).
  final ClaudeHub? hub;
  final String? computer;

  /// Show only, send nothing back (tests on the same computer as the agent, where input would loop).
  final bool viewOnly;

  @override
  State<RemoteView> createState() => _RemoteViewState();
}

/// The most Claude sees of a screen at once (Anthropic's advice for screenshots).
const _claudeMaxW = 1280, _claudeMaxH = 800;

/// «22:30»: when a recording began.
String _clock(DateTime t) => '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';

class _RemoteViewState extends State<RemoteView> with TickerProviderStateMixin implements ClaudeScreen, TouchTarget {
  /// How the screens are scaled down: smoothly (mipmaps) with a graphics card; plainly when Flutter draws on the
  /// processor (Linux without one), where the mipmaps of every picture cost more than all the rest (ΓΝΩΣΤΑ-BUG
  /// 26/11/2026, measured 28/11/2026). Tests: PORTLIGHT_FILTER=low|medium.
  FilterQuality _filter =
      Platform.environment['PORTLIGHT_FILTER'] == 'low' ? FilterQuality.low : FilterQuality.medium;
  bool _askedGl = !Platform.isLinux || Platform.environment['PORTLIGHT_FILTER'] != null;

  /// Linux: asked once the first picture has gone up (the runner knows the renderer from then on).
  Future<void> _askSoftwareGl() async {
    _askedGl = true;
    for (var i = 0; i < 10 && mounted; i++) {
      await Future<void>.delayed(const Duration(seconds: 1));
      final soft = await _view.invokeMethod<bool>('softwareGl').catchError((_) => null);
      if (soft == null) continue;
      if (soft && mounted) setState(() => _filter = FilterQuality.low);
      return;
    }
  }

  int _session = 0;

  // Touch (Android): the gestures, the picture's zoom and where it sits, as the last frame laid it out.
  late final TouchInput _touch = TouchInput(this);
  double _zoom = 1;
  Offset _pan = Offset.zero;
  Rect _geoArea = Rect.zero;
  double _geoBase = 1; // the scale that fits the whole picture (zoom 1)
  double _geoScale = 1;
  Offset _geoOrigin = Offset.zero;
  Size _geoBox = Size.zero;
  Timer? _poll;
  Timer? _clipboard;
  final Map<int, int> _textures = {}; // surface -> texture id
  final Map<int, (int, int)> _textureSizes = {}; // surface -> its texture's size (Android)
  final FocusNode _focus = FocusNode();

  // The remote pointer.
  int _pointerSeq = -1;
  ui.Image? _pointerImage;
  (int, int) _hotspot = (0, 0);
  bool _pointerVisible = true;
  Offset? _hover; // where the mouse is, in this view

  // The clipboard: what came from the remote, what was offered to it.
  String? _fromRemote;
  String? _offered;

  // A copy from the remote computer while this window is not the active one: Wayland takes a new
  // clipboard only from the window in use (19/11/2026, measured on GNOME), so it is put there again when
  // the user comes back, unless they copied something else meanwhile.
  String? _remoteWaiting;
  String? _clipboardBefore; // what this computer's clipboard held when that copy came
  AppLifecycleListener? _life;
  StreamSubscription<(int, bool)>? _hookedKeys;

  RemoteController get _c => widget.controller;

  @override
  void initState() {
    super.initState();
    _c.addListener(_onController);
    _session = widget.core.open(widget.target);
    if (_session == 0) {
      _c.state = 'Not an address: ${widget.target}';
      return;
    }
    // Android: the notification that keeps the connection going while the app is in the background.
    AndroidLink.session(_session, widget.computer ?? widget.target);
    _c.ctrlAltDel = _ctrlAltDel;
    _c.setAudio = _setAudio;
    _c.hangUp = _hangUp;
    _c.toggleRecording = () => _c.recording ? _stopRecording() : _record(claude: false);
    _c.keyRaw = (usage, down) {
      if (!widget.viewOnly) widget.core.key(_session, usage, down);
    };
    _c.typeText = (text) {
      if (!widget.viewOnly) _typing = _typing.then((_) => _typePhone(text));
    };
    _life = AppLifecycleListener(
      onResume: _remoteCopyAgain,
      onShow: () {
        _remoteCopyAgain();
        // Android: back in front, the computer's pictures again (whole ones), if its tab is the one in front.
        if (Platform.isAndroid && _session != 0) {
          if (_c.front) {
            widget.core.display(_session, true);
            widget.core.decode(_session, true);
          } else {
            _behind();
          }
        }
      },
      // Android: in the background nothing shows, so the computer sends nothing (battery and data); while it is
      // being recorded, its pictures keep coming for the file, undecoded (M14).
      onHide: Platform.isAndroid
          ? () {
              if (_session == 0) return;
              _c.recording ? widget.core.decode(_session, false) : widget.core.display(_session, false);
            }
          : null,
    );
    listenToWindow();
    windowActive.addListener(_onWindowActive);
    _hookedKeys = _systemKeys.stream.listen((k) {
      if (!widget.viewOnly && _session != 0 && _c.front) _send(k.$1, k.$2);
    });
    _poll = Timer.periodic(const Duration(milliseconds: 40), (_) => _readEvents());
    if (!widget.viewOnly) {
      _clipboard = Timer.periodic(const Duration(seconds: 1), (_) {
        // Right after a paste, the tool that pasted may put the old text back: let the paste finish first.
        if (DateTime.now().difference(_lastPaste) > const Duration(milliseconds: 1500)) _checkLocalClipboard();
      });
    }
  }

  bool _wasFront = true;

  void _onController() {
    if (_c.front != _wasFront) {
      _wasFront = _c.front;
      _frontChanged(_c.front);
    }
    if (mounted) setState(() {});
    if (_c.front) _focus.requestFocus();
  }

  /// The sound as it was when the tab went behind: (muted, microphone on).
  (bool, bool)? _audioBefore;

  /// Its tab came in front, or went behind (M13). Behind: see `_behind`; the keys held go up. In front: all as it
  /// was.
  void _frontChanged(bool front) {
    if (_session == 0) return;
    if (!front) {
      _releaseHeld();
      _behind();
      return;
    }
    final s = _session;
    widget.core.display(s, true);
    widget.core.decode(s, true);
    widget.core.play(s, true);
    final before = _audioBefore;
    _audioBefore = null;
    if (before != null) widget.core.audio(s, sound: !before.$1, mic: before.$2);
    _remoteCopyAgain();
  }

  /// What a tab behind gets (M13, M14): pictures only while Claude works there or it is being recorded, decoded
  /// only for Claude (a recording takes them as they come); its sound never heard, and coming only for a
  /// recording (unless the user had muted it); never the microphone.
  void _behind() {
    if (_session == 0 || _c.front) return;
    final s = _session;
    widget.core.display(s, _claudeAwake || _c.recording);
    widget.core.decode(s, _claudeAwake || !_c.recording);
    widget.core.play(s, false);
    if (_c.audioConnected) {
      final before = _audioBefore ??= (_c.muted, _c.micOn);
      widget.core.audio(s, sound: _c.recording && !before.$1, mic: false);
    }
  }

  /// Claude at work on a tab behind (M13): its pictures come meanwhile, so it sees the screen as it is now, and stop
  /// a while after its last step. True when they were off until now (the first new picture is on its way).
  bool _claudeAwake = false;
  Timer? _claudeSleep;

  bool _wakeForClaude() {
    if (_c.front || _session == 0) return false;
    _claudeSleep?.cancel();
    _claudeSleep = Timer(claudeLinger, () {
      _claudeAwake = false;
      _behind();
    });
    if (_claudeAwake) return false;
    _claudeAwake = true;
    _behind();
    return true;
  }

  // --- recording (M14) -------------------------------------------------------------------------------------

  bool _recordStarting = false;
  Timer? _claudeRecordStop;
  ScaffoldMessengerState? _messenger;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Kept: a recording can end as the view goes (its tab closed), when it may no longer look it up.
    _messenger = ScaffoldMessenger.maybeOf(context);
  }

  /// Start recording: a file per screen in Videos/Portlight, from the whole pictures asked for now.
  Future<void> _record({required bool claude}) async {
    if (_session == 0 || !_c.connected || _c.recording || _recordStarting) return;
    _recordStarting = true;
    try {
      final dir = await Recordings.folder();
      if (_session == 0 || _c.recording) return;
      final name = Recordings.name(widget.title ?? widget.computer ?? 'computer', claude: claude);
      final r = widget.core.record(_session, dir, name);
      if (r['ok'] != true) {
        _sayRecording('Could not record: ${r['error']}');
        return;
      }
      _c.recordingSince = DateTime.now();
      _c.recordingByClaude = claude;
      _c.changed();
      // A tab behind (Claude's work there): its pictures come again, for the file.
      _behind();
    } finally {
      _recordStarting = false;
    }
  }

  /// Stop recording and save.
  void _stopRecording() {
    _claudeRecordStop?.cancel();
    if (!_c.recording || _session == 0) return;
    _recordingEnded(widget.core.recordStop(_session));
  }

  /// The recording ended (stopped, the connection gone, or writing failed): saved, and said.
  void _recordingEnded(Map<String, dynamic>? r, {bool quiet = false}) {
    _c.recordingSince = null;
    _c.recordingByClaude = false;
    if (!quiet) {
      _c.changed();
      _behind();
    }
    unawaited(_saved(r));
  }

  Future<void> _saved(Map<String, dynamic>? r) async {
    if (r == null) return;
    final files = ((r['files'] as List?) ?? const []).cast<String>();
    final error = r['error'] as String?;
    final kept = await Recordings.keep(files);
    if (kept.isEmpty) {
      _sayRecording(error != null ? 'The recording stopped: $error' : 'Nothing was recorded: no picture came from the computer.');
      return;
    }
    final what = files.length == 1 ? baseName(files.first) : '${files.length} files';
    _sayRecording('${error != null ? 'The recording stopped ($error). ' : ''}Saved $what in ${Recordings.place}', show: kept.first);
  }

  void _sayRecording(String text, {String? show}) {
    _messenger
      ?..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(
        content: Text(text),
        duration: const Duration(seconds: 8),
        action: show == null ? null : SnackBarAction(label: 'Show', onPressed: () => Recordings.show(show)),
        persist: false,
        // A phone: beside the round button, not over it (the S22 test, 26/11/2026: «Show» lay on it).
        behavior: Platform.isAndroid ? SnackBarBehavior.floating : null,
        margin: Platform.isAndroid ? const EdgeInsets.fromLTRB(16, 0, 16 + _RoundMenu.size + 12, 16) : null,
      ));
  }

  /// A step of Claude's on this screen: with «Record Claude's work» on for this computer, a recording starts (if
  /// none is going) and ends a minute after Claude's last step. A recording the user started goes on as it is.
  void _claudeRecordStep() {
    final hub = widget.hub, computer = widget.computer;
    if (hub == null || computer == null || (_c.recording && !_c.recordingByClaude)) return;
    if (!_c.recording) {
      if (!hub.access.records(computer)) return;
      unawaited(_record(claude: true));
    }
    _claudeRecordStop?.cancel();
    _claudeRecordStop = Timer(claudeLinger, () {
      if (_c.recordingByClaude) _stopRecording();
    });
  }

  Future<void> _readEvents() async {
    for (final e in widget.core.events(_session)) {
      switch (e['event']) {
        case 'connected':
          _c.state = 'Connected';
          _c.connected = true;
          _c.retries = 0;
          _c.changed();
          _checkLocalClipboard();
        case 'screens':
          await _setScreens(e);
        case 'pointer' || 'pointer_default':
          _readPointer();
        case 'pointer_hidden':
          if (mounted) setState(() => _pointerVisible = false);
        case 'clipboard':
          final text = e['text'] as String?;
          if (text != null && !widget.viewOnly) {
            _fromRemote = text;
            _offered = text;
            _clipboardBefore = (await Clipboard.getData(Clipboard.kTextPlain))?.text;
            _remoteWaiting = text;
            // A tab behind (M13): its copy waits, and goes on the clipboard when the tab comes in front.
            if (_c.front) await Clipboard.setData(ClipboardData(text: text));
          }
        case 'audio':
          _onAudio(e);
        // Writing the recording failed (the disk full): it ended with what it has.
        case 'recording':
          if (_c.recording && _session != 0) _recordingEnded(widget.core.recordStop(_session));
        case 'closed':
          _poll?.cancel();
          _clipboard?.cancel();
          _detachClaude();
          // The recording ended with the connection, whole.
          if (_c.recording && _session != 0) _recordingEnded(widget.core.recordStop(_session));
          final wasConnected = _c.connected;
          final error = e['error'] as String?, replaced = e['replaced'] == true;
          _c.connected = false;
          if (error != null) logLine('[session] ended: $error');
          _c.state = disconnectedText(error, e['reason'] as String?, replaced: replaced, through: _through);
          // Lost, or one of the tries after a loss failed: once more, by itself (a first connection that fails
          // waits for the user's Reconnect, as before).
          final again = error != null && !replaced && (wasConnected || _c.retries > 0) && _c.retries < maxRetries;
          if (again) _c.state = '${_c.state} Connecting again…';
          _c.screens = const [];
          _c.changed();
          if (again) _c.lost?.call();
      }
    }
  }

  /// What this screen reaches through a bridge: "proxmox" for a guest's console, "remote" for a computer without
  /// the agent (Remote Desktop, VNC); null for a computer with the agent.
  String? get _through => !widget.target.startsWith('console:')
      ? null
      : widget.target.contains('"kind":"proxmox"')
          ? 'proxmox'
          : 'remote';


  // The microphone's button was pressed and the answer has not come: a "no" is said once, out loud.
  bool _micAsked = false;
  bool _soundErrorSaid = false;

  Future<void> _setAudio({required bool sound, required bool mic}) async {
    // Android asks the user once whether Portlight may use the microphone (not for a computer that takes none).
    if (Platform.isAndroid && mic && !_c.micOn && !_c.noMic) {
      final allowed = await _view.invokeMethod<bool>('askMicrophone').catchError((_) => false) ?? false;
      if (!allowed) {
        if (mounted) {
          ScaffoldMessenger.maybeOf(context)?.showSnackBar(const SnackBar(
              content: Text('Portlight may not use the microphone (Android settings, Apps, Portlight, Permissions).'),
              duration: Duration(seconds: 6)));
        }
        return;
      }
    }
    if (mic && !_c.micOn) _micAsked = true;
    widget.core.audio(_session, sound: sound, mic: mic);
  }

  void _onAudio(Map<String, dynamic> e) {
    _c.audioConnected = e['connected'] == true;
    _c.muted = e['muted'] == true;
    _c.micOn = e['mic'] == true;
    _c.soundError = e['sound_error'] as String?;
    _c.micError = e['mic_error'] as String?;
    _c.micName = e['mic_name'] as String?;
    _c.noMic = e['no_mic'] == true;
    _c.changed();
    String? say;
    if (_c.micOn) {
      _micAsked = false;
    } else if (_micAsked && _c.micError != null) {
      _micAsked = false;
      say = _c.micError;
    }
    if (_c.soundError != null && !_c.muted && !_soundErrorSaid) {
      _soundErrorSaid = true;
      say ??= _c.soundError;
    }
    if (say != null && mounted) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(say), duration: const Duration(seconds: 6)));
    }
  }

  Future<void> _setScreens(Map<String, dynamic> e) async {
    final screens = [
      for (final s in (e['screens'] as List).cast<Map<String, dynamic>>())
        RemoteScreen(s['surface'] as int, s['x'] as int, s['y'] as int, s['width'] as int, s['height'] as int),
    ]..sort((a, b) => a.y != b.y ? a.y.compareTo(b.y) : a.x.compareTo(b.x));
    for (final s in screens) {
      // Android: a texture of the screen's size, made again when the size changes (the hardware decoder
      // draws into it); Linux and Windows size theirs themselves.
      final size = (s.width, s.height);
      if (!_textures.containsKey(s.surface) || (Platform.isAndroid && _textureSizes[s.surface] != size)) {
        final id = await _view.invokeMethod<int>(
            'texture', {'session': _session, 'surface': s.surface, 'width': s.width, 'height': s.height});
        if (id != null) {
          _textures[s.surface] = id;
          _textureSizes[s.surface] = size;
        }
      }
    }
    if (!_askedGl && _textures.isNotEmpty) unawaited(_askSoftwareGl());
    if (Platform.isAndroid) {
      // Screens that are gone give their texture back (each holds a few pictures' worth of memory).
      for (final gone in _textures.keys.where((k) => !screens.any((s) => s.surface == k)).toList()) {
        _textures.remove(gone);
        _textureSizes.remove(gone);
        unawaited(_view.invokeMethod('releaseTexture', {'session': _session, 'surface': gone}).catchError((_) => null));
      }
    }
    if (!mounted) return;
    _c.screens = screens;
    if (_c.only != null && !screens.any((s) => s.surface == _c.only)) _c.only = null;
    _c.changed();
    // Claude may use the screen once its first pictures are on their way.
    if (widget.hub != null && widget.computer != null && !_attached && screens.isNotEmpty) {
      _attached = true;
      Future.delayed(const Duration(milliseconds: 300), () {
        if (mounted && _c.connected) widget.hub!.attach(widget.computer!, this);
      });
    }
  }

  void _readPointer() {
    final p = widget.core.pointer(_session);
    if (p == null || p.seq == _pointerSeq) return;
    _pointerSeq = p.seq;
    final rgba = p.rgba;
    if (rgba == null || p.width == 0 || p.height == 0) {
      setState(() {
        _pointerImage = null; // the system's own arrow
        _pointerVisible = true;
      });
      return;
    }
    ui.decodeImageFromPixels(rgba, p.width, p.height, ui.PixelFormat.rgba8888, (image) {
      if (!mounted) return;
      setState(() {
        _pointerImage?.dispose();
        _pointerImage = image;
        _hotspot = (p.hotspotX, p.hotspotY);
        _pointerVisible = p.visible;
      });
    });
  }

  /// Something new on this computer's clipboard: the remote computer can paste it.
  Future<void> _checkLocalClipboard() async {
    // A tab behind offers nothing (M13): the clipboard goes to the computer in front.
    if (!_c.connected || widget.viewOnly || !_c.front) return;
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text == null || text.isEmpty || text == _offered || text == _fromRemote) return;
    _offered = text;
    widget.core.offerClipboard(_session, text);
  }

  void _onWindowActive() {
    // A moment after: the compositor hands the window the current clipboard as it becomes active.
    if (windowActive.value && _c.front) Future.delayed(const Duration(milliseconds: 150), _remoteCopyAgain);
    if (!windowActive.value) _releaseHeld();
  }

  /// Back in this window: the remote copy that came meanwhile goes on the clipboard now (if the
  /// clipboard still holds it or nothing: else the user copied something newer elsewhere).
  Future<void> _remoteCopyAgain() async {
    final text = _remoteWaiting;
    if (text == null) return;
    _remoteWaiting = null;
    // Wayland shows the window the clipboard as the compositor has it: still the old one if our copy did not
    // take, something else if the user copied there meanwhile (then that, being newer, stays).
    final now = (await Clipboard.getData(Clipboard.kTextPlain))?.text;
    final unchanged = now == null || now.isEmpty || now == text || now == _clipboardBefore;
    logLine('[clipboard] back in the window: the remote copy ${unchanged ? 'goes on the clipboard' : 'stays out (newer one there)'}');
    if (unchanged) await Clipboard.setData(ClipboardData(text: text));
  }

  void _ctrlAltDel() {
    if (widget.viewOnly) return;
    for (final k in [_leftCtrl, _leftAlt, _delete]) {
      widget.core.key(_session, k, true);
    }
    for (final k in [_delete, _leftAlt, _leftCtrl]) {
      widget.core.key(_session, k, false);
    }
    _focus.requestFocus();
  }

  @override
  void dispose() {
    _detachClaude();
    for (final a in _glides) {
      a.dispose();
    }
    _ripple?.dispose();
    _touch.dispose();
    _hideClaude?.cancel();
    _claudeSleep?.cancel();
    _claudeRecordStop?.cancel();
    _c.removeListener(_onController);
    _life?.dispose();
    _hookedKeys?.cancel();
    windowActive.removeListener(_onWindowActive);
    _poll?.cancel();
    _clipboard?.cancel();
    _pointerImage?.dispose();
    _hangUp();
    _focus.dispose();
    super.dispose();
  }

  /// The connection ends: when the view goes, or at once (the notification's «Disconnect»).
  void _hangUp() {
    if (_session == 0) return;
    final s = _session;
    // A recording ends with the connection and is saved (quietly here: the view may be going).
    if (_c.recording) _recordingEnded(widget.core.recordStop(s), quiet: true);
    _session = 0;
    _poll?.cancel();
    _clipboard?.cancel();
    _detachClaude();
    AndroidLink.session(s, null);
    _keepLastPicture(s);
    // Textures first (they read the session's pictures), then the session.
    _view.invokeMethod('release', {'session': s}).whenComplete(() => widget.core.close(s));
  }

  /// The connection's last picture, for the list's card (M13): it shows until a newer one comes.
  void _keepLastPicture(int s) {
    final as = widget.keepAs;
    final pictures = Thumbnails.current;
    if (as == null || pictures == null || _c.screens.isEmpty) return;
    final d = _desktop;
    final r = widget.core.snapshot(s, d.left.toInt(), d.top.toInt(), d.width.toInt(), d.height.toInt(), Thumbnails.width, Thumbnails.height);
    final png = r['png'];
    if (r['ok'] == true && png is String && (r['pictures'] as int? ?? 0) > 0) pictures.keep(as, base64Decode(png));
  }

  // --- the area shown --------------------------------------------------------------------------------

  /// The part of the remote desktop shown: all screens, or the one chosen.
  Rect get _area {
    final shown = _c.only == null ? _c.screens : _c.screens.where((s) => s.surface == _c.only).toList();
    if (shown.isEmpty) return Rect.zero;
    final left = shown.map((s) => s.x).reduce(math.min).toDouble();
    final top = shown.map((s) => s.y).reduce(math.min).toDouble();
    final right = shown.map((s) => s.x + s.width).reduce(math.max).toDouble();
    final bottom = shown.map((s) => s.y + s.height).reduce(math.max).toDouble();
    return Rect.fromLTRB(left, top, right, bottom);
  }

  // --- touch (Android) -------------------------------------------------------------------------------

  @override
  Offset get cursor => _lastSent;

  @override
  void moveTo(Offset remote) {
    final a = _geoArea;
    if (a.isEmpty || widget.viewOnly) return;
    final r = Offset(remote.dx.clamp(a.left, a.right - 1), remote.dy.clamp(a.top, a.bottom - 1));
    _lastSent = r;
    widget.core.mouseMove(_session, r.dx.round(), r.dy.round());
    // Zoomed in, the picture follows the pointer so it never leaves the view.
    if (_zoom > 1 && _c.touchMode == TouchMode.touchpad) {
      const margin = 48.0;
      final local = _geoOrigin + (r - a.topLeft) * _geoScale;
      var dx = 0.0, dy = 0.0;
      if (local.dx < margin) dx = margin - local.dx;
      if (local.dx > _geoBox.width - margin) dx = _geoBox.width - margin - local.dx;
      if (local.dy < margin) dy = margin - local.dy;
      if (local.dy > _geoBox.height - margin) dy = _geoBox.height - margin - local.dy;
      if (dx != 0 || dy != 0) {
        _pan = _clampPan(_geoScale, _pan + Offset(dx, dy));
        _geoOrigin = _centred(_geoScale) + _pan;
      }
    }
    setState(() {});
  }

  @override
  void button(int button, bool down) {
    if (widget.viewOnly || _geoArea.isEmpty) return;
    _focus.requestFocus();
    widget.core.mouseButton(_session, button, down, _lastSent.dx.round(), _lastSent.dy.round());
  }

  @override
  void wheel(int units, bool horizontal) {
    if (widget.viewOnly || _geoArea.isEmpty) return;
    widget.core.wheel(_session, units, horizontal, _lastSent.dx.round(), _lastSent.dy.round());
  }

  @override
  Offset toRemote(Offset local) => _geoArea.topLeft + (local - _geoOrigin) / _geoScale;

  @override
  double get remotePerLocal => 1 / _geoScale;

  @override
  void zoom(double factor, Offset focal, Offset pan) {
    if (_geoArea.isEmpty) return;
    // From the zoom as it is now, not as the last frame drew it: a pinch moves faster than frames come.
    final before = toRemote(focal);
    final zoom = (_zoom * factor).clamp(1.0, 6.0);
    final scale = _geoBase * zoom;
    // The remote point under the fingers stays under them (then moves with them).
    final origin = focal - (before - _geoArea.topLeft) * scale + pan;
    setState(() {
      _zoom = zoom;
      _pan = origin - _centred(scale);
      _pan = _clampPan(scale);
      _geoScale = scale;
      _geoOrigin = _centred(scale) + _pan;
    });
  }

  /// Where the picture sits at `scale` with no pan: in the middle of the view.
  Offset _centred(double scale) =>
      Offset((_geoBox.width - _geoArea.width * scale) / 2, (_geoBox.height - _geoArea.height * scale) / 2);

  /// The pan (`_pan`, or `pan`), kept so the picture (when larger than the view) always covers it.
  Offset _clampPan(double scale, [Offset? pan]) {
    final p = pan ?? _pan;
    final centred = _centred(scale);
    double axis(double pan, double centre) => centre >= 0 ? 0 : pan.clamp(centre, -centre);
    return Offset(axis(p.dx, centred.dx), axis(p.dy, centred.dy));
  }

  // --- input -----------------------------------------------------------------------------------------

  int? _button(int buttons) => switch (buttons) {
        kPrimaryMouseButton => 1,
        kSecondaryMouseButton => 2,
        kMiddleMouseButton => 3,
        kBackMouseButton => 4,
        kForwardMouseButton => 5,
        _ => null,
      };

  int _held = 0;

  void _pointer(PointerEvent e, Rect area, double scale, Offset origin) {
    setState(() => _hover = e.localPosition);
    if (_remoteWaiting != null && e is PointerDownEvent) _remoteCopyAgain();
    if (widget.viewOnly || area.isEmpty) return;
    final d = (e.localPosition - origin) / scale;
    final x = (area.left + d.dx).round().clamp(area.left.toInt(), area.right.toInt() - 1);
    final y = (area.top + d.dy).round().clamp(area.top.toInt(), area.bottom.toInt() - 1);
    final core = widget.core;
    _lastSent = Offset(x.toDouble(), y.toDouble());
    switch (e) {
      case PointerDownEvent():
        _focus.requestFocus();
        final b = _button(e.buttons);
        if (b != null) {
          _held = e.buttons;
          core.mouseButton(_session, b, true, x, y);
        }
      case PointerUpEvent():
        final b = _button(_held);
        if (b != null) core.mouseButton(_session, b, false, x, y);
        _held = 0;
      case PointerScrollEvent():
        // Flutter scrolls down with a positive dy; RDP turns the wheel up with a positive number, 120 a notch.
        if (e.scrollDelta.dy != 0) core.wheel(_session, -(e.scrollDelta.dy / _notch * 120).round(), false, x, y);
        if (e.scrollDelta.dx != 0) core.wheel(_session, (e.scrollDelta.dx / _notch * 120).round(), true, x, y);
      default:
        core.mouseMove(_session, x, y);
    }
  }

  // A paste goes to the remote computer only after this computer's clipboard has: tools that type by
  // pasting (dictation: they put the text on the clipboard, press Ctrl+V, then put the old text back) are
  // faster than the one-second check (19/11/2026: Spokenly pasted the old text). Keys that come meanwhile
  // wait behind it, in order.
  final List<(int, bool)> _heldKeys = [];
  bool _syncing = false;
  DateTime _lastPaste = DateTime.fromMillisecondsSinceEpoch(0);

  bool _isPaste(KeyEvent e) {
    final k = HardwareKeyboard.instance;
    final key = e.physicalKey;
    return (key == PhysicalKeyboardKey.keyV && (k.isControlPressed || k.isMetaPressed)) ||
        (key == PhysicalKeyboardKey.insert && k.isShiftPressed);
  }

  KeyEventResult _key(FocusNode _, KeyEvent e) {
    if (widget.viewOnly || _session == 0) return KeyEventResult.ignored;
    final usage = e.physicalKey.usbHidUsage;
    final down = e is KeyDownEvent || e is KeyRepeatEvent;
    if (_syncing) {
      _heldKeys.add((usage, down));
      return KeyEventResult.handled;
    }
    if (e is KeyDownEvent && _isPaste(e)) {
      _syncing = true;
      _lastPaste = DateTime.now();
      _heldKeys.add((usage, down));
      _syncClipboardThenKeys();
      return KeyEventResult.handled;
    }
    // Windows, in a window: Alt+F4 closes Portlight's own window, as on Linux (where the desktop takes it
    // first). The Alt already held there is let go (masked). In full screen it goes on with every other key.
    if (Platform.isWindows && !_c.fullscreen && e.physicalKey == PhysicalKeyboardKey.f4 &&
        HardwareKeyboard.instance.isAltPressed) {
      if (down) _releaseHeld();
      return KeyEventResult.ignored;
    }
    return _send(usage, down) ? KeyEventResult.handled : KeyEventResult.ignored;
  }

  // This desktop's own shortcuts stay here (20/11/2026, his «Ναι, φτιάξ' το»). The Win key goes to the
  // remote computer only in full screen, as in other remote desktops, and never with Ctrl or Alt held: those
  // are his dictation (his words: Alt+Win «για να μιλάω μαζί σου», Ctrl+Win «για να μιλάω και να μου γράφει
  // οπουδήποτε»); what the dictation types still comes here as a paste and goes on. His keyboard gives the Win
  // first, so in full screen a Win waits for the next key: Alt or Ctrl keep it here, any other key (Win+E)
  // sends it first, and let go alone it is a tap (the Start menu). An Alt let go after a Win
  // that stayed here would open the remote program's menus (a lone Alt does: Notepad's key tips ate the start
  // of Claude's typing, 20/11/2026): a Ctrl tap before it masks it, as Windows itself does.
  final Set<int> _down = {}; // keys held down on the remote computer (usages without the page)
  final Set<int> _keptHere = {}; // Win keys held now that stayed on this desktop
  int? _pendingWin; // full screen: a Win held, not sent yet (the next key decides)
  bool _maskAlt = false;

  static int _plain(int usage) => usage >> 16 == 0x0007 ? usage & 0xFFFF : usage;
  static bool _isWin(int u) => u == 0xE3 || u == 0xE7;
  static bool _isAlt(int u) => u == 0xE2 || u == 0xE6;
  static bool _isCtrl(int u) => u == 0xE0 || u == 0xE4;

  /// PORTLIGHT_LOG_KEYS=1: what becomes of Ctrl, Shift, Alt and Win (never the other keys: what is typed).
  static final _logKeys = Platform.environment['PORTLIGHT_LOG_KEYS'] == '1';

  /// Sends one key of the user's to the remote computer, unless it stays here; false for a key the remote
  /// computer has no scancode for.
  bool _send(int usage, bool down) {
    final u = _plain(usage);
    final (sent, what) = _decide(u, usage, down);
    if (_logKeys && u >= 0xE0 && u <= 0xE7) {
      final k = HardwareKeyboard.instance;
      logLine('[keys] ${u.toRadixString(16)} ${down ? 'down' : 'up'}: $what '
          '(here: ctrl ${k.isControlPressed} alt ${k.isAltPressed} win ${k.isMetaPressed}; full screen ${_c.fullscreen})');
    }
    return sent;
  }

  (bool, String) _decide(int u, int usage, bool down) {
    final pending = _pendingWin;
    if (pending != null && pending != u && down) {
      _pendingWin = null;
      if (_isAlt(u) || _isCtrl(u)) {
        _keptHere.add(pending); // Win, then Alt or Ctrl: his dictation (his keyboard gives the Win first)
      } else if (widget.core.key(_session, pending, true)) {
        _down.add(pending); // Win+E and the like: the Win goes first
      }
    }
    if (_isWin(u)) {
      if (!down) {
        if (_keptHere.remove(u)) return (true, 'stays here');
        if (_pendingWin == u) {
          _pendingWin = null;
          widget.core.key(_session, usage, true);
          return (widget.core.key(_session, usage, false), 'sent as a tap (the Start menu)');
        }
      } else if (_keptHere.contains(u) || _pendingWin == u) {
        return (true, 'stays here (repeat)');
      } else if (!_down.contains(u)) {
        final k = HardwareKeyboard.instance;
        final dictation = k.isControlPressed || k.isAltPressed || _down.any((d) => _isCtrl(d) || _isAlt(d));
        if (!_c.fullscreen || dictation) {
          _keptHere.add(u);
          if (_down.any(_isAlt)) _maskAlt = true;
          return (true, dictation ? 'stays here (dictation)' : 'stays here (not full screen)');
        }
        // Full screen: it waits for the next key, which tells a Win shortcut from his dictation.
        _pendingWin = u;
        return (true, 'waits for the next key (full screen)');
      }
    }
    // An Alt pressed while a Win that stays here is held (Win first, then Alt) is masked too.
    if (down && _isAlt(u) && !_down.contains(u)) _maskAlt = _keptHere.isNotEmpty;
    var masked = false;
    if (!down) {
      if (!_down.contains(u)) return (true, 'not sent (never down there)');
      if (_isAlt(u)) masked = _maskBeforeAltUp();
      _down.remove(u);
    }
    final sent = widget.core.key(_session, usage, down);
    if (sent && down) _down.add(u);
    return (sent, masked ? 'sent after a Ctrl tap (no menus)' : (sent ? 'sent' : 'no scancode'));
  }

  /// Before an Alt goes up: a Ctrl tap when a Win key stayed here meanwhile; whether it was sent.
  bool _maskBeforeAltUp() {
    if (!_maskAlt) return false;
    _maskAlt = false;
    if (_down.any(_isCtrl)) return false; // a Ctrl held is a key in between already
    widget.core.key(_session, _leftCtrl, true);
    widget.core.key(_session, _leftCtrl, false);
    return true;
  }

  /// The window is left with keys held (Alt+Win brings the Claude window up): they are let go there, or the
  /// remote computer would keep them down, under Claude's typing too.
  void _releaseHeld() {
    if (_session == 0 || widget.viewOnly) return;
    final held = _down.toList();
    if (_logKeys && held.isNotEmpty) logLine('[keys] window left: ${held.length} keys let go there');
    if (held.any(_isAlt)) _maskAlt = true;
    for (final u in held.reversed) {
      if (_isAlt(u)) _maskBeforeAltUp();
      widget.core.key(_session, u, false);
    }
    _down.clear();
    _keptHere.clear();
    _pendingWin = null;
  }

  Future<void> _syncClipboardThenKeys() async {
    try {
      await _checkLocalClipboard(); // the offer goes out before the keys: one ordered stream
    } finally {
      _syncing = false;
      final keys = List.of(_heldKeys);
      _heldKeys.clear();
      if (_session != 0) {
        for (final (usage, down) in keys) {
          _send(usage, down);
        }
      }
    }
  }

  // --- Claude (M6) -----------------------------------------------------------------------------------

  bool _attached = false;
  Offset? _claudeAt; // Claude's pointer, in desktop pixels
  bool _claudeShown = false;
  bool _claudeTyping = false;
  Timer? _hideClaude;
  final List<(Offset, DateTime)> _ripples = [];
  Ticker? _ripple;
  final Set<AnimationController> _glides = {};
  Offset _lastSent = Offset.zero; // the remote mouse, as last sent (desktop pixels)

  // Claude's last screenshot: the desktop box it shows, and its pixels per desktop pixel. Claude's
  // coordinates are pixels of it.
  Rect? _shot;
  double _shotScale = 1;

  static const _rippleMs = 520.0;
  static const _typePace = 15; // ms: each key held, and between keys

  void _detachClaude() {
    if (widget.hub != null && widget.computer != null) widget.hub!.detach(widget.computer!, this);
    _attached = false;
  }

  /// Every screen together.
  Rect get _desktop {
    final s = _c.screens;
    if (s.isEmpty) return Rect.zero;
    return Rect.fromLTRB(
      s.map((e) => e.x).reduce(math.min).toDouble(),
      s.map((e) => e.y).reduce(math.min).toDouble(),
      s.map((e) => e.x + e.width).reduce(math.max).toDouble(),
      s.map((e) => e.y + e.height).reduce(math.max).toDouble(),
    );
  }

  /// The picture's size for a box of the desktop (never made bigger), as the core makes it.
  static (int, int) _fit(double w, double h) {
    final scale = math.min(1.0, math.min(_claudeMaxW / w, _claudeMaxH / h));
    return (math.max(1, (w * scale).round()), math.max(1, (h * scale).round()));
  }

  /// Claude's coordinates on the desktop: those of its last screenshot (or of a screenshot of all the screens,
  /// before its first).
  (Rect, double) get _mapping {
    if (_shot != null) return (_shot!, _shotScale);
    final d = _desktop;
    return (d, _fit(d.width, d.height).$1 / d.width);
  }

  Offset _fromClaude(num x, num y) {
    final (box, scale) = _mapping;
    final d = _desktop;
    return Offset((box.left + x / scale).clamp(d.left, d.right - 1), (box.top + y / scale).clamp(d.top, d.bottom - 1));
  }

  Offset _toClaude(Offset p) {
    final (box, scale) = _mapping;
    return Offset((p.dx - box.left) * scale, (p.dy - box.top) * scale);
  }

  /// Claude's pointer shows while Claude is at work here, also when it only types: then it stands where the
  /// remote mouse is, with "typing" beside its name.
  void _seeClaude({bool typing = false}) {
    _wakeForClaude();
    _hideClaude?.cancel();
    setState(() {
      _claudeShown = true;
      _claudeAt ??= _lastSent;
      _claudeTyping = typing;
    });
    _hideClaude = Timer(claudeLinger, () {
      if (mounted) setState(() => _claudeShown = false);
    });
  }

  void _typed() {
    if (mounted && _claudeTyping) setState(() => _claudeTyping = false);
  }

  /// Show all the screens when Claude works on one that is not shown.
  void _showPoint(Offset p) {
    final only = _c.only;
    if (only == null) return;
    final s = _c.screens.where((e) => e.surface == only);
    if (s.isEmpty || !Rect.fromLTWH(s.first.x.toDouble(), s.first.y.toDouble(), s.first.width.toDouble(), s.first.height.toDouble()).contains(p)) {
      _c.show(null);
    }
  }

  /// Claude's pointer goes to [to], where the user can follow it; the remote mouse goes with it.
  Future<void> _glide(Offset to) async {
    _showPoint(to);
    _seeClaude();
    final from = _claudeAt ?? _lastSent;
    final distance = (to - from).distance;
    final ms = (160 + distance * 0.35).clamp(160, 650).round();
    final a = AnimationController(vsync: this, duration: Duration(milliseconds: ms));
    _glides.add(a);
    final curve = CurvedAnimation(parent: a, curve: Curves.easeInOutCubic);
    var sent = Offset(-1, -1);
    void step() {
      final p = Offset.lerp(from, to, curve.value)!;
      final r = Offset(p.dx.roundToDouble(), p.dy.roundToDouble());
      if (r != sent) {
        sent = r;
        widget.core.mouseMove(_session, r.dx.toInt(), r.dy.toInt());
        _lastSent = r;
      }
      if (mounted) setState(() => _claudeAt = p);
    }

    a.addListener(step);
    try {
      await a.forward().orCancel;
    } on TickerCanceled {
      // the view closed
    } finally {
      _glides.remove(a);
      a.dispose();
    }
    step();
  }

  void _addRipple(Offset p) {
    _ripples.add((p, DateTime.now()));
    _ripple ??= createTicker((_) {
      _ripples.removeWhere((r) => DateTime.now().difference(r.$2).inMilliseconds > _rippleMs);
      if (mounted) setState(() {});
      if (_ripples.isEmpty) _ripple?.stop();
    });
    if (!_ripple!.isActive) _ripple!.start();
  }

  static Future<void> _pause(int ms) => Future<void>.delayed(Duration(milliseconds: ms));

  /// Android: what the phone's keyboard typed, in order. The agents take keys, not characters: each
  /// character as its key on a US keyboard (as Claude types, at the same pace), Enter as Enter, and what has no
  /// key there (Greek, emoji) pasted through the remote clipboard.
  Future<void> _typing = Future<void>.value();

  Future<void> _typePhone(String text) async {
    var rest = '';
    Future<void> paste() async {
      if (rest.isEmpty) return;
      _offered = rest;
      _lastPaste = DateTime.now();
      widget.core.offerClipboard(_session, rest);
      _keys(_pasteKeys, true);
      _keys(_pasteKeys, false);
      rest = '';
      await _pause(150);
    }

    for (final r in text.runes) {
      final ch = String.fromCharCode(r);
      final key = ch == '\n' ? (0x28, false) : charKey(ch);
      if (key == null) {
        rest += ch;
        continue;
      }
      await paste();
      final (usage, shift) = key;
      if (shift) {
        widget.core.key(_session, 0xE1, true);
        await _pause(_typePace);
      }
      widget.core.key(_session, usage, true);
      await _pause(_typePace);
      widget.core.key(_session, usage, false);
      if (shift) {
        await _pause(_typePace);
        widget.core.key(_session, 0xE1, false);
      }
      await _pause(_typePace);
    }
    await paste();
  }

  /// Ctrl+V, or Ctrl+Shift+V on a computer set so (a terminal: Settings.shiftPaste).
  List<int> get _pasteKeys =>
      Settings.current?.shiftPaste.contains(widget.target) == true ? const [0xE0, 0xE1, 0x19] : const [0xE0, 0x19];

  void _keys(List<int> usages, bool down) {
    for (final u in down ? usages : usages.reversed) {
      widget.core.key(_session, u, down);
    }
  }

  int? _int(Object? v) => v is num ? v.round() : null;

  @override
  Future<Map<String, dynamic>> claude(String tool, Map<String, dynamic> args) async {
    if (!_c.connected || _c.screens.isEmpty || _session == 0) {
      return mcpError('The screen of this computer is not connected (${_c.state}).');
    }
    if (widget.viewOnly) return mcpError('This window only shows the computer (a test): it sends nothing.');
    _claudeRecordStep();
    switch (tool) {
      case 'screenshot':
        return _screenshot(args['screen']);
      case 'zoom':
        final r = ((args['region'] as List?) ?? const []).map(_int).toList();
        if (r.length != 4 || r.contains(null) || r[2]! <= r[0]! || r[3]! <= r[1]!) {
          return mcpError('zoom needs region: [x0, y0, x1, y1], with x1 > x0 and y1 > y0.');
        }
        final a = _fromClaude(r[0]!, r[1]!), b = _fromClaude(r[2]!, r[3]!);
        return _picture(Rect.fromPoints(a, b), remember: false, what: 'A closer look at ${args['region']}');
      case 'click':
        final (x, y) = (_int(args['x']), _int(args['y']));
        if (x == null || y == null) return mcpError('click needs x and y.');
        final button = switch (args['button']) { 'right' => 2, 'middle' => 3, _ => 1 };
        final count = (_int(args['count']) ?? 1).clamp(1, 3);
        final held = <int>[];
        for (final m in ((args['modifiers'] as List?) ?? const []).cast<Object?>()) {
          final u = keyUsage('$m');
          if (u == null) return mcpError('No modifier "$m": ctrl, shift, alt or super.');
          held.add(u);
        }
        final p = _fromClaude(x, y);
        await _glide(p);
        _keys(held, true);
        for (var i = 0; i < count; i++) {
          widget.core.mouseButton(_session, button, true, p.dx.toInt(), p.dy.toInt());
          _addRipple(p);
          await _pause(35);
          widget.core.mouseButton(_session, button, false, p.dx.toInt(), p.dy.toInt());
          if (i < count - 1) await _pause(70);
        }
        _keys(held, false);
        await _pause(120);
        final what = count == 1 ? 'Clicked' : count == 2 ? 'Double-clicked' : 'Triple-clicked';
        return mcpText('$what${button == 1 ? '' : ' (${args['button']})'} at $x, $y.');
      case 'drag':
        final f = ((args['from'] as List?) ?? const []).map(_int).toList();
        final t = ((args['to'] as List?) ?? const []).map(_int).toList();
        if (f.length != 2 || t.length != 2 || f.contains(null) || t.contains(null)) {
          return mcpError('drag needs from: [x, y] and to: [x, y].');
        }
        final a = _fromClaude(f[0]!, f[1]!), b = _fromClaude(t[0]!, t[1]!);
        await _glide(a);
        widget.core.mouseButton(_session, 1, true, a.dx.toInt(), a.dy.toInt());
        _addRipple(a);
        await _pause(60);
        await _glide(b);
        await _pause(60);
        widget.core.mouseButton(_session, 1, false, b.dx.toInt(), b.dy.toInt());
        _addRipple(b);
        await _pause(120);
        return mcpText('Dragged from ${f[0]}, ${f[1]} to ${t[0]}, ${t[1]}.');
      case 'scroll':
        final (x, y) = (_int(args['x']), _int(args['y']));
        if (x == null || y == null) return mcpError('scroll needs x and y.');
        final dir = args['direction'];
        if (dir is! String || !const ['up', 'down', 'left', 'right'].contains(dir)) {
          return mcpError('scroll needs direction: up, down, left or right.');
        }
        final notches = (_int(args['amount']) ?? 3).clamp(1, 30);
        final p = _fromClaude(x, y);
        await _glide(p);
        final horizontal = dir == 'left' || dir == 'right';
        final sign = dir == 'up' || dir == 'right' ? 1 : -1;
        for (var i = 0; i < notches; i++) {
          widget.core.wheel(_session, sign * 120, horizontal, p.dx.toInt(), p.dy.toInt());
          await _pause(25);
        }
        await _pause(150);
        return mcpText('Scrolled $dir by $notches at $x, $y.');
      case 'mouse_move':
        final (x, y) = (_int(args['x']), _int(args['y']));
        if (x == null || y == null) return mcpError('mouse_move needs x and y.');
        await _glide(_fromClaude(x, y));
        return mcpText('The mouse is at $x, $y.');
      case 'cursor_position':
        final p = _toClaude(_lastSent);
        return mcpText('The mouse is at ${p.dx.round()}, ${p.dy.round()} (pixels of your last screenshot).');
      case 'type_text':
        final text = '${args['text'] ?? ''}'.replaceAll('\r\n', '\n');
        if (text.isEmpty) return mcpError('type_text needs text.');
        final how = args['how'] ?? (typeable(text) ? 'keys' : 'paste');
        _seeClaude(typing: true);
        if (how == 'paste' || how == 'terminal') {
          // On the remote clipboard first (the agent holds the keys until it is there), then Ctrl+V (or
          // Ctrl+Shift+V: into a terminal, or on a computer set so). A Ctrl+V into a Linux terminal does harm:
          // the shell waits for a raw character and the next paste comes out as «^[[200~…» (29/11/2026, VM 301).
          final keys = how == 'terminal' ? const [0xE0, 0xE1, 0x19] : _pasteKeys;
          _offered = text;
          _lastPaste = DateTime.now();
          widget.core.offerClipboard(_session, text);
          _keys(keys, true);
          _keys(keys, false);
          await _pause(150);
          _typed();
          return mcpText('Pasted ${text.length} characters (${keys.length == 3 ? 'Ctrl+Shift+V' : 'Ctrl+V'}).');
        }
        if (!typeable(text)) {
          return mcpError('Some characters have no key on a US keyboard: use how: "paste" (or "terminal" for a Linux '
              'terminal).');
        }
        // Every key held a moment and a moment apart, Shift too. Windows 11 Notepad lost letters and capitals
        // with keys ~6 ms apart; 10 ms lost one character in 17 lines, 15 and 20 ms none (measured 19/11/2026,
        // text and code). About 30 characters a second.
        for (final r in text.runes) {
          final (usage, shift) = charKey(String.fromCharCode(r))!;
          if (shift) {
            widget.core.key(_session, 0xE1, true);
            await _pause(_typePace);
          }
          widget.core.key(_session, usage, true);
          await _pause(_typePace);
          widget.core.key(_session, usage, false);
          if (shift) {
            await _pause(_typePace);
            widget.core.key(_session, 0xE1, false);
          }
          await _pause(_typePace);
        }
        await _pause(100);
        _typed();
        return mcpText('Typed ${text.length} characters.');
      case 'key':
        final combo = '${args['keys'] ?? ''}';
        final (usages, unknown) = keyCombo(combo);
        if (unknown != null || usages.isEmpty) {
          return mcpError('No key "${unknown ?? combo}". Names such as Return, Escape, Tab, BackSpace, Delete, Home, '
              'Page_Up, Up, F5, and ctrl, shift, alt, super joined by +.');
        }
        _seeClaude(typing: true);
        final times = (_int(args['repeat']) ?? 1).clamp(1, 50);
        for (var i = 0; i < times; i++) {
          _keys(usages, true);
          await _pause(30);
          _keys(usages, false);
          if (i < times - 1) await _pause(40);
        }
        await _pause(120);
        _typed();
        return mcpText('Pressed $combo${times > 1 ? ' × $times' : ''}.');
    }
    return mcpError('Portlight does not know "$tool" on a screen.');
  }

  Future<Map<String, dynamic>> _screenshot(Object? screen) async {
    var box = _desktop;
    var what = _c.screens.length == 1 ? 'The screen' : 'All ${_c.screens.length} screens';
    if (screen != null) {
      final i = _int(screen);
      if (i == null || i < 1 || i > _c.screens.length) {
        return mcpError('This computer has ${_c.screens.length} screen${_c.screens.length == 1 ? '' : 's'} (1 to ${_c.screens.length}).');
      }
      final s = _c.screens[i - 1];
      box = Rect.fromLTWH(s.x.toDouble(), s.y.toDouble(), s.width.toDouble(), s.height.toDouble());
      what = 'Screen $i';
    }
    return _picture(box, remember: true, what: what);
  }

  /// A picture of [box] (desktop pixels) for Claude; [remember]: its pixels become Claude's coordinates.
  Future<Map<String, dynamic>> _picture(Rect box, {required bool remember, required String what}) async {
    // A tab behind (M13): its pictures were off; the screen as it is now comes in a moment.
    if (_wakeForClaude()) await _pause(900);
    final b = Rect.fromLTRB(box.left.floorToDouble(), box.top.floorToDouble(), box.right.ceilToDouble(), box.bottom.ceilToDouble());
    Map<String, dynamic> r = const {};
    // Right after connecting, the first pictures may still be on their way.
    for (var i = 0; i < 30; i++) {
      r = widget.core.snapshot(_session, b.left.toInt(), b.top.toInt(), b.width.toInt(), b.height.toInt(), _claudeMaxW, _claudeMaxH);
      if (r['ok'] != true || (r['pictures'] as int? ?? 0) > 0) break;
      await _pause(100);
    }
    if (r['ok'] != true) return mcpError('No screenshot: ${r['error']}');
    final (w, h) = (r['width'] as int, r['height'] as int);
    if (remember) {
      _shot = b;
      _shotScale = w / b.width;
    }
    final scale = w / b.width;
    final coords = remember
        ? 'Coordinates of the mouse tools are pixels of this picture.'
        : 'The mouse tools still take the coordinates of your last screenshot.';
    return mcpImage(r['png'] as String,
        '$what: a picture of $w×$h, showing ${b.width.toInt()}×${b.height.toInt()} pixels of the desktop'
        '${scale < 0.999 ? ' (made ${(1 / scale).toStringAsFixed(2)} times smaller)' : ''}. $coords');
  }

  // --- picture ---------------------------------------------------------------------------------------

  @override
  Widget build(BuildContext context) {
    final area = _area;
    if (area.isEmpty) {
      final ended = !_c.connected && _c.state != 'Connecting…' && _c.state != 'Connected';
      return ColoredBox(
        color: Colors.black,
        child: Center(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            if (!ended) const Padding(padding: EdgeInsets.only(bottom: 16), child: CircularProgressIndicator()),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 32),
              child: Text(_c.state, style: const TextStyle(color: Colors.white70), textAlign: TextAlign.center),
            ),
            if (ended && _c.reconnect != null && !_c.state.startsWith('Not an address'))
              Padding(
                padding: const EdgeInsets.only(top: 20),
                child: FilledButton.icon(
                  onPressed: _c.reconnect,
                  icon: const Icon(Icons.refresh),
                  label: const Text('Reconnect'),
                ),
              ),
          ]),
        ),
      );
    }
    return ColoredBox(
      color: Colors.black,
      child: LayoutBuilder(builder: (context, box) {
        // Android: zoomed in with two fingers, and moved; elsewhere `_zoom` stays 1.
        _geoBase = math.min(box.maxWidth / area.width, box.maxHeight / area.height);
        final scale = _geoBase * _zoom;
        _geoArea = area;
        _geoScale = scale;
        _geoBox = Size(box.maxWidth, box.maxHeight);
        _pan = _clampPan(scale);
        final origin = _centred(scale) + _pan;
        _geoOrigin = origin;
        final touchpad = Platform.isAndroid && _c.touchMode == TouchMode.touchpad;
        void on(PointerEvent e) {
          if (Platform.isAndroid && e.kind == PointerDeviceKind.touch) {
            _touch.mode = _c.touchMode;
            _touch.handle(e);
          } else {
            _pointer(e, area, scale, origin);
          }
        }
        // With the touchpad, the pointer is drawn where it is on the remote computer (no mouse hovers here).
        final pointerAt = touchpad ? origin + (_lastSent - area.topLeft) * scale : _hover;
        final drawPointer = _pointerImage != null && _pointerVisible && pointerAt != null && !widget.viewOnly;
        final drawArrow = touchpad && _pointerImage == null && _pointerVisible && !widget.viewOnly;
        return Focus(
          focusNode: _focus,
          autofocus: true,
          onKeyEvent: _key,
          child: Listener(
            onPointerDown: on,
            onPointerUp: on,
            onPointerMove: on,
            onPointerHover: on,
            onPointerSignal: (e) {
              if (e is PointerScrollEvent) on(e);
            },
            child: MouseRegion(
              cursor: drawPointer || (!_pointerVisible && !widget.viewOnly)
                  ? SystemMouseCursors.none
                  : SystemMouseCursors.basic,
              onExit: (e) => setState(() => _hover = null),
              child: Stack(children: [
                // Fills the view, so the mouse is followed over the black margins too.
                const Positioned.fill(child: SizedBox.expand()),
                for (final s in _c.screens)
                  if (_textures[s.surface] != null && (_c.only == null || _c.only == s.surface))
                    Positioned(
                      left: origin.dx + (s.x - area.left) * scale,
                      top: origin.dy + (s.y - area.top) * scale,
                      width: s.width * scale,
                      height: s.height * scale,
                      child: Texture(textureId: _textures[s.surface]!, filterQuality: _filter),
                    ),
                if (drawPointer)
                  Positioned(
                    left: pointerAt.dx - _hotspot.$1,
                    top: pointerAt.dy - _hotspot.$2,
                    child: IgnorePointer(child: RawImage(image: _pointerImage)),
                  ),
                if (drawArrow && pointerAt != null)
                  Positioned(
                    left: pointerAt.dx,
                    top: pointerAt.dy,
                    child: const IgnorePointer(child: CustomPaint(size: Size(16, 24), painter: _SystemArrowPainter())),
                  ),
                if (_ripples.isNotEmpty)
                  Positioned.fill(
                    child: IgnorePointer(
                      child: CustomPaint(
                        painter: _RipplePainter([
                          for (final (p, at) in _ripples)
                            (origin + (p - area.topLeft) * scale, DateTime.now().difference(at).inMilliseconds / _rippleMs),
                        ]),
                      ),
                    ),
                  ),
                if (_claudeAt != null && _claudeShown)
                  Positioned(
                    left: origin.dx + (_claudeAt!.dx - area.left) * scale,
                    top: origin.dy + (_claudeAt!.dy - area.top) * scale,
                    child: IgnorePointer(child: _ClaudePointer(typing: _claudeTyping)),
                  ),
              ]),
            ),
          ),
        );
      }),
    );
  }
}

/// A full-window viewer for one remote computer, with its toolbar.
class RemotePage extends StatefulWidget {
  const RemotePage({super.key, required this.core, required this.target, required this.title, this.hub, this.computer, this.files,
      this.tab});

  final Core core;
  final String target;
  final String title;
  final ClaudeHub? hub;

  /// The computer's name in the tailnet (Claude's name for it).
  final String? computer;

  /// Its agent's address, when it takes files (M12): «Send files», the Files panel, files dropped on the screen.
  final String? files;

  /// Its tab's key (M13): Back shows the list and ✕ closes the tab. Null: a page of its own (tests), closed by Back.
  final String? tab;

  @override
  State<RemotePage> createState() => _RemotePageState();
}

class _RemotePageState extends State<RemotePage> implements KeySink {
  final _controller = RemoteController();
  int _attempt = 0; // a new view (and connection) for each
  Timer? _retry; // the next try after the connection was lost
  StreamSubscription<void>? _fromNotification;
  StreamSubscription<List<String>>? _drops;
  final _scaffold = GlobalKey<ScaffoldState>();

  /// The Files panel's folder (kept while the connection lasts), and whether the panel is open: files dropped go
  /// there then, else to the computer's Downloads.
  String? _filesPath;
  bool _panelOpen = false;

  @override
  void initState() {
    super.initState();
    _controller.reconnect = () => setState(() {
          _retry?.cancel();
          _attempt++;
          _controller.startOver();
        });
    _controller.lost = () {
      _controller.retries++;
      _retry?.cancel();
      _retry = Timer(retryAfter, () {
        if (mounted && !_controller.connected) _controller.reconnect?.call();
      });
    };
    // Android: «Disconnect» in the notification ends the connection at once, and the page closes (with
    // anything open over it).
    Settings.current?.addListener(_onSettings);
    _controller.addListener(_onController);
    _fromNotification = _disconnects.stream.listen((_) {
      _controller.hangUp?.call();
      if (!mounted) return;
      // In a tab (M13): every tab goes (the notification's «Disconnect» ends them all).
      if (widget.tab != null) {
        Tabs.current?.close(widget.tab!);
        return;
      }
      final page = ModalRoute.of(context);
      if (page == null || !page.isActive) return; // closing already
      final navigator = Navigator.of(context);
      navigator.popUntil((route) => route == page);
      navigator.pop();
    });
    _drops = FileDrops.dropped.stream.listen(_onDrop);
    final tab = widget.tab;
    if (tab != null) {
      final tabs = Tabs.current;
      _controller.front = tabs?.isFront(tab) ?? true;
      tabs?.attach(tab, _controller, _tabBack);
      tabs?.addListener(_onTabs);
    }
  }

  /// Its tab came in front, or went behind (M13): behind, out of full screen and with the round button's bars shut.
  void _onTabs() {
    final tab = widget.tab;
    final tabs = Tabs.current;
    if (tab == null || tabs == null || !mounted) return;
    final front = tabs.isFront(tab);
    if (front == _controller.front) return;
    _controller.front = front;
    _controller.changed();
    if (!front) {
      if (_fullscreen) _setFullscreen(false);
      setState(() {
        _round = false;
        _keys = false;
      });
    }
  }

  /// What Back does first on this page, in a tab: the round button's bars close (else the list comes).
  bool _tabBack() {
    if (_closePanel()) return true;
    if (_round) {
      setState(() => _round = false);
      return true;
    }
    return false;
  }

  /// Back closes the Files panel first, when it is open.
  bool _closePanel() {
    final scaffold = _scaffold.currentState;
    if (scaffold == null || !scaffold.isEndDrawerOpen) return false;
    scaffold.closeEndDrawer();
    return true;
  }

  /// Out of this computer: in a tab, to the list (the connection stays); a page of its own closes.
  void _toList() => widget.tab != null ? Tabs.current?.show(null) : Navigator.of(context).maybePop();

  /// The connection ends: in a tab, the tab closes; a page of its own goes.
  void _disconnect() => widget.tab != null ? Tabs.current?.close(widget.tab!) : Navigator.of(context).pop();

  void _say(String text, {bool files = false}) {
    // The newest says it at once: files dropped one after another do not wait in a queue (26/11/2026).
    ScaffoldMessenger.maybeOf(context)
      ?..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(
      content: Text(text),
      action: files && widget.files != null ? SnackBarAction(label: 'Files', onPressed: _openFiles) : null,
      // With a button Flutter keeps it until closed: it stayed over the screen, and over the list after it
      // (the Windows test, 26/11/2026). The transfer itself stays in the panel.
      persist: false,
    ));
  }

  void _openFiles() => _scaffold.currentState?.openEndDrawer();

  /// Files go to the folder open in the panel, else to the computer's Downloads (his choice, 26/11/2026).
  Future<void> _send(List<Outgoing> items) async {
    final address = widget.files;
    final transfers = Transfers.current;
    if (items.isEmpty || address == null || transfers == null) return;
    String to;
    try {
      to = _panelOpen && _filesPath != null ? _filesPath! : (await RemotePlaces.of(widget.core, address)).downloads;
    } catch (e) {
      await letGo(items);
      _say('$e'.replaceFirst('Bad state: ', ''));
      return;
    }
    final why = await transfers.send(address, widget.title, to, items);
    if (!mounted) return;
    // A folder among them: «2 items», not «2 files» (the Windows test, 26/11/2026).
    final folders = items.any((i) => i.path != null && FileSystemEntity.isDirectorySync(i.path!));
    final what = items.length == 1 ? items.first.name : '${items.length} ${folders ? 'items' : 'files'}';
    _say(why ?? 'Sending $what to ${baseName(to)} on ${widget.title}', files: why == null);
  }

  void _onDrop(List<String> paths) {
    // Only the screen in front takes them: its tab in front (M13), its page on top.
    if (!mounted || !_controller.front || ModalRoute.of(context)?.isCurrent != true || paths.isEmpty) return;
    if (widget.files == null) {
      _say('Files go only to a computer with the Portlight agent (an up-to-date one).');
      return;
    }
    _send([for (final p in paths) Outgoing.fromPath(p)]);
  }

  Future<void> _pickAndSend() async => _send(await pickFiles());
  bool _fullscreen = false;
  bool _keys = false; // Android: the phone's keyboard and the row of keys
  bool _round = false; // narrow: the round button's bars are open
  bool _touchTip = false; // Android, the first connection: the card of the touch gestures

  int _screenCount = 0; // the bar's width depends on it: the page is built again when it changes

  void _onController() {
    final n = _controller.screens.length;
    if (n != _screenCount && mounted) setState(() => _screenCount = n);
    // Android: at the first connection ever, the gestures, once (his «A · Help + «?»», 27/11/2026).
    if (Platform.isAndroid && !_touchTip && mounted && _controller.connected && _controller.front &&
        Settings.current?.touchTipSeen == false) {
      setState(() => _touchTip = true);
    }
  }

  void _touchTipDone() {
    Settings.current?.sawTouchTip();
    if (mounted) setState(() => _touchTip = false);
  }

  /// How wide the bar must be to hold all its buttons in one row with the pinned shortcuts (the S22 sideways has
  /// 834 dp, 21/11/2026). The computer's name is not in it: only its dot (his call: the list showed it already).
  double _barNeeds(BuildContext context, List<Shortcut> pinned, int buttons) {
    final scaler = MediaQuery.textScalerOf(context);
    var chips = 0.0;
    for (final s in pinned) {
      // As ShortcutButton draws it: its name, 10 each side, at most 140, 3 each side.
      final name = TextPainter(
        text: TextSpan(text: s.name, style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 13)),
        textDirection: TextDirection.ltr,
        textScaler: scaler,
        maxLines: 1,
      )..layout();
      chips += math.min(140, name.width + 20) + 6;
      name.dispose();
    }
    if (pinned.isNotEmpty) chips = math.min(chips, MediaQuery.sizeOf(context).width * 0.4) + 6;
    final screens = _controller.screens.length;
    // Every segment as wide as «All» with its icon: 71 dp each (measured), and 8 each side.
    final selector = screens < 2 ? 0.0 : (screens + 1) * scaler.scale(71) + 16;
    const back = 56.0, title = 24.0, button = 48.0; // title: the dot
    return back + title + chips + selector + (buttons + 1) * button + 4; // + 1: ✕
  }

  @override
  void key(int usage, bool down) => _controller.keyRaw?.call(usage, down);

  /// The screen's own buttons, for the bar (when it has room) and for the round button (when it has not): one
  /// list, so the two never differ.
  List<_Button> _buttons(BuildContext context, bool phone, {bool round = false}) {
    final c = _controller;
    final ready = c.audioConnected;
    final noSound = c.soundError != null;
    final pad = c.touchMode == TouchMode.touchpad;
    // Through a bridge (M11) there is no microphone. A Proxmox console has no sound either: only the picture, the
    // keys and the mouse. A computer without the agent has its sound (25/11/2026), unless it is its VNC server.
    final console = widget.target.startsWith('console:');
    final soundless = console && (widget.target.contains('"kind":"proxmox"') || widget.target.contains('"sound":false'));
    return [
      if (!soundless)
        _Button(
          c.muted ? Icons.volume_off : (noSound ? Icons.volume_mute : Icons.volume_up),
          !ready
              ? (c.soundError ?? 'Sound: connecting…')
              : c.muted
                  ? 'Sound muted: turn it on'
                  : noSound
                      ? c.soundError!
                      : 'Sound on: mute it',
          ready ? () => c.setAudio?.call(sound: c.muted, mic: c.micOn) : null,
          audio: true,
        ),
      if (!console)
        _Button(
          c.micOn ? Icons.mic : Icons.mic_off,
          c.micOn
              ? 'Microphone on (${c.micName ?? 'on the remote computer'}): turn it off'
              : 'Microphone off: let the remote computer hear you',
          ready ? () => c.setAudio?.call(sound: !c.muted, mic: !c.micOn) : null,
          color: c.micOn ? Colors.redAccent : null,
          audio: true,
        ),
      if (phone) ...[
        _Button(_keys ? Icons.keyboard_hide : Icons.keyboard, _keys ? 'Hide the keyboard' : 'Keyboard',
            () => setState(() => _keys = !_keys)),
        _Button(
          pad ? Icons.mouse : Icons.touch_app,
          pad
              ? 'Touchpad: the finger moves the pointer. Tap for direct touch'
              : 'Direct touch: clicks where you touch. Tap for the touchpad',
          () {
            final next = pad ? TouchMode.direct : TouchMode.touchpad;
            Settings.setTouchMode(next);
            c.touchMode = next;
            c.changed();
            ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(
                content: Text(next == TouchMode.touchpad
                    ? 'Touchpad: move the pointer with a finger, tap to click'
                    : 'Direct touch: tap where you want to click'),
                duration: const Duration(seconds: 2),
                // Without room: beside the round button, not over it.
                behavior: round ? SnackBarBehavior.floating : null,
                margin: round ? const EdgeInsets.fromLTRB(16, 0, 16 + _RoundMenu.size + 12, 16) : null));
          },
        ),
      ] else
        _Button(Icons.keyboard_command_key, 'Send Ctrl+Alt+Del', () => c.ctrlAltDel?.call()),
      if (widget.files != null) ...[
        _Button(Icons.upload_file, 'Send files to ${widget.title}', _pickAndSend),
        _Button(Icons.folder_open, 'Files on ${widget.title}', _openFiles),
      ],
      // Recording (M14): red while it goes; a tap stops and saves.
      _Button(
        c.recording ? Icons.stop_circle_outlined : Icons.fiber_manual_record_outlined,
        c.recording
            ? '${c.recordingByClaude ? 'Recording Claude\'s work' : 'Recording'} since ${_clock(c.recordingSince!)}: stop and save'
            : 'Record the screen${c.audioConnected ? ' and sound' : ''} (into ${Recordings.place})',
        c.connected ? () => c.toggleRecording?.call() : null,
        color: c.recording ? Colors.redAccent : null,
      ),
      _Button(_fullscreen ? Icons.fullscreen_exit : Icons.fullscreen, _fullscreen ? 'Leave full screen' : 'Full screen',
          () => _setFullscreen(!_fullscreen)),
      // A phone held upright has no strip of tabs: the computers open, from the round button (M13).
      if (round && widget.tab != null && Tabs.current != null)
        _Button(Icons.tab, 'Computers open', () => showTabsSheet(context, Tabs.current!)),
      // The help of this screen (F1 is the computer's key here): the fingers on a phone, the bar elsewhere.
      _Button(Icons.help_outline, 'Help', () => showHelp(context, phone ? 'touch' : 'connected')),
    ];
  }

  /// The round button's bars: the buttons on the inner one, the screens (when there are two or more) outside.
  List<List<Widget>> _roundBars(BuildContext context, bool phone) {
    void then(VoidCallback act) {
      act();
      setState(() => _round = false);
    }
    // A little smaller than the bar's buttons (his words 03/12/2026: «να μικρύνουν λίγο»): 38 dp, icons 20.
    final small = IconButton.styleFrom(
        fixedSize: const Size.square(38), minimumSize: const Size.square(38), padding: EdgeInsets.zero, iconSize: 20);
    final buttons = [
      for (final b in _buttons(context, phone, round: true))
        b.color != null
            ? IconButton.filled(
                tooltip: b.tip,
                onPressed: b.press == null ? null : () => then(b.press!),
                style: small.merge(IconButton.styleFrom(backgroundColor: b.color, foregroundColor: Colors.white)),
                icon: Icon(b.icon),
              )
            : IconButton.filledTonal(
                tooltip: b.tip,
                onPressed: b.press == null ? null : () => then(b.press!),
                style: small,
                icon: Icon(b.icon)),
    ];
    final screens = _controller.screens;
    final shown = _controller.only ?? -1;
    Widget screen(int value, Widget label, String tip) => value == shown
        ? IconButton.filled(tooltip: tip, onPressed: () => then(() {}), style: small, icon: label)
        : IconButton.filledTonal(
            tooltip: tip,
            onPressed: () => then(() => _controller.show(value == -1 ? null : value)),
            style: small,
            icon: label);
    const number = TextStyle(fontSize: 15, fontWeight: FontWeight.w600);
    return roundMenuBars(buttons, [
      if (screens.length >= 2) ...[
        screen(-1, const Icon(Icons.grid_view, size: 18), 'All screens'),
        for (var i = 0; i < screens.length; i++)
          screen(screens[i].surface, Text('${i + 1}', style: number), 'Screen ${i + 1}'),
      ],
    ]);
  }

  @override
  void text(String s) => _controller.typeText?.call(s);

  /// Android: the back gesture would end the connection by mistake; it asks first.
  Future<void> _askDisconnect() async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Disconnect from ${widget.title}?'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Stay')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Disconnect')),
        ],
      ),
    );
    if (yes == true && mounted) _disconnect();
  }

  Future<void> _setFullscreen(bool on) async {
    await _view.invokeMethod('fullscreen', {'on': on});
    _controller.fullscreen = on;
    if (widget.tab != null) Tabs.current?.setFullscreen(widget.tab!, on);
    if (mounted) setState(() => _fullscreen = on);
  }

  void _onSettings() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    Settings.current?.removeListener(_onSettings);
    Tabs.current?.removeListener(_onTabs);
    _retry?.cancel();
    _fromNotification?.cancel();
    _drops?.cancel();
    if (_fullscreen) _view.invokeMethod('fullscreen', {'on': false});
    _controller.removeListener(_onController);
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final viewOnly = Platform.environment['PORTLIGHT_VIEW_ONLY'] == '1';
    final scheme = Theme.of(context).colorScheme;
    final phone = Platform.isAndroid;
    // The pinned shortcuts: in the bar when it has room, else (a phone upright) in a row right under it.
    final pinned = [for (final s in Settings.current?.shortcuts ?? const <Shortcut>[]) if (s.pinned) s];
    final width = MediaQuery.sizeOf(context).width;
    final roomy = width >= _barNeeds(context, pinned, _buttons(context, phone).length);
    final shortcuts = Row(mainAxisSize: MainAxisSize.min, children: [
      for (final s in pinned) ShortcutButton(shortcut: s, send: (usage, down) => _controller.keyRaw?.call(usage, down)),
    ]);
    // Without room for all (a phone upright), the buttons go into a round button bottom right, and the bar keeps only
    // the dot, the pinned shortcuts and ✕, in one row (21/11/2026). The back arrow goes too: ✕ and the back gesture
    // do the same.
    final round = _round && !roomy;
    // In a tab (M13) the home page takes Back (the list, without closing); a page of its own decides here.
    return PopScope(
      canPop: widget.tab != null || (!phone && !round && !_panelOpen),
      onPopInvokedWithResult: (didPop, _) {
        if (didPop || widget.tab != null) return;
        if (_closePanel()) return;
        if (round) {
          setState(() => _round = false); // back closes the round button's bars first
        } else if (phone) {
          _askDisconnect();
        }
      },
      child: Stack(children: [
      Scaffold(
      key: _scaffold,
      backgroundColor: Colors.black,
      // The Files panel (M12): opened from its button only, never by a swipe over the remote screen.
      endDrawerEnableOpenDragGesture: false,
      onEndDrawerChanged: (open) => setState(() => _panelOpen = open),
      endDrawer: widget.files == null
          ? null
          : Drawer(
              width: math.min(440.0, width * 0.92),
              child: FilesPanel(
                core: widget.core,
                address: widget.files!,
                title: widget.title,
                path: _filesPath,
                onPath: (p) => _filesPath = p,
              ),
            ),
      appBar: AppBar(
        toolbarHeight: 44,
        titleSpacing: roomy ? 0 : 8,
        automaticallyImplyLeading: roomy && widget.tab == null,
        leading: roomy && widget.tab != null
            ? IconButton(tooltip: 'All computers (this one stays open)', icon: const Icon(Icons.arrow_back), onPressed: _toList)
            : null,
        // Only the dot, not the name: it was chosen in the list (his call, 21/11/2026); held, it says both.
        title: ListenableBuilder(
          listenable: _controller,
          builder: (context, _) => Align(
            alignment: Alignment.centerLeft,
            child: Tooltip(
              message: '${widget.title} · ${_controller.state}'
                  '${_controller.recording ? ' · recording since ${_clock(_controller.recordingSince!)}' : ''}',
              child: Padding(
                padding: const EdgeInsets.all(8),
                // Recording (M14): a red dot and «REC», still (no clock ticking: each change is a redraw).
                child: _controller.recording
                    ? const Row(mainAxisSize: MainAxisSize.min, children: [
                        Icon(Icons.circle, size: 10, color: Colors.redAccent),
                        SizedBox(width: 4),
                        Text('REC', style: TextStyle(color: Colors.redAccent, fontSize: 12, fontWeight: FontWeight.w700)),
                      ])
                    : Icon(Icons.circle, size: 10, color: _controller.connected ? Colors.green : scheme.outline),
              ),
            ),
          ),
        ),
        actions: [
          // As many as people pin, beside the dot: past their share of the bar they scroll sideways (with the
          // buttons, 40 %; without, all but the dot and ✕), and ✕ always stays.
          if (pinned.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(right: 6),
              child: ConstrainedBox(
                constraints: BoxConstraints(maxWidth: roomy ? width * 0.4 : math.max(0.0, width - 120)),
                child: SingleChildScrollView(scrollDirection: Axis.horizontal, child: shortcuts),
              ),
            ),
          if (roomy) ...[
          ListenableBuilder(
            listenable: _controller,
            builder: (context, _) {
              final screens = _controller.screens;
              if (screens.length < 2) return const SizedBox.shrink();
              return Padding(
                padding: const EdgeInsets.symmetric(horizontal: 8),
                child: SegmentedButton<int>(
                  showSelectedIcon: false,
                  style: const ButtonStyle(visualDensity: VisualDensity.compact),
                  segments: [
                    const ButtonSegment(value: -1, icon: Icon(Icons.grid_view, size: 18), label: Text('All')),
                    for (var i = 0; i < screens.length; i++)
                      ButtonSegment(value: screens[i].surface, label: Text('${i + 1}'), tooltip: 'Screen ${i + 1}'),
                  ],
                  selected: {_controller.only ?? -1},
                  onSelectionChanged: (s) => _controller.show(s.first == -1 ? null : s.first),
                ),
              );
            },
          ),
          ListenableBuilder(
            listenable: _controller,
            builder: (context, _) => Row(mainAxisSize: MainAxisSize.min, children: [
              for (final b in _buttons(context, phone))
                // The sound and the microphone come once connected.
                if (!b.audio || _controller.connected)
                  IconButton(tooltip: b.tip, onPressed: b.press, color: b.color, icon: Icon(b.icon)),
            ]),
          ),
          ],
          IconButton(
            tooltip: 'Disconnect',
            onPressed: _disconnect,
            icon: const Icon(Icons.close),
          ),
          const SizedBox(width: 4),
        ],
      ),
      // Claude's bar floats over the screen: the picture never moves when it comes and goes.
      body: Column(children: [
        Expanded(
          child: Stack(children: [
            Positioned.fill(
              child: RemoteView(key: ValueKey(_attempt), core: widget.core, target: widget.target, controller: _controller, viewOnly: viewOnly,
                  hub: widget.hub, computer: widget.computer, keepAs: widget.tab ?? widget.target, title: widget.title),
            ),
            if (widget.hub != null && widget.computer != null)
              Positioned(
                left: 16,
                // beside the round button, not under it
                right: roomy ? 16 : 16 + _RoundMenu.size + 12 + MediaQuery.paddingOf(context).right,
                bottom: 18,
                child: Center(child: _ClaudeBar(hub: widget.hub!, computer: widget.computer!)),
              ),
            if (_touchTip)
              Positioned(
                left: 16,
                right: 16,
                top: 16,
                child: Center(
                  child: ListenableBuilder(
                    listenable: _controller,
                    builder: (context, _) =>
                        TouchTipCard(touchpad: _controller.touchMode == TouchMode.touchpad, onDone: _touchTipDone),
                  ),
                ),
              ),
            if (widget.files != null && Transfers.current != null)
              Positioned(
                left: 12,
                top: 12,
                child: _TransfersChip(transfers: Transfers.current!, address: widget.files!, onTap: _openFiles),
              ),
            if (!roomy)
              Positioned.fill(
                child: ListenableBuilder(
                  listenable: _controller,
                  builder: (context, _) => _RoundMenu(
                    open: round,
                    onOpen: (open) => setState(() => _round = open),
                    bars: _roundBars(context, phone),
                    micOn: _controller.micOn,
                    opacity: Settings.current?.roundOpacity ?? 1.0,
                  ),
                ),
              ),
          ]),
        ),
        if (_keys)
          SoftKeys(
            sink: this,
            onClose: () => setState(() => _keys = false),
            shiftPaste: Settings.current?.shiftPaste.contains(widget.target) == true,
            onShiftPaste: Settings.current == null
                ? null
                : (on) => setState(() => Settings.current!.setShiftPaste(widget.target, on)),
          ),
      ]),
    ),
      // Over the whole page, the Files panel too: under it, the panel's shade dimmed it (the Windows test,
      // 26/11/2026).
      Positioned.fill(
        child: ValueListenableBuilder<bool>(
          valueListenable: FileDrops.over,
          builder: (context, over, _) => over ? _DropOverlay(
            title: widget.title,
            folder: widget.files == null ? null : (_panelOpen && _filesPath != null ? baseName(_filesPath!) : 'Downloads'),
          ) : const SizedBox.shrink(),
        ),
      ),
      ]),
    );
  }
}

/// Files dragged over the window (M12): where they will go when dropped, or why they cannot.
class _DropOverlay extends StatelessWidget {
  const _DropOverlay({required this.title, required this.folder});

  final String title;

  /// The folder on the computer; null when this computer takes no files.
  final String? folder;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final can = folder != null;
    // Its own Material: it lies over the Scaffold, outside it.
    return IgnorePointer(
      child: Material(
        type: MaterialType.transparency,
        child: Container(
        color: Colors.black.withValues(alpha: 0.55),
        alignment: Alignment.center,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 32, vertical: 24),
          decoration: BoxDecoration(
            color: scheme.surface,
            borderRadius: BorderRadius.circular(20),
            border: Border.all(color: can ? scheme.primary : scheme.error, width: 2),
          ),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            Icon(can ? Icons.file_download_outlined : Icons.block, size: 44, color: can ? scheme.primary : scheme.error),
            const SizedBox(height: 12),
            Text(can ? 'Drop to send to $title' : 'This computer takes no files',
                style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 4),
            Text(can ? 'Into $folder' : 'Files go to computers with the Portlight agent',
                style: TextStyle(color: scheme.onSurfaceVariant)),
          ]),
        ),
        ),
      ),
    );
  }
}

/// While files go to or from this computer: how far, in a small chip over the screen; a tap opens the panel.
class _TransfersChip extends StatelessWidget {
  const _TransfersChip({required this.transfers, required this.address, required this.onTap});

  final Transfers transfers;
  final String address;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: transfers,
      builder: (context, _) {
        final going = [for (final t in transfers.of(address)) if (t.running) t];
        if (going.isEmpty) return const SizedBox.shrink();
        final bytes = going.fold<int>(0, (s, t) => s + t.bytes);
        final total = going.fold<int>(0, (s, t) => s + t.total);
        final up = going.every((t) => t.sending);
        final share = total > 0 ? bytes / total : null;
        return Material(
          color: Theme.of(context).colorScheme.surface.withValues(alpha: 0.92),
          borderRadius: BorderRadius.circular(18),
          child: InkWell(
            borderRadius: BorderRadius.circular(18),
            onTap: onTap,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Row(mainAxisSize: MainAxisSize.min, children: [
                SizedBox(width: 18, height: 18, child: CircularProgressIndicator(value: share, strokeWidth: 2.5)),
                const SizedBox(width: 10),
                Text('${up ? 'Sending' : 'Taking'}${share == null ? '…' : ' ${(share * 100).floor()}%'}',
                    style: const TextStyle(fontWeight: FontWeight.w600)),
              ]),
            ),
          ),
        );
      },
    );
  }
}

/// One of the screen's buttons (sound, microphone, keyboard…), drawn in the bar or in the round button.
class _Button {
  const _Button(this.icon, this.tip, this.press, {this.color, this.audio = false});

  final IconData icon;
  final String tip;
  final VoidCallback? press; // null: not yet (greyed)
  final Color? color; // lit (the microphone on)
  final bool audio; // the sound or the microphone: in the bar only once connected
}

/// The round menu's buttons on its bars, inner first: the first [roundInner] buttons on the inner bar, the rest on
/// the next one, the screens (two or more) outside. All on one quarter circle took ten buttons out to ~290 dp and
/// the screens to ~360 dp, almost half an upright phone, with the last screen past its edge (his words 03/12/2026:
/// «από δύο σειρές να τα σπάσεις σε τρεις σειρές… να μικρύνουν λίγο οι σειρές»).
List<List<T>> roundMenuBars<T>(List<T> buttons, List<T> screens) => [
      if (buttons.length > roundInner + 1) ...[buttons.sublist(0, roundInner), buttons.sublist(roundInner)]
      else if (buttons.isNotEmpty) buttons,
      if (screens.length >= 2) screens,
    ];

/// How many buttons the inner bar holds when they are more than fit on one.
const roundInner = 4;

/// The radius (dp) of each round bar holding so many buttons, inner first: the inner one [roundFirst] out at
/// least, each next one [roundApart] further at least, and each as far out as its buttons need to stand
/// [roundSpacing] apart (middle to middle) along its quarter circle.
List<double> roundMenuRadii(List<int> counts) {
  final radii = <double>[];
  for (final n in counts) {
    final step = n < 2 ? math.pi / 2 : math.pi / 2 / (n - 1);
    radii.add(math.max(radii.isEmpty ? roundFirst : radii.last + roundApart, roundSpacing / 2 / math.sin(step / 2)));
  }
  return radii;
}

const roundFirst = 88.0; // the inner bar's radius, clear of the round button
const roundApart = 52.0; // from one bar to the next
const roundSpacing = 44.0; // from a button's middle to the next one's, along a bar
const roundBarWidth = 46.0;

/// Without room for the bar's buttons (a phone upright, his choice 21/11/2026): a round button bottom right. It
/// opens round bars round it, a quarter of a circle each ([roundMenuBars], [roundMenuRadii]).
/// Closed, only the button takes touches; open, a touch on the picture (or back) closes it.
class _RoundMenu extends StatelessWidget {
  const _RoundMenu(
      {required this.open, required this.onOpen, required this.bars, this.micOn = false, this.opacity = 1.0});

  static const size = 56.0; // the button
  static const _edge = 16.0;

  final bool open;
  final ValueChanged<bool> onOpen;
  final List<List<Widget>> bars; // inner first
  final bool micOn; // a red dot on the closed button: the remote computer hears you
  final double opacity; // the closed button's (Settings); open, it is solid. The red dot is always solid.

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return LayoutBuilder(builder: (context, c) {
      // Clear of the phone's own buttons: at the bottom upright, on the side sideways.
      final pad = MediaQuery.paddingOf(context);
      final centre = Offset(c.maxWidth - pad.right - _edge - size / 2, c.maxHeight - pad.bottom - _edge - size / 2);
      final shown = [for (final b in bars) if (b.isNotEmpty) b];
      final radii = roundMenuRadii([for (final b in shown) b.length]);
      final button = Positioned(
        left: centre.dx - size / 2,
        top: centre.dy - size / 2,
        child: Badge(
          isLabelVisible: micOn && !open,
          backgroundColor: Colors.redAccent,
          smallSize: 12,
          child: Opacity(
            opacity: open ? 1.0 : opacity,
            child: FloatingActionButton(
              heroTag: null,
              tooltip: open ? 'Close' : 'Buttons',
              onPressed: () => onOpen(!open),
              backgroundColor: open ? scheme.primary : scheme.primaryContainer,
              foregroundColor: open ? scheme.onPrimary : scheme.onPrimaryContainer,
              shape: const CircleBorder(),
              child: Icon(open ? Icons.close : Icons.tune),
            ),
          ),
        ),
      );
      if (!open) return Stack(children: [button]);
      return Stack(children: [
        Positioned.fill(
          child: GestureDetector(onTap: () => onOpen(false), child: const ColoredBox(color: Color(0x99000000))),
        ),
        Positioned.fill(
          child: TweenAnimationBuilder<double>(
            tween: Tween(begin: 0, end: 1),
            duration: const Duration(milliseconds: 160),
            curve: Curves.easeOutCubic,
            builder: (context, t, child) => Opacity(
              opacity: t,
              child: Transform.scale(scale: .7 + .3 * t, alignment: Alignment.topLeft, origin: centre, child: child),
            ),
            child: Stack(children: [
              Positioned.fill(
                child: CustomPaint(
                    painter: _RoundBars(centre, radii, scheme.surfaceContainerHigh, scheme.shadow.withValues(alpha: .6))),
              ),
              for (var r = 0; r < shown.length; r++)
                for (var i = 0; i < shown[r].length; i++)
                  _at(centre, radii[r], shown[r].length < 2 ? 135 : 90 + 90 * i / (shown[r].length - 1), shown[r][i]),
            ]),
          ),
        ),
        button,
      ]);
    });
  }

  /// A button on a bar: [degrees] from straight right, turning up (90 = straight up, 180 = straight left).
  static Widget _at(Offset centre, double radius, double degrees, Widget child) {
    final a = degrees * math.pi / 180;
    const box = roundSpacing; // each button's touch area, as wide as the space to the next one
    return Positioned(
      left: centre.dx + radius * math.cos(a) - box / 2,
      top: centre.dy - radius * math.sin(a) - box / 2,
      width: box,
      height: box,
      child: Center(child: child),
    );
  }
}

/// The round bars behind the buttons: a quarter of a circle each, from straight up to straight left, round ends.
class _RoundBars extends CustomPainter {
  const _RoundBars(this.centre, this.radii, this.color, this.shadow);

  static const width = roundBarWidth;

  final Offset centre;
  final List<double> radii;
  final Color color;
  final Color shadow;

  @override
  void paint(Canvas canvas, Size size) {
    final under = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = width + 2
      ..strokeCap = StrokeCap.round
      ..color = shadow
      ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 6);
    final bar = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = width
      ..strokeCap = StrokeCap.round
      ..color = color;
    for (final r in radii) {
      final rect = Rect.fromCircle(center: centre, radius: r);
      canvas.drawArc(rect.shift(const Offset(0, 2)), -math.pi, math.pi / 2, false, under);
      canvas.drawArc(rect, -math.pi, math.pi / 2, false, bar);
    }
  }

  /// A touch on a bar between its buttons stays on it: only one on the picture closes them.
  @override
  bool hitTest(Offset p) {
    for (final r in radii) {
      if ((p - (centre - Offset(0, r))).distance <= width / 2) return true; // the round end at the top
      if ((p - (centre - Offset(r, 0))).distance <= width / 2) return true; // and on the left
      if (p.dx <= centre.dx && p.dy <= centre.dy && ((p - centre).distance - r).abs() <= width / 2) return true;
    }
    return false;
  }

  @override
  bool shouldRepaint(_RoundBars old) =>
      old.centre != centre || old.color != color || old.radii.join(',') != radii.join(',');
}

/// "Claude is working" over a computer's screen, with Stop; "stopped", with Resume.
class _ClaudeBar extends StatelessWidget {
  const _ClaudeBar({required this.hub, required this.computer});

  final ClaudeHub hub;
  final String computer;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: hub,
      builder: (context, _) {
        final stopped = hub.paused.contains(computer);
        final working = hub.active(computer);
        if (!stopped && !working) return const SizedBox.shrink();
        final text = Theme.of(context).textTheme;
        final doing = hub.doing(computer);
        return Material(
          color: stopped ? Theme.of(context).colorScheme.surfaceContainerHigh : claudeColor,
          elevation: 6,
          shadowColor: Colors.black,
          borderRadius: BorderRadius.circular(26),
          child: Padding(
            padding: const EdgeInsets.fromLTRB(16, 6, 6, 6),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.auto_awesome, size: 18, color: stopped ? claudeColor : Colors.white),
              const SizedBox(width: 10),
              // Flexible: on a narrow screen the words shorten (…) and Stop stays on it.
              Flexible(
                child: ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 420),
                  child: Text(
                    stopped
                        ? 'Claude is stopped on this computer'
                        : 'Claude is working${doing == null ? '' : ' · $doing'}',
                    style: text.bodyMedium?.copyWith(color: stopped ? null : Colors.white, fontWeight: FontWeight.w600),
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ),
              const SizedBox(width: 14),
              if (stopped)
                FilledButton.tonal(onPressed: () => hub.resume(computer), child: const Text('Resume'))
              else
                FilledButton(
                  style: FilledButton.styleFrom(backgroundColor: Colors.white, foregroundColor: claudeColor),
                  onPressed: () => hub.stop(computer),
                  child: const Text('Stop'),
                ),
            ]),
          ),
        );
      },
    );
  }
}

/// Claude's pointer: an arrow in Claude's colour, with its name beside it. Its tip is the widget's top left.
class _ClaudePointer extends StatelessWidget {
  const _ClaudePointer({this.typing = false});

  final bool typing;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 150,
      height: 48,
      child: Stack(clipBehavior: Clip.none, children: [
        const CustomPaint(size: Size(22, 28), painter: _ArrowPainter()),
        Positioned(
          left: 17,
          top: 24,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
            decoration: BoxDecoration(
              color: claudeColor,
              borderRadius: BorderRadius.circular(9),
              border: Border.all(color: Colors.white, width: 1.2),
              boxShadow: const [BoxShadow(color: Color(0x66000000), blurRadius: 4, offset: Offset(0, 1))],
            ),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              const Text('Claude',
                  style: TextStyle(color: Colors.white, fontSize: 12, fontWeight: FontWeight.w700, height: 1.2)),
              if (typing) ...[
                const SizedBox(width: 5),
                const Icon(Icons.keyboard, size: 14, color: Colors.white),
                const SizedBox(width: 3),
                const Text('typing',
                    style: TextStyle(color: Colors.white, fontSize: 12, fontWeight: FontWeight.w500, height: 1.2)),
              ],
            ]),
          ),
        ),
      ]),
    );
  }
}

class _ArrowPainter extends CustomPainter {
  const _ArrowPainter();

  @override
  void paint(Canvas canvas, Size size) {
    final path = Path()
      ..moveTo(0, 0)
      ..lineTo(0, 20)
      ..lineTo(5.2, 15.4)
      ..lineTo(8.8, 23.5)
      ..lineTo(12, 22.1)
      ..lineTo(8.5, 14.3)
      ..lineTo(15.2, 14.3)
      ..close();
    canvas.drawShadow(path, Colors.black, 3, false);
    canvas.drawPath(path, Paint()..color = claudeColor);
    canvas.drawPath(path, Paint()
      ..color = Colors.white
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.6
      ..strokeJoin = StrokeJoin.round);
  }

  @override
  bool shouldRepaint(covariant CustomPainter oldDelegate) => false;
}

/// Where Claude clicked: rings that grow and fade.
class _RipplePainter extends CustomPainter {
  _RipplePainter(this.ripples);

  /// (centre in the view, progress 0..1)
  final List<(Offset, double)> ripples;

  @override
  void paint(Canvas canvas, Size size) {
    for (final (c, t) in ripples) {
      final k = t.clamp(0.0, 1.0);
      final paint = Paint()
        ..color = claudeColor.withValues(alpha: 1 - k)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3;
      canvas.drawCircle(c, 6 + 24 * Curves.easeOut.transform(k), paint);
      canvas.drawCircle(c, 3, Paint()..color = claudeColor.withValues(alpha: (1 - k) * 0.9));
    }
  }

  @override
  bool shouldRepaint(covariant _RipplePainter oldDelegate) => true;
}

/// The system's own arrow, drawn where the remote pointer is (touchpad on Android, when the computer shows its
/// default pointer and sends no picture of it).
class _SystemArrowPainter extends CustomPainter {
  const _SystemArrowPainter();

  @override
  void paint(Canvas canvas, Size size) {
    final path = Path()
      ..moveTo(0, 0)
      ..lineTo(0, 17)
      ..lineTo(4.5, 13)
      ..lineTo(7.5, 20)
      ..lineTo(10.5, 18.7)
      ..lineTo(7.5, 12)
      ..lineTo(13, 12)
      ..close();
    canvas.drawPath(path, Paint()..color = Colors.white);
    canvas.drawPath(path, Paint()
      ..color = Colors.black
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.2);
  }

  @override
  bool shouldRepaint(_SystemArrowPainter old) => false;
}

/// Why the connection ended, in words for the user (the library's own words are for the log). [through] as a
/// screen's `_through`: a console or a computer without the agent has no agent of its own to blame, and is most often
/// shut down (29/11/2026: a console tab said «…or its agent did» after its guest's Shut down).
String disconnectedText(String? error, String? reason, {bool replaced = false, String? through}) {
  if (error == null) return reason == 'closed by the app' ? 'Disconnected.' : 'Disconnected: ${reason ?? ''}';
  // The agent shows one viewer at a time: a newer one took the screen (the core asked the agent).
  if (replaced) return 'Another device connected to this computer and took the screen. Reconnect to take it back.';
  final e = error.toLowerCase();
  final closed = e.contains('close_notify') || e.contains('reset') || e.contains('broken pipe') || e.contains('eof');
  final lost = e.contains('no sign from the computer');
  if (closed || lost) {
    return switch (through) {
      'proxmox' => closed
          ? 'The console closed (the machine may have been shut down or restarted).'
          : 'The console stopped answering (the machine may have been shut down or restarted).',
      'remote' => closed
          ? 'The computer closed the connection (it may have been shut down or restarted).'
          : 'The connection to the computer was lost (it may have been shut down or restarted).',
      _ => closed
          ? 'The computer closed the connection (it may have restarted, or its agent did).'
          : 'The connection to the computer was lost (it may have restarted, or its agent did).',
    };
  }
  if (e.contains('timed out') || e.contains('deadline')) return 'The computer did not answer.';
  if (e.contains('refused')) return 'The computer refused the connection: is the Portlight agent running there?';
  // Anything else as it came, without web links.
  return 'Disconnected: ${error.replaceAll(RegExp(r'\s*:?\s*https?://\S+'), '')}';
}
