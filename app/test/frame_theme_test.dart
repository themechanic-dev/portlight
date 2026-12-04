// The window's title bar follows the app's own theme (Settings → Appearance), not only the system's.

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:portlight/theme.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('the title bar is told the theme once for each change', (tester) async {
    final told = <Object?>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(const MethodChannel('portlight/view'), (call) async {
      if (call.method == 'darkFrame') told.add(call.arguments);
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(const MethodChannel('portlight/view'), null));
    FrameTheme.forget();
    Widget app(ThemeMode mode) => MaterialApp(
          theme: PortlightTheme.light(),
          darkTheme: PortlightTheme.dark(),
          themeMode: mode,
          builder: (context, child) {
            FrameTheme.tell(Theme.of(context).brightness == Brightness.dark);
            return child ?? const SizedBox.shrink();
          },
          home: const Scaffold(body: Text('x')),
        );
    await tester.pumpWidget(app(ThemeMode.dark));
    await tester.pumpAndSettle();
    await tester.pumpWidget(app(ThemeMode.dark));
    await tester.pumpAndSettle();
    expect(told, [
      {'on': true},
    ]);
    await tester.pumpWidget(app(ThemeMode.light));
    await tester.pumpAndSettle();
    expect(told.last, {'on': false});
    expect(told.length, 2);
  });
}
