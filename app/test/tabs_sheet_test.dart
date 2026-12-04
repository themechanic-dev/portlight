// Six computers open on a phone, each with a long state: every one can be reached in the sheet (29/11/2026, Note 8:
// the fifth and sixth were below the screen and the sheet did not scroll).

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:portlight/tabs.dart';
import 'package:portlight/view.dart';

void main() {
  testWidgets('six tabs with long states: the last one is reached by scrolling, and opens', (tester) async {
    tester.view.physicalSize = const Size(1080, 2220); // a phone upright, 360 × 740 dp
    tester.view.devicePixelRatio = 3;
    addTearDown(tester.view.reset);

    final tabs = Tabs();
    for (var i = 1; i <= Tabs.most; i++) {
      expect(tabs.openOrShow('tailnet:pc-$i:3389', 'pc-$i', () => const SizedBox()), isNull);
      tabs.of('tailnet:pc-$i:3389')!.controller = RemoteController()
        ..state = 'Another device connected to this computer and took the screen. Reconnect to take it back.';
    }
    expect(tabs.openOrShow('tailnet:pc-7:3389', 'pc-7', () => const SizedBox()), contains('At most 6'));

    await tester.pumpWidget(MaterialApp(
      home: Builder(builder: (context) => Scaffold(body: TextButton(onPressed: () => showTabsSheet(context, tabs), child: const Text('open')))),
    ));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();

    expect(find.text('All computers'), findsOneWidget);
    await tester.scrollUntilVisible(find.text('pc-6'), 100, scrollable: find.byType(Scrollable).last);
    await tester.tap(find.text('pc-6'));
    await tester.pumpAndSettle();
    expect(tabs.front, 'tailnet:pc-6:3389');
  });
}
