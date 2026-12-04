// Shortcuts as they are kept and shared (sync, Phase 3).
import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/shortcuts.dart';
import 'package:portlight/sync.dart';
import 'package:portlight/tailnet.dart';

class _Tailnet extends Tailnet {
  _Tailnet() : super(null);

  void changed() => notifyListeners();
}

void main() {
  const claude = Shortcut(name: 'Claude', keys: [0xe2, 0xe3], onOff: true, id: 'a1', created: 5, updated: 9);

  test('the settings line keeps id, times, pin, on/off, keys and a name with a bar in it', () {
    final named = claude.stamped(pinned: false);
    final back = Shortcut.decodeShared(Shortcut(name: 'Copy | paste', keys: const [0xe0, 0x06], id: 'b', created: 1, updated: 2).encodeShared())!;
    expect(back.name, 'Copy | paste');
    expect(back.keys, [0xe0, 0x06]);
    expect((back.id, back.created, back.updated), ('b', 1, 2));
    final again = Shortcut.decodeShared(named.encodeShared())!;
    expect((again.pinned, again.onOff, again.id, again.created, again.updated), (false, true, 'a1', 5, 9));
    expect(Shortcut.decodeShared('broken'), isNull);
  });

  test('as a sync item and back', () {
    final item = claude.toItem();
    expect(item['kind'], 'shortcut');
    final back = Shortcut.fromItem(item)!;
    expect(back.encodeShared(), claude.encodeShared());
    expect(Shortcut.fromItem({'kind': 'shortcut', 'id': 'x', 'value': {'name': '', 'keys': [1]}}), isNull);
    expect(Shortcut.fromItem({'kind': 'shortcut', 'id': 'x', 'value': {'name': 'n', 'keys': [999]}}), isNull);
  });

  test('a shortcut kept before sync gets the same id on every device', () {
    const one = Shortcut(name: 'Claude', keys: [0xe2, 0xe3]);
    const pinnedElsewhere = Shortcut(name: 'Claude', keys: [0xe2, 0xe3], pinned: false, onOff: true);
    const other = Shortcut(name: 'Run', keys: [0xe3, 0x15]);
    expect(Shortcut.legacyId(one), Shortcut.legacyId(pinnedElsewhere));
    expect(Shortcut.legacyId(one), isNot(Shortcut.legacyId(other)));
    expect(Shortcut.legacyId(one), matches(RegExp(r'^k[0-9a-f]{8}$')));
  });

  test('signed out: the last round\'s time goes (it is not shared outside the tailnet)', () {
    final tailnet = _Tailnet()..state = 'NeedsLogin';
    final sync = ShortcutSync(null, tailnet, Settings())
      ..last = DateTime(2026, 11, 28, 14, 5)
      ..devices = 2;
    var told = 0;
    sync.addListener(() => told++);
    tailnet.changed();
    expect((sync.last, sync.devices, told), (null, 0, 1));
    tailnet.changed(); // nothing more to say
    expect(told, 1);
  });
}
