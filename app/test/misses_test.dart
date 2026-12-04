// An app that wakes finds every agent silent for its first scans: the computers were grey «Off» for ~5 s each
// time the phone woke (03/12/2026, S22). A computer keeps its card for a while before it is shown off.

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/tailnet.dart';

void main() {
  final t0 = DateTime(2026, 12, 3, 17, 34);
  DateTime at(int seconds) => t0.add(Duration(seconds: seconds));

  test('a computer that misses a few seconds of scans keeps its card', () {
    final m = Misses();
    expect(m.hold('pc.tail0.ts.net.', at(0)), isTrue);
    expect(m.hold('pc.tail0.ts.net.', at(5)), isTrue);
    expect(m.hold('pc.tail0.ts.net.', at(11)), isTrue);
  });

  test('one that stays silent is shown off after 12 s', () {
    final m = Misses();
    m.hold('pc', at(0));
    expect(m.hold('pc', at(12)), isFalse);
    expect(m.hold('pc', at(60)), isFalse);
  });

  test('an answer starts the count again', () {
    final m = Misses();
    m.hold('pc', at(0));
    m.answered('pc');
    expect(m.hold('pc', at(30)), isTrue, reason: 'a new silence, counted from its own start');
    expect(m.hold('pc', at(41)), isTrue);
    expect(m.hold('pc', at(42)), isFalse);
  });

  test('each computer is counted on its own', () {
    final m = Misses();
    m.hold('a', at(0));
    expect(m.hold('b', at(20)), isTrue);
    expect(m.hold('a', at(20)), isFalse);
    m.clear();
    expect(m.hold('a', at(21)), isTrue);
  });
}
