// The owner's files (M12, his «A · Με βοηθό», 26/11/2026), to and from a computer with the agent:
// - sent: dropped on its screen (Linux, Windows), «Send files» (every system's own window to choose), and on
//   Android «Share → Portlight» from another app. They go to the computer's Downloads, or to the folder open in
//   the Files panel; never over a file there («name (1).ext»).
// - taken: the Files panel (Home, Desktop, Downloads, Documents, a folder's list) into this device's Downloads,
//   with «Show».
// - each transfer with its progress, its speed and Cancel; a file cut half-way leaves nothing behind.
// The core moves the bytes (`pl_files_*`); the runners give the drops, the file windows and Downloads.

import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'places.dart';
import 'tailnet.dart';
import 'help.dart';

const _channel = MethodChannel('portlight/view');

/// Files dragged over the window and dropped on it (Linux, Windows: the runner tells), and files shared with
/// Portlight from another app (Android).
class FileDrops {
  static final over = ValueNotifier<bool>(false);
  static final dropped = StreamController<List<String>>.broadcast();
  static final shared = StreamController<void>.broadcast();
}

/// «1.2 MB», as file managers write it (powers of 1000).
String sizeText(num bytes) {
  if (bytes < 1000) return '${bytes.toInt()} B';
  const units = ['kB', 'MB', 'GB', 'TB'];
  var v = bytes / 1000;
  var i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  return '${v < 10 ? v.toStringAsFixed(1) : v.toStringAsFixed(0)} ${units[i]}';
}

const _months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/// A file's last change: the time today, the date before.
String whenText(int seconds) {
  if (seconds <= 0) return '';
  final t = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
  final now = DateTime.now();
  String two(int n) => n.toString().padLeft(2, '0');
  if (t.year == now.year && t.month == now.month && t.day == now.day) return '${two(t.hour)}:${two(t.minute)}';
  return '${t.day} ${_months[t.month - 1]} ${t.year}';
}

/// The last part of a path, either separator.
String baseName(String path) {
  final p = path.replaceAll(RegExp(r'[/\\]+$'), '');
  final i = math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'));
  return i < 0 ? p : p.substring(i + 1);
}

/// A remote folder and a name in it, with the computer's own separator (as the core joins them).
String remoteJoin(String dir, String name) {
  final sep = dir.contains('\\') && !dir.contains('/') ? '\\' : '/';
  return dir.endsWith(sep) ? '$dir$name' : '$dir$sep$name';
}

/// The folder above, or null at the top («/», «C:\»).
String? remoteParent(String path) {
  final p = path.length > 1 ? path.replaceAll(RegExp(r'[/\\]+$'), '') : path;
  final i = math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'));
  if (i < 0) return null;
  if (i == 0) return p == '/' ? null : '/';
  final up = p.substring(0, i);
  // «C:» alone is not a folder: «C:\».
  if (RegExp(r'^[A-Za-z]:$').hasMatch(up)) return p.length == 3 ? null : '$up\\';
  return up;
}

/// Something chosen to send: a file or a folder here, or (Android) a file another app gave, open already.
class Outgoing {
  const Outgoing({this.path, this.fd, required this.name, this.size = 0, this.temporary = false});

  final String? path;
  final int? fd;
  final String name;
  final int size;

  /// A copy made in the app's cache (Android: a stream from another app), gone once sent.
  final bool temporary;

  Map<String, dynamic> get item => fd != null ? {'fd': fd, 'name': name, 'size': size} : {'path': path};

  static Outgoing fromPath(String p) => Outgoing(path: p, name: baseName(p));

  static Outgoing fromMap(Map m) => Outgoing(
        path: m['path'] as String?,
        fd: (m['fd'] as num?)?.toInt(),
        name: '${m['name'] ?? 'file'}',
        size: (m['size'] as num?)?.toInt() ?? 0,
        temporary: m['temporary'] == true,
      );
}

/// The system's own window to choose files; none when cancelled.
Future<List<Outgoing>> pickFiles() async {
  final chosen = await _channel.invokeMethod<List<dynamic>>('pickFiles') ?? const [];
  return [
    for (final c in chosen)
      if (c is String) Outgoing.fromPath(c) else if (c is Map) Outgoing.fromMap(c),
  ];
}

/// Files shared with Portlight from another app and not taken yet (Android).
Future<List<Outgoing>> takeShared() async {
  if (!Platform.isAndroid) return const [];
  final items = await _channel.invokeMethod<List<dynamic>>('takeShared') ?? const [];
  return [for (final m in items) if (m is Map) Outgoing.fromMap(m)];
}

/// What will not be sent after all: the open files closed, the copies gone.
Future<void> letGo(List<Outgoing> items) async {
  final fds = [for (final i in items) if (i.fd != null) i.fd!];
  if (fds.isNotEmpty) await _channel.invokeMethod('closeFiles', {'fds': fds});
  for (final i in items) {
    if (i.temporary && i.path != null) {
      try {
        File(i.path!).deleteSync();
      } on FileSystemException {
        // gone already
      }
    }
  }
}

/// Where files taken from a computer go: Downloads (Linux, Windows); on Android the app's cache first, then the
/// phone's Downloads.
Future<String> _localDownloads() async {
  final d = await _channel.invokeMethod<String>('downloads');
  if (d != null && d.isNotEmpty) return d;
  return '${Places.userHome}${Platform.pathSeparator}Downloads';
}

// --- the computer's side --------------------------------------------------------------------------------

/// A question to the agent at [address] ({"op": "list", "path"} or {"op": "places"}): its answer.
Future<Map<String, dynamic>> askFiles(Core core, String address, Map<String, dynamic> request) async {
  final started = core.filesAsk(address, request);
  final id = (started['id'] as num?)?.toInt();
  if (id == null) throw StateError('${started['error'] ?? 'The question could not be asked.'}');
  final until = DateTime.now().add(const Duration(seconds: 45));
  while (DateTime.now().isBefore(until)) {
    await Future<void>.delayed(const Duration(milliseconds: 80));
    final answer = core.filesAnswer(id);
    if (answer == null) continue;
    if (answer['ok'] != true) throw StateError('${answer['error'] ?? 'The computer said no.'}');
    return answer;
  }
  throw StateError('The computer did not answer in time.');
}

/// The user's own folders on a computer, asked once.
class RemotePlaces {
  const RemotePlaces(this.folders);

  /// "home", "desktop", "downloads", "documents": the ones it has.
  final Map<String, String> folders;

  String get home => folders['home'] ?? '~';

  /// Where things sent go when no folder is open: Downloads (his choice), else the home.
  String get downloads => folders['downloads'] ?? home;

  static final _known = <String, RemotePlaces>{};

  static Future<RemotePlaces> of(Core core, String address) async {
    final known = _known[address];
    if (known != null) return known;
    final answer = await askFiles(core, address, {'op': 'places'});
    final data = (answer['data'] as Map?) ?? const {};
    final p = RemotePlaces({for (final e in data.entries) '${e.key}': '${e.value}'});
    _known[address] = p;
    return p;
  }
}

/// One entry of a remote folder.
class RemoteEntry {
  const RemoteEntry(this.name, this.kind, this.size, this.modified, {this.hidden = false});

  final String name;

  /// "file", "dir", "link" or "other".
  final String kind;
  final int size;
  final int modified;

  /// Hidden there: a leading dot, or Windows' hidden or system mark (desktop.ini, the «My Music» links).
  final bool hidden;

  bool get isDir => kind == 'dir';
}

// --- transfers ------------------------------------------------------------------------------------------

/// How a transfer goes, as the core tells it.
class Transfer {
  Transfer(this.json, this.computer, this.address, this.speed);

  final Map<String, dynamic> json;

  /// The computer's name (the list's) and its address.
  final String computer;
  final String address;

  /// Bytes a second, of late.
  final double speed;

  int get id => (json['id'] as num).toInt();
  bool get sending => json['sending'] == true;
  String get phase => '${json['phase']}';
  bool get running => phase == 'preparing' || phase == 'moving';
  int get bytes => (json['bytes'] as num?)?.toInt() ?? 0;
  int get total => (json['total'] as num?)?.toInt() ?? 0;
  int get files => (json['files'] as num?)?.toInt() ?? 0;

  /// The things the owner chose (a file, or a whole folder); 0 from a core before 26/11/2026.
  int get items => (json['items'] as num?)?.toInt() ?? 0;
  int get done => (json['done'] as num?)?.toInt() ?? 0;
  String get current => '${json['current'] ?? ''}';
  List<String> get placed => [for (final p in (json['placed'] as List?) ?? const []) '$p'];
  int get failedCount => (json['failed_count'] as num?)?.toInt() ?? 0;
  List<Map<String, dynamic>> get failed => ((json['failed'] as List?) ?? const []).cast<Map<String, dynamic>>();
  String? get error => json['error'] as String?;
}

/// Every transfer of this app, read from the core while any is on its way.
class Transfers extends ChangeNotifier {
  Transfers(this.core) {
    _current = this;
  }

  final Core core;

  static Transfers? _current;
  static Transfers? get current => _current;

  List<Transfer> all = const [];
  final _computers = <int, (String, String)>{};
  final _samples = <int, (int, DateTime)>{};
  final _speeds = <int, double>{};
  final _temporaries = <int, List<Outgoing>>{};

  /// Android: a transfer taken into the app's cache (its folder), put into Downloads when it ends; then the
  /// names it took there.
  final _androidDirs = <int, String>{};
  final saved = <int, List<String>>{};
  Timer? _timer;

  List<Transfer> of(String address) => [for (final t in all) if (t.address == address) t];

  /// Send [items] to the folder [to] of the computer at [address]. Null when it started, else why not.
  Future<String?> send(String address, String computer, String to, List<Outgoing> items) async {
    final answer = core.filesSend(address, {'to': to, 'items': [for (final i in items) i.item]});
    final id = (answer['id'] as num?)?.toInt();
    // The core took the open files whatever it said; copies are ours to clear.
    final copies = [for (final i in items) if (i.temporary) i];
    if (id == null) {
      await letGo(copies);
      return '${answer['error'] ?? 'The files could not be sent.'}';
    }
    _computers[id] = (computer, address);
    if (copies.isNotEmpty) _temporaries[id] = copies;
    _follow();
    return null;
  }

  /// Take [items] ({"path", "kind", "size"}) from the computer at [address] into this device's Downloads.
  Future<String?> receive(String address, String computer, List<Map<String, dynamic>> items) async {
    var to = await _localDownloads();
    if (Platform.isAndroid) {
      // A folder of its own in the cache: into Downloads when it ends.
      to = '$to/${DateTime.now().microsecondsSinceEpoch}';
    }
    final answer = core.filesReceive(address, {'to': to, 'items': items});
    final id = (answer['id'] as num?)?.toInt();
    if (id == null) return '${answer['error'] ?? 'The files could not be taken.'}';
    _computers[id] = (computer, address);
    if (Platform.isAndroid) _androidDirs[id] = to;
    _follow();
    return null;
  }

  void cancel(int id) {
    core.filesCancel(id);
    _follow();
  }

  /// An ended transfer out of the list.
  void forget(int id) {
    core.filesForget(id);
    _computers.remove(id);
    saved.remove(id);
    _read();
  }

  /// Where it went: the file manager at it (Linux, Windows), the phone's Downloads (Android).
  Future<void> show(Transfer t) async {
    final at = t.placed.isEmpty ? null : t.placed.last;
    await _channel.invokeMethod('showFile', {'path': at ?? ''});
  }

  void _follow() {
    _read();
    _timer ??= Timer.periodic(const Duration(milliseconds: 300), (_) => _read());
  }

  void _read() {
    final now = DateTime.now();
    final list = <Transfer>[];
    for (final j in core.filesTransfers()) {
      final id = (j['id'] as num).toInt();
      final who = _computers[id];
      if (who == null) continue; // another part of the app's (none yet)
      final bytes = (j['bytes'] as num?)?.toInt() ?? 0;
      final before = _samples[id];
      if (before != null) {
        final dt = now.difference(before.$2).inMicroseconds / 1e6;
        if (dt > 0.2) {
          final rate = math.max(0, bytes - before.$1) / dt;
          // Smoothed: a network's bursts do not make the number jump.
          _speeds[id] = _speeds[id] == null ? rate : _speeds[id]! * 0.6 + rate * 0.4;
          _samples[id] = (bytes, now);
        }
      } else {
        _samples[id] = (bytes, now);
      }
      final t = Transfer(j, who.$1, who.$2, _speeds[id] ?? 0);
      if (!t.running) _ended(t);
      list.add(t);
    }
    all = list;
    if (!list.any((t) => t.running) && _androidDirs.isEmpty) {
      _timer?.cancel();
      _timer = null;
    }
    notifyListeners();
  }

  void _ended(Transfer t) {
    final copies = _temporaries.remove(t.id);
    if (copies != null) letGo(copies);
    final dir = _androidDirs.remove(t.id);
    if (dir != null) {
      _channel.invokeMethod<List<dynamic>>('saveDownloads', {'dir': dir}).then((names) {
        saved[t.id] = [for (final n in names ?? const []) '$n'];
        notifyListeners();
      });
    }
  }
}

/// One transfer, as a row: what, how far, how fast; Cancel, or Show and ✕.
class TransferTile extends StatelessWidget {
  const TransferTile({super.key, required this.transfer, required this.transfers, this.showComputer = false});

  final Transfer transfer;
  final Transfers transfers;
  final bool showComputer;

  @override
  Widget build(BuildContext context) {
    final t = transfer;
    final scheme = Theme.of(context).colorScheme;
    // One file: its name; one folder: its name and how many files are in it; several: how many (26/11/2026: the
    // tests showed «Taking 1 files», and «photo.jpg (2 files)» for two files chosen together).
    final String what;
    final items = t.items;
    if (t.files == 1) {
      what = t.placed.isNotEmpty ? baseName(t.placed.first) : (t.current.isNotEmpty ? baseName(t.current) : '1 file');
    } else if (t.files > 1 && items == 1) {
      what = t.placed.isNotEmpty ? '${baseName(t.placed.first)} (${t.files} files)' : '${t.files} files';
    } else if (t.files > 1 && items > 1 && items < t.files) {
      what = '$items items (${t.files} files)';
    } else if (t.files > 1) {
      what = '${t.files} files';
    } else {
      what = 'files';
    }
    final where = showComputer ? (t.sending ? ' to ${t.computer}' : ' from ${t.computer}') : '';
    final title = switch (t.phase) {
      'preparing' => t.sending ? 'Getting ready to send$where' : 'Getting ready to take$where',
      'moving' => '${t.sending ? 'Sending' : 'Taking'} $what$where',
      'done' => '${t.sending ? 'Sent' : 'Taken'} $what$where',
      'cancelled' => 'Cancelled$where',
      _ => 'Not ${t.sending ? 'sent' : 'taken'}$where',
    };
    final saved = transfers.saved[t.id];
    final detail = switch (t.phase) {
      'preparing' => 'Looking at the folders…',
      'moving' => [
          '${sizeText(t.bytes)} of ${sizeText(t.total)}',
          if (t.speed > 0) '${sizeText(t.speed)}/s',
          if (t.files > 1) 'file ${math.min(t.done + 1, t.files)} of ${t.files}',
        ].join(' · '),
      'done' => [
          sizeText(t.total),
          if (!t.sending && Platform.isAndroid) saved == null ? 'putting in Downloads…' : 'in Downloads',
          if (t.sending && t.placed.length == 1) 'as ${baseName(t.placed.first)}',
          if (t.failedCount > 0) '${t.failedCount} could not go: ${t.failed.isEmpty ? '' : t.failed.first['error']}',
        ].join(' · '),
      'cancelled' => 'Nothing half-way was kept',
      _ => t.error ?? (t.failed.isEmpty ? 'Something went wrong' : '${t.failed.first['name']}: ${t.failed.first['error']}'),
    };
    final value = t.phase == 'moving' && t.total > 0 ? (t.bytes / t.total).clamp(0.0, 1.0) : (t.running ? null : 1.0);
    final failed = t.phase == 'failed' || t.phase == 'cancelled';
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Row(children: [
        Icon(t.sending ? Icons.upload : Icons.download, color: failed ? scheme.error : scheme.primary),
        const SizedBox(width: 12),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(title, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 4),
            if (t.running || t.phase == 'done')
              LinearProgressIndicator(value: value, color: t.phase == 'done' ? scheme.primary : null),
            const SizedBox(height: 4),
            Text(detail, maxLines: 2, overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 12, color: failed ? scheme.error : scheme.onSurfaceVariant)),
          ]),
        ),
        const SizedBox(width: 4),
        if (t.running)
          TextButton(onPressed: () => transfers.cancel(t.id), child: const Text('Cancel'))
        else ...[
          if (t.phase == 'done' && !t.sending) TextButton(onPressed: () => transfers.show(t), child: const Text('Show')),
          IconButton(tooltip: 'Clear', onPressed: () => transfers.forget(t.id), icon: const Icon(Icons.close, size: 18)),
        ],
      ]),
    );
  }
}

// --- the Files panel ------------------------------------------------------------------------------------

/// A computer's files, beside its screen: its own folders, a folder's list, Download, and «Send files here».
class FilesPanel extends StatefulWidget {
  const FilesPanel({super.key, required this.core, required this.address, required this.title, this.path, required this.onPath});

  final Core core;
  final String address;
  final String title;

  /// The folder open last time (the panel keeps it while the connection lasts).
  final String? path;
  final ValueChanged<String> onPath;

  @override
  State<FilesPanel> createState() => _FilesPanelState();
}

class _FilesPanelState extends State<FilesPanel> {
  RemotePlaces? _places;
  String? _path;
  List<RemoteEntry> _entries = const [];
  bool _more = false;
  bool _loading = true;
  String? _error;
  bool _hidden = false;
  final _selected = <String>{};

  /// What is being sent to this computer: once one ends into the folder open here, the list shows it.
  final _going = <int>{};

  @override
  void initState() {
    super.initState();
    Transfers.current?.addListener(_onTransfers);
    _start();
  }

  @override
  void dispose() {
    Transfers.current?.removeListener(_onTransfers);
    super.dispose();
  }

  void _onTransfers() {
    final transfers = Transfers.current;
    final path = _path;
    if (transfers == null) return;
    String bare(String p) => p.length > 1 ? p.replaceAll(RegExp(r'[/\\]+$'), '') : p;
    var again = false;
    for (final t in transfers.of(widget.address)) {
      if (!t.sending) continue;
      if (t.running) {
        _going.add(t.id);
      } else if (_going.remove(t.id) && path != null) {
        again |= t.placed.any((p) => remoteParent(p) != null && bare(remoteParent(p)!) == bare(path));
      }
    }
    if (again && !_loading && mounted) _open(path!);
  }

  Future<void> _start() async {
    try {
      final p = await RemotePlaces.of(widget.core, widget.address);
      if (!mounted) return;
      setState(() => _places = p);
      await _open(widget.path ?? p.downloads);
    } catch (e) {
      if (mounted) _failed(e);
    }
  }

  void _failed(Object e) => setState(() {
        _loading = false;
        _error = '$e'.replaceFirst('Bad state: ', '');
      });

  Future<void> _open(String path) async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final answer = await askFiles(widget.core, widget.address, {'op': 'list', 'path': path});
      if (!mounted) return;
      final shown = '${answer['path'] ?? path}';
      setState(() {
        _path = shown;
        _entries = [
          for (final e in (answer['entries'] as List?) ?? const [])
            RemoteEntry('${e['name']}', '${e['kind']}', (e['size'] as num?)?.toInt() ?? 0, (e['modified'] as num?)?.toInt() ?? 0,
                hidden: e['hidden'] == true || '${e['name']}'.startsWith('.')),
        ];
        _more = answer['more'] == true;
        _selected.clear();
        _loading = false;
      });
      widget.onPath(shown);
    } catch (e) {
      if (mounted) _failed(e);
    }
  }

  void _say(String text) => ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(text)));

  Future<void> _sendHere() async {
    final path = _path;
    final t = Transfers.current;
    if (path == null || t == null) return;
    final chosen = await pickFiles();
    if (chosen.isEmpty) return;
    final why = await t.send(widget.address, widget.title, path, chosen);
    if (why != null) _say(why);
  }

  Future<void> _download() async {
    final path = _path;
    final t = Transfers.current;
    if (path == null || t == null || _selected.isEmpty) return;
    final items = [
      for (final e in _entries)
        if (_selected.contains(e.name)) {'path': remoteJoin(path, e.name), 'kind': e.isDir ? 'dir' : 'file', 'size': e.size},
    ];
    final why = await t.receive(widget.address, widget.title, items);
    if (why != null) {
      _say(why);
    } else {
      setState(() => _selected.clear());
    }
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final text = Theme.of(context).textTheme;
    final places = _places?.folders ?? const <String, String>{};
    final shown = [for (final e in _entries) if (_hidden || !e.hidden) e];
    final up = _path == null ? null : remoteParent(_path!);
    const labels = {'home': ('Home', Icons.home_outlined), 'desktop': ('Desktop', Icons.desktop_windows_outlined),
                    'downloads': ('Downloads', Icons.download_outlined), 'documents': ('Documents', Icons.description_outlined)};
    return SafeArea(
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 8, 4),
          child: Row(children: [
            Icon(Icons.folder_open, color: scheme.primary),
            const SizedBox(width: 10),
            Expanded(child: Text('Files on ${widget.title}', style: text.titleMedium, maxLines: 1, overflow: TextOverflow.ellipsis)),
            const HelpButton('files', section: 'taking-files'),
            IconButton(
              tooltip: _hidden ? 'Hide hidden files' : 'Show hidden files',
              onPressed: () => setState(() => _hidden = !_hidden),
              icon: Icon(_hidden ? Icons.visibility : Icons.visibility_off_outlined),
            ),
            IconButton(tooltip: 'Refresh', onPressed: _path == null ? null : () => _open(_path!), icon: const Icon(Icons.refresh)),
            // The panel is the page's end drawer: it closes, the page stays (28/11/2026, the Note 8: popping the
            // route took the user out of the computer, and the panel was open again the next time).
            IconButton(
              tooltip: 'Close',
              onPressed: () {
                final scaffold = Scaffold.maybeOf(context);
                scaffold != null && scaffold.isEndDrawerOpen ? scaffold.closeEndDrawer() : Navigator.of(context).maybePop();
              },
              icon: const Icon(Icons.close),
            ),
          ]),
        ),
        if (places.isNotEmpty)
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.symmetric(horizontal: 12),
            child: Row(children: [
              for (final key in labels.keys)
                if (places[key] != null)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: ChoiceChip(
                      avatar: Icon(labels[key]!.$2, size: 18),
                      label: Text(labels[key]!.$1),
                      selected: _path == places[key],
                      onSelected: (_) => _open(places[key]!),
                    ),
                  ),
            ]),
          ),
        Padding(
          padding: const EdgeInsets.fromLTRB(4, 4, 12, 0),
          child: Row(children: [
            IconButton(tooltip: 'Up', onPressed: up == null || _loading ? null : () => _open(up), icon: const Icon(Icons.arrow_upward)),
            Expanded(
              child: Tooltip(
                message: _path ?? '',
                // A long path shows its end (the folder you are in) and scrolls back to its start. (Right-to-left
                // text did it too, but moved the first «/» to the end: «home/user/Downloads/», the test 26/11/2026.)
                child: SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  reverse: true,
                  child: Text(_path ?? '', maxLines: 1, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
                ),
              ),
            ),
          ]),
        ),
        const Divider(height: 1),
        Expanded(
          child: _loading
              ? const Center(child: CircularProgressIndicator())
              : _error != null
                  ? Center(
                      child: Padding(
                        padding: const EdgeInsets.all(24),
                        child: Column(mainAxisSize: MainAxisSize.min, children: [
                          Icon(Icons.folder_off_outlined, color: scheme.error, size: 36),
                          const SizedBox(height: 12),
                          Text(_error!, textAlign: TextAlign.center),
                          const SizedBox(height: 12),
                          OutlinedButton(onPressed: _places == null ? _start : () => _open(_path ?? _places!.downloads), child: const Text('Try again')),
                        ]),
                      ),
                    )
                  : shown.isEmpty
                      ? Center(child: Text('Nothing here', style: TextStyle(color: scheme.onSurfaceVariant)))
                      : ListView.builder(
                          itemCount: shown.length + (_more ? 1 : 0),
                          itemBuilder: (context, i) {
                            if (i == shown.length) {
                              return const ListTile(dense: true, title: Text('… and more: the first 2000 are shown'));
                            }
                            final e = shown[i];
                            final picked = _selected.contains(e.name);
                            final selectable = e.isDir || e.kind == 'file';
                            void toggle() => setState(() => picked ? _selected.remove(e.name) : _selected.add(e.name));
                            return ListTile(
                              dense: true,
                              selected: picked,
                              leading: Icon(e.isDir ? Icons.folder : (e.kind == 'link' ? Icons.link : Icons.insert_drive_file_outlined),
                                  color: e.isDir ? scheme.primary : null),
                              title: Text(e.name, maxLines: 1, overflow: TextOverflow.ellipsis),
                              subtitle: Text([if (!e.isDir) sizeText(e.size), whenText(e.modified)].where((s) => s.isNotEmpty).join(' · ')),
                              trailing: selectable
                                  ? Checkbox(value: picked, onChanged: (_) => toggle())
                                  : null,
                              onTap: e.isDir && _path != null ? () => _open(remoteJoin(_path!, e.name)) : (selectable ? toggle : null),
                              onLongPress: selectable ? toggle : null,
                            );
                          },
                        ),
        ),
        const Divider(height: 1),
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 10, 12, 6),
          child: Row(children: [
            Expanded(
              child: FilledButton.icon(
                onPressed: _path == null ? null : _sendHere,
                icon: const Icon(Icons.upload_file),
                label: const Text('Send files here'),
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: FilledButton.tonalIcon(
                onPressed: _selected.isEmpty ? null : _download,
                icon: const Icon(Icons.download),
                label: Text(_selected.isEmpty ? 'Download' : 'Download (${_selected.length})'),
              ),
            ),
          ]),
        ),
        if (Transfers.current != null)
          ListenableBuilder(
            listenable: Transfers.current!,
            builder: (context, _) {
              final mine = Transfers.current!.of(widget.address);
              if (mine.isEmpty) return const SizedBox.shrink();
              return ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 220),
                child: ListView(
                  shrinkWrap: true,
                  padding: const EdgeInsets.fromLTRB(16, 0, 8, 8),
                  children: [for (final t in mine.reversed) TransferTile(transfer: t, transfers: Transfers.current!)],
                ),
              );
            },
          ),
      ]),
    );
  }
}

// --- Android: Share → Portlight -------------------------------------------------------------------------

/// Files shared from another app: which computer they go to (one with the agent's files, on now), then they go
/// to its Downloads, with their progress on the screen.
class SharedFiles {
  SharedFiles(this.core, this.tailnet, this.navigator) {
    if (!Platform.isAndroid) return;
    FileDrops.shared.stream.listen((_) => _take());
    // Shared before the app was running: once it is in the tailnet.
    tailnet.addListener(_onTailnet);
  }

  final Core core;
  final Tailnet tailnet;
  final GlobalKey<NavigatorState> navigator;
  bool _asking = false;
  bool _first = true;

  void _onTailnet() {
    if (!_first || !tailnet.running) return;
    _first = false;
    Future<void>.delayed(const Duration(milliseconds: 800), _take);
  }

  Future<void> _take() async {
    if (_asking) return;
    final items = await takeShared();
    if (items.isEmpty) return;
    _asking = true;
    try {
      await _ask(items);
    } finally {
      _asking = false;
    }
  }

  Future<void> _ask(List<Outgoing> items) async {
    final context = navigator.currentContext;
    if (context == null) {
      await letGo(items);
      return;
    }
    final total = items.fold<int>(0, (s, i) => s + i.size);
    final what = items.length == 1 ? items.first.name : '${items.length} files';
    final chosen = await showDialog<Computer>(
      context: context,
      builder: (context) => ListenableBuilder(
        listenable: tailnet,
        builder: (context, _) {
          final ready = [for (final c in tailnet.computers) if (c.online && c.features.contains('files')) c];
          return AlertDialog(
            title: Text('Send $what'),
            content: SizedBox(
              width: 360,
              child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text('${sizeText(total)} · to the Downloads folder of'),
                const SizedBox(height: 8),
                if (ready.isEmpty)
                  const Padding(padding: EdgeInsets.symmetric(vertical: 12), child: Text('No computer that takes files is on now.')),
                for (final c in ready)
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    leading: const Icon(Icons.computer),
                    title: Text(c.name),
                    subtitle: Text(c.system),
                    onTap: () => Navigator.pop(context, c),
                  ),
              ]),
            ),
            actions: [TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel'))],
          );
        },
      ),
    );
    if (chosen == null) {
      await letGo(items);
      return;
    }
    final transfers = Transfers.current;
    String? why;
    try {
      final places = await RemotePlaces.of(core, chosen.address);
      why = transfers == null ? 'Transfers are not ready.' : await transfers.send(chosen.address, chosen.name, places.downloads, items);
    } catch (e) {
      await letGo(items);
      why = '$e'.replaceFirst('Bad state: ', '');
    }
    final now = navigator.currentContext;
    if (now == null || !now.mounted) return;
    if (why != null) {
      ScaffoldMessenger.maybeOf(now)?.showSnackBar(SnackBar(content: Text(why)));
      return;
    }
    showModalBottomSheet<void>(
      context: now,
      showDragHandle: true,
      builder: (context) => ListenableBuilder(
        listenable: transfers!,
        builder: (context, _) {
          final mine = [for (final t in transfers.all) if (t.address == chosen.address) t];
          return SafeArea(
            child: ListView(
              shrinkWrap: true,
              padding: const EdgeInsets.fromLTRB(20, 0, 12, 16),
              children: [for (final t in mine.reversed) TransferTile(transfer: t, transfers: transfers, showComputer: true)],
            ),
          );
        },
      ),
    );
  }
}
