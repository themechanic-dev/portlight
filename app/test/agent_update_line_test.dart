// What a computer's card says after the owner's "Update now" (28/11/2026: an update that did not go in left the
// card on "Updating…" past its 3 minutes, then quiet).

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/tailnet.dart';
import 'package:portlight/update.dart';

void main() {
  const c = Computer(name: 'home', address: '100.1.2.3', system: 'Windows', direct: true, screens: [], version: '0.0.200');

  test('updating while it may still come, then that it did not go in', () {
    final u = Updates(null);
    u.status = {
      'agents': {
        '100.1.2.3': {'state': 'asked'},
      },
    };
    u.askedAt(c, DateTime.now().subtract(const Duration(seconds: 30)));
    expect(u.agentLine(c), ('Updating: the agent is back in a minute.', false));
    u.askedAt(c, DateTime.now().subtract(const Duration(minutes: 4)));
    expect(u.agentLine(c), ('Agent 0.0.200 · the update did not go in', false));
    // A new version there: the card says it as usual.
    const newer = Computer(name: 'home', address: '100.1.2.3', system: 'Windows', direct: true, screens: [], version: '0.0.201');
    expect(u.agentLine(newer), ('Agent 0.0.201', false));
  });
}
