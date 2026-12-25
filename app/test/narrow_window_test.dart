// A narrow window on Linux and Windows (ΓΝΩΣΤΑ-BUG 142, 20/12/2026): at 334 px the «?» of Connect by address fell
// on its arrow, at 244 px words were cut. The window goes no narrower than 360 px now (my_application.cc,
// win32_window.cpp). There, and wider, each page and each Help article with no word over another and none cut short.
// With a real font from the system: the test's own one draws every letter as wide as it is high.

import 'dart:io';

import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:portlight/claude.dart';
import 'package:portlight/help.dart';
import 'package:portlight/main.dart';
import 'package:portlight/native.dart';
import 'package:portlight/tailnet.dart';
import 'package:portlight/theme.dart';

/// Windows: its own Segoe UI. Linux: DejaVu Sans, wider than Ubuntu's font, so what fits with it fits there.
final _regular = Platform.isWindows ? r'C:\Windows\Fonts\segoeui.ttf' : '/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf';
final _bold = Platform.isWindows ? r'C:\Windows\Fonts\segoeuib.ttf' : '/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf';
const _family = 'PortlightTestSans';

ThemeData _withFont(ThemeData t) =>
    t.copyWith(textTheme: t.textTheme.apply(fontFamily: _family), primaryTextTheme: t.primaryTextTheme.apply(fontFamily: _family));

/// A piece of text on the screen: where its letters are (not its box: a title given the whole row is as wide as
/// the row), only as much of them as shows (a list hides what is scrolled out under its edge), the text it is
/// drawn inside (a link in a line of the Help is a text of its own), and the widgets it comes from (for a failure).
typedef _Text = ({int id, String text, List<Rect> boxes, Set<int> inside, String from});

Rect _onScreen(RenderBox o) => MatrixUtils.transformRect(o.getTransformTo(null), Offset.zero & o.size);

List<_Text> _texts(WidgetTester tester, {RenderObject? root}) {
  final out = <_Text>[];
  void visit(RenderObject o, Set<int> inside, Rect clip) {
    // Not painted: a page kept offstage, something faded out.
    if ((o is RenderOffstage && o.offstage) ||
        (o is RenderOpacity && o.opacity == 0) ||
        (o is RenderAnimatedOpacity && o.opacity.value == 0)) {
      return;
    }
    var within = inside;
    var shows = clip;
    if (o is RenderBox && o.hasSize && (o is RenderAbstractViewport || o is RenderClipRect)) {
      shows = clip.intersect(_onScreen(o));
    }
    if (o is RenderParagraph && o.attached && o.hasSize) {
      final text = o.text.toPlainText(includeSemanticsLabels: false);
      // Through every transform above it (a FittedBox makes the letters smaller too).
      final toScreen = o.getTransformTo(null);
      final boxes = <Rect>[];
      for (final b in o.getBoxesForSelection(TextSelection(baseOffset: 0, extentOffset: text.length))) {
        final r = MatrixUtils.transformRect(toScreen, b.toRect());
        if (r.width > 0 && r.overlaps(shows)) boxes.add(r.intersect(shows));
      }
      final id = out.length;
      final creator = o.debugCreator;
      final from = creator is DebugCreator ? creator.element.debugGetCreatorChain(9) : '';
      out.add((id: id, text: text, boxes: boxes, inside: inside, from: from));
      within = {...inside, id};
    }
    o.visitChildren((c) => visit(c, within, shows));
  }

  if (root != null) {
    visit(root, const {}, Rect.largest);
  } else {
    for (final view in tester.binding.renderViews) {
      visit(view, const {}, Rect.largest);
    }
  }
  return out;
}

/// Nothing cut, nothing out of the window, no two pieces of text over each other ([within]: only in that, a
/// window over the page).
void _expectClean(WidgetTester tester, String where, {Finder? within}) {
  final width = tester.view.physicalSize.width / tester.view.devicePixelRatio;
  final height = tester.view.physicalSize.height / tester.view.devicePixelRatio;
  final paragraphs = within == null ? find.byType(RichText) : find.descendant(of: within, matching: find.byType(RichText));
  for (final o in paragraphs.evaluate().map((e) => e.renderObject).whereType<RenderParagraph>()) {
    final text = o.text.toPlainText(includeSemanticsLabels: false);
    expect(o.didExceedMaxLines, isFalse, reason: '$where: «$text» cut short');
  }
  // Only what is on the screen: lists lay out a little more than they show.
  final shown = [
    for (final t in _texts(tester, root: within == null ? null : tester.renderObject(within)))
      if (t.text.trim().isNotEmpty) (t: t, boxes: [for (final r in t.boxes) if (r.bottom > 0 && r.top < height) r]),
  ];
  for (final (:t, :boxes) in shown) {
    for (final r in boxes) {
      expect(r.left >= -0.5 && r.right <= width + 0.5, isTrue, reason: '$where: «${t.text}» goes out of the window ($r)');
    }
  }
  for (var i = 0; i < shown.length; i++) {
    for (var j = i + 1; j < shown.length; j++) {
      final (t: a, boxes: ba) = shown[i];
      final (t: b, boxes: bb) = shown[j];
      if (b.inside.contains(a.id) || a.inside.contains(b.id)) continue;
      for (final ra in ba) {
        for (final rb in bb) {
          final over = ra.intersect(rb);
          expect(over.width > 0.5 && over.height > 0.5, isFalse, reason: '$where: «${a.text}» over «${b.text}» ($ra, $rb)\n  first: ${a.from}\n  second: ${b.from}');
        }
      }
    }
  }
}

void main() {
  final fonts = File(_regular).existsSync() && File(_bold).existsSync();

  setUpAll(() async {
    if (!fonts) return;
    final loader = FontLoader(_family)
      ..addFont(Future.value(ByteData.sublistView(File(_regular).readAsBytesSync())))
      ..addFont(Future.value(ByteData.sublistView(File(_bold).readAsBytesSync())));
    await loader.load();
  });

  for (final width in [360.0, 400.0, 479.0, 480.0, 640.0]) {
    for (final dark in [false, true]) {
      final name = '${width.toInt()} px, ${dark ? 'dark' : 'light'}';
      testWidgets('a window $name: the list, Settings and the Help with every word whole and in its place', (tester) async {
        expect(fonts, isTrue, reason: 'no $_regular on this computer: the test needs a real font');
        // A test that failed with a help window open leaves it marked open: the next would open none.
        Help.open = false;
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = Size(width, 720);
        addTearDown(tester.view.reset);
        final native = Native.load();
        final tailnet = Tailnet(native.core)
          ..state = 'Running'
          ..scannedOnce = true;
        final claude = ClaudeHub(native.core, tailnet, ClaudeAccess());
        final settings = Settings();
        await tester.runAsync(HelpLibrary.loadAll);
        await tester.pumpWidget(MaterialApp(
          theme: _withFont(PortlightTheme.light()),
          darkTheme: _withFont(PortlightTheme.dark()),
          themeMode: dark ? ThemeMode.dark : ThemeMode.light,
          home: HomePage(native: native, tailnet: tailnet, settings: settings, claude: claude),
        ));
        await tester.pumpAndSettle();

        // The empty list: the page of the bug.
        expect(find.text('No computers yet'), findsOneWidget);
        _expectClean(tester, '$name, Computers');
        // Every word of the page inside the page's own room, not under its edge (at 244 px «How to add a com»).
        final page = tester.getRect(find.byType(ComputersPage));
        final room = width < 480 ? 16.0 : 32.0;
        for (final t in _texts(tester)) {
          for (final r in t.boxes) {
            if (r.left < page.left) continue; // the sections at the side
            expect(r.left >= page.left + room - 0.5 && r.right <= page.right - room + 0.5, isTrue,
                reason: '$name: «${t.text}» out of the page\'s room ($r in $page)');
          }
        }
        // The «?» of Connect by address beside its words, not on the arrow that opens it.
        final tile = find.byType(ExpansionTile);
        final help = tester.getRect(find.descendant(of: tile, matching: find.byType(HelpButton)));
        final arrow = tester.getRect(find.descendant(of: tile, matching: find.byIcon(Icons.expand_more)));
        expect(help.right <= arrow.left, isTrue, reason: '$name: the «?» ($help) on the arrow ($arrow)');

        await tester.tap(find.descendant(of: find.byType(NavigationRail), matching: find.text('Settings')));
        await tester.pumpAndSettle();
        _expectClean(tester, '$name, Settings');

        await tester.tap(find.descendant(of: find.byType(NavigationRail), matching: find.text('Help')));
        await tester.pumpAndSettle();
        _expectClean(tester, '$name, Help');

        // Every topic in its window, from its top to its end.
        for (final topic in helpTopics) {
          final open = find.descendant(of: find.byType(HelpTopicList), matching: find.text(topic.title));
          await tester.ensureVisible(open);
          await tester.pumpAndSettle();
          await tester.tap(open);
          await tester.pumpAndSettle();
          final window = find.byType(Dialog);
          expect(window, findsOneWidget, reason: '$name: no window for «${topic.title}»');
          final scroll = tester.state<ScrollableState>(
              find.descendant(of: find.byType(HelpArticle), matching: find.byType(Scrollable)).first);
          for (var step = 0;; step++) {
            _expectClean(tester, '$name, Help «${topic.title}» at ${scroll.position.pixels.round()} px', within: window);
            final position = scroll.position;
            if (position.pixels >= position.maxScrollExtent - 0.5 || step > 80) break;
            position.jumpTo((position.pixels + position.viewportDimension * 0.8).clamp(0.0, position.maxScrollExtent));
            await tester.pumpAndSettle();
          }
          await tester.tap(find.descendant(of: window, matching: find.byTooltip('Close')));
          await tester.pumpAndSettle();
        }
      });
    }
  }
}
