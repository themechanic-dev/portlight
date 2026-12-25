// Portlight — remote desktop for every computer in your tailnet.

import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'bridge.dart';
import 'claude.dart';
import 'files.dart';
import 'help.dart';
import 'links.dart';
import 'native.dart';
import 'places.dart';
import 'recordings.dart';
import 'shortcuts.dart';
import 'tailnet.dart';
import 'sync.dart';
import 'tabs.dart';
import 'thumbnails.dart';
import 'update.dart';
import 'theme.dart';
import 'view.dart';

/// How often the app draws, for the log (26/11/2026: in VMs it drew all the time, also with nothing changing).
/// PORTLIGHT_LOG_FRAMES=1: the frames drawn in each 5 seconds. PORTLIGHT_FRAME_STACKS=1, debug builds: who
/// asked for each frame.
void _frameDiagnostics() {
  final env = Platform.environment;
  if (kDebugMode && env['PORTLIGHT_FRAME_STACKS'] == '1') debugPrintScheduleFrameStacks = true;
  if (env['PORTLIGHT_LOG_FRAMES'] != '1') return;
  var frames = 0;
  SchedulerBinding.instance.addTimingsCallback((timings) => frames += timings.length);
  Timer.periodic(const Duration(seconds: 5), (_) {
    logLine('[frames] $frames in 5 s');
    frames = 0;
  });
}

Future<void> main(List<String> args) async {
  // The Windows uninstaller's question (30/11/2026): `portlight --sign-out` leaves the tailnet and ends, before
  // anything is drawn, so no window shows.
  if (args.contains('--sign-out')) exit(await Tailnet.signOutWithoutWindow(Native.load().core));
  WidgetsFlutterBinding.ensureInitialized();
  _frameDiagnostics();
  await Places.init();
  final native = Native.load(log: true);
  final tailnet = Tailnet(native.core);
  final claude = ClaudeHub(native.core, tailnet, ClaudeAccess());
  // Tests: PORTLIGHT_CONNECT opens one computer at once, without the tailnet's own device.
  if (Platform.environment['PORTLIGHT_CONNECT'] == null) {
    tailnet.start();
    // Claude Code runs on Linux and Windows, not on Android: no bridge there.
    if (!Platform.isAndroid) claude.start();
  }
  final core = native.core;
  // Computers open at once, and the list's pictures (M13).
  final tabs = Tabs();
  if (core != null) {
    Thumbnails(core, tailnet);
    claude.opener = (c) => tabs.openOrShow(c.target, c.name,
        () => RemotePage(core: core, target: c.target, title: c.name, hub: claude, computer: c.name, files: c.filesAddress, tab: c.target));
    // The owner's files (M12): transfers, and Share → Portlight on Android.
    Transfers(core);
    // Android: a recording the app never ended (it closed, the phone turned off) goes into Movies now (M14).
    unawaited(Recordings.keepLeftovers());
    SharedFiles(core, tailnet, claude.navigator);
  }
  // Files dropped and shared are heard from the start, not only once a screen is open.
  listenToWindow();
  final settings = Settings();
  // The shortcuts shared with the owner's other devices (Phase 3).
  ShortcutSync(native.core, tailnet, settings);
  // New versions: how they stand here, Android's own, and each agent's (Phase 3).
  Updates(native.core).start();
  // The bridges: Proxmox servers, their consoles, Wake-on-LAN (M11).
  Bridges(native.core, tailnet).start();
  runApp(PortlightApp(native: native, tailnet: tailnet, settings: settings, claude: claude));
}

class PortlightApp extends StatelessWidget {
  const PortlightApp({super.key, required this.native, required this.tailnet, required this.settings, required this.claude});

  final Native native;
  final Tailnet tailnet;
  final Settings settings;
  final ClaudeHub claude;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: settings,
      builder: (context, _) => MaterialApp(
        title: 'Portlight',
        navigatorKey: claude.navigator,
        debugShowCheckedModeBanner: false,
        theme: PortlightTheme.light(),
        darkTheme: PortlightTheme.dark(),
        themeMode: settings.theme,
        builder: (context, child) {
          FrameTheme.tell(Theme.of(context).brightness == Brightness.dark);
          return child ?? const SizedBox.shrink();
        },
        // F1: the help of where you are (help.dart), with Flutter's own keys as they were.
        shortcuts: Help.shortcuts,
        actions: Help.actions,
        home: _start(),
      ),
    );
  }

  /// Tests: `PORTLIGHT_CONNECT=tailnet:HOST:PORT` (or `tcp:…`) opens that computer at once.
  Widget _start() {
    final target = Platform.environment['PORTLIGHT_CONNECT'];
    final core = native.core;
    if (target != null && target.isNotEmpty && core != null) {
      return RemotePage(core: core, target: target, title: target);
    }
    return HomePage(native: native, tailnet: tailnet, settings: settings, claude: claude);
  }
}

class HomePage extends StatefulWidget {
  const HomePage({super.key, required this.native, required this.tailnet, required this.settings, required this.claude});

  final Native native;
  final Tailnet tailnet;
  final Settings settings;
  final ClaudeHub claude;

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  int _section = 0;

  /// Android: the version whose window was shown already (once each, by itself).
  String? _offered;

  @override
  void initState() {
    super.initState();
    Updates.current?.addListener(_offerUpdate);
    Tabs.current?.addListener(_onTabs);
    Help.f1 = _f1;
  }

  @override
  void dispose() {
    Updates.current?.removeListener(_offerUpdate);
    Tabs.current?.removeListener(_onTabs);
    if (Help.f1 == _f1) Help.f1 = null;
    super.dispose();
  }

  /// F1: the help of what is in front. A computer's screen takes F1 itself once connected (it is its key), so
  /// here only while it connects.
  void _f1() {
    if (!mounted) return;
    if (Tabs.current?.front != null) {
      showHelp(context, Platform.isAndroid ? 'touch' : 'connected');
      return;
    }
    switch (_section) {
      case 0:
        showHelp(context, 'getting-started');
      case 1:
        showHelp(context, '');
      default:
        HelpPage.search.requestFocus();
    }
  }

  void _onTabs() {
    if (mounted) setState(() {});
  }

  /// Back: on a computer, first what its page does (its round button's bars close), then the list; on the list
  /// with computers open, the app goes behind and they stay (Android).
  void _back() {
    final tabs = Tabs.current;
    if (tabs == null) return;
    final front = tabs.front;
    if (front != null) {
      if (tabs.of(front)?.back?.call() == true) return;
      tabs.show(null);
      return;
    }
    if (Platform.isAndroid && tabs.open.isNotEmpty) {
      const MethodChannel('portlight/view').invokeMethod('background').catchError((_) => null);
    }
  }

  /// A newer version found: its small window, by itself, once.
  void _offerUpdate() {
    final updates = Updates.current;
    if (updates == null || !updates.androidAvailable || !mounted) return;
    final version = updates.availableVersion;
    if (version == _offered) return;
    _offered = version;
    // Not over a computer's screen: only when the list or Settings is in front.
    if (ModalRoute.of(context)?.isCurrent != true || Tabs.current?.front != null) {
      _offered = null;
      return;
    }
    showUpdateWindow(context, updates);
  }

  @override
  Widget build(BuildContext context) {
    final tabs = Tabs.current;
    final home = _home(context);
    if (tabs == null) return home;
    final front = tabs.front;
    // The list's pictures come only while it shows (M13).
    final listShown = front == null && _section == 0;
    WidgetsBinding.instance.addPostFrameCallback((_) => Thumbnails.current?.listShown(listShown));
    // The list and every open computer, one in front: the others stay (their connections, Claude's work), unseen,
    // out of reach of the keyboard and the mouse.
    // Each keyed on the outside: a tab closed between others leaves theirs as they are (no new connection).
    final pages = Stack(children: [
      Positioned.fill(
        key: const ValueKey('portlight:list'),
        // Behind a computer, the list's animations stop (as a page under another did before the tabs): its
        // spinning ring alone kept two cores busy in a VM without a graphics card (26/11/2026). Not the tabs':
        // Claude's steps there wait for its pointer's animations.
        child: Offstage(
          offstage: front != null,
          child: TickerMode(enabled: front == null, child: ExcludeFocus(excluding: front != null, child: home)),
        ),
      ),
      for (final t in tabs.open)
        Positioned.fill(
          key: ValueKey(t.key),
          child: Offstage(offstage: front != t.key, child: ExcludeFocus(excluding: front != t.key, child: t.page)),
        ),
    ]);
    // The strip of tabs where there is room for it (not a phone held upright), not over a full screen.
    final strip = tabs.open.isNotEmpty && !narrow(context) && !tabs.fullscreen;
    return PopScope(
      canPop: front == null && (tabs.open.isEmpty || !Platform.isAndroid),
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _back();
      },
      // The same shape with the strip or without it (full screen, a phone turned): the pages are never made anew,
      // and their connections stay.
      child: ColoredBox(
        color: Theme.of(context).colorScheme.surface,
        child: Column(children: [
          if (strip) SafeArea(bottom: false, left: false, right: false, child: TabStrip(tabs: tabs)) else const SizedBox.shrink(),
          Expanded(child: MediaQuery.removePadding(context: context, removeTop: strip, child: pages)),
        ]),
      ),
    );
  }

  Widget _home(BuildContext context) {
    // A phone's keyboard open (typing an address): read here, above the Scaffold, which takes its height
    // out of what the pages below see.
    final typing = Platform.isAndroid && MediaQuery.viewInsetsOf(context).bottom > 0;
    final page = switch (_section) {
      0 => ComputersPage(native: widget.native, tailnet: widget.tailnet, claude: widget.claude, typing: typing),
      1 => SettingsPage(native: widget.native, tailnet: widget.tailnet, settings: widget.settings, claude: widget.claude),
      // The instructions (his «A · Help + «?»», 27/11/2026).
      _ => HelpPage(padding: pagePadding(context)),
    };
    // A phone held upright: the sections at the bottom, under the thumb.
    if (narrow(context)) {
      return Scaffold(
        body: SafeArea(bottom: false, child: page),
        bottomNavigationBar: NavigationBar(
          selectedIndex: _section,
          onDestinationSelected: (i) => setState(() => _section = i),
          destinations: const [
            NavigationDestination(icon: Icon(Icons.computer_outlined), selectedIcon: Icon(Icons.computer), label: 'Computers'),
            NavigationDestination(icon: Icon(Icons.settings_outlined), selectedIcon: Icon(Icons.settings), label: 'Settings'),
            NavigationDestination(icon: Icon(Icons.help_outline), selectedIcon: Icon(Icons.help), label: 'Help'),
          ],
        ),
      );
    }
    return Scaffold(
      body: SafeArea(child: Row(
        children: [
          NavigationRail(
            selectedIndex: _section,
            onDestinationSelected: (i) => setState(() => _section = i),
            labelType: NavigationRailLabelType.all,
            // Portlight's own logo at the top (his choice, 29/11/2026: in place of a sun that did nothing).
            leading: Padding(
              padding: const EdgeInsets.symmetric(vertical: 18),
              child: Image.asset('assets/portlight-logo.png', width: 36, height: 36,
                  filterQuality: FilterQuality.medium, semanticLabel: 'Portlight'),
            ),
            destinations: const [
              NavigationRailDestination(
                icon: Icon(Icons.computer_outlined),
                selectedIcon: Icon(Icons.computer),
                label: Text('Computers'),
              ),
              NavigationRailDestination(
                icon: Icon(Icons.settings_outlined),
                selectedIcon: Icon(Icons.settings),
                label: Text('Settings'),
              ),
              NavigationRailDestination(
                icon: Icon(Icons.help_outline),
                selectedIcon: Icon(Icons.help),
                label: Text('Help'),
              ),
            ],
          ),
          const VerticalDivider(width: 1),
          Expanded(child: page),
        ],
      )),
    );
  }
}

/// A phone held upright: less room around the pages, the sections at the bottom. (Linux and Windows keep
/// their sections at the side at any window size; their window is never narrower than 360 px, see
/// my_application.cc and win32_window.cpp.)
bool narrow(BuildContext context) => Platform.isAndroid && MediaQuery.sizeOf(context).width < 600;

/// The room around a page's content. A narrow window on Linux and Windows keeps less of it at the sides, as a
/// phone does: at 334 px the «?» of Connect by address fell on its arrow (ΓΝΩΣΤΑ-BUG 142, 20/12/2026).
EdgeInsets pagePadding(BuildContext context) {
  if (narrow(context)) return const EdgeInsets.fromLTRB(16, 16, 16, 12);
  if (MediaQuery.sizeOf(context).width < 480) return const EdgeInsets.fromLTRB(16, 28, 16, 24);
  return const EdgeInsets.fromLTRB(32, 28, 32, 24);
}

class ComputersPage extends StatelessWidget {
  const ComputersPage({super.key, required this.native, required this.tailnet, required this.claude, this.typing = false});

  final Native native;
  final Tailnet tailnet;
  final ClaudeHub claude;

  /// A phone's keyboard is open: only the address field shows.
  final bool typing;

  /// The address field keeps its text, its focus and the phone's keyboard when the page lays out anew
  /// around it (keyboard open: only the field).
  static final _connectKey = GlobalKey();

  /// A computer in front, in a tab of its own (M13): opened, or shown when it is open already.
  static void _tab(BuildContext context, String target, String title, Widget Function() page) {
    final why = Tabs.current?.openOrShow(target, title, page);
    if (why != null) ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(why)));
  }

  void _open(BuildContext context, Computer c) {
    final core = native.core;
    if (core == null) return;
    _tab(context, c.target, c.name,
        () => RemotePage(core: core, target: c.target, title: c.name, hub: claude, computer: c.name, files: c.filesAddress, tab: c.target));
  }

  /// A Proxmox guest's console, through the bridge that keeps its server (M11).
  void _console(BuildContext context, ProxmoxServer s, ProxmoxGuest g) {
    final core = native.core;
    if (core == null) return;
    final target = Bridges.consoleTarget(s, g);
    // Its name in the phone's notification (no Claude on consoles yet: no hub).
    _tab(context, target, '${g.title} · console',
        () => RemotePage(core: core, target: target, title: '${g.title} · console', computer: g.title, tab: target));
  }

  /// A computer without the agent, through the bridge that keeps it (M11, «Στη γέφυρα»).
  void _remote(BuildContext context, RemoteComputer r) {
    final core = native.core;
    if (core == null) return;
    // Its desktop the size of this screen (his choice, 25/11/2026): a phone's lying down, as the screen shows it.
    final d = View.of(context).display.size;
    final screen = Platform.isAndroid ? Size(d.longestSide, d.shortestSide) : d;
    final target = Bridges.remoteTarget(r, screen: screen);
    // One tab for it, whatever this screen's size was when it opened.
    final key = 'remote:${r.bridge.address}:${r.id}';
    _tab(context, key, r.name, () => RemotePage(core: core, target: target, title: r.name, computer: r.name, tab: key));
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    // A phone with its keyboard open (typing an address): only the address, so it stays in view (landscape
    // left no room for it, 20/11/2026).
    if (typing) {
      return Padding(
        padding: pagePadding(context),
        child: Align(
          alignment: Alignment.bottomCenter,
          child: SingleChildScrollView(reverse: true, child: _ConnectTo(key: _connectKey, native: native)),
        ),
      );
    }
    return ListenableBuilder(
      listenable: Listenable.merge([tailnet, ?Bridges.current]),
      builder: (context, _) => Padding(
        padding: pagePadding(context),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(children: [
              // Never under the buttons beside it, however narrow the window.
              Expanded(
                child: Text('Computers', style: text.headlineMedium?.copyWith(fontWeight: FontWeight.w700),
                    maxLines: 1, overflow: TextOverflow.ellipsis),
              ),
              if (tailnet.running)
                IconButton(
                  tooltip: 'Look again',
                  onPressed: tailnet.scanSeen ? null : () => tailnet.refresh(shown: true),
                  icon: tailnet.scanSeen
                      ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2))
                      : const Icon(Icons.refresh),
                ),
              const HelpButton('getting-started', section: 'the-list-of-computers'),
            ]),
            const SizedBox(height: 4),
            Text('Every computer in your tailnet that runs the Portlight agent.',
                style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant)),
            const SizedBox(height: 20),
            Expanded(child: _body(context)),
            _ConnectTo(key: _connectKey, native: native),
            const SizedBox(height: 12),
            _StatusBar(native: native, tailnet: tailnet),
          ],
        ),
      ),
    );
  }

  Widget _body(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    if (tailnet.state == 'NeedsLogin' || tailnet.signInUrl != null) {
      return _Message(
        icon: Icons.hub_outlined,
        title: 'Sign in to your tailnet',
        body: 'Portlight reaches your computers through Tailscale. Sign in once, and this app '
            'joins your tailnet as “${Tailnet.deviceName}”.',
        action: tailnet.signInUrl == null
            ? null
            : Column(children: [
                FilledButton.icon(
                  onPressed: tailnet.openSignIn,
                  icon: const Icon(Icons.open_in_new),
                  label: const Text('Sign in'),
                ),
                const SizedBox(height: 10),
                SelectableText(tailnet.signInUrl!, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
                const SizedBox(height: 6),
                TextButton.icon(
                  onPressed: () => showHelp(context, 'getting-started', section: 'your-tailnet'),
                  icon: const Icon(Icons.help_outline),
                  label: const Text('How it works'),
                ),
              ]),
      );
    }
    if (!tailnet.running) {
      return _Message(
        icon: Icons.hourglass_top,
        title: 'Joining your tailnet…',
        body: tailnet.error ?? 'This takes a few seconds.',
      );
    }
    final bridges = Bridges.current;
    final servers = bridges?.servers ?? const <ProxmoxServer>[];
    final remotes = bridges?.remotes ?? const <RemoteComputer>[];
    if (tailnet.computers.isEmpty && tailnet.offline.isEmpty && servers.isEmpty && remotes.isEmpty) {
      return _Message(
        icon: Icons.desktop_windows_outlined,
        title: tailnet.scannedOnce ? 'No computers yet' : 'Looking for computers…',
        body: 'Install the Portlight agent on a computer, and it shows up here.',
        action: const GetTheAgent(),
      );
    }
    return ListView(children: [
      Wrap(spacing: 16, runSpacing: 16, children: [
        for (final c in tailnet.computers)
          _ComputerCard(computer: c, bridges: bridges, onOpen: () => _open(context, c), onConsole: (s, g) => _console(context, s, g)),
        for (final c in tailnet.offline)
          _ComputerCard(computer: c, bridges: bridges, onOpen: () {}, onConsole: (s, g) => _console(context, s, g)),
      ]),
      if (bridges != null) ...[
        for (final s in servers) ...[
          const SizedBox(height: 28),
          ProxmoxSection(bridges: bridges, server: s, onConsole: (s, g) => _console(context, s, g)),
        ],
        if (remotes.isNotEmpty) ...[
          const SizedBox(height: 28),
          RemoteSection(bridges: bridges, onConnect: (r) => _remote(context, r)),
        ],
        for (final MapEntry(key: name, value: why) in bridges.errors.entries)
          Padding(
            padding: const EdgeInsets.only(top: 12),
            child: Text('$name: $why', style: text.bodySmall?.copyWith(color: scheme.error)),
          ),
        if (bridges.bridges.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(top: 20),
            child: Wrap(spacing: 8, runSpacing: 4, children: [
              TextButton.icon(
                icon: const Icon(Icons.add),
                label: const Text('Add a Proxmox server'),
                onPressed: () => showDialog<void>(context: context, builder: (_) => AddProxmoxDialog(bridges: bridges)),
              ),
              TextButton.icon(
                icon: const Icon(Icons.add),
                label: const Text('Add a computer without the agent'),
                onPressed: () => showDialog<void>(context: context, builder: (_) => AddRemoteDialog(bridges: bridges)),
              ),
            ]),
          ),
      ],
      if (tailnet.others.isNotEmpty) ...[
        const SizedBox(height: 28),
        Text('Other devices in your tailnet', style: text.titleSmall?.copyWith(color: scheme.onSurfaceVariant)),
        const SizedBox(height: 8),
        Wrap(spacing: 8, runSpacing: 8, children: [
          for (final d in tailnet.others)
            Chip(avatar: const Icon(Icons.devices_other, size: 18), label: Text(d.name)),
        ]),
      ],
    ]);
  }
}

class _ComputerCard extends StatelessWidget {
  const _ComputerCard({required this.computer, required this.bridges, required this.onOpen, required this.onConsole});

  final Computer computer;
  final Bridges? bridges;
  final VoidCallback onOpen;
  final void Function(ProxmoxServer, ProxmoxGuest) onConsole;

  /// A computer that is off: what it was, when it was last on, and what wakes it (Start on its Proxmox server,
  /// or Wake-on-LAN through a bridge of its network).
  Widget _off(BuildContext context, GuestOn? on) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final c = computer;
    final b = bridges;
    final seen = c.seen;
    final when = seen == null || seen.millisecondsSinceEpoch == 0
        ? 'Off'
        : 'Off · on last ${seen.day}/${seen.month} ${seen.hour.toString().padLeft(2, '0')}:${seen.minute.toString().padLeft(2, '0')}';
    final canWake = b != null && c.nics.isNotEmpty && b.wakersOf(c).isNotEmpty;
    return SizedBox(
      width: 280,
      child: Card(
        clipBehavior: Clip.antiAlias,
        child: Padding(
          padding: const EdgeInsets.all(18),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Row(children: [
              Container(
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(color: scheme.surfaceContainerHighest, borderRadius: BorderRadius.circular(12)),
                child: Icon(Icons.desktop_access_disabled_outlined, color: scheme.onSurfaceVariant),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  // A long name is cut on the card; held or pointed at, it shows whole (19/11/2026).
                  Tooltip(
                    message: c.name,
                    child: Text(c.name, style: text.titleMedium?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
                  ),
                  Text(c.system, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
                ]),
              ),
            ]),
            const SizedBox(height: 14),
            Row(children: [
              Icon(Icons.power_settings_new, size: 16, color: scheme.onSurfaceVariant),
              const SizedBox(width: 6),
              Expanded(child: Text(on == null ? when : '$when · ${on.guest.kind} ${on.guest.vmid} on ${on.server.name}',
                  style: text.bodySmall, overflow: TextOverflow.ellipsis)),
            ]),
            const SizedBox(height: 14),
            Align(
              alignment: Alignment.centerRight,
              child: on != null && !on.guest.running
                  ? FilledButton.tonalIcon(
                      onPressed: () => guestAction(context, b!, on, 'start'), icon: const Icon(Icons.play_arrow), label: const Text('Start'))
                  : on != null
                      ? FilledButton.tonalIcon(
                          onPressed: () => onConsole(on.server, on.guest), icon: const Icon(Icons.terminal), label: const Text('Console'))
                      : canWake
                          ? FilledButton.tonalIcon(
                              onPressed: () => wakeComputer(context, b, c), icon: const Icon(Icons.alarm_on), label: const Text('Wake'))
                          : Text('Wake-on-LAN needs a computer of its network on.',
                              style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
            ),
          ]),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final c = computer;
    final on = bridges?.guestOf(c);
    if (!c.online) return _off(context, on);
    final screens = c.screens.isEmpty
        ? 'Screen asleep'
        : c.screens.length == 1
            ? '1 screen · ${c.screens[0].$1}×${c.screens[0].$2}'
            : '${c.screens.length} screens';
    return SizedBox(
      width: 280,
      child: Card(
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onOpen,
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            // Its screens as they are now (M13), or as they were at its last connection.
            if (Thumbnails.current case final pictures?)
              ListenableBuilder(
                listenable: pictures,
                builder: (context, _) {
                  final png = pictures.of(c.target);
                  return png == null ? const SizedBox.shrink() : ThumbnailPicture(png: png);
                },
              ),
            Padding(
            padding: const EdgeInsets.all(18),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Row(children: [
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(color: scheme.primaryContainer, borderRadius: BorderRadius.circular(12)),
                  child: Icon(Icons.desktop_windows_outlined, color: scheme.onPrimaryContainer),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Tooltip(message: c.name, child: Text(c.name, style: text.titleMedium, overflow: TextOverflow.ellipsis)),
                    Text(c.system, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
                        overflow: TextOverflow.ellipsis),
                  ]),
                ),
              ]),
              const SizedBox(height: 14),
              Row(children: [
                Icon(Icons.monitor_outlined, size: 16, color: scheme.onSurfaceVariant),
                const SizedBox(width: 6),
                Text(screens, style: text.bodySmall),
                const Spacer(),
                Tooltip(
                  message: c.direct ? 'Direct connection' : 'Through a Tailscale relay',
                  child: Icon(c.direct ? Icons.bolt : Icons.cloud_outlined, size: 18, color: scheme.primary),
                ),
              ]),
              if (Updates.current case final updates?)
                ListenableBuilder(
                  listenable: updates,
                  builder: (context, _) {
                    final (line, offer) = updates.agentLine(c);
                    if (line.isEmpty) return const SizedBox.shrink();
                    return Padding(
                      padding: const EdgeInsets.only(top: 10),
                      child: Row(children: [
                        Icon(offer ? Icons.system_update_alt : Icons.verified_outlined, size: 16, color: scheme.onSurfaceVariant),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(line, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
                              maxLines: 2, overflow: TextOverflow.ellipsis),
                        ),
                        if (offer)
                          TextButton(onPressed: () => updates.updateAgent(c), child: const Text('Update now')),
                      ]),
                    );
                  },
                ),
              if (on != null)
                Padding(
                  padding: const EdgeInsets.only(top: 10),
                  child: Row(children: [
                    Icon(Icons.dns_outlined, size: 16, color: scheme.onSurfaceVariant),
                    const SizedBox(width: 6),
                    Expanded(
                      child: Text('${on.guest.kind} ${on.guest.vmid} on ${on.server.name}',
                          style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
                    ),
                    if (on.guest.running) GuestMenu(bridges: bridges!, on: on),
                  ]),
                ),
              const SizedBox(height: 14),
              Row(mainAxisAlignment: MainAxisAlignment.end, children: [
                // The console works also while its system starts, or has no network.
                if (on != null && on.guest.running) ...[
                  OutlinedButton.icon(
                      onPressed: () => onConsole(on.server, on.guest), icon: const Icon(Icons.terminal), label: const Text('Console')),
                  const SizedBox(width: 8),
                ],
                // Open in a tab already (M13): it comes in front.
                if (Tabs.current case final tabs?)
                  ListenableBuilder(
                    listenable: tabs,
                    builder: (context, _) => tabs.isOpen(c.target)
                        ? FilledButton.icon(onPressed: onOpen, icon: const Icon(Icons.tab), label: const Text('Show'))
                        : FilledButton.tonalIcon(onPressed: onOpen, icon: const Icon(Icons.login), label: const Text('Connect')),
                  )
                else
                  FilledButton.tonalIcon(onPressed: onOpen, icon: const Icon(Icons.login), label: const Text('Connect')),
              ]),
            ]),
          ),
          ]),
        ),
      ),
    );
  }
}

/// Under the empty list: the page with the agent's files, and how a computer is added.
class GetTheAgent extends StatelessWidget {
  const GetTheAgent({super.key});

  @override
  Widget build(BuildContext context) {
    return Column(children: [
      const PageButton(label: 'Get the agent', url: agentPage),
      const SizedBox(height: 6),
      TextButton.icon(
        onPressed: () => showHelp(context, 'add-a-computer'),
        icon: const Icon(Icons.help_outline),
        label: const Text('How to add a computer'),
      ),
    ]);
  }
}

class _Message extends StatelessWidget {
  const _Message({required this.icon, required this.title, required this.body, this.action});

  final IconData icon;
  final String title;
  final String body;
  final Widget? action;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    // Scrolls when there is little room (a phone with its keyboard open), instead of spilling over.
    return Center(
      child: SingleChildScrollView(
        child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 520),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          Container(
            padding: const EdgeInsets.all(22),
            decoration: BoxDecoration(color: scheme.primaryContainer, shape: BoxShape.circle),
            child: Icon(icon, size: 40, color: scheme.onPrimaryContainer),
          ),
          const SizedBox(height: 18),
          Text(title, style: text.titleLarge, textAlign: TextAlign.center),
          const SizedBox(height: 6),
          Text(body, style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant), textAlign: TextAlign.center),
          if (action != null) ...[const SizedBox(height: 20), action!],
        ]),
      ),
      ),
    );
  }
}

/// A computer by its address: on the same network (tcp:), or a tailnet name.
/// Whether a Connect by address names a computer: «tailnet:» or «tcp:» with nothing after them does not.
bool addressComplete(String text) {
  final t = text.trim();
  for (final prefix in ['tailnet:', 'tcp:']) {
    // The computer is what comes before its port: «tailnet::3389» names none.
    if (t.startsWith(prefix)) return t.substring(prefix.length).split(':').first.trim().isNotEmpty;
  }
  return t.isNotEmpty;
}

class _ConnectTo extends StatefulWidget {
  const _ConnectTo({super.key, required this.native});

  final Native native;

  @override
  State<_ConnectTo> createState() => _ConnectToState();
}

class _ConnectToState extends State<_ConnectTo> {
  final _target = TextEditingController(text: 'tailnet:');

  @override
  void dispose() {
    _target.dispose();
    super.dispose();
  }

  void _connect() {
    final core = widget.native.core;
    final target = _target.text.trim();
    if (core == null || !addressComplete(target)) return;
    // In a tab of its own, as a computer of the list (M13).
    ComputersPage._tab(context, target, target, () => RemotePage(core: core, target: target, title: target, tab: target));
  }

  @override
  Widget build(BuildContext context) {
    return ExpansionTile(
      tilePadding: EdgeInsets.zero,
      // The words give way, not the «?»: it fell on the arrow in a narrow window (ΓΝΩΣΤΑ-BUG 142).
      title: const Row(children: [
        Flexible(child: Text('Connect by address', maxLines: 1, overflow: TextOverflow.ellipsis)),
        SizedBox(width: 4),
        HelpButton('without-the-agent', section: 'connect-by-address'),
      ]),
      childrenPadding: const EdgeInsets.only(bottom: 8),
      children: [
        Row(children: [
          Expanded(
            child: TextField(
              controller: _target,
              decoration: const InputDecoration(
                labelText: 'Address',
                hintText: 'tailnet:computer:3389 or tcp:address:port',
                border: OutlineInputBorder(),
                isDense: true,
              ),
              onSubmitted: (_) => _connect(),
            ),
          ),
          const SizedBox(width: 12),
          // Not before there is a computer to reach: «tailnet:» alone gave the tailnet's own words on the screen
          // («lookup : no such host», 03/12/2026).
          ListenableBuilder(
            listenable: _target,
            builder: (context, _) => FilledButton(
                onPressed: widget.native.core == null || !addressComplete(_target.text) ? null : _connect,
                child: const Text('Connect')),
          ),
        ]),
      ],
    );
  }
}

class SettingsPage extends StatelessWidget {
  const SettingsPage({super.key, required this.native, required this.tailnet, required this.settings, required this.claude});

  final Native native;
  final Tailnet tailnet;
  final Settings settings;
  final ClaudeHub claude;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return ListenableBuilder(
      listenable: Listenable.merge([settings, tailnet]),
      builder: (context, _) => Padding(
        padding: pagePadding(context),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Expanded(
              child: ListView(children: [
            Text('Settings', style: text.headlineMedium?.copyWith(fontWeight: FontWeight.w700)),
            const SizedBox(height: 24),
            Row(children: [
              Text('Appearance', style: text.titleMedium),
              const HelpButton('connected', section: 'the-round-button'),
            ]),
            const SizedBox(height: 6),
            // Smaller as a whole in a narrow window, never a word broken in two («Syst/em», «Ligh/t»: Windows
            // window 420 px wide, 29/11/2026).
            Align(
              alignment: Alignment.centerLeft,
              child: FittedBox(
              fit: BoxFit.scaleDown,
              child: SegmentedButton<ThemeMode>(
              segments: const [
                ButtonSegment(value: ThemeMode.system, icon: Icon(Icons.brightness_auto), label: Text('System')),
                ButtonSegment(value: ThemeMode.light, icon: Icon(Icons.light_mode), label: Text('Light')),
                ButtonSegment(value: ThemeMode.dark, icon: Icon(Icons.dark_mode), label: Text('Dark')),
              ],
              selected: {settings.theme},
              onSelectionChanged: (s) => settings.setTheme(s.first),
              ),
              ),
            ),
            const SizedBox(height: 18),
            Text('Round button', style: text.titleSmall),
            const SizedBox(height: 4),
            Text(
              'How solid it is over a computer’s screen, when the top bar has no room for its buttons '
              '(a phone held upright).',
              style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant),
            ),
            // Align: in a list the slider would otherwise be as wide as the window.
            Align(
              alignment: Alignment.centerLeft,
              child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 460),
              child: Row(children: [
                Expanded(
                  child: Slider(
                    value: settings.roundOpacity,
                    min: 0.2,
                    max: 1.0,
                    divisions: 8,
                    label: '${(settings.roundOpacity * 100).round()} %',
                    onChanged: (v) => settings.setRoundOpacity(v, keep: false),
                    onChangeEnd: (v) => settings.setRoundOpacity(v),
                  ),
                ),
                // The button as it will look.
                Opacity(
                  opacity: settings.roundOpacity,
                  child: CircleAvatar(
                    radius: 20,
                    backgroundColor: scheme.primaryContainer,
                    child: Icon(Icons.tune, size: 20, color: scheme.onPrimaryContainer),
                  ),
                ),
                const SizedBox(width: 8),
              ]),
            ),
            ),
            const SizedBox(height: 28),
            Row(children: [
              Text('Tailnet', style: text.titleMedium),
              const HelpButton('getting-started', section: 'your-tailnet'),
            ]),
            const SizedBox(height: 6),
            Text(
              tailnet.running
                  ? 'This app is “${tailnet.selfName ?? Tailnet.deviceName}” in your tailnet '
                      '(${tailnet.selfAddresses.isEmpty ? '' : tailnet.selfAddresses.first}).'
                  : 'Not in your tailnet yet (${tailnet.state}).',
              style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant),
            ),
            if (tailnet.running) ...[
              const SizedBox(height: 12),
              Align(
                alignment: Alignment.centerLeft,
                child: OutlinedButton.icon(
                  icon: const Icon(Icons.logout),
                  label: const Text('Sign out'),
                  onPressed: tailnet.signingOut ? null : () => _confirmSignOut(context),
                ),
              ),
            ],
            if (Updates.current case final updates?) ...[
              const SizedBox(height: 28),
              UpdateSettings(updates: updates),
            ],
            const SizedBox(height: 28),
            ShortcutSettings(settings: settings),
            if (!Platform.isAndroid) ...[
              const SizedBox(height: 28),
              ClaudeSettings(claude: claude, tailnet: tailnet),
            ],
            const _Signature(),
              ]),
            ),
            const SizedBox(height: 12),
            _StatusBar(native: native, tailnet: tailnet),
          ],
        ),
      ),
    );
  }

  Future<void> _confirmSignOut(BuildContext context) async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Sign out of your tailnet?'),
        content: const Text(
          'This app leaves your tailnet and no longer sees your computers. '
          'You can sign in again at any time.',
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Sign out')),
        ],
      ),
    );
    if (yes == true) {
      // Out of the tailnet, no computer is reachable: their tabs close first (Settings shows over open tabs, M13).
      Tabs.current?.closeAll();
      await tailnet.signOut();
    }
  }
}

/// His mark at the end of Settings, under the version (his «Ναι, βάλ' τη», 29/11/2026): quiet, not an advert.
class _Signature extends StatelessWidget {
  const _Signature();

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final muted = scheme.onSurfaceVariant;
    final faint = text.bodySmall?.copyWith(color: muted.withValues(alpha: 0.7));
    final version = Updates.current?.version ?? '';
    return Padding(
      padding: const EdgeInsets.only(top: 36, bottom: 8),
      child: Column(children: [
        Divider(height: 1, color: scheme.outlineVariant),
        const SizedBox(height: 20),
        Container(
          padding: const EdgeInsets.fromLTRB(12, 4, 9, 4),
          decoration: BoxDecoration(
            border: Border.all(color: muted.withValues(alpha: 0.6)),
            borderRadius: BorderRadius.circular(4),
          ),
          child: Text('HOME LAB',
              style: text.labelMedium?.copyWith(color: muted, letterSpacing: 3, fontWeight: FontWeight.w600)),
        ),
        const SizedBox(height: 6),
        Text('by the mechanic', style: faint),
        if (version.isNotEmpty) ...[
          const SizedBox(height: 2),
          Text('Portlight $version', style: faint),
        ],
      ]),
    );
  }
}

class _StatusBar extends StatelessWidget {
  const _StatusBar({required this.native, required this.tailnet});

  final Native native;
  final Tailnet tailnet;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final core = native.coreVersion;
    Widget chip(IconData icon, String label, bool ok) => Chip(
          avatar: Icon(icon, size: 18, color: ok ? scheme.primary : scheme.error),
          label: Text(label, style: text.bodySmall),
        );
    return Wrap(spacing: 8, children: [
      chip(Icons.memory, core ?? 'Core library missing', core != null),
      chip(Icons.hub_outlined, tailnet.running ? 'In your tailnet' : 'Tailnet: ${tailnet.state}', tailnet.running),
    ]);
  }
}

/// Settings → Claude: connect the Claude apps, and each computer's switches.
class ClaudeSettings extends StatefulWidget {
  const ClaudeSettings({super.key, required this.claude, required this.tailnet});

  final ClaudeHub claude;
  final Tailnet tailnet;

  @override
  State<ClaudeSettings> createState() => _ClaudeSettingsState();
}

class _ClaudeSettingsState extends State<ClaudeSettings> {
  bool _busy = false;
  String? _error;

  /// From the Snap Store: whether the snap may write Claude's settings (elsewhere always allowed).
  SnapClaude _snap = SnapClaude.allowed;

  @override
  void initState() {
    super.initState();
    if (Places.snap) _checkSnap();
  }

  Future<void> _checkSnap() async {
    final s = await ClaudeApps.snapPermission();
    if (mounted) setState(() => _snap = s);
  }

  /// A command or path to copy, in a box with a copy button.
  Widget _copyBox(String value) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Container(
      margin: const EdgeInsets.only(top: 8, bottom: 8),
      padding: const EdgeInsets.only(left: 12),
      decoration: BoxDecoration(color: scheme.surfaceContainerHighest, borderRadius: BorderRadius.circular(8)),
      child: Row(children: [
        Expanded(child: SelectableText(value, style: mono(text.bodyMedium))),
        IconButton(
          tooltip: 'Copy',
          icon: const Icon(Icons.copy, size: 18),
          onPressed: () => Clipboard.setData(ClipboardData(text: value)),
        ),
      ]),
    );
  }

  /// From the Snap Store, without the permission (or a snap built without it): how Claude gets Portlight.
  Widget _snapNote() {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final muted = text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant);
    if (_snap == SnapClaude.absent) {
      return Padding(
        padding: const EdgeInsets.only(bottom: 10),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text('To use Claude with Portlight from the Snap Store, add it to Claude Code or the Claude app as a '
              'connector (an MCP server) with this command:', style: muted),
          _copyBox(Places.bridge),
        ]),
      );
    }
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text('Portlight from the Snap Store needs your permission to add itself to Claude Code and the Claude app. '
            'Run this once in a terminal, then press Check again:', style: muted),
        _copyBox(ClaudeApps.snapAllowCommand),
        OutlinedButton.icon(
          icon: const Icon(Icons.refresh, size: 18),
          label: const Text('Check again'),
          onPressed: _checkSnap,
        ),
      ]),
    );
  }

  Future<void> _do(Future<void> Function() action) async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await action();
    } catch (e) {
      _error = '$e';
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Widget _app(String name, String detail, bool connected, Future<void> Function() connect, Future<void> Function() disconnect) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Row(children: [
        Icon(connected ? Icons.check_circle : Icons.radio_button_unchecked,
            size: 20, color: connected ? scheme.primary : scheme.outline),
        const SizedBox(width: 10),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(name, style: text.bodyLarge),
            Text(connected ? 'Connected: it can use Portlight\'s tools.' : detail,
                style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
          ]),
        ),
        const SizedBox(width: 12),
        connected
            ? OutlinedButton(onPressed: _busy ? null : () => _do(disconnect), child: const Text('Disconnect'))
            : FilledButton.tonal(onPressed: _busy ? null : () => _do(connect), child: const Text('Connect')),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return ListenableBuilder(
      listenable: Listenable.merge([widget.claude, widget.claude.access, widget.tailnet]),
      builder: (context, _) {
        final hubError = widget.claude.error;
        final computers = widget.tailnet.computers;
        return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Text('Claude', style: text.titleMedium),
            const SizedBox(width: 8),
            const Icon(Icons.auto_awesome, size: 18, color: claudeColor),
            const HelpButton('claude'),
          ]),
          const SizedBox(height: 6),
          Text('Claude can see and use your computers through Portlight, as each computer\'s switches allow. '
              'Ask: you approve each request here, once or for an hour.',
              style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant)),
          const SizedBox(height: 14),
          if (_snap == SnapClaude.allowed) ...[
            _app('Claude Code', 'From its next session on.', ClaudeApps.codeConnected,
                ClaudeApps.connectCode, ClaudeApps.disconnectCode),
            _app('Claude app', 'Its chats (read when it starts).', ClaudeApps.desktopConnected,
                () async => ClaudeApps.connectDesktop(), () async => ClaudeApps.disconnectDesktop()),
          ] else
            _snapNote(),
          if (_error != null || hubError != null)
            Padding(
              padding: const EdgeInsets.only(bottom: 10),
              child: Text(_error ?? hubError!, style: text.bodySmall?.copyWith(color: scheme.error)),
            ),
          const SizedBox(height: 8),
          if (computers.isEmpty)
            Text('Your computers show up here once Portlight finds them.',
                style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant))
          else
            SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: DataTable(
                headingRowHeight: 40,
                dataRowMinHeight: 44,
                dataRowMaxHeight: 52,
                columnSpacing: 18,
                horizontalMargin: 4,
                columns: [
                  const DataColumn(label: Text('Computer')),
                  for (final k in Kind.values) DataColumn(label: Tooltip(message: 'Claude may ${k.what}', child: Text(k.label))),
                  const DataColumn(
                      label: Tooltip(message: 'Record the screen while Claude works on it (into Videos/Portlight)', child: Text('Record'))),
                ],
                rows: [
                  for (final c in computers)
                    DataRow(cells: [
                      DataCell(ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 220),
                        child: Text(c.name, overflow: TextOverflow.ellipsis),
                      )),
                      for (final k in Kind.values)
                        DataCell(_AllowChip(
                          value: widget.claude.access.get(c.name, k),
                          label: '${k.label} on ${c.name}',
                          onChanged: (a) => widget.claude.access.set(c.name, k, a),
                        )),
                      DataCell(Tooltip(
                        message: 'Record Claude\'s work on ${c.name}: from its first step on the screen to a minute after its last',
                        child: Switch(
                          value: widget.claude.access.records(c.name),
                          onChanged: (on) => widget.claude.access.setRecords(c.name, on),
                        ),
                      )),
                    ]),
                ],
              ),
            ),
        ]);
      },
    );
  }
}

/// One switch: Off, Ask or On, chosen from a menu.
class _AllowChip extends StatelessWidget {
  const _AllowChip({required this.value, required this.label, required this.onChanged});

  final Allow value;
  final String label;
  final ValueChanged<Allow> onChanged;

  static String _name(Allow a) => switch (a) { Allow.off => 'Off', Allow.ask => 'Ask', Allow.on => 'On' };

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final (bg, fg) = switch (value) {
      Allow.off => (scheme.surfaceContainerHighest, scheme.onSurfaceVariant),
      Allow.ask => (scheme.tertiaryContainer, scheme.onTertiaryContainer),
      Allow.on => (scheme.primaryContainer, scheme.onPrimaryContainer),
    };
    return PopupMenuButton<Allow>(
      tooltip: label,
      initialValue: value,
      onSelected: onChanged,
      itemBuilder: (_) => [for (final a in Allow.values) PopupMenuItem(value: a, child: Text(_name(a)))],
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(color: bg, borderRadius: BorderRadius.circular(14)),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          Text(_name(value), style: TextStyle(color: fg, fontWeight: FontWeight.w600)),
          Icon(Icons.arrow_drop_down, size: 18, color: fg),
        ]),
      ),
    );
  }
}
