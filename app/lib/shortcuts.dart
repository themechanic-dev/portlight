// Shortcuts (21/11/2026, his idea): keys pressed together on the remote computer from a button in the top
// bar of its screen, e.g. Alt+Win for dictation there with this device's microphone. Made in Settings, each
// pinned to the bar or not; the same on Linux, Windows and Android. Tap the button for one press, or hold it
// and the keys stay down as long as it is held («θα το πατάω και θα το κρατάω», his words about Alt+Win).
// An on/off shortcut (dictation) stays lit after a tap until the next tap («να μένει αναμμένο… όταν το
// ξαναπατάω μια σύντομη φορά να σβήνει», 21/11/2026).

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'softkeys.dart';
import 'sync.dart';
import 'tailnet.dart';
import 'help.dart';

class Shortcut {
  const Shortcut({
    required this.name,
    required this.keys,
    this.pinned = true,
    this.onOff = false,
    this.id = '',
    this.created = 0,
    this.updated = 0,
  });

  final String name;

  /// The same on each of the owner's devices (sync, Phase 3), and when it was made and last changed (ms since
  /// 1970): of two copies the newer stays; the list keeps the order they were made.
  final String id;
  final int created;
  final int updated;

  /// HID usages, in the order they go down: the modifiers, then at most one other key.
  final List<int> keys;
  final bool pinned;

  /// It turns something on and off (dictation): its button stays lit after a tap, until the next tap.
  final bool onOff;

  /// "Alt+Win", "Ctrl+Shift+Esc".
  String get label => keys.map(Hid.name).join('+');

  Shortcut copyWith({bool? pinned}) => stamped(pinned: pinned);

  /// The same shortcut with another id, times or pin.
  Shortcut stamped({String? id, int? created, int? updated, bool? pinned}) => Shortcut(
        name: name,
        keys: keys,
        pinned: pinned ?? this.pinned,
        onOff: onOff,
        id: id ?? this.id,
        created: created ?? this.created,
        updated: updated ?? this.updated,
      );

  /// As a line of the settings file: "1L|e2+e3|Talk to Claude" (1 = pinned, L = on/off).
  String encode() => '${pinned ? 1 : 0}${onOff ? 'L' : ''}|${keys.map((k) => k.toRadixString(16)).join('+')}|$name';

  /// With its id and times in front (the "shortcut2" line): "ID|CREATED|UPDATED|1L|e2+e3|Talk to Claude".
  String encodeShared() => '$id|$created|$updated|${encode()}';

  static Shortcut? decodeShared(String v) {
    final parts = v.split('|');
    if (parts.length < 6) return null;
    final s = decode(parts.sublist(3).join('|'));
    final created = int.tryParse(parts[1]), updated = int.tryParse(parts[2]);
    if (s == null || parts[0].isEmpty || created == null || updated == null) return null;
    return s.stamped(id: parts[0], created: created, updated: updated);
  }

  /// An id for a shortcut kept before sync: from its keys and name, so the same one made on two devices is one
  /// when they first share.
  static String legacyId(Shortcut s) {
    var h = 0x811c9dc5;
    for (final c in '${s.keys.join('+')}|${s.name}'.codeUnits) {
      h = ((h ^ c) * 0x01000193) & 0xffffffff;
    }
    return 'k${h.toRadixString(16).padLeft(8, '0')}';
  }

  /// As a sync item (`pl_proto::sync`).
  Map<String, dynamic> toItem() => {
        'kind': 'shortcut',
        'id': id,
        'created': created,
        'updated': updated,
        'value': {'name': name, 'keys': keys, 'pinned': pinned, 'on_off': onOff},
      };

  static Shortcut? fromItem(Map<String, dynamic> item) {
    final v = item['value'];
    if (v is! Map) return null;
    final keys = [for (final k in (v['keys'] as List? ?? const [])) if (k is int && k > 0 && k <= 0xFF) k];
    final name = '${v['name'] ?? ''}'.trim();
    if (keys.isEmpty || name.isEmpty) return null;
    return Shortcut(
      name: name,
      keys: keys,
      pinned: v['pinned'] == true,
      onOff: v['on_off'] == true,
      id: '${item['id']}',
      created: (item['created'] as num?)?.toInt() ?? 0,
      updated: (item['updated'] as num?)?.toInt() ?? 0,
    );
  }

  static Shortcut? decode(String v) {
    final parts = v.split('|');
    if (parts.length < 3) return null;
    final keys = <int>[];
    for (final k in parts[1].split('+')) {
      final u = int.tryParse(k, radix: 16);
      if (u == null || u <= 0 || u > 0xFF) return null;
      keys.add(u);
    }
    final name = parts.sublist(2).join('|').trim();
    if (keys.isEmpty || name.isEmpty) return null;
    return Shortcut(name: name, keys: keys, pinned: parts[0].startsWith('1'), onOff: parts[0].contains('L'));
  }
}

/// Settings → Shortcuts: the list, and adding, changing, pinning and removing them.
class ShortcutSettings extends StatelessWidget {
  const ShortcutSettings({super.key, required this.settings});

  final Settings settings;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final list = settings.shortcuts;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        Text('Shortcuts', style: text.titleMedium),
        const HelpButton('keys-and-shortcuts', section: 'your-own-shortcuts'),
      ]),
      const SizedBox(height: 2),
      Text(
        'Keys pressed together on the computer you are connected to. A pinned shortcut is a button in the top bar '
        'of its screen: tap it for one press, or hold it to keep the keys down for as long as you hold it '
        '(for dictation that listens while a key is held, say). One set to "On and off" (dictation that a press '
        'turns on and the next press off) keeps its button lit after a tap, until the next tap.',
        style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant),
      ),
      // Shared with the owner's other devices (Phase 3): when it last reached them.
      if (ShortcutSync.current case final sync?)
        ListenableBuilder(
          listenable: Listenable.merge([sync, sync.tailnet]),
          builder: (context, _) {
            final when = sync.last;
            final words = !sync.tailnet.running
                ? 'Shared with your other devices once Portlight is in your tailnet.'
                : when == null
                    ? 'Shared with your other devices when one of them is on.'
                    : 'Shared with your other devices · synced at '
                        '${when.hour.toString().padLeft(2, '0')}:${when.minute.toString().padLeft(2, '0')}';
            return Padding(
              padding: const EdgeInsets.only(top: 6),
              child: Row(children: [
                Icon(Icons.sync, size: 16, color: scheme.onSurfaceVariant),
                const SizedBox(width: 6),
                Flexible(child: Text(words, style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant))),
              ]),
            );
          },
        ),
      const SizedBox(height: 10),
      for (var i = 0; i < list.length; i++)
        Padding(
          padding: const EdgeInsets.only(bottom: 4),
          child: Row(children: [
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(list[i].name, style: text.bodyLarge, overflow: TextOverflow.ellipsis),
                Text('${list[i].label}${list[i].onOff ? ' · on/off' : ''}',
                    style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
              ]),
            ),
            IconButton(
              tooltip: list[i].pinned ? 'Pinned to the top bar: unpin it' : 'Pin it to the top bar',
              isSelected: list[i].pinned,
              color: list[i].pinned ? scheme.primary : null,
              onPressed: () => settings.saveShortcut(i, list[i].copyWith(pinned: !list[i].pinned)),
              icon: Icon(list[i].pinned ? Icons.push_pin : Icons.push_pin_outlined),
            ),
            IconButton(
              tooltip: 'Change it',
              onPressed: () => _edit(context, i),
              icon: const Icon(Icons.edit_outlined),
            ),
            IconButton(
              tooltip: 'Remove it',
              onPressed: () => _remove(context, i),
              icon: const Icon(Icons.delete_outline),
            ),
          ]),
        ),
      Align(
        alignment: Alignment.centerLeft,
        child: OutlinedButton.icon(
          icon: const Icon(Icons.add),
          label: const Text('Add a shortcut'),
          onPressed: () => _edit(context, null),
        ),
      ),
    ]);
  }

  Future<void> _edit(BuildContext context, int? index) async {
    final made = await showDialog<Shortcut>(
      context: context,
      builder: (_) => _ShortcutEditor(start: index == null ? null : settings.shortcuts[index]),
    );
    if (made != null) settings.saveShortcut(index, made);
  }

  void _remove(BuildContext context, int index) {
    final gone = settings.shortcuts[index];
    settings.removeShortcut(index);
    // One message at a time, and it goes by itself (one with an action would stay until dismissed, and a
    // second removal would wait behind it, its Undo bringing back the wrong one: measured 21/11/2026).
    final messenger = ScaffoldMessenger.maybeOf(context);
    messenger?.hideCurrentSnackBar();
    messenger?.showSnackBar(SnackBar(
      persist: false,
      content: Text('Removed “${gone.name}”'),
      action: SnackBarAction(label: 'Undo', onPressed: () => settings.insertShortcut(index, gone)),
    ));
  }
}

class _ShortcutEditor extends StatefulWidget {
  const _ShortcutEditor({this.start});

  final Shortcut? start;

  @override
  State<_ShortcutEditor> createState() => _ShortcutEditorState();
}

class _ShortcutEditorState extends State<_ShortcutEditor> {
  static const _modifiers = [Hid.ctrl, Hid.alt, Hid.shift, Hid.win];

  late final _name = TextEditingController(text: widget.start?.name ?? '');
  late final Set<int> _mods = {...?widget.start?.keys.where(_modifiers.contains)};
  late int _key = widget.start?.keys.where((k) => !_modifiers.contains(k)).firstOrNull ?? 0;
  late bool _pinned = widget.start?.pinned ?? true;
  late bool _onOff = widget.start?.onOff ?? false;

  List<int> get _keys => [..._modifiers.where(_mods.contains), if (_key != 0) _key];

  bool get _ready => _name.text.trim().isNotEmpty && _keys.isNotEmpty;

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final keys = _keys;
    return AlertDialog(
      title: Text(widget.start == null ? 'New shortcut' : 'Change the shortcut'),
      content: SizedBox(
        width: 380,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            TextField(
              controller: _name,
              autofocus: widget.start == null,
              maxLength: 24,
              decoration: const InputDecoration(labelText: 'Name', hintText: 'e.g. Dictation'),
              onChanged: (_) => setState(() {}),
            ),
            const SizedBox(height: 8),
            Text('Keys', style: text.titleSmall),
            const SizedBox(height: 8),
            Wrap(spacing: 8, runSpacing: 8, children: [
              for (final m in _modifiers)
                FilterChip(
                  label: Text(Hid.name(m)),
                  selected: _mods.contains(m),
                  onSelected: (on) => setState(() => on ? _mods.add(m) : _mods.remove(m)),
                ),
            ]),
            const SizedBox(height: 14),
            DropdownButtonFormField<int>(
              initialValue: _key,
              menuMaxHeight: 320,
              decoration: const InputDecoration(labelText: 'And a key (or none)'),
              items: [
                const DropdownMenuItem(value: 0, child: Text('None')),
                for (final k in Hid.choices) DropdownMenuItem(value: k, child: Text(Hid.name(k))),
              ],
              onChanged: (k) => setState(() => _key = k ?? 0),
            ),
            const SizedBox(height: 14),
            Text(
              keys.isEmpty ? 'Choose at least one key.' : 'Sends $_preview',
              style: text.bodyMedium?.copyWith(
                  color: keys.isEmpty ? scheme.onSurfaceVariant : scheme.primary, fontWeight: FontWeight.w600),
            ),
            const SizedBox(height: 6),
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              controlAffinity: ListTileControlAffinity.leading,
              value: _pinned,
              onChanged: (on) => setState(() => _pinned = on ?? true),
              title: const Text('Pin it to the top bar'),
            ),
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              controlAffinity: ListTileControlAffinity.leading,
              value: _onOff,
              onChanged: (on) => setState(() => _onOff = on ?? false),
              title: const Text('On and off'),
              subtitle: const Text('For a shortcut that turns something on and off, like dictation: its button '
                  'stays lit after a tap, until the next tap.'),
            ),
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(
          onPressed: _ready
              ? () => Navigator.pop(
                  context, Shortcut(name: _name.text.trim(), keys: _keys, pinned: _pinned, onOff: _onOff))
              : null,
          child: const Text('Save'),
        ),
      ],
    );
  }

  String get _preview => _keys.map(Hid.name).join('+');
}

/// A pinned shortcut in a screen's top bar. The keys go down when the finger (or the mouse button) does, and
/// up when it lifts: a tap is one press, holding keeps them down. An on/off one stays lit after a tap until the
/// next tap; after a hold it is off (the keys were held for as long as it was on).
class ShortcutButton extends StatefulWidget {
  const ShortcutButton({super.key, required this.shortcut, required this.send});

  final Shortcut shortcut;
  final void Function(int usage, bool down) send;

  @override
  State<ShortcutButton> createState() => _ShortcutButtonState();
}

class _ShortcutButtonState extends State<ShortcutButton> {
  // A press shorter than this is held this long (one that is down and up in the same instant is not always
  // seen: the same with clicks on GNOME, 20/11/2026).
  static const _shortest = Duration(milliseconds: 80);
  // Up to this long it is a tap; longer, a hold (his taps measured 80–155 ms, his holds 0.8–2.8 s, 21/11/2026).
  static const _tap = Duration(milliseconds: 400);

  List<int>? _down; // the keys that went down, until they go up
  DateTime _at = DateTime.now();
  bool _lit = false; // on/off: on since the last tap

  void _press() {
    if (_down != null) return;
    final keys = widget.shortcut.keys;
    _down = keys;
    _at = DateTime.now();
    HapticFeedback.selectionClick();
    for (final k in keys) {
      widget.send(k, true);
    }
    setState(() {});
  }

  Future<void> _release() async {
    final keys = _down;
    if (keys == null) return;
    final held = DateTime.now().difference(_at);
    if (widget.shortcut.onOff) _lit = held <= _tap && !_lit;
    final left = _shortest - held;
    if (left > Duration.zero) await Future<void>.delayed(left);
    for (final k in keys.reversed) {
      widget.send(k, false);
    }
    _down = null;
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    final keys = _down;
    if (keys != null) {
      for (final k in keys.reversed) {
        widget.send(k, false);
      }
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final held = _down != null || _lit;
    final s = widget.shortcut;
    final button = Listener(
      behavior: HitTestBehavior.opaque,
      onPointerDown: (_) => _press(),
      onPointerUp: (_) => _release(),
      onPointerCancel: (_) => _release(),
      // Just as wide as its name («ίσα-ίσα να φαίνεται αυτό που γράφει», 21/11/2026).
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 90),
        height: 32,
        constraints: const BoxConstraints(maxWidth: 140),
        padding: const EdgeInsets.symmetric(horizontal: 10),
        decoration: BoxDecoration(
          color: held ? scheme.primary : scheme.secondaryContainer,
          borderRadius: BorderRadius.circular(16),
        ),
        child: Center(
          widthFactor: 1,
          child: Text(
            s.name,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: TextStyle(
                fontWeight: FontWeight.w600, fontSize: 13, color: held ? scheme.onPrimary : scheme.onSecondaryContainer),
          ),
        ),
      ),
    );
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 3),
      // A tooltip only where there is a mouse to hover (on a phone it would answer the hold).
      child: Theme.of(context).platform == TargetPlatform.android
          ? button
          : Tooltip(
              message: s.onOff
                  ? '${s.label}: click to turn it on, click again to turn it off; or hold'
                  : '${s.label}: click, or hold to keep the keys down',
              child: button),
    );
  }
}
