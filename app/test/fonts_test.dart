// Fixed-width text keeps its width on Windows too (ΓΝΩΣΤΑ-BUG 27/11/2026: «monospace» alone fell back to Segoe UI
// there): every «monospace» in the app comes with Windows' own fonts.

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/theme.dart';

void main() {
  test('every «monospace» has the Windows fonts after it', () {
    expect(monoFallback.first, 'Consolas');
    final bare = <String>[];
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>().where((f) => f.path.endsWith('.dart'))) {
      final lines = f.readAsLinesSync();
      for (var i = 0; i < lines.length; i++) {
        if (!lines[i].contains("fontFamily: 'monospace'")) continue;
        final near = lines.sublist(i, (i + 3).clamp(0, lines.length)).join('\n');
        if (!near.contains('monoFallback')) bare.add('${f.path}:${i + 1}');
      }
    }
    expect(bare, isEmpty, reason: 'use mono(style) from theme.dart');
  });
}
