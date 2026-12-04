// The phone's key row: Ctrl, Alt, Win and Shift stay down until the next key, whatever that key is (29/11/2026, S22:
// a symbol after Ctrl went as text without the Ctrl, and the Ctrl stayed down for the letter after it).

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:portlight/softkeys.dart';

class _Sink implements KeySink {
  final events = <String>[];
  @override
  void key(int usage, bool down) => events.add('${down ? '+' : '-'}${usage.toRadixString(16)}');
  @override
  void text(String s) => events.add('"$s"');
}

void main() {
  test('symbols have their US keys, with Shift where they need it', () {
    expect(Hid.ofSymbol('-'), (0x2D, false));
    expect(Hid.ofSymbol('+'), (0x2E, true));
    expect(Hid.ofSymbol('/'), (0x38, false));
    expect(Hid.ofSymbol('?'), (0x38, true));
    expect(Hid.ofSymbol(r'\'), (0x31, false));
    expect(Hid.ofSymbol('!'), (0x1E, true));
    expect(Hid.ofSymbol('é'), isNull);
    expect(Hid.ofSymbol('•'), isNull);
  });

  Future<_Sink> row(WidgetTester tester) async {
    final sink = _Sink();
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SoftKeys(sink: sink, onClose: () {}))));
    await tester.pump();
    return sink;
  }

  // What the phone's keyboard types arrives in the hidden field after its two spaces.
  Future<void> type(WidgetTester tester, String s) async {
    await tester.enterText(find.byType(TextField), '  $s');
    await tester.pump();
  }

  testWidgets('Ctrl, then +, is Ctrl+Shift+= and the Ctrl lets go', (tester) async {
    final sink = await row(tester);
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    await type(tester, '+');
    await type(tester, 'w');
    expect(sink.events, ['+e0', '+e1', '+2e', '-2e', '-e1', '-e0', '"w"']);
  });

  testWidgets('Ctrl, then a letter of another script: the letter as text, and the Ctrl lets go', (tester) async {
    final sink = await row(tester);
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    await type(tester, 'λ');
    await type(tester, 'w');
    expect(sink.events, ['"λ"', '"w"']);
  });

  testWidgets('Ctrl, then C, is still Ctrl+C; and without a modifier, symbols are text', (tester) async {
    final sink = await row(tester);
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    await type(tester, 'c');
    await type(tester, '+');
    expect(sink.events, ['+e0', '+6', '-6', '-e0', '"+"']);
  });

  // His «Ρύθμιση ανά υπολογιστή» (29/11/2026): Greek from the phone into a Linux terminal came as «^V».
  testWidgets('the row has the Ctrl+Shift+V switch only when the screen gives one, and it flips', (tester) async {
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SoftKeys(sink: _Sink(), onClose: () {}))));
    expect(find.text('Paste with Ctrl+Shift+V'), findsNothing);

    final flips = <bool>[];
    Future<void> row(bool on) => tester.pumpWidget(MaterialApp(
        home: Scaffold(body: SoftKeys(sink: _Sink(), onClose: () {}, shiftPaste: on, onShiftPaste: flips.add))));
    await row(false);
    await tester.scrollUntilVisible(find.text('Paste with Ctrl+Shift+V'), 200, scrollable: find.byType(Scrollable).last);
    await tester.tap(find.text('Paste with Ctrl+Shift+V'));
    await row(true);
    await tester.tap(find.text('Paste with Ctrl+Shift+V'));
    expect(flips, [true, false]);
  });
}
