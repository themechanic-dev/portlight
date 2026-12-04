// This app in the user's tailnet (M4): it joins as its own device (no Tailscale to install), shows the
// sign-in link the first time, and finds the computers that run the Portlight agent.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'places.dart';
import 'shortcuts.dart';
import 'touch.dart';

/// A network card of a computer: what wakes it (Wake-on-LAN), and the networks it is on ("192.168.0.84/24").
class Nic {
  const Nic(this.mac, this.ipv4);

  final String mac;
  final List<String> ipv4;

  Map<String, dynamic> toJson() => {'mac': mac, 'ipv4': ipv4};

  static Nic? fromJson(Object? j) {
    if (j is! Map) return null;
    final mac = j['mac'];
    if (mac is! String || mac.isEmpty) return null;
    return Nic(mac.toLowerCase(), [for (final a in (j['ipv4'] as List?) ?? const []) '$a']);
  }

  static List<Nic> listFrom(Object? j) => [for (final n in (j as List?) ?? const []) ?Nic.fromJson(n)];
}

/// A computer of the tailnet that runs the agent.
class Computer {
  const Computer({
    required this.name,
    required this.address,
    required this.system,
    required this.direct,
    required this.screens,
    this.places = const [],
    this.features = const [],
    this.version = '',
    this.update,
    this.nics = const [],
    this.online = true,
    this.seen,
  });

  /// Its name in the tailnet (what the app connects to).
  final String name;
  final String address;
  final String system;

  /// Reached directly (not through a Tailscale relay).
  final bool direct;

  /// Its screens, as (width, height).
  final List<(int, int)> screens;

  /// Where its screens sit, as (x, y, width, height), top to bottom, then left to right (the order the
  /// screen buttons and Claude number them in).
  final List<(int, int, int, int)> places;

  /// What its agent offers beyond the screens: "work" = commands and files (M6).
  final List<String> features;

  bool get hasWork => features.contains('work');

  /// Its agent takes files from the owner and gives them (M12): its address for them, else null.
  String? get filesAddress => features.contains('files') && address.isNotEmpty ? address : null;

  /// Its agent's version, and a newer one it has ready or is putting in (Phase 3: it updates itself).
  final String version;
  final String? update;

  /// Its network cards, as its agent said (M11: to wake it when it is off).
  final List<Nic> nics;

  /// On now. An agent seen before and off now is in the list too (to wake it or start it), not to connect.
  final bool online;

  /// When it was last seen on (for one that is off).
  final DateTime? seen;

  /// Its agent is a bridge to its network (M11): Proxmox servers, their consoles, Wake-on-LAN.
  bool get isBridge => features.contains('bridge');

  String get target => 'tailnet:$address:3389';
}

/// Whether two computers share a network (an IPv4 network of one holds an address of the other's).
bool sameNetwork(List<Nic> a, List<Nic> b) {
  int? parse(String ip) {
    final p = ip.split('.');
    if (p.length != 4) return null;
    var v = 0;
    for (final x in p) {
      final n = int.tryParse(x);
      if (n == null || n < 0 || n > 255) return null;
      v = (v << 8) | n;
    }
    return v;
  }

  for (final x in a.expand((n) => n.ipv4)) {
    final [ip, bits, ...] = [...x.split('/'), '32'];
    final (net, prefix) = (parse(ip), int.tryParse(bits) ?? 32);
    if (net == null || prefix < 8 || prefix > 32) continue;
    final mask = prefix == 32 ? 0xFFFFFFFF : (0xFFFFFFFF << (32 - prefix)) & 0xFFFFFFFF;
    for (final y in b.expand((n) => n.ipv4)) {
      final other = parse(y.split('/').first);
      if (other != null && other & mask == net & mask) return true;
    }
  }
  return false;
}

/// A device of the tailnet without the agent.
class OtherDevice {
  const OtherDevice(this.name, this.system, [this.address = '']);

  final String name;
  final String system;

  /// Its tailnet address (another Portlight app is reached there for sync).
  final String address;
}

/// How long each computer's agent has gone without answering the scans: a computer that stops answering keeps
/// its card for [allowed] before it is shown off (an app waking finds every agent silent for a few seconds).
class Misses {
  Misses([this.allowed = const Duration(seconds: 12)]);

  final Duration allowed;
  final Map<String, DateTime> _since = {};

  /// [key]'s agent answered.
  void answered(String key) => _since.remove(key);

  /// [key]'s agent did not answer at [now]: whether its card is still held (true) or it is off now (false).
  bool hold(String key, DateTime now) => now.difference(_since.putIfAbsent(key, () => now)) < allowed;

  void clear() => _since.clear();
}

class Tailnet extends ChangeNotifier {
  Tailnet(this.core);

  final Core? core;

  String state = 'Starting';
  String? signInUrl;
  String? error;
  String? selfName;
  List<String> selfAddresses = const [];
  List<Computer> computers = const [];

  /// Computers that ran the agent before and are off now (M11: to wake them, or start them on Proxmox).
  List<Computer> offline = const [];
  List<OtherDevice> others = const [];
  bool scanning = false;
  bool scannedOnce = false;

  /// The list shows the scan going on («Look again» pressed): the scan every 10 s goes on unseen, each turn of
  /// the spinning ring is a redraw (26/11/2026, M13 test: in a VM without a graphics card, up to two cores).
  bool scanShown = false;

  /// What the list shows of a scan: the first one, and one the user asked for.
  bool get scanSeen => scanning && (scanShown || !scannedOnce);
  DateTime? _runningSince; // when this app came into the tailnet (started, or signed in)

  /// Each computer's card from the last scan its agent answered in (by DNS name), and how long each has not
  /// answered since: see [_readAgents].
  Map<String, Computer> _answered = {};
  final Misses _misses = Misses();
  Timer? _status;
  Timer? _scan;

  bool get running => state == 'Running';

  static String get stateDir => Places.join(Places.data, 'tailscale');

  static String get libPath => Places.tsnetLib;

  /// This app's device name in the tailnet: `portlight-app-` and this computer's name (on Android the
  /// phone's: "galaxy-s22-ultra"; Dart's own host name there is "localhost").
  static String get deviceName {
    final name = Platform.isAndroid ? Places.androidDevice : Platform.localHostname;
    final host = name.toLowerCase().replaceAll(RegExp(r'[^a-z0-9-]+'), '-').replaceAll(RegExp(r'^-+|-+$'), '');
    return 'portlight-app-${host.isEmpty ? 'device' : host}';
  }

  void start() {
    final c = core;
    if (c == null) {
      state = 'NoCore';
      notifyListeners();
      return;
    }
    _startNode(c);
    _status = Timer.periodic(const Duration(seconds: 2), (_) => _read());
    _scan = Timer.periodic(const Duration(seconds: 10), (_) => refresh());
    // Android: no looking for computers while the app is hidden. Its scans there found no path (the phone holds
    // a hidden app's network back) and every computer went grey «Off», still so for a few seconds when the app
    // came back (03/12/2026, S22, after 4 minutes hidden). Hidden, the list keeps what it last showed; shown
    // again, it asks at once. On a computer the app keeps looking (Claude's bridge reads the list when the
    // window is down).
    if (Platform.isAndroid) {
      _life = AppLifecycleListener(onHide: () => _hidden = true, onShow: _shownAgain);
    }
  }

  // ignore: unused_field
  AppLifecycleListener? _life;
  bool _hidden = false;

  void _shownAgain() {
    _hidden = false;
    _misses.clear();
    refresh();
  }

  void _startNode(Core c) {
    final watch = Stopwatch()..start();
    final r = c.tailnetStart(libPath, stateDir, deviceName);
    logLine('[tailnet] started in ${watch.elapsedMilliseconds} ms');
    if (r['ok'] == false) error = '${r['error']}';
    _read();
  }

  bool signingOut = false;

  /// `portlight --sign-out`, with no window: this device leaves the tailnet, as Settings → Sign out does. The
  /// Windows uninstaller runs it when the user says yes to its question, as the agent's does (30/11/2026: an app
  /// removed while signed in stayed in the tailnet, offline). Exit code: 0 it left, or was in none; 1 it could not.
  static Future<int> signOutWithoutWindow(Core? c) async {
    if (c == null) {
      stderr.writeln('Portlight: the core library is missing.');
      return 1;
    }
    if (!Directory(stateDir).existsSync()) {
      stdout.writeln('Portlight: this device was not in a tailnet.');
      return 0;
    }
    final r = c.tailnetStart(libPath, stateDir, deviceName);
    if (r['ok'] == false) {
      stderr.writeln('Portlight: ${r['error']}');
      return 1;
    }
    final until = DateTime.now().add(const Duration(seconds: 30));
    while (DateTime.now().isBefore(until)) {
      final s = c.tailnetStatus();
      switch (s['state']) {
        case 'Running':
          final out = c.tailnetLogout();
          if (out['ok'] == false) {
            stderr.writeln('Portlight: leaving the tailnet failed: ${out['error']}');
            return 1;
          }
          stdout.writeln('Portlight: this device has left your tailnet.');
          return 0;
        case 'NeedsLogin':
          stdout.writeln('Portlight: this device was not in a tailnet.');
          return 0;
        case 'StartFailed':
          stderr.writeln('Portlight: the tailnet did not start: ${s['error']}');
          return 1;
      }
      await Future<void>.delayed(const Duration(milliseconds: 300));
    }
    stderr.writeln('Portlight: the tailnet did not answer within 30 seconds.');
    return 1;
  }

  /// Leave the tailnet: this device is taken out of it, the computers go from the list, and a new sign-in
  /// link comes (the node starts again, signed out).
  Future<void> signOut() async {
    final c = core;
    if (c == null || signingOut) return;
    signingOut = true;
    notifyListeners();
    // Let the greyed button show before the call (it waits for the coordination server, about a second).
    await Future<void>.delayed(const Duration(milliseconds: 60));
    try {
      final r = c.tailnetLogout();
      if (r['ok'] == false) error = '${r['error']}';
      computers = const [];
      offline = const [];
      others = const [];
      scanning = false;
      scanShown = false;
      scannedOnce = false;
      selfName = null;
      selfAddresses = const [];
      _answered = {};
      _misses.clear();
      _startNode(c);
    } finally {
      signingOut = false;
      notifyListeners();
    }
  }

  void _read() {
    final s = core!.tailnetStatus();
    final was = state;
    state = (s['state'] as String?) ?? 'Starting';
    final url = s['auth_url'] as String?;
    signInUrl = url == null || url.isEmpty ? null : url;
    final self = s['self'] as Map<String, dynamic>?;
    selfName = self?['name'] as String?;
    selfAddresses = ((self?['ips'] as List?) ?? const []).cast<String>();
    if (s['error'] != null && state != 'Running') error = '${s['error']}';
    if (state == 'Running') error = null;
    if (scanning) _readAgents();
    if (state == 'Running' && was != 'Running') {
      _runningSince = DateTime.now();
      refresh();
      // Android: signed in, the sign-in's notification goes (a connection brings its own).
      if (Platform.isAndroid && was == 'NeedsLogin') AndroidLink.signingIn(false);
    }
    _changed();
  }

  /// What the app shows of the tailnet, as one string.
  String _shown() => jsonEncode([
        state, signInUrl, error, selfName, selfAddresses, scanSeen, scannedOnce, signingOut,
        for (final list in [computers, offline])
          [
            for (final c in list)
              [c.name, c.address, c.system, c.direct, c.version, c.update, c.online, c.seen?.millisecondsSinceEpoch,
               c.features, [for (final s in c.screens) [s.$1, s.$2]], [for (final p in c.places) [p.$1, p.$2, p.$3, p.$4]],
               [for (final n in c.nics) [n.mac, n.ipv4]]],
          ],
        [for (final o in others) [o.name, o.system, o.address]],
      ]);
  String? _lastShown;

  /// Listeners hear of it only when something shown changed: the status is read every 2 s and the computers
  /// every 10 s, and each word to the listeners draws the window again (26/11/2026: in VMs without a graphics
  /// card that redraw cost up to two cores, with nothing changing).
  void _changed() {
    final now = _shown();
    if (now == _lastShown) return;
    _lastShown = now;
    notifyListeners();
  }

  /// Look for computers now; [shown]: the list shows it (the user asked).
  void refresh({bool shown = false}) {
    if (!running || _hidden) return;
    if (core!.scanAgents()) scanning = true;
    if (shown && scanning) scanShown = true;
    _changed();
  }

  void _readAgents() {
    final r = core!.agents();
    if (r['scanning'] == true) return;
    scanning = false;
    scanShown = false;
    // Just in the tailnet, its list of devices may not have come yet: the first scan finds nothing at all,
    // not even other devices («No computers yet» for ~10 s at every start, seen 21/11/2026). For the first
    // 30 s such a scan says «Looking for computers…» still, and looks again in 2 s.
    final devices = (r['devices'] as List?) ?? const [];
    final since = _runningSince;
    final early = devices.isEmpty && since != null && DateTime.now().difference(since) < const Duration(seconds: 30);
    scannedOnce = !early;
    if (early) Timer(const Duration(seconds: 2), refresh);
    final found = <Computer>[];
    final rest = <OtherDevice>[];
    final off = <Computer>[];
    final known = _known();
    var changed = false;
    final at = DateTime.now();
    final now = at.millisecondsSinceEpoch;
    final answered = <String, Computer>{};
    // Just in the tailnet (started, or signed in): no card of the computers kept from before yet.
    final starting = since != null && at.difference(since) < const Duration(seconds: 20);
    var holding = false;
    for (final d in devices.cast<Map<String, dynamic>>()) {
      final agent = d['agent'] as Map<String, dynamic>?;
      final key = _keyOf(d);
      if (d['online'] == false || agent == null) {
        final card = offCard(d, known[key], now);
        if (card != null) {
          // A computer the tailnet says is on, whose agent stops answering, is shown off only once that has
          // lasted a while. An app that wakes, or has just started, finds the tailnet's paths down for its first
          // scans and every agent silent: all the computers were grey «Off» for ~5 s each time the phone woke
          // (03/12/2026, S22). Meanwhile it keeps the card it had (or, just started, it is not shown yet), asked
          // again in 2 s. One the tailnet says is off is off at once.
          final before = _answered[key];
          if (d['online'] != false && (before != null || starting) && _misses.hold(key, at)) {
            holding = true;
            if (before != null) {
              found.add(before);
              answered[key] = before;
            }
          } else {
            off.add(card);
          }
        } else if (d['online'] != false) {
          rest.add(OtherDevice('${d['name']}', '${d['os'] ?? ''}', '${d['address'] ?? ''}'));
        }
        continue;
      }
      _misses.answered(key);
      final monitors = ((agent['monitors'] as List?) ?? const []).cast<Map<String, dynamic>>();
      final places = [for (final m in monitors) (m['x'] as int, m['y'] as int, m['width'] as int, m['height'] as int)]
        ..sort((a, b) => a.$2 != b.$2 ? a.$2.compareTo(b.$2) : a.$1.compareTo(b.$1));
      found.add(Computer(
        name: '${d['name']}',
        address: '${d['address']}',
        system: '${agent['os']}',
        direct: d['direct'] == true,
        screens: [for (final m in monitors) (m['width'] as int, m['height'] as int)],
        places: places,
        features: ((agent['features'] as List?) ?? const []).cast<String>(),
        version: '${agent['version'] ?? ''}',
        update: agent['update'] as String?,
        nics: Nic.listFrom(agent['nics']),
      ));
      // Remembered, to be woken or started once it is off.
      final c = found.last;
      answered[key] = c;
      final entry = {'system': c.system, 'nics': [for (final n in c.nics) n.toJson()]};
      final was = known[key];
      if (was is! Map || jsonEncode({...was}..remove('seen')) != jsonEncode(entry) ||
          DateTime.now().millisecondsSinceEpoch - ((was['seen'] as num?)?.toInt() ?? 0) > const Duration(minutes: 10).inMilliseconds) {
        known[key] = {...entry, 'seen': DateTime.now().millisecondsSinceEpoch};
        changed = true;
      }
    }
    _answered = answered;
    if (holding) {
      Timer(const Duration(seconds: 2), refresh);
      // Nothing to show yet but computers being asked again: «Looking for computers…», not «No computers yet».
      if (found.isEmpty && off.isEmpty) scannedOnce = false;
    }
    found.sort((a, b) => a.name.compareTo(b.name));
    off.sort((a, b) => a.name.compareTo(b.name));
    computers = found;
    offline = off;
    others = rest;
    if (changed) _keep(known);
  }

  /// The grey card of a device [d] of the scan that ran the agent ([k]: what was kept of it), when it is off:
  /// said to be off by the tailnet, or said to be on with no agent answering, within 30 minutes of its agent
  /// last answering. The tailnet tells of a computer shut down only minutes later (29/11/2026: ~11 minutes,
  /// and it was among the other devices meanwhile). Null: not a computer of the list.
  static Computer? offCard(Map<String, dynamic> d, Object? k, int nowMs) {
    if (k is! Map<String, dynamic>) return null;
    final seen = (k['seen'] as num?)?.toInt() ?? 0;
    if (d['online'] != false && nowMs - seen > const Duration(minutes: 30).inMilliseconds) return null;
    final key = _keyOf(d);
    return Computer(
      // Its machine name in the tailnet («portlight-x-1»): an old device of the same computer is told apart.
      name: key.contains('.') ? key.split('.').first : '${d['name']}',
      address: '${d['address']}',
      system: '${k['system'] ?? d['os'] ?? ''}',
      direct: false,
      screens: const [],
      nics: Nic.listFrom(k['nics']),
      online: false,
      seen: DateTime.fromMillisecondsSinceEpoch(seen),
    );
  }

  /// A device's own name in the tailnet (its DNS name): two devices can have the same name ("portlight-x" of a
  /// computer restored from a backup, next to the old one that never signed out: seen 23/11/2026, four cards of
  /// one VM), never the same DNS name ("portlight-x-1.tail….ts.net.").
  static String _keyOf(Map<String, dynamic> d) {
    final dns = '${d['dns'] ?? ''}';
    return dns.isNotEmpty && dns != 'null' ? dns : '${d['name']}';
  }

  /// The computers that ran the agent, as last seen: {DNS name: {"system", "nics", "seen"}}.
  static File get _knownFile => File(Places.join(Places.data, 'computers.json'));

  Map<String, dynamic> _known() {
    try {
      final j = jsonDecode(_knownFile.readAsStringSync());
      if (j is Map<String, dynamic>) {
        // Kept by name before 23/11/2026 (no dot): they match nothing now.
        return {...?(j['computers'] as Map<String, dynamic>?)}..removeWhere((k, _) => !k.contains('.'));
      }
    } on Object {
      // none yet, or unreadable: start again
    }
    return {};
  }

  void _keep(Map<String, dynamic> known) {
    try {
      _knownFile.parent.createSync(recursive: true);
      _knownFile.writeAsStringSync(jsonEncode({'computers': known}));
    } on FileSystemException catch (e) {
      logLine('[tailnet] could not keep the computers: $e');
    }
  }

  /// Open the sign-in link in the browser (on Android in a Custom Tab over the app).
  Future<void> openSignIn() async {
    final url = signInUrl;
    if (url == null) return;
    try {
      if (Platform.isAndroid) {
        AndroidLink.signingIn(true);
        await const MethodChannel('portlight/view').invokeMethod('openUrl', {'url': url});
      } else if (Platform.isWindows) {
        // The user's default browser (xdg-open is Linux's).
        await Process.run('rundll32', ['url.dll,FileProtocolHandler', url]);
      } else {
        await Process.run('xdg-open', [url]);
      }
    } on Exception catch (e) {
      logLine('[tailnet] could not open the sign-in page: $e');
    }
  }

  @override
  void dispose() {
    _status?.cancel();
    _scan?.cancel();
    _life?.dispose();
    super.dispose();
  }
}

/// Android: the notification that keeps the tailnet going while the app is in the background (signing in,
/// or connected to computers). It shows while any reason for it is left.
class AndroidLink {
  static bool _signingIn = false;
  static final Map<int, String> _sessions = {};

  static void signingIn(bool on) {
    _signingIn = on;
    _update();
  }

  /// A computer's screen opened (`name`) or closed (null).
  static void session(int id, String? name) {
    if (name == null) {
      _sessions.remove(id);
    } else {
      _sessions[id] = name;
    }
    _update();
  }

  static void _update() {
    if (!Platform.isAndroid) return;
    final names = _sessions.values.toSet().toList()..sort();
    final String? text = names.isNotEmpty
        ? 'Connected to ${names.join(', ')}'
        : _signingIn
            ? 'Signing in to your tailnet'
            : null;
    const MethodChannel('portlight/view')
        .invokeMethod('link', {'text': text, 'connected': names.isNotEmpty})
        .catchError((_) => null);
  }
}

/// The app's own settings, kept in ~/.config/portlight/settings (%APPDATA%\Portlight\settings on Windows),
/// one "key=value" a line.
class Settings extends ChangeNotifier {
  Settings() {
    _load();
    _current = this;
  }

  static Settings? _current;

  /// The app's settings (made when the app starts).
  static Settings? get current => _current;

  ThemeMode theme = ThemeMode.system;

  /// Keys pressed together on the remote computer, from buttons in its top bar (the pinned ones). Shared with
  /// the owner's other devices (sync, Phase 3).
  final List<Shortcut> shortcuts = [];

  /// The shortcuts removed here or elsewhere, by id, and when: kept so an older copy does not bring one back.
  final Map<String, int> _removed = {};

  /// Called after each change made here (the sync passes it on).
  void Function()? onShared;

  static int _now() => DateTime.now().millisecondsSinceEpoch;

  static String _newId() {
    final r = Random.secure();
    return List.generate(8, (_) => r.nextInt(256).toRadixString(16).padLeft(2, '0')).join();
  }

  void _changed() {
    _save();
    notifyListeners();
    onShared?.call();
  }

  /// A new shortcut (`index` null) or a changed one.
  void saveShortcut(int? index, Shortcut s) {
    final now = _now();
    if (index == null) {
      shortcuts.add(s.stamped(id: _newId(), created: now, updated: now));
    } else {
      final was = shortcuts[index];
      shortcuts[index] = s.stamped(id: was.id, created: was.created, updated: now);
    }
    _changed();
  }

  void removeShortcut(int index) {
    final gone = shortcuts.removeAt(index);
    _removed[gone.id] = _now();
    _changed();
  }

  /// Undo of a removal: back, newer than its mark.
  void insertShortcut(int index, Shortcut s) {
    _removed.remove(s.id);
    shortcuts.insert(index.clamp(0, shortcuts.length), s.stamped(updated: _now()));
    _changed();
  }

  /// All this device shares (a sync bundle): its shortcuts, and the marks of the removed ones.
  Map<String, dynamic> shared() => {
        'items': [
          for (final s in shortcuts) s.toItem(),
          for (final MapEntry(key: id, value: at) in _removed.entries)
            {'kind': 'shortcut', 'id': id, 'updated': at, 'deleted': true},
        ],
      };

  /// The merge of all the owner's devices becomes this device's list. True when something changed.
  bool takeShared(Map<String, dynamic> bundle) {
    final list = <Shortcut>[];
    final removed = <String, int>{};
    for (final item in ((bundle['items'] as List?) ?? const []).whereType<Map<String, dynamic>>()) {
      if (item['kind'] != 'shortcut') continue;
      if (item['deleted'] == true) {
        removed['${item['id']}'] = (item['updated'] as num?)?.toInt() ?? 0;
      } else {
        final s = Shortcut.fromItem(item);
        if (s != null) list.add(s);
      }
    }
    final same = list.length == shortcuts.length &&
        [for (var i = 0; i < list.length; i++) list[i].encodeShared() == shortcuts[i].encodeShared()].every((b) => b) &&
        removed.length == _removed.length &&
        removed.entries.every((e) => _removed[e.key] == e.value);
    if (same) return false;
    shortcuts
      ..clear()
      ..addAll(list);
    _removed
      ..clear()
      ..addAll(removed);
    _save();
    notifyListeners();
    return true;
  }

  /// How solid the round button is over a computer's screen (when the top bar has no room for its buttons):
  /// 1 solid, down to 0.2 (his idea, 21/11/2026: «όσο διάφανο θέλει ο καθένας»).
  double roundOpacity = 1.0;

  /// [keep] false while the slider moves: it is saved when the finger lets go.
  void setRoundOpacity(double value, {bool keep = true}) {
    roundOpacity = value.clamp(0.2, 1.0);
    if (keep) _save();
    notifyListeners();
  }

  /// Android: what a finger does on a computer's screen, kept for the next time.
  static TouchMode touchMode = TouchMode.touchpad;

  static void setTouchMode(TouchMode mode) {
    touchMode = mode;
    _current?._save();
  }

  /// Computers whose text with no key (Greek, emoji: pasted through their clipboard) goes with Ctrl+Shift+V,
  /// not Ctrl+V: a terminal pastes only so (his «Ρύθμιση ανά υπολογιστή», 29/11/2026: Greek from the phone into
  /// GNOME Terminal came as «^V»). By the screen's target.
  final Set<String> shiftPaste = {};

  void setShiftPaste(String target, bool on) {
    on ? shiftPaste.add(target) : shiftPaste.remove(target);
    _save();
    notifyListeners();
  }

  /// Android: the card of the touch gestures was seen (at the first connection), and does not come again.
  bool touchTipSeen = false;

  void sawTouchTip() {
    touchTipSeen = true;
    _save();
  }

  static File get _file {
    return File(Places.join(Places.config, 'settings'));
  }

  void _load() {
    try {
      for (final line in _file.readAsLinesSync()) {
        final i = line.indexOf('=');
        if (i < 0) continue;
        final (k, v) = (line.substring(0, i).trim(), line.substring(i + 1).trim());
        if (k == 'theme') theme = ThemeMode.values.firstWhere((t) => t.name == v, orElse: () => ThemeMode.system);
        if (k == 'round') roundOpacity = (double.tryParse(v) ?? 1.0).clamp(0.2, 1.0);
        if (k == 'touch') touchMode = TouchMode.values.firstWhere((t) => t.name == v, orElse: () => TouchMode.touchpad);
        if (k == 'touch-tip') touchTipSeen = v == 'seen';
        if (k == 'shift-paste' && v.isNotEmpty) shiftPaste.add(v);
        if (k == 'shortcut') {
          // Kept before sync: an id from its keys and name, its place as the order, older than any change.
          final s = Shortcut.decode(v);
          if (s != null) shortcuts.add(s.stamped(id: Shortcut.legacyId(s), created: shortcuts.length + 1, updated: 1));
        }
        if (k == 'shortcut2') {
          final s = Shortcut.decodeShared(v);
          if (s != null) shortcuts.add(s);
        }
        if (k == 'shortcut-removed') {
          final [id, at, ...] = [...v.split('|'), ''];
          final t = int.tryParse(at);
          if (id.isNotEmpty && t != null) _removed[id] = t;
        }
      }
    } on FileSystemException {
      // first run: defaults
    }
    // Tests: PORTLIGHT_THEME=light|dark.
    final forced = Platform.environment['PORTLIGHT_THEME'];
    if (forced != null) theme = ThemeMode.values.firstWhere((t) => t.name == forced, orElse: () => theme);
  }

  void setTheme(ThemeMode mode) {
    theme = mode;
    _save();
    notifyListeners();
  }

  void _save() {
    try {
      _file.parent.createSync(recursive: true);
      _file.writeAsStringSync('theme=${theme.name}\ntouch=${touchMode.name}\nround=${roundOpacity.toStringAsFixed(2)}\n'
          '${touchTipSeen ? 'touch-tip=seen\n' : ''}'
          '${shiftPaste.map((t) => 'shift-paste=$t\n').join()}'
          '${shortcuts.map((s) => 'shortcut2=${s.encodeShared()}\n').join()}'
          '${_removed.entries.map((e) => 'shortcut-removed=${e.key}|${e.value}\n').join()}');
    } on FileSystemException {
      // a read-only home: the choice lasts until the app closes
    }
  }
}
