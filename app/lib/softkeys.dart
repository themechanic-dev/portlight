// The phone's own keyboard for the remote computer (M10, 20/11/2026), with a row of the keys it does not
// have: Esc, Tab, Ctrl, Alt, Win, Shift, the arrows, Home/End, Page Up/Down, Delete, F1–F12, Ctrl+Alt+Del.
// Ctrl, Alt, Win and Shift stay down until the next key (tap again to let go).
//
// What is typed arrives in a hidden text field and goes on at once: letters as themselves (any language,
// as Unicode), Enter and Backspace as keys; with a modifier down, letters and digits go as keys (Ctrl+C).

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// HID usages of the keys in the row.
class Hid {
  static const enter = 0x28, escape = 0x29, backspace = 0x2A, tab = 0x2B;
  static const f1 = 0x3A;
  static const home = 0x4A, pageUp = 0x4B, delete = 0x4C, end = 0x4D, pageDown = 0x4E;
  static const right = 0x4F, left = 0x50, down = 0x51, up = 0x52;
  static const ctrl = 0xE0, shift = 0xE1, alt = 0xE2, win = 0xE3;
  static const printScreen = 0x46, insert = 0x49, space = 0x2C, menu = 0x65;

  /// The keys a shortcut can have besides the modifiers, in the order they are offered.
  static final List<int> choices = [
    for (var u = 0x04; u <= 0x1D; u++) u, // A–Z
    for (var u = 0x1E; u <= 0x27; u++) u, // 1–9, 0
    for (var u = f1; u < f1 + 12; u++) u, // F1–F12
    escape, tab, enter, space, backspace, delete, insert, home, end, pageUp, pageDown,
    left, right, up, down, printScreen, menu,
  ];

  /// A key's name, as on a keyboard: "Ctrl", "A", "7", "F5", "PgUp".
  static String name(int u) {
    if (u >= 0x04 && u <= 0x1D) return String.fromCharCode(0x41 + u - 0x04);
    if (u >= 0x1E && u <= 0x26) return '${u - 0x1D}';
    if (u >= f1 && u < f1 + 12) return 'F${u - f1 + 1}';
    return switch (u) {
      0x27 => '0',
      ctrl => 'Ctrl',
      shift => 'Shift',
      alt => 'Alt',
      win => 'Win',
      enter => 'Enter',
      escape => 'Esc',
      backspace => 'Backspace',
      tab => 'Tab',
      space => 'Space',
      delete => 'Delete',
      insert => 'Insert',
      home => 'Home',
      end => 'End',
      pageUp => 'PgUp',
      pageDown => 'PgDn',
      left => 'Left',
      right => 'Right',
      up => 'Up',
      down => 'Down',
      printScreen => 'PrtSc',
      menu => 'Menu',
      _ => '0x${u.toRadixString(16)}',
    };
  }

  /// A letter or digit as its key (for Ctrl+C and the like), else null.
  static int? ofChar(String c) {
    final u = c.toLowerCase().codeUnitAt(0);
    if (u >= 0x61 && u <= 0x7A) return 0x04 + u - 0x61; // a–z
    if (u >= 0x31 && u <= 0x39) return 0x1E + u - 0x31; // 1–9
    if (u == 0x30) return 0x27; // 0
    if (u == 0x20) return 0x2C; // space
    return null;
  }

  /// A symbol as its key on a US keyboard, and whether it needs Shift ('+' is Shift and '='), else null: for
  /// Ctrl+'+', Ctrl+'/' and the like. (29/11/2026: a symbol went as text, without the Ctrl, and the Ctrl stayed down
  /// for the letter after it.)
  static (int, bool)? ofSymbol(String c) => switch (c) {
        '-' => (0x2D, false), '=' => (0x2E, false), '[' => (0x2F, false), ']' => (0x30, false),
        '\\' => (0x31, false), ';' => (0x33, false), "'" => (0x34, false), '`' => (0x35, false),
        ',' => (0x36, false), '.' => (0x37, false), '/' => (0x38, false),
        '_' => (0x2D, true), '+' => (0x2E, true), '{' => (0x2F, true), '}' => (0x30, true),
        '|' => (0x31, true), ':' => (0x33, true), '"' => (0x34, true), '~' => (0x35, true),
        '<' => (0x36, true), '>' => (0x37, true), '?' => (0x38, true),
        '!' => (0x1E, true), '@' => (0x1F, true), '#' => (0x20, true), r'$' => (0x21, true), '%' => (0x22, true),
        '^' => (0x23, true), '&' => (0x24, true), '*' => (0x25, true), '(' => (0x26, true), ')' => (0x27, true),
        _ => null,
      };
}

/// How the keys reach the remote computer.
abstract class KeySink {
  void key(int usage, bool down);
  void text(String s);
}

class SoftKeys extends StatefulWidget {
  const SoftKeys({super.key, required this.sink, required this.onClose, this.shiftPaste = false, this.onShiftPaste});

  final KeySink sink;
  final VoidCallback onClose;

  /// This computer takes text with no key (Greek, emoji) with Ctrl+Shift+V, as terminals do; null: no switch.
  final bool shiftPaste;
  final ValueChanged<bool>? onShiftPaste;

  @override
  State<SoftKeys> createState() => _SoftKeysState();
}

class _SoftKeysState extends State<SoftKeys> {
  // The field always holds this; what the keyboard adds or takes away is what was typed.
  static const _rest = '  ';
  final _field = TextEditingController(text: _rest);
  final _focus = FocusNode();
  final Set<int> _mods = {};
  bool _fKeys = false;

  @override
  void initState() {
    super.initState();
    _reset();
    WidgetsBinding.instance.addPostFrameCallback((_) => _show());
  }

  void _show() {
    _focus.requestFocus();
    SystemChannels.textInput.invokeMethod<void>('TextInput.show');
  }

  void _reset() {
    _field.value = const TextEditingValue(text: _rest, selection: TextSelection.collapsed(offset: _rest.length));
  }

  void _changed(String now) {
    if (now.length < _rest.length) {
      for (var i = now.length; i < _rest.length; i++) {
        _press(Hid.backspace);
      }
    } else if (now.length > _rest.length) {
      final typed = now.substring(_rest.length);
      if (_mods.isEmpty) {
        widget.sink.text(typed);
      } else {
        for (final c in typed.characters) {
          final k = Hid.ofChar(c);
          final s = k == null ? Hid.ofSymbol(c) : null;
          if (k != null) {
            _press(k);
          } else if (s != null) {
            _press(s.$1, shift: s.$2);
          } else {
            // No key for it (another script, an emoji): it goes as text, and the modifiers let go, as after any key.
            widget.sink.text(c);
            if (_mods.isNotEmpty) setState(_mods.clear);
          }
        }
      }
    }
    _reset();
  }

  /// A key with the modifiers that are down; then they let go.
  void _press(int usage, {bool shift = false}) {
    final mods = [..._mods, if (shift && !_mods.contains(Hid.shift)) Hid.shift];
    for (final m in mods) {
      widget.sink.key(m, true);
    }
    widget.sink.key(usage, true);
    widget.sink.key(usage, false);
    for (final m in mods.reversed) {
      widget.sink.key(m, false);
    }
    if (_mods.isNotEmpty) setState(_mods.clear);
  }

  void _ctrlAltDel() {
    for (final k in [Hid.ctrl, Hid.alt, Hid.delete]) {
      widget.sink.key(k, true);
    }
    for (final k in [Hid.delete, Hid.alt, Hid.ctrl]) {
      widget.sink.key(k, false);
    }
    if (_mods.isNotEmpty) setState(_mods.clear);
  }

  @override
  void dispose() {
    _field.dispose();
    _focus.dispose();
    super.dispose();
  }

  Widget _key(String label, VoidCallback onTap, {bool on = false, String? tip}) {
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 2),
      child: Material(
        color: on ? scheme.primary : scheme.surfaceContainerHighest,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: () {
            HapticFeedback.selectionClick();
            onTap();
          },
          child: Tooltip(
            message: tip ?? label,
            child: Container(
              constraints: const BoxConstraints(minWidth: 44),
              height: 40,
              alignment: Alignment.center,
              padding: const EdgeInsets.symmetric(horizontal: 10),
              child: Text(label,
                  style: TextStyle(fontWeight: FontWeight.w600, color: on ? scheme.onPrimary : scheme.onSurface)),
            ),
          ),
        ),
      ),
    );
  }

  Widget _mod(String label, int usage) => _key(label, () {
        setState(() => _mods.contains(usage) ? _mods.remove(usage) : _mods.add(usage));
      }, on: _mods.contains(usage), tip: '$label: down until the next key');

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final keys = _fKeys
        ? [
            for (var i = 0; i < 12; i++) _key('F${i + 1}', () => _press(Hid.f1 + i)),
          ]
        : [
            _key('Esc', () => _press(Hid.escape)),
            _key('Tab', () => _press(Hid.tab)),
            _mod('Ctrl', Hid.ctrl),
            _mod('Alt', Hid.alt),
            _mod('Win', Hid.win),
            _mod('Shift', Hid.shift),
            _key('←', () => _press(Hid.left), tip: 'Left'),
            _key('↑', () => _press(Hid.up), tip: 'Up'),
            _key('↓', () => _press(Hid.down), tip: 'Down'),
            _key('→', () => _press(Hid.right), tip: 'Right'),
            _key('Home', () => _press(Hid.home)),
            _key('End', () => _press(Hid.end)),
            _key('PgUp', () => _press(Hid.pageUp), tip: 'Page Up'),
            _key('PgDn', () => _press(Hid.pageDown), tip: 'Page Down'),
            _key('Del', () => _press(Hid.delete), tip: 'Delete'),
            _key('Ctrl+Alt+Del', _ctrlAltDel),
            if (widget.onShiftPaste != null)
              _key('Paste with Ctrl+Shift+V', () => widget.onShiftPaste!(!widget.shiftPaste),
                  on: widget.shiftPaste,
                  tip: widget.shiftPaste
                      ? 'On this computer, text with no key (Greek, emoji) is pasted with Ctrl+Shift+V, as terminals '
                          'want. Tap for Ctrl+V.'
                      : 'Text with no key (Greek, emoji) is pasted with Ctrl+V. Tap for Ctrl+Shift+V on this '
                          'computer, as terminals want.'),
          ];
    return Material(
      color: scheme.surfaceContainer,
      child: SafeArea(
        top: false,
        child: SizedBox(
          height: 52,
          child: Row(children: [
            // The hidden field the phone's keyboard types into.
            SizedBox(
              width: 1,
              height: 1,
              child: Opacity(
                opacity: 0,
                child: TextField(
                  controller: _field,
                  focusNode: _focus,
                  autocorrect: false,
                  enableSuggestions: false,
                  keyboardType: TextInputType.visiblePassword,
                  textInputAction: TextInputAction.send,
                  onChanged: _changed,
                  onSubmitted: (_) => _press(Hid.enter),
                  onEditingComplete: () {}, // Enter keeps the keyboard open
                ),
              ),
            ),
            // F1–F12 and back. A word, not the "functions" icon: that one reads as a Greek capital sigma
            // (21/11/2026, his question).
            Padding(
              padding: const EdgeInsets.only(left: 6),
              child: _key('Fn', () => setState(() => _fKeys = !_fKeys),
                  on: _fKeys, tip: _fKeys ? 'Back to the other keys' : 'F1 to F12'),
            ),
            Expanded(
              child: ListView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(vertical: 6),
                children: keys,
              ),
            ),
            IconButton(tooltip: 'Show the keyboard', onPressed: _show, icon: const Icon(Icons.keyboard)),
            IconButton(tooltip: 'Close the keys', onPressed: widget.onClose, icon: const Icon(Icons.keyboard_hide)),
          ]),
        ),
      ),
    );
  }
}
