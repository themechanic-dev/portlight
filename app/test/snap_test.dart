// Portlight from the Snap Store (28/11/2026): the user's real home, the bridge's stable name, the permission's
// answers, and Claude's settings changed with all else in them kept.

import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/claude.dart';
import 'package:portlight/places.dart';

void main() {
  const inSnap = {
    'SNAP': '/snap/portlight/x1',
    'SNAP_NAME': 'portlight',
    'HOME': '/home/ann/snap/portlight/x1',
    'SNAP_REAL_HOME': '/home/ann',
  };

  test('a snap is known by SNAP and SNAP_NAME; its user\'s home is SNAP_REAL_HOME', () {
    expect(Places.isSnap(inSnap), isTrue);
    expect(Places.isSnap(const {'HOME': '/home/ann'}), isFalse);
    expect(Places.isSnap(const {'SNAP': '', 'SNAP_NAME': 'portlight'}), isFalse);
    expect(Places.userHomeOf(inSnap), '/home/ann');
    expect(Places.userHomeOf(const {'HOME': '/home/ann'}), '/home/ann');
    // Outside a snap a SNAP_REAL_HOME left in the environment counts for nothing.
    expect(Places.userHomeOf(const {'HOME': '/home/bob', 'SNAP_REAL_HOME': '/home/ann'}), '/home/bob');
    expect(Places.userHomeOf(const {'USERPROFILE': r'C:\Users\ann'}), r'C:\Users\ann');
  });

  test('Claude starts the bridge by the name that stays across the Store\'s updates', () {
    expect(Places.snapBridgeOf(inSnap), '/snap/bin/portlight.mcp');
    expect(Places.snapBridgeOf({...inSnap, 'SNAP_INSTANCE_NAME': 'portlight_beta'}), '/snap/bin/portlight_beta.mcp');
    expect(Places.snapBridgeOf({...inSnap, 'SNAP_INSTANCE_NAME': ''}), '/snap/bin/portlight.mcp');
  });

  test('snapctl\'s no: a snap without the permission, or the permission not given', () {
    // As snapd 2.77 says it (measured 28/11/2026, the snap built without the permission).
    expect(ClaudeApps.snapPermissionFrom('error: snapctl: snap "portlight" has no plug or slot named "claude-config"'),
        SnapClaude.absent);
    expect(ClaudeApps.snapPermissionFrom(''), SnapClaude.notAllowed);
    expect(ClaudeApps.snapPermissionFrom('error: cannot communicate with server'), SnapClaude.notAllowed);
  });

  test('Claude Code\'s entry is the one `claude mcp add --scope user` writes', () {
    expect(ClaudeApps.codeEntry('/snap/bin/portlight.mcp'),
        {'type': 'stdio', 'command': '/snap/bin/portlight.mcp', 'args': <String>[], 'env': <String, String>{}});
  });

  test('a settings file changed in place keeps everything else; broken JSON is left as it is', () {
    final dir = Directory.systemTemp.createTempSync('pl-snap-');
    addTearDown(() => dir.deleteSync(recursive: true));
    final f = File('${dir.path}/.claude.json')
      ..writeAsStringSync(jsonEncode({
        'numStartups': 7,
        'projects': {'/home/ann/x': {'allowedTools': <String>[]}},
        'mcpServers': {'other': {'command': 'x'}},
      }));
    final before = f.statSync();
    ClaudeApps.writeJson(f, inPlace: true, (d) => (d['mcpServers'] as Map)['portlight'] = ClaudeApps.codeEntry('/b'));
    final after = jsonDecode(f.readAsStringSync()) as Map<String, dynamic>;
    expect(after['numStartups'], 7);
    expect((after['projects'] as Map).keys, ['/home/ann/x']);
    expect((after['mcpServers'] as Map).keys, ['other', 'portlight']);
    expect(dir.listSync().length, 1, reason: 'in place: no file beside it');
    expect(f.statSync().modified.isBefore(before.modified), isFalse);
    // No file yet: made.
    final fresh = File('${dir.path}/new/claude_desktop_config.json');
    ClaudeApps.writeJson(fresh, (d) => d['mcpServers'] = {'portlight': {'command': '/b', 'args': <String>[]}});
    expect(jsonDecode(fresh.readAsStringSync())['mcpServers']['portlight']['command'], '/b');
    // Not JSON: refused, and the file stays as it was.
    f.writeAsStringSync('{ broken');
    expect(() => ClaudeApps.writeJson(f, inPlace: true, (d) => d['x'] = 1), throwsA(isA<String>()));
    expect(f.readAsStringSync(), '{ broken');
  });

  test('in a snap the Claude app\'s file is written over itself: the Store allows that one file, no .tmp beside it', () {
    // The reviewer's answer (forum.snapcraft.io/t/54801, 16/12/2026): the plug names the file, not its folder.
    final dir = Directory.systemTemp.createTempSync('pl-snap-app-');
    addTearDown(() => dir.deleteSync(recursive: true));
    final f = File('${dir.path}/claude_desktop_config.json');
    // As the snap's confinement does: the path beside the file cannot be written (a folder sits there).
    Directory('${f.path}.tmp').createSync();
    f.writeAsStringSync(jsonEncode({
      'theme': 'dark',
      'mcpServers': {'other': {'command': 'x', 'args': <String>[]}},
    }));
    ClaudeApps.connectDesktopIn(f, bridge: '/snap/bin/portlight.mcp', snap: true);
    var after = jsonDecode(f.readAsStringSync()) as Map<String, dynamic>;
    expect(after['theme'], 'dark');
    expect((after['mcpServers'] as Map).keys, ['other', 'portlight']);
    expect(after['mcpServers']['portlight'], {'command': '/snap/bin/portlight.mcp', 'args': <String>[]});
    ClaudeApps.disconnectDesktopIn(f, snap: true);
    after = jsonDecode(f.readAsStringSync()) as Map<String, dynamic>;
    expect(after, {'theme': 'dark', 'mcpServers': {'other': {'command': 'x', 'args': <String>[]}}});
    expect(Directory('${f.path}.tmp').listSync(), isEmpty, reason: 'nothing written beside the file');
    // Outside a snap the same path beside it is used: here it fails, as the snap's confinement would.
    expect(() => ClaudeApps.connectDesktopIn(f, bridge: '/b', snap: false), throwsA(isA<FileSystemException>()));
    // A Claude app that never ran: the snap's file in a folder snapd made, empty.
    final fresh = File('${dir.path}/Claude/claude_desktop_config.json');
    Directory('${dir.path}/Claude').createSync();
    ClaudeApps.connectDesktopIn(fresh, bridge: '/snap/bin/portlight.mcp', snap: true);
    expect(jsonDecode(fresh.readAsStringSync()), {
      'mcpServers': {'portlight': {'command': '/snap/bin/portlight.mcp', 'args': <String>[]}}
    });
    expect(Directory('${dir.path}/Claude').listSync().length, 1);
  });

  test('in a snap with no Claude folder yet: told to open Portlight again, and nothing is made', () {
    // The permission given while Portlight runs: snapd makes ~/.config/Claude only at the next start, and the
    // snap may not make it (17/12/2026: apparmor DENIED mkdir, the user saw a FileSystemException).
    final dir = Directory.systemTemp.createTempSync('pl-snap-nofolder-');
    addTearDown(() => dir.deleteSync(recursive: true));
    final f = File('${dir.path}/Claude/claude_desktop_config.json');
    expect(() => ClaudeApps.connectDesktopIn(f, bridge: '/snap/bin/portlight.mcp', snap: true),
        throwsA(ClaudeApps.snapFolderMissing));
    ClaudeApps.disconnectDesktopIn(f, snap: true);
    expect(dir.listSync(), isEmpty, reason: 'no folder and no file made by the snap');
  });

  test('outside a snap the Claude app\'s file still goes through a new file put in its place', () {
    final dir = Directory.systemTemp.createTempSync('pl-app-');
    addTearDown(() => dir.deleteSync(recursive: true));
    final f = File('${dir.path}/Claude/claude_desktop_config.json');
    ClaudeApps.connectDesktopIn(f, bridge: '/opt/portlight/portlight-mcp', snap: false);
    expect(jsonDecode(f.readAsStringSync())['mcpServers']['portlight']['command'], '/opt/portlight/portlight-mcp');
    ClaudeApps.disconnectDesktopIn(f, snap: false);
    expect(jsonDecode(f.readAsStringSync()), {'mcpServers': <String, dynamic>{}});
    expect(Directory('${dir.path}/Claude').listSync().length, 1);
  });
}
