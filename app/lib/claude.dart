// Claude in Portlight (M6, 19/11/2026): Claude sees and uses the user's computers, with the user's say.
//
// Claude starts `portlight-mcp`, which hands each tool call to this app (the core's `pl_claude_*`). Here each
// call is held against the computer's switches (his decisions, 19/11/2026: every new computer starts with
// «Ask σε όλα»; commands run «Ως ο χρήστης», with a switch of its own for admin). "Ask" opens an approval
// window: once, for an hour, or no. Screen, mouse and keyboard tools open the computer's screen in the app,
// where the user sees Claude's pointer move and click («να φαίνεται… πού πηγαίνει το ποντίκι και κάνει
// click»); commands and files go back to the core, which does them on the agent's work port.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'places.dart';
import 'tailnet.dart';
import 'theme.dart';

const _window = MethodChannel('portlight/view');

/// Claude's colour: its pointer, its badge, its banner.
const claudeColor = Color(0xFFD97757);

/// How long after Claude's last request on a computer it still counts as at work there: the bar and Claude's
/// pointer stay that long, through its thinking between steps (19/11/2026: «Το ποντίκι πρέπει να φαίνεται»).
const claudeLinger = Duration(seconds: 60);

enum Allow { off, ask, on }

/// The switches of a computer.
enum Kind {
  screen('Screen', 'see its screens'),
  control('Control', 'use its mouse and keyboard'),
  commands('Commands', 'run commands as its user'),
  admin('Admin', 'work as administrator (root)'),
  files('Files', 'read and write its files');

  const Kind(this.label, this.what);

  final String label;
  final String what;
}

/// Which switch a tool needs.
Kind kindOf(String tool, Map<String, dynamic> args) {
  final admin = args['admin'] == true;
  return switch (tool) {
    'screenshot' || 'zoom' || 'cursor_position' => Kind.screen,
    'run_command' => admin ? Kind.admin : Kind.commands,
    'list_files' || 'send_files' || 'receive_files' => admin ? Kind.admin : Kind.files,
    _ => Kind.control,
  };
}

/// The tools the core does (on the agent's work port); the others need the computer's screen open here.
const workTools = {'run_command', 'list_files', 'send_files', 'receive_files'};

Map<String, dynamic> mcpText(String s) => {
      'content': [
        {'type': 'text', 'text': s}
      ]
    };

Map<String, dynamic> mcpError(String s) => {
      'content': [
        {'type': 'text', 'text': s}
      ],
      'isError': true,
    };

Map<String, dynamic> mcpImage(String pngBase64, String text) => {
      'content': [
        {'type': 'text', 'text': text},
        {'type': 'image', 'data': pngBase64, 'mimeType': 'image/png'},
      ]
    };

/// The switches of every computer, kept in ~/.config/portlight/claude.json (%APPDATA%\Portlight on Windows).
class ClaudeAccess extends ChangeNotifier {
  ClaudeAccess() {
    _load();
  }

  final Map<String, Map<Kind, Allow>> _computers = {};

  /// Computers whose screen is recorded while Claude works on it (M14: «Record Claude's work», off at first).
  final Set<String> _records = {};

  bool records(String computer) => _records.contains(computer);

  void setRecords(String computer, bool on) {
    on ? _records.add(computer) : _records.remove(computer);
    _save();
    notifyListeners();
  }

  static File get _file => File(Places.join(Places.config, 'claude.json'));

  /// A computer never set starts with "ask" everywhere.
  Allow get(String computer, Kind kind) => _computers[computer]?[kind] ?? Allow.ask;

  void set(String computer, Kind kind, Allow allow) {
    (_computers[computer] ??= {})[kind] = allow;
    _save();
    notifyListeners();
  }

  Map<String, String> of(String computer) => {for (final k in Kind.values) k.name: get(computer, k).name};

  void _load() {
    try {
      final data = jsonDecode(_file.readAsStringSync()) as Map<String, dynamic>;
      for (final MapEntry(key: name, value: v) in ((data['computers'] as Map?) ?? const {}).cast<String, dynamic>().entries) {
        final switches = <Kind, Allow>{};
        for (final k in Kind.values) {
          final a = Allow.values.where((a) => a.name == (v as Map)[k.name]);
          if (a.isNotEmpty) switches[k] = a.first;
        }
        _computers[name] = switches;
        if ((v as Map)['record'] == true) _records.add(name);
      }
    } on FileSystemException {
      // first run: every switch on "ask"
    } on FormatException {
      // a broken file: "ask" everywhere until the user sets them again
    }
  }

  void _save() {
    try {
      _file.parent.createSync(recursive: true);
      final data = {
        'computers': {
          for (final name in {..._computers.keys, ..._records})
            name: {
              for (final e in (_computers[name] ?? const <Kind, Allow>{}).entries) e.key.name: e.value.name,
              if (_records.contains(name)) 'record': true,
            },
        },
      };
      final tmp = File('${_file.path}.tmp')..writeAsStringSync('${const JsonEncoder.withIndent('  ').convert(data)}\n');
      tmp.renameSync(_file.path);
    } on FileSystemException {
      // a read-only home: the switches last until the app closes
    }
  }
}

/// An open screen Claude can use (a computer's view).
abstract class ClaudeScreen {
  /// A screen, mouse or keyboard tool, done on this screen: its MCP result.
  Future<Map<String, dynamic>> claude(String tool, Map<String, dynamic> args);
}

enum _Answer { once, hour, no, stopped }

class _Ask {
  _Ask(this.computer, this.kind, this.tool, this.args);

  final String computer;
  final Kind kind;
  final String tool;
  final Map<String, dynamic> args;
  final done = Completer<_Answer>();
}

class ClaudeHub extends ChangeNotifier {
  ClaudeHub(this.core, this.tailnet, this.access);

  final Core? core;
  final Tailnet tailnet;
  final ClaudeAccess access;

  /// The app's navigator: approval windows, and the screens Claude opens.
  final navigator = GlobalKey<NavigatorState>();

  /// Opens a computer's screen page (set by the app).
  void Function(Computer computer)? opener;

  String? error;
  String? socket;
  Timer? _poll;
  Timer? _tick;

  final _screens = <String, ClaudeScreen>{};
  final _screenWaiters = <String, List<Completer<ClaudeScreen>>>{};
  final _lastSeen = <String, DateTime>{};
  final _doing = <String, String>{};

  /// Computers the user stopped Claude on (until "Resume").
  final paused = <String>{};
  final _grants = <String, DateTime>{};
  final _queue = <_Ask>[];
  bool _asking = false;
  _Ask? _shown;
  BuildContext? _dialog;
  List<Map<String, dynamic>> _working = const [];

  void start() {
    final c = core;
    if (c == null) return;
    final r = c.claudeStart();
    if (r['ok'] == true) {
      socket = r['path'] as String?;
    } else {
      error = '${r['error']}';
    }
    _poll = Timer.periodic(const Duration(milliseconds: 100), (_) => _take());
    _tick = Timer.periodic(const Duration(seconds: 1), (_) {
      final was = _working.length;
      _working = c.claudeWorking();
      if (was != 0 || _working.isNotEmpty || _lastSeen.isNotEmpty) notifyListeners();
    });
  }

  @override
  void dispose() {
    _poll?.cancel();
    _tick?.cancel();
    super.dispose();
  }

  // --- the computers' screens ----------------------------------------------------------------------------

  void attach(String computer, ClaudeScreen screen) {
    _screens[computer] = screen;
    for (final w in _screenWaiters.remove(computer) ?? const <Completer<ClaudeScreen>>[]) {
      if (!w.isCompleted) w.complete(screen);
    }
  }

  void detach(String computer, ClaudeScreen screen) {
    if (identical(_screens[computer], screen)) _screens.remove(computer);
  }

  bool isOpen(String computer) => _screens.containsKey(computer);

  /// Claude is at work on [computer]: a request in the last seconds, an approval asked, a command running.
  bool active(String computer) {
    if (paused.contains(computer)) return false;
    final seen = _lastSeen[computer];
    return (seen != null && DateTime.now().difference(seen) < claudeLinger) ||
        _queue.any((a) => a.computer == computer) ||
        _working.any((w) => w['computer'] == computer);
  }

  /// What Claude does now on [computer], in a few words.
  String? doing(String computer) {
    final w = _working.where((w) => w['computer'] == computer);
    if (w.isNotEmpty) return '${_toolWords(w.first['tool'] as String)} · ${w.first['seconds']} s';
    return _doing[computer];
  }

  /// The user's Stop: nothing more from Claude on [computer] until "Resume"; its commands end.
  void stop(String computer) {
    paused.add(computer);
    _grants.removeWhere((k, _) => k.startsWith('$computer|'));
    core?.claudeStop(computer);
    for (final a in List.of(_queue)) {
      if (a.computer != computer) continue;
      if (identical(a, _shown) && _dialog != null) {
        Navigator.of(_dialog!).pop(_Answer.stopped);
      } else {
        _queue.remove(a);
        if (!a.done.isCompleted) a.done.complete(_Answer.stopped);
      }
    }
    notifyListeners();
  }

  void resume(String computer) {
    paused.remove(computer);
    notifyListeners();
  }

  // --- requests ------------------------------------------------------------------------------------------

  void _take() {
    final c = core;
    if (c == null) return;
    for (final call in c.claudeCalls()) {
      _handle(call['id'] as int, call['tool'] as String, ((call['args'] as Map?) ?? const {}).cast<String, dynamic>());
    }
  }

  void _answer(int id, Map<String, dynamic> result) => core?.claudeAnswer(id, result);

  Computer? _find(String? name) {
    if (name == null || name.isEmpty) return null;
    final n = name.toLowerCase();
    for (final c in tailnet.computers) {
      if (c.name.toLowerCase() == n || c.address == name) return c;
    }
    for (final c in tailnet.computers) {
      if (c.name.toLowerCase().split('.').first == n.split('.').first) return c;
    }
    return null;
  }

  Future<void> _handle(int id, String tool, Map<String, dynamic> args) async {
    try {
      if (tool == 'list_computers') return _answer(id, _listComputers());
      final c = _find(args['computer'] as String?);
      if (c == null) {
        return _answer(id, mcpError('No computer "${args['computer'] ?? ''}" in the user\'s tailnet. Call list_computers '
            'for their names.'));
      }
      if (paused.contains(c.name)) {
        return _answer(id, mcpError('The user stopped you on ${c.name} (Stop, in Portlight). Wait until they press Resume.'));
      }
      final kind = kindOf(tool, args);
      final refused = await _permit(c, kind, tool, args);
      if (refused != null) return _answer(id, mcpError(refused));
      _lastSeen[c.name] = DateTime.now();
      _doing[c.name] = _toolWords(tool);
      notifyListeners();
      if (workTools.contains(tool)) {
        if (!c.hasWork) {
          return _answer(id, mcpError('${c.name} runs an older Portlight agent, without commands and files. Ask the user '
              'to update it there.'));
        }
        core!.claudeWork(id, c.name, c.address);
        return;
      }
      final screen = await _openScreen(c);
      _answer(id, await screen.claude(tool, args));
      _lastSeen[c.name] = DateTime.now();
    } catch (e) {
      _answer(id, mcpError('$e'));
    }
  }

  Map<String, dynamic> _listComputers() {
    if (!tailnet.running) {
      return mcpError('Portlight is not in the user\'s tailnet yet (${tailnet.state}). Ask the user to sign in, in Portlight.');
    }
    if (tailnet.computers.isEmpty) {
      tailnet.refresh();
      return mcpText(tailnet.scannedOnce
          ? 'No computer in the user\'s tailnet runs the Portlight agent yet.'
          : 'Portlight is still looking for the computers: try again in a few seconds.');
    }
    final list = [
      for (final c in tailnet.computers)
        {
          'name': c.name,
          'system': c.system,
          'screens': [
            for (var i = 0; i < c.places.length; i++)
              {'screen': i + 1, 'x': c.places[i].$1, 'y': c.places[i].$2, 'width': c.places[i].$3, 'height': c.places[i].$4},
          ],
          'open_in_portlight': isOpen(c.name),
          'connection': c.direct ? 'direct' : 'through a relay',
          'commands_and_files': c.hasWork,
          'switches': access.of(c.name),
          if (paused.contains(c.name)) 'stopped_by_user': true,
        },
    ];
    return mcpText(const JsonEncoder.withIndent('  ').convert({'computers': list}));
  }

  bool _granted(String computer, Kind kind) {
    final until = _grants['$computer|${kind.name}'];
    return until != null && until.isAfter(DateTime.now());
  }

  /// Null when the request may go ahead; else what to tell Claude.
  Future<String?> _permit(Computer c, Kind kind, String tool, Map<String, dynamic> args) async {
    final allow = access.get(c.name, kind);
    if (allow == Allow.off) {
      return 'Refused: the "${kind.label}" switch is off for ${c.name}. The user can switch it on in Portlight → '
          'Settings → Claude.';
    }
    if (allow == Allow.on || _granted(c.name, kind)) return null;
    final ask = _Ask(c.name, kind, tool, args);
    _queue.add(ask);
    _doing[c.name] = 'Waiting for your answer';
    notifyListeners();
    unawaited(_nextAsk());
    return switch (await ask.done.future) {
      _Answer.once || _Answer.hour => null,
      _Answer.no => 'The user said no.',
      _Answer.stopped => 'The user stopped you on ${c.name}.',
    };
  }

  /// The approval windows, one at a time.
  Future<void> _nextAsk() async {
    if (_asking) return;
    _asking = true;
    try {
      while (_queue.isNotEmpty) {
        final a = _queue.first;
        if (paused.contains(a.computer) || _granted(a.computer, a.kind)) {
          _queue.removeAt(0);
          a.done.complete(paused.contains(a.computer) ? _Answer.stopped : _Answer.once);
          continue;
        }
        final context = navigator.currentContext;
        if (context == null) {
          await Future<void>.delayed(const Duration(milliseconds: 200));
          continue;
        }
        unawaited(_window.invokeMethod('present').catchError((_) => null));
        _shown = a;
        final answer = await showDialog<_Answer>(
          context: context,
          barrierDismissible: false,
          builder: (dialog) {
            _dialog = dialog;
            return _ApprovalDialog(ask: a);
          },
        );
        _shown = null;
        _dialog = null;
        _queue.remove(a);
        if (answer == _Answer.hour) _grants['${a.computer}|${a.kind.name}'] = DateTime.now().add(const Duration(hours: 1));
        if (!a.done.isCompleted) a.done.complete(answer ?? _Answer.no);
        notifyListeners();
      }
    } finally {
      _asking = false;
    }
  }

  /// The computer's screen, opened here if it is not yet (his decision: «Ανοίγει η οθόνη του»).
  Future<ClaudeScreen> _openScreen(Computer c) async {
    final open = _screens[c.name];
    if (open != null) return open;
    final waiter = Completer<ClaudeScreen>();
    final waiters = _screenWaiters.putIfAbsent(c.name, () => []);
    waiters.add(waiter);
    if (waiters.length == 1) opener?.call(c);
    try {
      return await waiter.future.timeout(const Duration(seconds: 25));
    } on TimeoutException {
      _screenWaiters.remove(c.name);
      throw 'The screen of ${c.name} did not open in 25 seconds (is it on, and its agent running?).';
    }
  }
}

String _toolWords(String tool) => switch (tool) {
      'screenshot' => 'Looking at the screen',
      'zoom' => 'Looking closer',
      'click' => 'Clicking',
      'drag' => 'Dragging',
      'scroll' => 'Scrolling',
      'mouse_move' => 'Moving the mouse',
      'type_text' => 'Typing',
      'key' => 'Pressing keys',
      'cursor_position' => 'Looking at the mouse',
      'run_command' => 'Running a command',
      'list_files' => 'Looking at files',
      'send_files' => 'Sending files',
      'receive_files' => 'Copying files back',
      _ => tool,
    };

String _short(String s, int n) => s.length <= n ? s : '${s.substring(0, n)}…';

class _ApprovalDialog extends StatelessWidget {
  const _ApprovalDialog({required this.ask});

  final _Ask ask;

  List<Widget> _details(BuildContext context) {
    final a = ask.args;
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    Widget line(String s) => Padding(padding: const EdgeInsets.only(top: 6), child: Text(s, style: text.bodyMedium));
    Widget code(String s) => Container(
          margin: const EdgeInsets.only(top: 8),
          padding: const EdgeInsets.all(10),
          width: double.infinity,
          decoration: BoxDecoration(color: scheme.surfaceContainerHighest, borderRadius: BorderRadius.circular(8)),
          child: SelectableText(_short(s, 2000), style: mono(text.bodyMedium)),
        );
    final files = ((a['files'] as List?) ?? const []).cast<Object?>().map((f) => '$f').toList();
    return switch (ask.tool) {
      'screenshot' => [line(a['screen'] == null ? 'Take a screenshot of its screens.' : 'Take a screenshot of screen ${a['screen']}.')],
      'zoom' => [line('Look closer at a part of the screen.')],
      'click' => [line('${(a['count'] ?? 1) == 2 ? 'Double-click' : 'Click'} at ${a['x']}, ${a['y']} of its last screenshot.')],
      'drag' => [line('Drag from ${a['from']} to ${a['to']}.')],
      'scroll' => [line('Scroll ${a['direction']} at ${a['x']}, ${a['y']}.')],
      'mouse_move' => [line('Move the mouse to ${a['x']}, ${a['y']}.')],
      'type_text' => [line('Type:'), code('${a['text'] ?? ''}')],
      'key' => [line('Press ${a['keys']}${(a['repeat'] ?? 1) != 1 ? ' × ${a['repeat']}' : ''}.')],
      'cursor_position' => [line('See where the mouse is.')],
      'run_command' => [
          line(a['admin'] == true ? 'Run as administrator (root):' : 'Run as the computer\'s user:'),
          code('${a['command'] ?? ''}'),
          if (a['cwd'] != null) line('In ${a['cwd']}'),
        ],
      'list_files' => [line('See the files in ${a['path'] ?? 'the home folder'}.')],
      'send_files' => [line('Copy to ${a['to']} there:'), code(files.join('\n'))],
      'receive_files' => [line('Copy to ${a['to']} on this computer:'), code(files.join('\n'))],
      _ => [line(ask.tool)],
    };
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final reason = ask.args['reason'];
    return AlertDialog(
      icon: const Icon(Icons.auto_awesome, color: claudeColor, size: 30),
      title: Text('Claude wants to ${ask.kind.what}'),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 520),
        child: SingleChildScrollView(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
            Text.rich(TextSpan(children: [
              const TextSpan(text: 'On '),
              TextSpan(text: ask.computer, style: const TextStyle(fontWeight: FontWeight.w700)),
            ]), style: text.bodyLarge),
            ..._details(context),
            if (reason is String && reason.isNotEmpty) ...[
              const SizedBox(height: 12),
              Text('Claude says: “${_short(reason, 400)}”',
                  style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant, fontStyle: FontStyle.italic)),
            ],
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context, _Answer.no), child: const Text('Deny')),
        OutlinedButton(onPressed: () => Navigator.pop(context, _Answer.once), child: const Text('Allow once')),
        FilledButton(onPressed: () => Navigator.pop(context, _Answer.hour), child: const Text('Allow for 1 hour')),
      ],
    );
  }
}

// --- connecting the Claude apps -------------------------------------------------------------------------

/// Inside a snap (28/11/2026), whether the user let Portlight write Claude's settings: the snap's
/// `claude-config` permission. [absent]: a snap built without it (Claude is then added by hand).
enum SnapClaude { allowed, notAllowed, absent }

/// Adds Portlight to the Claude apps on this computer, so the user needs no terminal (as Proxmox Controller):
/// Claude Code (and the Claude app's Code tab) with its own `claude mcp add --scope user`, which writes its
/// settings safely even while it runs; the Claude app through its claude_desktop_config.json.
///
/// From the Snap Store the app cannot start the user's `claude` (the snap's sandbox), so it writes the same entry
/// into ~/.claude.json itself, in place: the snap may write that one file, not a new one beside it.
class ClaudeApps {
  static const name = 'portlight';

  static String get _home => Places.userHome;

  /// The permission, asked of the snap (`snapctl`); outside a snap always [SnapClaude.allowed].
  static Future<SnapClaude> snapPermission() async {
    if (!Places.snap) return SnapClaude.allowed;
    try {
      final r = await Process.run('snapctl', ['is-connected', 'claude-config']).timeout(const Duration(seconds: 10));
      if (r.exitCode == 0) return SnapClaude.allowed;
      return snapPermissionFrom('${r.stderr}${r.stdout}');
    } catch (_) {
      return SnapClaude.notAllowed;
    }
  }

  /// What `snapctl is-connected` said when it did not say yes.
  static SnapClaude snapPermissionFrom(String said) =>
      RegExp('has no plug|no plug or slot named', caseSensitive: false).hasMatch(said) ? SnapClaude.absent : SnapClaude.notAllowed;

  /// The command that gives the permission, for a terminal.
  static String get snapAllowCommand =>
      'sudo snap connect ${Platform.environment['SNAP_INSTANCE_NAME'] ?? Platform.environment['SNAP_NAME'] ?? 'portlight'}:claude-config';

  /// Claude Code's entry for Portlight, as `claude mcp add --scope user` writes it.
  static Map<String, dynamic> codeEntry(String bridge) => {'type': 'stdio', 'command': bridge, 'args': <String>[], 'env': <String, String>{}};

  /// The bridge Claude starts: next to the app.
  static String get bridge => Places.bridge;

  static File get codeConfig =>
      File(Places.join(Platform.environment['CLAUDE_CONFIG_DIR'] ?? _home, '.claude.json'));

  static File get desktopConfig => File(Places.join(Places.claudeAppConfig, 'claude_desktop_config.json'));

  static Map<String, dynamic> _read(File f, {bool strict = false}) {
    try {
      final text = f.readAsStringSync();
      if (text.trim().isEmpty) return {};
      final data = jsonDecode(text);
      if (data is Map<String, dynamic>) return data;
      if (strict) throw '${f.path} does not hold settings; it was left as it is.';
    } on FileSystemException {
      return {};
    } on FormatException catch (e) {
      if (strict) throw '${f.path} is not valid JSON ($e); it was left as it is.';
    }
    return {};
  }

  static bool get codeConnected => ((_read(codeConfig)['mcpServers'] as Map?) ?? const {}).containsKey(name);

  static bool get desktopConnected => ((_read(desktopConfig)['mcpServers'] as Map?) ?? const {}).containsKey(name);

  /// The `claude` program: on the PATH, or where its installer puts it (an app started from the menu may not
  /// have ~/.local/bin on its PATH).
  static Future<String?> claudeCli() async {
    if (Platform.isWindows) {
      // `where` lists every match (claude, claude.cmd, claude.exe): a program Windows can start comes first.
      final r = await Process.run('where', ['claude']);
      final found = '${r.stdout}'.split(RegExp(r'\r?\n')).map((l) => l.trim()).where((l) => l.isNotEmpty);
      for (final ext in ['.exe', '.cmd']) {
        for (final f in found) {
          if (f.toLowerCase().endsWith(ext)) return f;
        }
      }
      final appData = Platform.environment['APPDATA'];
      for (final c in [
        Places.join(_home, r'.local\bin\claude.exe'),
        if (appData != null) Places.join(appData, r'npm\claude.cmd'),
      ]) {
        if (File(c).existsSync()) return c;
      }
      return null;
    }
    final r = await Process.run('sh', ['-c', 'command -v claude']);
    final found = '${r.stdout}'.trim();
    if (r.exitCode == 0 && found.isNotEmpty) return found;
    for (final c in ['$_home/.local/bin/claude', '$_home/.claude/local/claude']) {
      if (File(c).existsSync()) return c;
    }
    return null;
  }

  static Future<void> _run(String cli, List<String> args) async {
    // A .cmd (npm's claude) runs only through the command shell.
    final shell = Platform.isWindows && cli.toLowerCase().endsWith('.cmd');
    final r = await Process.run(cli, args, runInShell: shell).timeout(const Duration(seconds: 60));
    if (r.exitCode != 0) throw '${r.stderr}${r.stdout}'.trim();
  }

  static Future<void> connectCode() async {
    if (Places.snap) {
      writeJson(codeConfig, inPlace: true, (d) {
        final servers = (d['mcpServers'] as Map?)?.cast<String, dynamic>() ?? <String, dynamic>{};
        servers[name] = codeEntry(bridge);
        d['mcpServers'] = servers;
      });
      return;
    }
    final cli = await claudeCli();
    if (cli == null) throw 'Claude Code (the claude program) was not found on this computer.';
    if (codeConnected) await _run(cli, ['mcp', 'remove', '--scope', 'user', name]); // again: the app may have moved
    await _run(cli, ['mcp', 'add', '--scope', 'user', name, '--', bridge]);
  }

  static Future<void> disconnectCode() async {
    if (Places.snap) {
      if (codeConnected) writeJson(codeConfig, inPlace: true, (d) => (d['mcpServers'] as Map?)?.remove(name));
      return;
    }
    final cli = await claudeCli();
    if (cli != null && codeConnected) await _run(cli, ['mcp', 'remove', '--scope', 'user', name]);
  }

  /// Changes a settings file, keeping all else in it. Through a new file put in its place; [inPlace]: over
  /// the same file (a snap may write only that one). The folder is made only when it is not there.
  static void writeJson(File f, void Function(Map<String, dynamic>) change, {bool inPlace = false}) {
    final data = _read(f, strict: true);
    change(data);
    final text = '${const JsonEncoder.withIndent('  ').convert(data)}\n';
    if (!f.parent.existsSync()) f.parent.createSync(recursive: true);
    if (inPlace) {
      f.writeAsStringSync(text, flush: true);
      return;
    }
    final tmp = File('${f.path}.tmp')..writeAsStringSync(text);
    tmp.renameSync(f.path);
  }

  static void connectDesktop() => connectDesktopIn(desktopConfig, bridge: bridge, snap: Places.snap);

  static void disconnectDesktop() => disconnectDesktopIn(desktopConfig, snap: Places.snap);

  /// Said when the Claude app's folder is not there yet in a snap.
  static const snapFolderMissing = 'Close Portlight and open it again, then press Connect: the Snap Store makes '
      'the Claude app\'s settings folder when Portlight starts.';

  /// The Claude app's settings file [f] with Portlight's entry. In a snap over the same file: the Snap Store lets
  /// the snap write that one file only, not a file beside it (its reviewer, 16/12/2026). Nor its folder: snapd
  /// makes that when Portlight starts with the permission given, so a permission given while Portlight runs
  /// leaves it missing until the next start (measured 17/12/2026, Ubuntu 26.04, snapd 2.77).
  static void connectDesktopIn(File f, {required String bridge, required bool snap}) {
    if (snap && !f.parent.existsSync()) throw snapFolderMissing;
    writeJson(f, inPlace: snap, (d) {
      final servers = (d['mcpServers'] as Map?)?.cast<String, dynamic>() ?? <String, dynamic>{};
      servers[name] = {'command': bridge, 'args': <String>[]};
      d['mcpServers'] = servers;
    });
  }

  /// In a snap, no file means nothing to take out: nothing is made.
  static void disconnectDesktopIn(File f, {required bool snap}) {
    if (snap && !f.existsSync()) return;
    writeJson(f, inPlace: snap, (d) => (d['mcpServers'] as Map?)?.remove(name));
  }
}
