// Help (his words, 20/11/2026: «Βάλε στο πρόγραμμα και ένα help επάνω στην εφαρμογή, όπου θα φαίνονται οι
// οδηγίες. Θα έχει οδηγίες χρήσης»; his choice 27/11/2026: «A · Help + «?»»): the instructions inside the app,
// the same on Linux, Windows and Android, with no internet.
// - a page of its own next to Computers and Settings: the topics, and a search over them;
// - a «?» where a part of the app needs explaining (Settings, the Add windows, a computer's screen): its topic,
//   at once, in a window over what you were doing;
// - F1, except on a computer's screen once connected: there F1 is the computer's own key;
// - on a phone, a card of the touch gestures at the first connection (view.dart).
//
// The topics are Markdown files in help/ (assets), drawn by the small renderer here: "## " headings, paragraphs,
// "- " lists (two spaces a level), "1. " lists, "> " notes, **bold**, `keys`, [links](topic#heading) and :icons:,
// the app's own, as on its buttons. A [link](https://…) opens the browser; alone in its paragraph it is a button.
// No pictures: they would age, and could show something private.

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'claude.dart' show claudeColor;
import 'links.dart';
import 'theme.dart';

/// One topic of the help.
class HelpTopic {
  const HelpTopic(this.id, this.title, this.icon, this.about);

  final String id;
  final String title;
  final IconData icon;

  /// One line under its title in the list.
  final String about;

  String get asset => 'help/$id.md';
}

/// The topics, in the order they are read.
const helpTopics = <HelpTopic>[
  HelpTopic('getting-started', 'Getting started', Icons.flag_outlined, 'Your tailnet, signing in, the list of computers'),
  HelpTopic('add-a-computer', 'Add a computer', Icons.add_to_queue, 'The Portlight agent on Linux and Windows'),
  HelpTopic('without-the-agent', 'Computers without the agent', Icons.dns_outlined,
      'Proxmox, Remote Desktop, VNC, Wake-on-LAN, an address'),
  HelpTopic('connected', 'On a computer\'s screen', Icons.desktop_windows_outlined,
      'The buttons, screens, full screen, computers open at once'),
  HelpTopic('touch', 'Touch', Icons.touch_app_outlined, 'Your fingers as the mouse, on a phone or a tablet'),
  HelpTopic('keys-and-shortcuts', 'Keys and shortcuts', Icons.keyboard_outlined,
      'The keyboard, special keys, shortcuts of your own'),
  HelpTopic('sound', 'Sound and microphone', Icons.volume_up_outlined, 'Hearing the computer, and letting it hear you'),
  HelpTopic('files', 'Files', Icons.folder_open, 'Sending files to a computer, and taking them from it'),
  HelpTopic('recording', 'Recording', Icons.fiber_manual_record_outlined, 'A video of a computer\'s screen'),
  HelpTopic('claude', 'Claude', Icons.auto_awesome, 'Claude on your computers, with your say'),
  HelpTopic('sync-and-updates', 'Sync and updates', Icons.sync, 'Your devices together, and new versions'),
  HelpTopic('problems', 'When something goes wrong', Icons.build_outlined, 'No computer, no picture, slow, signed out'),
];

HelpTopic? helpTopic(String id) => helpTopics.where((t) => t.id == id).firstOrNull;

/// The icons the texts may show, by the names they use (`:name:`): the ones on the app's buttons.
const helpIcons = <String, IconData>{
  'help': Icons.help_outline,
  'computers': Icons.computer_outlined,
  'settings': Icons.settings_outlined,
  'refresh': Icons.refresh,
  'sign_in': Icons.open_in_new,
  'sign_out': Icons.logout,
  'connect': Icons.login,
  'show': Icons.tab,
  'console': Icons.terminal,
  'start': Icons.play_arrow,
  'wake': Icons.alarm_on,
  'more': Icons.more_vert,
  'shut_down': Icons.power_settings_new,
  'restart': Icons.restart_alt,
  'stop': Icons.stop_circle_outlined,
  'forget': Icons.link_off,
  'add': Icons.add,
  'direct': Icons.bolt,
  'relay': Icons.cloud_outlined,
  'back': Icons.arrow_back,
  'close': Icons.close,
  'sound': Icons.volume_up,
  'muted': Icons.volume_off,
  'mic': Icons.mic,
  'mic_off': Icons.mic_off,
  'keyboard': Icons.keyboard,
  'keyboard_hide': Icons.keyboard_hide,
  'touchpad': Icons.mouse,
  'touch': Icons.touch_app,
  'ctrl_alt_del': Icons.keyboard_command_key,
  'send_files': Icons.upload_file,
  'files': Icons.folder_open,
  'up': Icons.arrow_upward,
  'hidden': Icons.visibility_off_outlined, // «Show hidden files», as the Files panel draws it
  'download': Icons.download,
  'record': Icons.fiber_manual_record_outlined,
  'stop_record': Icons.stop_circle_outlined,
  'fullscreen': Icons.fullscreen,
  'fullscreen_exit': Icons.fullscreen_exit,
  'all_screens': Icons.grid_view,
  'tabs': Icons.tab,
  'round': Icons.tune,
  'pin': Icons.push_pin,
  'unpinned': Icons.push_pin_outlined,
  'edit': Icons.edit_outlined,
  'remove': Icons.delete_outline,
  'sync': Icons.sync,
  'update': Icons.system_update,
  'claude': Icons.auto_awesome,
};

/// The icons drawn in their own colour, as the app draws them (Claude's, a recording's stop, a microphone on).
Color? _iconColour(String name) => switch (name) {
      'claude' => claudeColor,
      'stop_record' || 'mic' => Colors.redAccent,
      _ => null,
    };

// --- the texts: Markdown, a small part of it ----------------------------------------------------------------

enum HelpSpan { text, code, icon, link }

/// A piece of a line: words (bold or not), a key or a command, an icon, or a link to a topic or a web page.
class HelpInline {
  const HelpInline(this.kind, this.text, {this.bold = false, this.target});

  final HelpSpan kind;

  /// The words, the code, the icon's name, or the link's words.
  final String text;
  final bool bold;

  /// A link's topic, and its heading after a #: "files#taking-files"; or a web page, "https://…".
  final String? target;

  /// A link that opens the browser, not a topic.
  bool get toWeb => kind == HelpSpan.link && (target ?? '').startsWith('https://');

  @override
  String toString() => '$kind(${bold ? '**' : ''}$text${target == null ? '' : ' → $target'})';
}

enum HelpBlockKind { heading, paragraph, bullet, numbered, note }

/// A heading, a paragraph, one item of a list, or a note.
class HelpBlock {
  const HelpBlock(this.kind, this.source, {this.depth = 0, this.number = 0});

  final HelpBlockKind kind;

  /// Its text with the inline marks still in it.
  final String source;

  /// A list item's level: 0, 1…
  final int depth;

  /// A numbered item's number.
  final int number;

  List<HelpInline> get inlines => parseHelpInline(source);

  /// A paragraph that is one link to a web page, and nothing else: it is drawn as a button.
  HelpInline? get button {
    if (kind != HelpBlockKind.paragraph) return null;
    final pieces = inlines;
    return pieces.length == 1 && pieces.single.toWeb ? pieces.single : null;
  }

  /// A heading's name in links: "Remote Desktop and VNC" → remote-desktop-and-vnc.
  String get anchor => helpAnchor(source);
}

final _bullet = RegExp(r'^( *)[-*] (.*)$');
final _numbered = RegExp(r'^( *)(\d+)\. (.*)$');
final _iconMark = RegExp(r':([a-z][a-z0-9_]*):');
final _linkMark = RegExp(r'\[([^\]]+)\]\((https://[^)\s]+|[a-z0-9#-]*)\)');

/// The blocks of a topic's text.
List<HelpBlock> parseHelp(String source) {
  final blocks = <HelpBlock>[];
  HelpBlockKind? kind;
  var depth = 0, number = 0;
  final words = <String>[];
  void close() {
    final k = kind;
    if (k != null && words.isNotEmpty) blocks.add(HelpBlock(k, words.join(' '), depth: depth, number: number));
    kind = null;
    words.clear();
  }

  for (final raw in source.split('\n')) {
    final line = raw.trimRight();
    if (line.trim().isEmpty) {
      close();
      continue;
    }
    if (line.startsWith('## ')) {
      close();
      blocks.add(HelpBlock(HelpBlockKind.heading, line.substring(3).trim()));
      continue;
    }
    final bullet = _bullet.firstMatch(line);
    if (bullet != null) {
      close();
      (kind, depth, number) = (HelpBlockKind.bullet, bullet[1]!.length ~/ 2, 0);
      words.add(bullet[2]!.trim());
      continue;
    }
    final numbered = _numbered.firstMatch(line);
    if (numbered != null) {
      close();
      (kind, depth, number) = (HelpBlockKind.numbered, numbered[1]!.length ~/ 2, int.parse(numbered[2]!));
      words.add(numbered[3]!.trim());
      continue;
    }
    if (line.startsWith('>')) {
      if (kind != HelpBlockKind.note) {
        close();
        (kind, depth, number) = (HelpBlockKind.note, 0, 0);
      }
      final rest = line.substring(1).trim();
      if (rest.isNotEmpty) words.add(rest);
      continue;
    }
    // A line that goes on: the list item above when indented, else a paragraph.
    final item = kind == HelpBlockKind.bullet || kind == HelpBlockKind.numbered;
    if (!(item && line.startsWith(' ')) && kind != HelpBlockKind.paragraph) {
      close();
      (kind, depth, number) = (HelpBlockKind.paragraph, 0, 0);
    }
    words.add(line.trim());
  }
  close();
  return blocks;
}

/// The pieces of one block's text.
List<HelpInline> parseHelpInline(String s) {
  final out = <HelpInline>[];
  var bold = false;
  final words = StringBuffer();
  void flush() {
    if (words.isEmpty) return;
    out.add(HelpInline(HelpSpan.text, words.toString(), bold: bold));
    words.clear();
  }

  var i = 0;
  while (i < s.length) {
    if (s.startsWith('**', i)) {
      flush();
      bold = !bold;
      i += 2;
      continue;
    }
    if (s[i] == '`') {
      final end = s.indexOf('`', i + 1);
      if (end > i + 1) {
        flush();
        out.add(HelpInline(HelpSpan.code, s.substring(i + 1, end)));
        i = end + 1;
        continue;
      }
    }
    if (s[i] == ':') {
      final m = _iconMark.matchAsPrefix(s, i);
      if (m != null) {
        flush();
        out.add(HelpInline(HelpSpan.icon, m[1]!));
        i = m.end;
        continue;
      }
    }
    if (s[i] == '[') {
      final m = _linkMark.matchAsPrefix(s, i);
      if (m != null) {
        flush();
        out.add(HelpInline(HelpSpan.link, m[1]!, bold: bold, target: m[2]!));
        i = m.end;
        continue;
      }
    }
    words.write(s[i]);
    i++;
  }
  flush();
  return out;
}

/// A heading's name in links: its words, small, joined by dashes.
String helpAnchor(String heading) => helpPlain(heading)
    .toLowerCase()
    .replaceAll(RegExp(r'[^a-z0-9]+'), '-')
    .replaceAll(RegExp(r'^-+|-+$'), '');

/// A text without its marks, for the search and the lines under the results.
String helpPlain(String source) => source
    // A heading ends as a sentence does, so it does not run into the words after it.
    .replaceAllMapped(RegExp(r'^\s*## (.*?)\s*$', multiLine: true), (m) => RegExp(r'[.:!?]$').hasMatch(m[1]!) ? m[1]! : '${m[1]}.')
    .replaceAllMapped(_linkMark, (m) => m[1]!)
    .replaceAll(_iconMark, '')
    .replaceAll(RegExp(r'^\s*(## |[-*] |\d+\. |> ?)', multiLine: true), '')
    .replaceAll(RegExp(r'[*`]'), '')
    .replaceAll(RegExp(r'\s+'), ' ')
    .trim();

/// "files#taking-files" → ("files", "taking-files").
(String, String?) splitHelpTarget(String target) {
  final i = target.indexOf('#');
  return i < 0 ? (target, null) : (target.substring(0, i), target.substring(i + 1));
}

/// The words looked for: each must be in the topic (its title or its text), in any case.
bool helpMatches(String query, HelpTopic topic, String plain) {
  final words = query.toLowerCase().split(RegExp(r'\s+')).where((w) => w.isNotEmpty);
  final where = '${topic.title} ${topic.about} $plain'.toLowerCase();
  return words.every(where.contains);
}

/// The words around the first word looked for, for the line under a result.
String? helpSnippet(String query, String plain) {
  final first = query.toLowerCase().split(RegExp(r'\s+')).where((w) => w.isNotEmpty).firstOrNull;
  if (first == null) return null;
  final at = plain.toLowerCase().indexOf(first);
  if (at < 0) return null;
  final from = plain.lastIndexOf(' ', at > 40 ? at - 40 : 0);
  final start = at <= 40 ? 0 : (from < 0 ? at - 40 : from + 1);
  final end = (at + 80).clamp(0, plain.length);
  return '${start > 0 ? '…' : ''}${plain.substring(start, end).trim()}${end < plain.length ? '…' : ''}';
}

/// The topics' texts, read from the app once.
class HelpLibrary {
  static final _texts = <String, String>{};

  static Future<String> text(HelpTopic t) async => _texts[t.id] ??= await rootBundle.loadString(t.asset);

  static String? loaded(HelpTopic t) => _texts[t.id];

  static Future<void> loadAll() => Future.wait([for (final t in helpTopics) text(t)]);
}

// --- opening it --------------------------------------------------------------------------------------------

/// F1 (the app's shortcuts): the help of where you are.
class HelpIntent extends Intent {
  const HelpIntent();
}

class Help {
  /// What F1 opens when nothing nearer says (the home page sets it: the list, Settings, a computer's screen).
  static void Function()? f1;

  /// A help window is open: F1 does not open a second one over it.
  static bool open = false;

  static final shortcuts = <ShortcutActivator, Intent>{
    ...WidgetsApp.defaultShortcuts,
    const SingleActivator(LogicalKeyboardKey.f1): const HelpIntent(),
  };

  static final actions = <Type, Action<Intent>>{
    ...WidgetsApp.defaultActions,
    HelpIntent: CallbackAction<HelpIntent>(onInvoke: (_) {
      if (!open) f1?.call();
      return null;
    }),
  };
}

/// A phone (not a tablet): the help fills the screen.
bool _phone(BuildContext context) => Platform.isAndroid && MediaQuery.sizeOf(context).shortestSide < 600;

/// A topic in a window over what is open (its heading [section] in view); '' opens the list of topics.
Future<void> showHelp(BuildContext context, String id, {String? section}) async {
  if (Help.open) return;
  Help.open = true;
  try {
    final full = _phone(context);
    // Full screen it reaches under the phone's status bar (its own SafeArea keeps the words clear of it): with
    // the dialog's SafeArea that strip stayed dimmed grey (the S22 test, 27/11/2026).
    await showDialog<void>(
        context: context, useSafeArea: !full, builder: (_) => _HelpWindow(start: (id, section), full: full));
  } finally {
    Help.open = false;
  }
}

/// A small «?» that opens a topic.
class HelpButton extends StatelessWidget {
  const HelpButton(this.topic, {super.key, this.section});

  final String topic;
  final String? section;

  @override
  Widget build(BuildContext context) {
    return IconButton(
      tooltip: 'Help: ${helpTopic(topic)?.title ?? 'Portlight'}',
      visualDensity: VisualDensity.compact,
      iconSize: 20,
      onPressed: () => showHelp(context, topic, section: section),
      icon: Icon(Icons.help_outline, color: Theme.of(context).colorScheme.onSurfaceVariant),
    );
  }
}

/// F1 inside a window (a dialog of its own): that window's topic.
class HelpScope extends StatelessWidget {
  const HelpScope({super.key, required this.topic, this.section, required this.child});

  final String topic;
  final String? section;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Actions(
      actions: {
        HelpIntent: CallbackAction<HelpIntent>(onInvoke: (_) {
          showHelp(context, topic, section: section);
          return null;
        }),
      },
      child: child,
    );
  }
}

/// The help in a window: a topic, its links one after another (back goes back), or the list of all.
class _HelpWindow extends StatefulWidget {
  const _HelpWindow({required this.start, required this.full});

  final (String, String?) start;
  final bool full;

  @override
  State<_HelpWindow> createState() => _HelpWindowState();
}

class _HelpWindowState extends State<_HelpWindow> {
  late final List<(String, String?)> _seen = [widget.start];

  void _go(String target) => setState(() => _seen.add(splitHelpTarget(target)));

  void _back() {
    if (_seen.length > 1) setState(_seen.removeLast);
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final (id, section) = _seen.last;
    final topic = helpTopic(id);
    final header = Padding(
      padding: const EdgeInsets.fromLTRB(8, 8, 8, 4),
      child: Row(children: [
        if (_seen.length > 1)
          IconButton(tooltip: 'Back', onPressed: _back, icon: const Icon(Icons.arrow_back))
        else
          const SizedBox(width: 8),
        const SizedBox(width: 4),
        if (topic != null) ...[Icon(topic.icon, size: 22), const SizedBox(width: 10)],
        // A phone: one line, as before. A window: as many as its width needs (a narrow one, ΓΝΩΣΤΑ-BUG 142:
        // «Compu…» in 400 px).
        Expanded(
          child: Text(topic?.title ?? 'Help',
              style: text.titleLarge,
              maxLines: widget.full ? 1 : null,
              overflow: widget.full ? TextOverflow.ellipsis : null),
        ),
        if (topic != null)
          IconButton(tooltip: 'All topics', onPressed: () => _go(''), icon: const Icon(Icons.list)),
        IconButton(tooltip: 'Close', onPressed: () => Navigator.of(context).pop(), icon: const Icon(Icons.close)),
      ]),
    );
    final body = topic == null
        ? HelpTopicList(onOpen: (t) => _go(t.id), padding: const EdgeInsets.fromLTRB(12, 4, 12, 16))
        : HelpArticle(
            key: ValueKey('${_seen.length} $id#$section'),
            topic: topic,
            section: section,
            onLink: _go,
            padding: EdgeInsets.fromLTRB(24, 8, 24, widget.full ? 32 : 24),
          );
    // Android's Back steps back through the topics seen; on a computer Escape closes the help (the test on
    // Linux, 27/11/2026: it stepped back, and F1 then found the help still open), and ← steps back.
    final content = PopScope(
      canPop: !Platform.isAndroid || _seen.length <= 1,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _back();
      },
      child: SafeArea(
        child: Column(children: [header, const Divider(height: 1), Expanded(child: body)]),
      ),
    );
    if (widget.full) return Dialog.fullscreen(child: content);
    final size = MediaQuery.sizeOf(context);
    return Dialog(
      clipBehavior: Clip.antiAlias,
      child: SizedBox(
        width: (size.width - 48).clamp(280.0, 760.0),
        height: (size.height * 0.85).clamp(240.0, 900.0),
        child: content,
      ),
    );
  }
}

// --- the Help page -----------------------------------------------------------------------------------------

/// The Help page, next to Computers and Settings: the topics and a search; wide, a topic beside the list.
class HelpPage extends StatefulWidget {
  const HelpPage({super.key, required this.padding});

  final EdgeInsets padding;

  /// F1 on this page: the search.
  static final search = FocusNode(debugLabel: 'help search');

  @override
  State<HelpPage> createState() => _HelpPageState();
}

class _HelpPageState extends State<HelpPage> {
  final _query = TextEditingController();
  (String, String?) _shown = (helpTopics.first.id, null);
  int _turn = 0; // a new article each time one is opened (its place in view again)

  @override
  void initState() {
    super.initState();
    _query.addListener(() => setState(() {}));
    HelpLibrary.loadAll().then((_) {
      if (mounted) setState(() {});
    });
  }

  @override
  void dispose() {
    _query.dispose();
    super.dispose();
  }

  void _show(String target) => setState(() {
        _shown = splitHelpTarget(target);
        _turn++;
      });

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return LayoutBuilder(builder: (context, room) {
      final wide = room.maxWidth >= 760;
      final list = Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text('Help', style: text.headlineMedium?.copyWith(fontWeight: FontWeight.w700)),
        const SizedBox(height: 4),
        Text('How Portlight works, step by step.', style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant)),
        const SizedBox(height: 16),
        TextField(
          controller: _query,
          focusNode: HelpPage.search,
          decoration: InputDecoration(
            hintText: 'Search the help',
            prefixIcon: const Icon(Icons.search),
            suffixIcon: _query.text.isEmpty
                ? null
                : IconButton(tooltip: 'Clear', onPressed: _query.clear, icon: const Icon(Icons.close)),
            border: const OutlineInputBorder(),
            isDense: true,
          ),
        ),
        const SizedBox(height: 8),
        Expanded(
          child: HelpTopicList(
            query: _query.text,
            selected: wide ? _shown.$1 : null,
            onOpen: (t) => wide ? _show(t.id) : showHelp(context, t.id),
          ),
        ),
      ]);
      if (!wide) return Padding(padding: widget.padding, child: list);
      final (id, section) = _shown;
      final topic = helpTopic(id) ?? helpTopics.first;
      return Padding(
        padding: widget.padding.copyWith(right: 0),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          SizedBox(width: 300, child: list),
          const SizedBox(width: 16),
          const VerticalDivider(width: 1),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(28, 4, 24, 0),
                child: Row(children: [
                  Icon(topic.icon, size: 26, color: scheme.primary),
                  const SizedBox(width: 12),
                  Expanded(child: Text(topic.title, style: text.headlineSmall)),
                ]),
              ),
              Expanded(
                child: HelpArticle(
                  key: ValueKey('$_turn $id#$section'),
                  topic: topic,
                  section: section,
                  onLink: _show,
                  padding: EdgeInsets.fromLTRB(28, 12, 24, widget.padding.bottom),
                ),
              ),
            ]),
          ),
        ]),
      );
    });
  }
}

/// The topics (those the search finds), each with its line.
class HelpTopicList extends StatefulWidget {
  const HelpTopicList({super.key, this.query = '', this.selected, required this.onOpen, this.padding = EdgeInsets.zero});

  final String query;
  final String? selected;
  final ValueChanged<HelpTopic> onOpen;
  final EdgeInsets padding;

  @override
  State<HelpTopicList> createState() => _HelpTopicListState();
}

class _HelpTopicListState extends State<HelpTopicList> {
  @override
  void initState() {
    super.initState();
    HelpLibrary.loadAll().then((_) {
      if (mounted) setState(() {});
    });
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final query = widget.query.trim();
    final found = <(HelpTopic, String?)>[];
    for (final t in helpTopics) {
      final source = HelpLibrary.loaded(t);
      final plain = source == null ? '' : helpPlain(source);
      if (query.isEmpty) {
        found.add((t, null));
      } else if (helpMatches(query, t, plain)) {
        found.add((t, helpSnippet(query, plain)));
      }
    }
    if (found.isEmpty) {
      return Padding(
        padding: const EdgeInsets.all(16),
        child: Text('Nothing about “$query”. Try other words.', style: TextStyle(color: scheme.onSurfaceVariant)),
      );
    }
    return ListView(padding: widget.padding, children: [
      for (final (t, snippet) in found)
        ListTile(
          leading: Icon(t.icon, color: scheme.primary),
          title: Text(t.title),
          // A topic's own line whole (in a narrow window it takes three); a search's piece of the text cut at two.
          subtitle: snippet == null ? Text(t.about) : Text(snippet, maxLines: 2, overflow: TextOverflow.ellipsis),
          selected: t.id == widget.selected,
          selectedTileColor: scheme.secondaryContainer.withValues(alpha: 0.5),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
          onTap: () => widget.onOpen(t),
        ),
    ]);
  }
}

// --- one topic, drawn --------------------------------------------------------------------------------------

/// A topic's text, scrolled to its heading [section] when one is given.
class HelpArticle extends StatefulWidget {
  const HelpArticle({super.key, required this.topic, this.section, required this.onLink, this.padding = EdgeInsets.zero});

  final HelpTopic topic;
  final String? section;
  final ValueChanged<String> onLink;
  final EdgeInsets padding;

  @override
  State<HelpArticle> createState() => _HelpArticleState();
}

class _HelpArticleState extends State<HelpArticle> {
  List<HelpBlock>? _blocks;
  String? _error;
  final _headings = <String, GlobalKey>{};

  @override
  void initState() {
    super.initState();
    final have = HelpLibrary.loaded(widget.topic);
    if (have != null) {
      _blocks = parseHelp(have);
      _toSection();
    } else {
      HelpLibrary.text(widget.topic).then((s) {
        if (!mounted) return;
        setState(() => _blocks = parseHelp(s));
        _toSection();
      }, onError: (Object e) {
        if (mounted) setState(() => _error = '$e');
      });
    }
  }

  /// Once drawn: its heading at the top.
  void _toSection() {
    final section = widget.section;
    if (section == null || section.isEmpty) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      final at = _headings[section]?.currentContext;
      if (at != null && at.mounted) Scrollable.ensureVisible(at, alignment: 0.0);
    });
  }

  @override
  Widget build(BuildContext context) {
    final blocks = _blocks;
    if (_error != null) return Center(child: Text('This topic could not be read: $_error'));
    if (blocks == null) return const Center(child: CircularProgressIndicator());
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final body = text.bodyLarge?.copyWith(height: 1.45);
    final children = <Widget>[];
    for (final (i, b) in blocks.indexed) {
      final line = Text.rich(TextSpan(children: _spans(context, b.inlines, body!)), style: body);
      switch (b.kind) {
        case HelpBlockKind.heading:
          final key = _headings.putIfAbsent(b.anchor, GlobalKey.new);
          children.add(Padding(
            key: key,
            padding: EdgeInsets.only(top: i == 0 ? 4 : 26, bottom: 6),
            child: Text.rich(TextSpan(children: _spans(context, b.inlines, text.titleMedium!)),
                style: text.titleMedium?.copyWith(fontWeight: FontWeight.w700, color: scheme.primary)),
          ));
        case HelpBlockKind.paragraph:
          final button = b.button;
          children.add(button == null
              ? Padding(padding: const EdgeInsets.symmetric(vertical: 6), child: line)
              // A button's words are not text to select.
              : Padding(
                  padding: const EdgeInsets.symmetric(vertical: 10),
                  child: SelectionContainer.disabled(child: PageButton(label: button.text, url: button.target!)),
                ));
        case HelpBlockKind.bullet || HelpBlockKind.numbered:
          final mark = b.kind == HelpBlockKind.bullet ? (b.depth == 0 ? '•' : '◦') : '${b.number}.';
          children.add(Padding(
            padding: EdgeInsets.only(left: 4.0 + 22.0 * b.depth, top: 3, bottom: 3),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              SizedBox(
                width: b.kind == HelpBlockKind.bullet ? 18 : 24,
                child: Text(mark, style: body.copyWith(color: scheme.primary, fontWeight: FontWeight.w700)),
              ),
              Expanded(child: line),
            ]),
          ));
        case HelpBlockKind.note:
          children.add(Container(
            margin: const EdgeInsets.symmetric(vertical: 10),
            padding: const EdgeInsets.fromLTRB(14, 12, 16, 12),
            decoration: BoxDecoration(
              color: scheme.secondaryContainer.withValues(alpha: 0.6),
              borderRadius: BorderRadius.circular(12),
            ),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Padding(
                padding: const EdgeInsets.only(top: 3, right: 10),
                child: Icon(Icons.lightbulb_outline, size: 20, color: scheme.onSecondaryContainer),
              ),
              Expanded(child: line),
            ]),
          ));
      }
    }
    return SelectionArea(
      child: SingleChildScrollView(
        padding: widget.padding,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 720),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: children),
        ),
      ),
    );
  }

  List<InlineSpan> _spans(BuildContext context, List<HelpInline> pieces, TextStyle style) {
    final scheme = Theme.of(context).colorScheme;
    final size = style.fontSize ?? 16;
    return [
      for (final p in pieces)
        switch (p.kind) {
          HelpSpan.text => TextSpan(text: p.text, style: p.bold ? const TextStyle(fontWeight: FontWeight.w700) : null),
          HelpSpan.code => TextSpan(
              text: ' ${p.text} ',
              style: TextStyle(
                // Windows has no font called «monospace» (the test on VM 304, 27/11/2026: Segoe UI): its own then.
                fontFamily: 'monospace',
                fontFamilyFallback: monoFallback,
                fontSize: size * 0.92,
                backgroundColor: scheme.surfaceContainerHighest,
                color: scheme.onSurface,
              ),
            ),
          HelpSpan.icon => helpIcons[p.text] == null
              ? TextSpan(text: ':${p.text}:')
              : WidgetSpan(
                  alignment: PlaceholderAlignment.middle,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 2),
                    child: Icon(helpIcons[p.text], size: size * 1.25, color: _iconColour(p.text) ?? scheme.primary,
                        semanticLabel: p.text.replaceAll('_', ' ')),
                  ),
                ),
          HelpSpan.link => WidgetSpan(
              alignment: PlaceholderAlignment.baseline,
              baseline: TextBaseline.alphabetic,
              child: MouseRegion(
                cursor: SystemMouseCursors.click,
                child: GestureDetector(
                  onTap: () => p.toWeb ? openPage(context, p.target!) : widget.onLink(p.target ?? ''),
                  child: Text(
                    p.text,
                    style: style.copyWith(
                      color: scheme.primary,
                      fontWeight: p.bold ? FontWeight.w700 : FontWeight.w600,
                      decoration: TextDecoration.underline,
                      decorationColor: scheme.primary.withValues(alpha: 0.5),
                    ),
                  ),
                ),
              ),
            ),
        },
    ];
  }
}

/// On a phone, at the first connection: the gestures of the way the fingers work now, once («Got it»).
class TouchTipCard extends StatelessWidget {
  const TouchTipCard({super.key, required this.touchpad, required this.onDone});

  final bool touchpad;
  final VoidCallback onDone;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final rows = touchpad
        ? const [
            (Icons.swipe, 'Move a finger', 'the pointer moves'),
            (Icons.touch_app, 'Tap', 'click (two taps: double-click)'),
            (Icons.back_hand_outlined, 'Touch, hold, then move', 'drag'),
            (Icons.looks_two_outlined, 'Tap with two fingers', 'right-click'),
            (Icons.unfold_more, 'Slide two fingers', 'scroll'),
            (Icons.pinch, 'Pinch', 'zoom in and out'),
          ]
        : const [
            (Icons.touch_app, 'Tap', 'click there'),
            (Icons.swipe, 'Touch and move', 'drag'),
            (Icons.back_hand_outlined, 'Touch and hold', 'right-click there'),
            (Icons.looks_two_outlined, 'Tap with two fingers', 'right-click'),
            (Icons.unfold_more, 'Slide two fingers', 'scroll'),
            (Icons.pinch, 'Pinch', 'zoom in and out'),
          ];
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 420),
      child: Card(
        elevation: 6,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(18, 16, 18, 8),
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Row(children: [
              Icon(touchpad ? Icons.mouse : Icons.touch_app, color: scheme.primary),
              const SizedBox(width: 10),
              Expanded(child: Text(touchpad ? 'Your finger is a touchpad' : 'Direct touch', style: text.titleMedium)),
            ]),
            const SizedBox(height: 10),
            for (final (icon, what, does) in rows)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 3),
                child: Row(children: [
                  Icon(icon, size: 20, color: scheme.onSurfaceVariant),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text.rich(TextSpan(children: [
                      TextSpan(text: what, style: const TextStyle(fontWeight: FontWeight.w600)),
                      TextSpan(text: ': $does'),
                    ])),
                  ),
                ]),
              ),
            const SizedBox(height: 8),
            Text(
              touchpad
                  ? 'For clicks right where you touch, choose direct touch among the buttons.'
                  : 'For a pointer you move like a touchpad, choose the touchpad among the buttons.',
              style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
            ),
            const SizedBox(height: 4),
            // Side by side, or one over the other where they do not fit (a narrow phone, large text).
            OverflowBar(alignment: MainAxisAlignment.end, spacing: 8, overflowAlignment: OverflowBarAlignment.end, children: [
              TextButton(
                onPressed: () {
                  // The window first: the card goes with onDone, and its context with it.
                  showHelp(context, 'touch');
                  onDone();
                },
                child: const Text('More in Help'),
              ),
              FilledButton(onPressed: onDone, child: const Text('Got it')),
            ]),
          ]),
        ),
      ),
    );
  }
}
