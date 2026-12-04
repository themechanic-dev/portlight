// Phase 3, sync (his choice 21/11/2026: «μόνο συντομεύσεις»): the shortcuts shared with the owner's other
// devices through the tailnet, with no account and no server. The agents keep a copy (so the phone finds what
// a PC made while that PC is off) and the apps reach each other directly while they run. Each round gives
// everything this device has; each answer is the merge (`pl_proto::sync`: the newest change of each shortcut,
// a removal kept as a mark), and that merge becomes this device's list.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'tailnet.dart';

class ShortcutSync extends ChangeNotifier {
  ShortcutSync(this.core, this.tailnet, this.settings) {
    settings.onShared = () => soon(delay: const Duration(seconds: 1));
    tailnet.addListener(_onTailnet);
    _current = this;
  }

  static ShortcutSync? _current;

  /// The app's sync (made when the app starts), for the line in Settings.
  static ShortcutSync? get current => _current;

  final Core? core;
  final Tailnet tailnet;
  final Settings settings;

  /// The last round that reached someone, and how many devices answered.
  DateTime? last;
  int devices = 0;

  ServerSocket? _server;
  bool _forwarded = false;
  bool _running = false;
  Timer? _soon;
  Timer? _poll;
  Timer? _every;

  /// The owner's devices that share: agents keeping a copy, and the other Portlight apps.
  List<String> _peers() => [
        for (final c in tailnet.computers)
          if (c.features.contains('sync') && c.address.isNotEmpty) c.address,
        for (final o in tailnet.others)
          if (o.name.startsWith('portlight-app-') && o.address.isNotEmpty) o.address,
      ];

  void _onTailnet() {
    if (!tailnet.running) {
      _forwarded = false; // signed out: the forward went with the node
      // Nothing is shared outside the tailnet: the last round's time is not true any more (ΓΝΩΣΤΑ-BUG 21/11/2026).
      if (last != null || devices != 0) {
        last = null;
        devices = 0;
        notifyListeners();
      }
      return;
    }
    _listen();
    _every ??= Timer.periodic(const Duration(seconds: 60), (_) => soon(delay: Duration.zero));
    // The first devices found after the app opens: share at once.
    if (last == null && _soon == null && !_running && _peers().isNotEmpty) soon(delay: Duration.zero);
  }

  /// A round [delay] from now (a later call moves it).
  void soon({Duration delay = const Duration(seconds: 1)}) {
    _soon?.cancel();
    _soon = Timer(delay, () {
      _soon = null;
      _round();
    });
  }

  void _round() {
    final c = core;
    if (c == null || !tailnet.running || _running) return;
    final peers = _peers();
    if (peers.isEmpty) return;
    if (!c.syncBegin(peers, settings.shared())) {
      soon(delay: const Duration(seconds: 2)); // one still on its way
      return;
    }
    _running = true;
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(milliseconds: 300), (t) {
      final r = c.syncResult();
      if (r['running'] == true) return;
      t.cancel();
      _running = false;
      final answered = ((r['peers'] as List?) ?? const []).where((p) => p is Map && p['ok'] == true).length;
      final bundle = r['bundle'];
      if (answered > 0 && bundle is Map<String, dynamic>) {
        // A change made here while the round was out is newer, and stays.
        settings.takeShared(c.syncMerge(settings.shared(), bundle));
        last = DateTime.now();
        devices = answered;
        notifyListeners();
      }
    });
  }

  /// Let the owner's other apps reach this one: a local port, which the tailnet's sync port leads to.
  Future<void> _listen() async {
    final c = core;
    if (c == null || _forwarded) return;
    _forwarded = true;
    try {
      var server = _server;
      if (server == null) {
        server = await ServerSocket.bind(InternetAddress.loopbackIPv4, 0);
        server.listen(_answer);
        _server = server;
      }
      final r = c.syncListen(server.port);
      if (r['ok'] != true) logLine('[sync] other apps cannot reach this one: $r');
    } on Exception catch (e) {
      _forwarded = false;
      logLine('[sync] $e');
    }
  }

  /// Another app's round: its bundle merged with this device's; the merge is kept and is the answer.
  void _answer(Socket socket) {
    final got = BytesBuilder(copy: false);
    late final StreamSubscription<Uint8List> sub;
    sub = socket.listen((data) {
      got.add(data);
      final bytes = got.toBytes();
      final end = bytes.indexOf(10);
      if (end < 0) {
        if (bytes.length > 1 << 20) socket.destroy();
        return;
      }
      sub.pause();
      try {
        final theirs = jsonDecode(utf8.decode(bytes.sublist(0, end))) as Map<String, dynamic>;
        final merged = core!.syncMerge(settings.shared(), theirs);
        final changed = settings.takeShared(merged);
        socket.add(utf8.encode('${jsonEncode(merged)}\n'));
        socket.flush().whenComplete(socket.close);
        last = DateTime.now();
        devices = devices < 1 ? 1 : devices;
        notifyListeners();
        // What came from that app goes on to the agents too.
        if (changed) soon(delay: const Duration(seconds: 1));
      } on Object catch (e) {
        logLine('[sync] a bad request: $e');
        socket.destroy();
      }
    }, onError: (_) => socket.destroy(), cancelOnError: true);
  }

  @override
  void dispose() {
    tailnet.removeListener(_onTailnet);
    _soon?.cancel();
    _poll?.cancel();
    _every?.cancel();
    _server?.close();
    super.dispose();
  }
}
