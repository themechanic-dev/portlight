// Keys for Claude (M6): key names ("ctrl+shift+t", "Return", "F5") and typed characters (a US keyboard) as
// USB HID usages, which the core sends as PC scancodes: the remote computer's own layout then applies.

/// Modifiers, by every name Claude may use.
const _modifiers = <String, int>{
  'ctrl': 0xE0, 'control': 0xE0, 'lctrl': 0xE0, 'ctrl_l': 0xE0, 'control_l': 0xE0,
  'shift': 0xE1, 'lshift': 0xE1, 'shift_l': 0xE1,
  'alt': 0xE2, 'lalt': 0xE2, 'alt_l': 0xE2, 'option': 0xE2,
  'super': 0xE3, 'win': 0xE3, 'windows': 0xE3, 'meta': 0xE3, 'cmd': 0xE3, 'command': 0xE3, 'super_l': 0xE3,
  'rctrl': 0xE4, 'ctrl_r': 0xE4, 'control_r': 0xE4,
  'rshift': 0xE5, 'shift_r': 0xE5,
  'ralt': 0xE6, 'alt_r': 0xE6, 'altgr': 0xE6,
  'rsuper': 0xE7, 'super_r': 0xE7,
};

/// Named keys (xdotool's names and the usual ones), lower case.
const _named = <String, int>{
  'return': 0x28, 'enter': 0x28, 'kp_enter': 0x58,
  'escape': 0x29, 'esc': 0x29,
  'backspace': 0x2A, 'back_space': 0x2A,
  'tab': 0x2B,
  'space': 0x2C,
  'minus': 0x2D, 'equal': 0x2E, 'bracketleft': 0x2F, 'bracketright': 0x30, 'backslash': 0x31,
  'semicolon': 0x33, 'apostrophe': 0x34, 'grave': 0x35, 'comma': 0x36, 'period': 0x37, 'slash': 0x38,
  'capslock': 0x39, 'caps_lock': 0x39,
  'printscreen': 0x46, 'print': 0x46, 'scrolllock': 0x47, 'scroll_lock': 0x47, 'pause': 0x48,
  'insert': 0x49, 'home': 0x4A, 'pageup': 0x4B, 'page_up': 0x4B, 'prior': 0x4B,
  'delete': 0x4C, 'del': 0x4C, 'end': 0x4D, 'pagedown': 0x4E, 'page_down': 0x4E, 'next': 0x4E,
  'right': 0x4F, 'left': 0x50, 'down': 0x51, 'up': 0x52,
  'numlock': 0x53, 'num_lock': 0x53,
  'menu': 0x65, 'contextmenu': 0x65,
};

/// The usage of one key name, or null.
int? keyUsage(String name) {
  final n = name.trim().toLowerCase();
  if (n.isEmpty) return null;
  final m = _modifiers[n] ?? _named[n];
  if (m != null) return m;
  final f = RegExp(r'^f([1-9]|1[0-2])$').firstMatch(n);
  if (f != null) return 0x3A + int.parse(f.group(1)!) - 1;
  if (n.length == 1) return charKey(n)?.$1;
  return null;
}

/// "ctrl+shift+t" as usages, held in order; null names the key that is not known.
(List<int>, String?) keyCombo(String combo) {
  final parts = combo.split('+');
  // "ctrl++" means ctrl and the plus key.
  if (combo.endsWith('++')) {
    parts.removeRange(parts.length - 2, parts.length);
    parts.add('+');
  }
  final usages = <int>[];
  for (final p in parts) {
    if (p.length == 1 && p != ' ') {
      final c = charKey(p);
      if (c == null) return (const [], p);
      if (c.$2) usages.add(0xE1); // shift for "+", "?", …
      usages.add(c.$1);
      continue;
    }
    final u = keyUsage(p);
    if (u == null) return (const [], p.trim());
    usages.add(u);
  }
  return (usages, null);
}

bool isModifier(int usage) => usage >= 0xE0 && usage <= 0xE7;

const _shifted = r'!@#$%^&*()';
const _usKeys = <String, (int, bool)>{
  ' ': (0x2C, false), '\n': (0x28, false), '\t': (0x2B, false),
  '-': (0x2D, false), '_': (0x2D, true), '=': (0x2E, false), '+': (0x2E, true),
  '[': (0x2F, false), '{': (0x2F, true), ']': (0x30, false), '}': (0x30, true),
  '\\': (0x31, false), '|': (0x31, true), ';': (0x33, false), ':': (0x33, true),
  "'": (0x34, false), '"': (0x34, true), '`': (0x35, false), '~': (0x35, true),
  ',': (0x36, false), '<': (0x36, true), '.': (0x37, false), '>': (0x37, true),
  '/': (0x38, false), '?': (0x38, true),
};

/// A character as (usage, with shift) on a US keyboard, or null when it has no key there.
(int, bool)? charKey(String ch) {
  if (ch.length != 1) return null;
  final c = ch.codeUnitAt(0);
  if (c >= 0x61 && c <= 0x7A) return (0x04 + c - 0x61, false); // a-z
  if (c >= 0x41 && c <= 0x5A) return (0x04 + c - 0x41, true); // A-Z
  if (c >= 0x31 && c <= 0x39) return (0x1E + c - 0x31, false); // 1-9
  if (c == 0x30) return (0x27, false); // 0
  final s = _shifted.indexOf(ch);
  if (s >= 0) return (s == 9 ? 0x27 : 0x1E + s, true); // !..( are shift+1..9, ) is shift+0
  return _usKeys[ch];
}

/// Whether every character of [text] has a key on a US keyboard.
bool typeable(String text) => text.runes.every((r) => charKey(String.fromCharCode(r)) != null);
