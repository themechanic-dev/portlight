// Phase 3, updates (his choices 21/11/2026: the agents «Μόνοι τους», the apps on Linux and Windows «Μόνες
// τους»). On Linux and Windows the system's updater puts new versions in while the app is closed: the app only
// says how it stands. On Android the app finds a newer version and offers it in a small window; its Download
// opens the file in a tab of the phone's default browser, which puts it in over this one (his choice 21/11/2026,
// after measuring Play Protect: an app outside the Play Store that may install apps is "potentially harmful",
// the same app without that permission is "safe"). For each computer, the agent's version, and "Update now".

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'places.dart';
import 'tailnet.dart';
import 'help.dart';

/// Whether version [a] comes after [b] ("0.10.0" after "0.9.1"), as the core compares them.
bool newerVersion(String a, String b) {
  List<int> parts(String v) => [
        for (final p in v.trim().replaceFirst(RegExp('^[vV]'), '').split('.'))
          int.tryParse(RegExp(r'^\d*').firstMatch(p)?.group(0) ?? '') ?? 0,
      ];
  final x = parts(a), y = parts(b);
  for (var i = 0; i < (x.length > y.length ? x.length : y.length); i++) {
    final p = i < x.length ? x[i] : 0, q = i < y.length ? y[i] : 0;
    if (p != q) return p > q;
  }
  return false;
}

class Updates extends ChangeNotifier {
  Updates(this.core) {
    _current = this;
  }

  static Updates? _current;

  /// The app's updates (made when the app starts).
  static Updates? get current => _current;

  final Core? core;
  Map<String, dynamic> status = const {};
  Timer? _poll;
  Timer? _fast;
  Timer? _fetch;
  String _seen = '';

  void start() {
    refresh();
    _poll = Timer.periodic(const Duration(seconds: 20), (_) => refresh());
    if (Platform.isAndroid) {
      // What earlier test versions downloaded here (they put updates in themselves) goes.
      try {
        final old = Directory(Places.join(Places.data, 'updates'));
        if (old.existsSync()) old.deleteSync(recursive: true);
      } on FileSystemException {
        // Nothing to clean.
      }
      // A few seconds after the start (the tailnet and the list first), then every 6 hours while it is open.
      Timer(const Duration(seconds: 8), fetch);
      _fetch = Timer.periodic(const Duration(hours: 6), (_) => fetch());
    }
  }

  void refresh() {
    final c = core;
    if (c == null) return;
    final s = c.updateStatus();
    final text = jsonEncode(s);
    if (text == _seen) return;
    _seen = text;
    status = s;
    notifyListeners();
  }

  /// Every second for a while (something is on its way), then back to the slow pace.
  void _soon() {
    var left = 120;
    _fast?.cancel();
    _fast = Timer.periodic(const Duration(seconds: 1), (t) {
      refresh();
      if (--left <= 0) t.cancel();
    });
  }

  /// Android: look for a newer version now.
  void fetch() {
    if (!Platform.isAndroid) return;
    core?.updateCheck();
    _soon();
  }

  String get version => '${status['version'] ?? ''}';
  Map<String, dynamic> get _system => (status['system'] as Map<String, dynamic>?) ?? const {};
  Map<String, dynamic> get _android => (status['android'] as Map<String, dynamic>?) ?? const {};

  /// The newest version known here (the system's updater read the feed, or this app did on Android).
  String? get latest {
    final s = Platform.isAndroid ? '${_android['version'] ?? _android['latest'] ?? ''}' : '${(_system['latest'] as Map?)?['version'] ?? ''}';
    return s.isEmpty ? null : s;
  }

  /// Android: a newer version is out (its window offers it).
  bool get androidAvailable => Platform.isAndroid && _android['state'] == 'available';

  /// Android: the newer version and what changed in it.
  String get availableVersion => '${_android['version'] ?? ''}';
  List<String> get availableNotes => [for (final n in (_android['notes'] as List?) ?? const []) '$n'];

  /// The line in Settings.
  String get line => Platform.isAndroid ? _androidLine() : _systemLine();

  String _when(Object? unix) {
    final s = unix is int ? unix : 0;
    if (s == 0) return '';
    final t = DateTime.fromMillisecondsSinceEpoch(s * 1000);
    final now = DateTime.now();
    String two(int n) => n.toString().padLeft(2, '0');
    final time = '${two(t.hour)}:${two(t.minute)}';
    return t.year == now.year && t.month == now.month && t.day == now.day ? time : '${t.day}/${t.month} $time';
  }

  String _systemLine() {
    // From the Snap Store: the Store puts new versions in (our updater is not in the snap).
    if (Places.snap) return 'New versions come from the Snap Store, by themselves.';
    final s = _system;
    final waiting = '${s['staged_version'] ?? latest ?? ''}';
    final checked = _when(s['checked']);
    switch (s['state']) {
      case null:
        return 'Automatic updates are not set up on this computer (they come with the installed app).';
      case 'not-from-package':
        return 'Automatic updates are for the installed app; this one runs from elsewhere.';
      case 'downloading':
        return 'Downloading version $waiting…';
      case 'ready':
        return s['waiting_for'] == 'Portlight to close'
            ? 'Version $waiting is ready: it goes in within 15 minutes after Portlight closes.'
            : 'Version $waiting is ready: it goes in soon.';
      case 'installing':
        return 'Putting version $waiting in…';
      case 'error':
        return 'Updates: ${s['error'] ?? 'something went wrong'}. They are tried again later.';
      default:
        return checked.isEmpty ? 'Up to date.' : 'Up to date · checked at $checked.';
    }
  }

  String _androidLine() {
    final a = _android;
    switch (a['state']) {
      case 'checking':
        return 'Looking for a new version…';
      case 'available':
        return 'Version ${a['version']} is ready.';
      case 'error':
        return 'Updates: ${a['error']}';
      case 'up-to-date':
        return 'Up to date.';
      default:
        return 'New versions are looked for when the app opens.';
    }
  }

  /// Android: the newer version's file in a tab of the phone's browser, which downloads it and puts it in.
  Future<void> openDownload() async {
    final url = '${_android['url'] ?? ''}';
    if (url.isEmpty) return;
    try {
      await const MethodChannel('portlight/view').invokeMethod('openDownload', {'url': url});
    } on PlatformException catch (e) {
      logLine('[update] the browser did not open: ${e.message}');
    }
  }

  /// The agents asked to update, with the version each had then and when (the card says "Updating…" until it
  /// changes, for 3 minutes at most: an agent that found nothing newer stays as it was).
  final Map<String, (String, DateTime)> _askedFrom = {};

  /// The owner's "Update now" for [c]'s agent.
  void updateAgent(Computer c) {
    _askedFrom[c.address] = (c.version, DateTime.now());
    core?.updateAgent(c.address);
    _soon();
    // The card says it again once the wait is over, even if nothing else changes then.
    Timer(_updateTakes + const Duration(seconds: 1), notifyListeners);
  }

  /// Tests: an "Update now" asked at [at].
  @visibleForTesting
  void askedAt(Computer c, DateTime at) => _askedFrom[c.address] = (c.version, at);

  /// How long a card says "Updating…" (Linux ~10 s, Windows ~30 s, measured; an agent that does not come back
  /// is put back after 2 minutes).
  static const _updateTakes = Duration(minutes: 3);

  /// How the owner's last "Update now" for [address] went: {"state": "asking" | "asked" | "error", "error"?}.
  Map<String, dynamic>? asked(String address) =>
      ((status['agents'] as Map<String, dynamic>?) ?? const {})[address] as Map<String, dynamic>?;

  /// What a computer's card says about its agent's version; and whether it offers "Update now".
  (String, bool) agentLine(Computer c) {
    final ask = asked(c.address);
    final from = _askedFrom[c.address];
    // Asked, and still the version it had then: it is on its way (Linux ~10 s, Windows ~30 s, measured).
    if (from != null && from.$1 == c.version && DateTime.now().difference(from.$2) < _updateTakes) {
      if (ask?['state'] == 'asking') return ('Asking the agent to update…', false);
      if (ask?['state'] == 'asked') return ('Updating: the agent is back in a minute.', false);
      if (ask?['state'] == 'error') return ('${ask?['error']}', true);
    }
    // Still that version after the wait: the new one did not go in (one that does not start is taken out again,
    // and that version is not tried again there; 28/11/2026, VM 304).
    if (from != null && from.$1 == c.version && ask?['state'] == 'asked') {
      return ('Agent ${c.version} · the update did not go in', false);
    }
    final ready = c.update;
    if (ready != null) return ('Agent ${c.version} · $ready ready', true);
    final l = latest;
    if (l != null && c.version.isNotEmpty && newerVersion(l, c.version)) return ('Agent ${c.version} · $l out', true);
    return (c.version.isEmpty ? '' : 'Agent ${c.version}', false);
  }

  @override
  void dispose() {
    _poll?.cancel();
    _fast?.cancel();
    _fetch?.cancel();
    super.dispose();
  }
}

/// Android: the small window that offers a newer version (by itself once for each version, and from Settings).
Future<void> showUpdateWindow(BuildContext context, Updates updates) {
  final text = Theme.of(context).textTheme;
  final scheme = Theme.of(context).colorScheme;
  final notes = updates.availableNotes;
  return showDialog<void>(
    context: context,
    builder: (context) => AlertDialog(
      icon: const Icon(Icons.system_update),
      title: Text('Portlight ${updates.availableVersion} is ready'),
      content: SingleChildScrollView(
        child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
          for (final n in notes)
            Padding(
              padding: const EdgeInsets.only(bottom: 4),
              child: Text('• $n', style: text.bodyMedium),
            ),
          if (notes.isNotEmpty) const SizedBox(height: 10),
          Text(
            'Download opens it in your browser. There, tap Download, then Open and Update. '
            'It goes in over this version: your settings stay.',
            style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant),
          ),
        ]),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Later')),
        FilledButton.icon(
          icon: const Icon(Icons.download),
          label: const Text('Download'),
          onPressed: () {
            Navigator.pop(context);
            updates.openDownload();
          },
        ),
      ],
    ),
  );
}

/// Settings → Updates.
class UpdateSettings extends StatelessWidget {
  const UpdateSettings({super.key, required this.updates});

  final Updates updates;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return ListenableBuilder(
      listenable: updates,
      builder: (context, _) => Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Text('Updates', style: text.titleMedium),
          const HelpButton('sync-and-updates', section: 'updates'),
        ]),
        const SizedBox(height: 6),
        Text('Portlight ${updates.version}', style: text.bodyLarge),
        const SizedBox(height: 4),
        Text(updates.line, style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant)),
        if (Platform.isAndroid) ...[
          const SizedBox(height: 12),
          Align(
            alignment: Alignment.centerLeft,
            child: updates.androidAvailable
                ? FilledButton.icon(
                    icon: const Icon(Icons.system_update),
                    label: const Text('Update'),
                    onPressed: () => showUpdateWindow(context, updates),
                  )
                : OutlinedButton.icon(
                    icon: const Icon(Icons.refresh),
                    label: const Text('Look for a new version'),
                    onPressed: updates.fetch,
                  ),
          ),
        ],
      ]),
    );
  }
}
