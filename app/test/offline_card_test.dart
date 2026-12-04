// A computer just shut down stays a grey card, though the tailnet says it is on for minutes more (29/11/2026:
// ~11 minutes among the other devices).

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/tailnet.dart';

void main() {
  const minute = 60 * 1000;
  final now = DateTime(2026, 11, 29, 13).millisecondsSinceEpoch;
  final kept = {
    'system': 'Ubuntu 26.04 LTS',
    'nics': [
      {'mac': 'AA:BB:CC:DD:EE:FF', 'ipv4': ['192.168.0.84/24']},
    ],
    'seen': now - 5 * minute,
  };
  Map<String, dynamic> device({required bool online}) =>
      {'name': 'portlight-pc', 'dns': 'portlight-pc.tail0.ts.net.', 'os': 'linux', 'address': '100.64.0.9', 'online': online};

  test('on in the tailnet, no agent answering, its agent answered minutes ago: a grey card', () {
    final c = Tailnet.offCard(device(online: true), kept, now)!;
    expect(c.online, isFalse);
    expect(c.name, 'portlight-pc');
    expect(c.system, 'Ubuntu 26.04 LTS');
    expect(c.nics.single.mac, 'aa:bb:cc:dd:ee:ff');
    expect(c.seen, DateTime.fromMillisecondsSinceEpoch(now - 5 * minute));
  });

  test('on, no agent, its agent last answered long ago: another device, not a card', () {
    expect(Tailnet.offCard(device(online: true), {...kept, 'seen': now - 31 * minute}, now), isNull);
  });

  test('off in the tailnet: a grey card however long ago it was seen', () {
    expect(Tailnet.offCard(device(online: false), {...kept, 'seen': now - 3 * 24 * 60 * minute}, now)?.online, isFalse);
  });

  test('never ran the agent: no card, on or off', () {
    expect(Tailnet.offCard(device(online: true), null, now), isNull);
    expect(Tailnet.offCard(device(online: false), null, now), isNull);
  });
}
