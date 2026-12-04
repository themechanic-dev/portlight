// Computers open at once (M13, his choice 26/11/2026: «A · Καρτέλες + μικρογραφίες»): up to six, each its own
// connection. The one in front shows; the others send no pictures and play no sound, and stay open (Claude works
// in them as in the front one). Back goes to the list without closing anything; only ✕ closes one.

import 'package:material_ui/material_ui.dart';

import 'view.dart';

/// One open computer.
class OpenTab {
  OpenTab({required this.key, required this.title, required this.page});

  /// Its target: one tab for each computer.
  final String key;
  final String title;

  /// Its page, made once and kept while the tab is open.
  final Widget page;

  /// Its connection's state, for the strip's dot (the page gives it).
  RemoteController? controller;

  /// What Back does first on this page (the round button's bars open: they close); true when it did something.
  bool Function()? back;
}

class Tabs extends ChangeNotifier {
  Tabs() {
    _current = this;
  }

  static Tabs? _current;

  /// The app's tabs (made when the app starts).
  static Tabs? get current => _current;

  /// The most open at once: each is a connection, a decoder and the computer's attention.
  static const most = 6;

  final List<OpenTab> open = [];

  /// The tab in front, or null: the list (or Settings).
  String? front;

  /// The front tab fills the screen: no strip then.
  bool fullscreen = false;

  bool isOpen(String key) => open.any((t) => t.key == key);
  bool isFront(String key) => front == key;
  OpenTab? of(String key) => open.where((t) => t.key == key).firstOrNull;

  /// [key] in front: opened with [page] when it is not open yet. Null when it is in front, else why not.
  String? openOrShow(String key, String title, Widget Function() page) {
    if (isOpen(key)) {
      show(key);
      return null;
    }
    if (open.length >= most) return 'At most $most computers open at once: close one first.';
    open.add(OpenTab(key: key, title: title, page: page()));
    front = key;
    fullscreen = false;
    notifyListeners();
    return null;
  }

  /// [key] in front, or the list (null).
  void show(String? key) {
    if (front == key) return;
    front = key;
    fullscreen = false;
    notifyListeners();
  }

  /// The tab's connection ends: it goes, and the list comes in front if it was there.
  void close(String key) {
    final i = open.indexWhere((t) => t.key == key);
    if (i < 0) return;
    open.removeAt(i);
    if (front == key) {
      front = null;
      fullscreen = false;
    }
    notifyListeners();
  }

  /// Every tab closes, their connections end (the app leaves the tailnet).
  void closeAll() {
    if (open.isEmpty) return;
    open.clear();
    front = null;
    fullscreen = false;
    notifyListeners();
  }

  void setFullscreen(String key, bool on) {
    if (front != key || fullscreen == on) return;
    fullscreen = on;
    notifyListeners();
  }

  /// The page tells its connection's state (the strip's dot), and what Back does on it first.
  void attach(String key, RemoteController controller, bool Function() back) {
    final t = of(key);
    if (t == null) return;
    t.controller = controller;
    t.back = back;
    // The page attaches while it is being built: the strip hears of it right after.
    WidgetsBinding.instance.addPostFrameCallback((_) => notifyListeners());
  }
}

/// A tab's dot: red while it is being recorded (M14), green connected, grey not.
Color _dot(OpenTab t, ColorScheme scheme) => (t.controller?.recording ?? false)
    ? Colors.redAccent
    : (t.controller?.connected ?? false)
        ? Colors.green
        : scheme.outline;

/// The tabs, in a strip over the screens (Linux, Windows, a phone on its side): the list first, then each
/// computer with its dot and ✕.
class TabStrip extends StatelessWidget {
  const TabStrip({super.key, required this.tabs});

  final Tabs tabs;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final controllers = [for (final t in tabs.open) ?t.controller];
    return ListenableBuilder(
      listenable: Listenable.merge([tabs, ...controllers]),
      builder: (context, _) => Material(
        color: scheme.surfaceContainer,
        child: SizedBox(
          height: 38,
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
            child: Row(children: [
              _TabChip(
                icon: Icon(Icons.apps, size: 18, color: scheme.onSurfaceVariant),
                label: 'Computers',
                selected: tabs.front == null,
                onTap: () => tabs.show(null),
              ),
              for (final t in tabs.open)
                _TabChip(
                  icon: Icon(Icons.circle, size: 10, color: _dot(t, scheme)),
                  label: t.title,
                  tooltip: '${t.title} · ${t.controller?.state ?? ''}',
                  selected: tabs.front == t.key,
                  onTap: () => tabs.show(t.key),
                  onClose: () => tabs.close(t.key),
                ),
            ]),
          ),
        ),
      ),
    );
  }
}

class _TabChip extends StatelessWidget {
  const _TabChip({required this.icon, required this.label, required this.selected, required this.onTap, this.onClose, this.tooltip});

  final Widget icon;
  final String label;
  final String? tooltip;
  final bool selected;
  final VoidCallback onTap;
  final VoidCallback? onClose;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final chip = Material(
      color: selected ? scheme.secondaryContainer : Colors.transparent,
      borderRadius: BorderRadius.circular(10),
      child: InkWell(
        borderRadius: BorderRadius.circular(10),
        onTap: onTap,
        child: Padding(
          padding: EdgeInsets.only(left: 10, right: onClose == null ? 12 : 2),
          child: Row(mainAxisSize: MainAxisSize.min, children: [
            icon,
            const SizedBox(width: 8),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 180),
              child: Text(label,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                      fontWeight: selected ? FontWeight.w600 : FontWeight.w500,
                      color: selected ? scheme.onSecondaryContainer : scheme.onSurfaceVariant)),
            ),
            if (onClose != null)
              IconButton(
                tooltip: 'Disconnect',
                visualDensity: VisualDensity.compact,
                iconSize: 16,
                onPressed: onClose,
                icon: const Icon(Icons.close),
              ),
          ]),
        ),
      ),
    );
    return Padding(
      padding: const EdgeInsets.only(right: 4),
      child: tooltip == null ? chip : Tooltip(message: tooltip!, child: chip),
    );
  }
}

/// A phone held upright: the open computers in a sheet from the bottom (the round button's «Computers»).
Future<void> showTabsSheet(BuildContext context, Tabs tabs) => showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      // Six computers, each with a long state («Another device connected…»), are taller than the sheet's usual half
      // screen: the fifth and sixth could not be reached (29/11/2026, Note 8). The list scrolls, under a fixed
      // «All computers», up to most of the screen.
      isScrollControlled: true,
      constraints: BoxConstraints(maxHeight: MediaQuery.sizeOf(context).height * 0.85),
      builder: (context) => ListenableBuilder(
        listenable: tabs,
        builder: (context, _) {
          final scheme = Theme.of(context).colorScheme;
          return SafeArea(
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              ListTile(
                leading: const Icon(Icons.apps),
                title: const Text('All computers'),
                onTap: () {
                  Navigator.pop(context);
                  tabs.show(null);
                },
              ),
              const Divider(height: 1),
              Flexible(
                child: ListView(shrinkWrap: true, children: [
                  for (final t in tabs.open)
                    ListTile(
                      leading: Icon(Icons.circle, size: 12, color: _dot(t, scheme)),
                      title: Text(t.title, overflow: TextOverflow.ellipsis),
                      subtitle: Text(t.controller?.state ?? '', maxLines: 2, overflow: TextOverflow.ellipsis),
                      selected: tabs.front == t.key,
                      onTap: () {
                        Navigator.pop(context);
                        tabs.show(t.key);
                      },
                      trailing:
                          IconButton(tooltip: 'Disconnect', icon: const Icon(Icons.close), onPressed: () => tabs.close(t.key)),
                    ),
                ]),
              ),
              const SizedBox(height: 8),
            ]),
          );
        },
      ),
    );
