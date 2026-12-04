// Why a connection ended, said to fit what was on the other end (29/11/2026: a Proxmox console that closed after
// its guest's Shut down said «…or its agent did», and there is no agent there).

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/view.dart';

void main() {
  const closed = 'connection reset by peer';
  const lost = 'no sign from the computer for 12 s';

  test('a computer with the agent: it, or its agent, restarted', () {
    expect(disconnectedText(closed, null), contains('or its agent did'));
    expect(disconnectedText(lost, null), contains('or its agent did'));
  });

  test("a guest's console: the machine shut down or restarted, no agent", () {
    final c = disconnectedText(closed, null, through: 'proxmox');
    expect(c, startsWith('The console closed'));
    expect(c, contains('shut down'));
    expect(c, isNot(contains('agent')));
    expect(disconnectedText(lost, null, through: 'proxmox'), startsWith('The console stopped answering'));
  });

  test('a computer without the agent (Remote Desktop, VNC): shut down or restarted, no agent', () {
    final c = disconnectedText(closed, null, through: 'remote');
    expect(c, contains('shut down or restarted'));
    expect(c, isNot(contains('agent')));
    expect(disconnectedText(lost, null, through: 'remote'), isNot(contains('agent')));
  });

  test('the rest stays as it was', () {
    expect(disconnectedText(null, 'closed by the app'), 'Disconnected.');
    expect(disconnectedText(closed, null, replaced: true, through: 'proxmox'), startsWith('Another device connected'));
    expect(disconnectedText('operation timed out', null, through: 'proxmox'), 'The computer did not answer.');
  });
}
