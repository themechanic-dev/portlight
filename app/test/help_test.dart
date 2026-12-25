// The help (27/11/2026): its texts, their marks, and every place that opens a topic.
import 'dart:async';
import 'dart:io';

import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:portlight/help.dart';
import 'package:portlight/links.dart';
import 'package:portlight/main.dart' show GetTheAgent;

/// A topic's headings, by their names in links.
Set<String> _anchors(String id) => {
      for (final b in parseHelp(File('help/$id.md').readAsStringSync()))
        if (b.kind == HelpBlockKind.heading) b.anchor,
    };

/// A link's target, or a «?»'s: its topic is there, and its heading.
void _expectTarget(String topic, String? section, String where) {
  if (topic.isEmpty) return; // the list of topics
  expect(helpTopic(topic), isNotNull, reason: '$where: no topic "$topic"');
  if (section != null) expect(_anchors(topic), contains(section), reason: '$where: no heading "$section" in $topic');
}

void main() {
  test('blocks: headings, paragraphs over lines, lists with levels and lines that go on, notes', () {
    final blocks = parseHelp('''
Intro line one
and two.

## Remote Desktop and VNC
- first
  - inner
    goes on
1. one
2. two
> a note
> of two lines
After.
''');
    expect([for (final b in blocks) b.kind], [
      HelpBlockKind.paragraph,
      HelpBlockKind.heading,
      HelpBlockKind.bullet,
      HelpBlockKind.bullet,
      HelpBlockKind.numbered,
      HelpBlockKind.numbered,
      HelpBlockKind.note,
      HelpBlockKind.paragraph,
    ]);
    expect(blocks[0].source, 'Intro line one and two.');
    expect(blocks[1].anchor, 'remote-desktop-and-vnc');
    expect((blocks[3].depth, blocks[3].source), (1, 'inner goes on'));
    expect(blocks[5].number, 2);
    expect(blocks[6].source, 'a note of two lines');
    expect(blocks[7].source, 'After.');
  });

  test('inline: bold, code, icons, links; a colon in words stays words', () {
    final pieces = parseHelpInline('Press :connect: **Connect**, run `sudo x`, see [Files](files#taking-files). At 10:30: ok');
    expect(pieces.map((p) => p.toString()).toList(), [
      'HelpSpan.text(Press )',
      'HelpSpan.icon(connect)',
      'HelpSpan.text( )',
      'HelpSpan.text(**Connect)',
      'HelpSpan.text(, run )',
      'HelpSpan.code(sudo x)',
      'HelpSpan.text(, see )',
      'HelpSpan.link(Files → files#taking-files)',
      'HelpSpan.text(. At 10:30: ok)',
    ]);
    final web = parseHelpInline('See [the page](https://example.com/a_b?c=D) or [Files](files)');
    expect([for (final p in web) p.toString()], [
      'HelpSpan.text(See )',
      'HelpSpan.link(the page → https://example.com/a_b?c=D)',
      'HelpSpan.text( or )',
      'HelpSpan.link(Files → files)',
    ]);
    expect([for (final p in web) p.toWeb], [false, true, false, false]);
    expect(splitHelpTarget('files#taking-files'), ('files', 'taking-files'));
    expect(splitHelpTarget('claude'), ('claude', null));
  });

  test('a button: a paragraph that is one web link, and nothing else', () {
    final blocks = parseHelp('''
[Open](https://example.com)

See [the page](https://example.com) there.

[Files](files)

- [Open](https://example.com)
''');
    expect([for (final b in blocks) b.button?.target], ['https://example.com', null, null, null]);
    expect(helpPlain('[Open](https://example.com)'), 'Open');
  });

  test('every topic has its text; its icons are the app\'s; its links lead somewhere', () {
    for (final t in helpTopics) {
      final file = File(t.asset);
      expect(file.existsSync(), isTrue, reason: '${t.asset} is missing');
      final blocks = parseHelp(file.readAsStringSync());
      expect(blocks, isNotEmpty, reason: t.id);
      for (final b in blocks) {
        for (final p in b.inlines) {
          if (p.kind == HelpSpan.icon) expect(helpIcons, contains(p.text), reason: '${t.id}: icon :${p.text}:');
          if (p.toWeb) {
            expect(p.target, agentPage, reason: '${t.id}: a web page the app does not know');
          } else if (p.kind == HelpSpan.link) {
            final (topic, section) = splitHelpTarget(p.target!);
            _expectTarget(topic, section, '${t.id} → ${p.target}');
          }
        }
        // A mark left open shows as it is: none may be.
        expect(b.source.split('**').length.isOdd, isTrue, reason: '${t.id}: a ** left open in «${b.source}»');
        expect(b.source.split('`').length.isOdd, isTrue, reason: '${t.id}: a ` left open in «${b.source}»');
      }
    }
    // Every file in help/ is a topic.
    final files = Directory('help').listSync().whereType<File>().map((f) => f.uri.pathSegments.last).toSet();
    expect(files, {for (final t in helpTopics) '${t.id}.md'});
  });

  test('where the agent is: its page, as a button and in words; both of its files', () {
    final source = File('help/add-a-computer.md').readAsStringSync();
    final buttons = [for (final b in parseHelp(source)) ?b.button];
    expect([for (final b in buttons) (b.text, b.target)], [('Get the agent', agentPage)]);
    expect(source, contains('`${agentPage.replaceFirst('https://', '')}`'));
    expect(source, contains('**portlight-agent_….deb**'));
    expect(source, contains('**Portlight-Agent-…-Setup.exe**'));
    // True wherever the app came from: the Snap Store has no agent (19/12/2026).
    expect(source, isNot(contains('same place')));
  });

  test('every «?», F1 and help window in the app opens a topic and a heading that are there', () {
    final opens = RegExp(r"(?:HelpButton\(|showHelp\(context, |HelpScope\(topic: )'([a-z-]*)'(?:, section: '([a-z0-9-]+)')?");
    var found = 0;
    for (final f in Directory('lib').listSync().whereType<File>().where((f) => f.path.endsWith('.dart'))) {
      for (final m in opens.allMatches(f.readAsStringSync())) {
        _expectTarget(m[1]!, m[2], '${f.path}: ${m[0]}');
        found++;
      }
    }
    expect(found, greaterThan(15));
    // The bar's Help and F1 on a computer's screen, chosen by the system.
    _expectTarget('touch', null, 'view.dart');
    _expectTarget('connected', null, 'view.dart');
  });

  test('the search: every word, in any case; the words around the first', () {
    final t = helpTopic('files')!;
    const plain = 'They go to the computer\'s Downloads folder, or to the folder open in the Files panel.';
    expect(helpMatches('downloads FOLDER', t, plain), isTrue);
    expect(helpMatches('downloads printer', t, plain), isFalse);
    expect(helpMatches('', t, plain), isTrue);
    expect(helpSnippet('panel', plain), contains('Files panel'));
    expect(helpPlain('## A **b** :mic: [c](d) `e`'), 'A b c e.');
    expect(helpPlain('## Heading\nWords'), 'Heading. Words');
  });

  testWidgets('a topic is drawn, with its icons, and a tap on a link in it leads on', (tester) async {
    final problems = helpTopic('problems')!;
    await tester.runAsync(() => HelpLibrary.text(problems));
    String? went;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: HelpArticle(topic: problems, onLink: (t) => went = t))));
    await tester.pumpAndSettle();
    expect(find.text('A computer is not in the list', findRichText: true), findsOneWidget);
    expect(find.byIcon(Icons.refresh), findsOneWidget);
    await tester.ensureVisible(find.text('Sound and microphone'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Sound and microphone'));
    expect(went, 'sound');
    // With a mouse too (Linux, Windows), over the text that can be selected.
    went = null;
    await tester.pump(const Duration(seconds: 1));
    await tester.tap(find.text('Sound and microphone'), kind: PointerDeviceKind.mouse);
    expect(went, 'sound');
  });

  testWidgets('Get the agent: in the Help and under the empty list it opens the agent\'s page', (tester) async {
    final opened = <String>[];
    pageOpener = (url) async {
      opened.add(url);
      return true;
    };
    var now = Duration.zero;
    final clock = pageClock;
    pageClock = () => now;
    forgetPagesSent();
    addTearDown(() {
      pageOpener = openInBrowser;
      pageClock = clock;
      forgetPagesSent();
    });
    final add = helpTopic('add-a-computer')!;
    await tester.runAsync(() => HelpLibrary.text(add));
    String? went;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: HelpArticle(topic: add, onLink: (t) => went = t))));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Get the agent'), kind: PointerDeviceKind.mouse);
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);
    expect(went, isNull, reason: 'a web page is not a topic');
    expect(find.byType(AlertDialog), findsNothing);

    opened.clear();
    now += samePress;
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: GetTheAgent())));
    await tester.tap(find.text('Get the agent'));
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);
    // The way to the Help is still there.
    await tester.tap(find.text('How to add a computer'));
    await tester.pumpAndSettle();
    expect(find.byType(Dialog), findsOneWidget);
    expect(find.widgetWithText(FilledButton, 'Get the agent'), findsNWidgets(2), reason: 'the list\'s, and the Help\'s');
    await tester.tap(find.byTooltip('Close'));
    await tester.pumpAndSettle();
    expect(find.byType(Dialog), findsNothing);
  });

  testWidgets('no browser: a window with the page\'s address, in front of the list and of the Help', (tester) async {
    var answer = Future.value(false);
    pageOpener = (_) => answer;
    forgetPagesSent();
    addTearDown(() {
      pageOpener = openInBrowser;
      forgetPagesSent();
    });
    final copied = <String>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') copied.add((call.arguments as Map)['text'] as String);
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.runAsync(() => HelpLibrary.text(helpTopic('add-a-computer')!));
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: GetTheAgent())));
    final message = find.widgetWithText(AlertDialog, 'The browser did not open');
    final address = find.descendant(of: message, matching: find.text(agentPage));

    // Under the empty list.
    await tester.tap(find.text('Get the agent'));
    await tester.pumpAndSettle();
    expect(address.hitTestable(), findsOneWidget);
    await tester.tap(find.text('Copy the address'));
    await tester.pumpAndSettle();
    expect(copied, [agentPage]);
    // It says so, and stays until closed (ΓΝΩΣΤΑ-BUG 141: it closed at once, saying nothing).
    expect(find.descendant(of: message, matching: find.text('Copied')).hitTestable(), findsOneWidget);
    expect(find.descendant(of: message, matching: find.byIcon(Icons.check)), findsOneWidget);
    expect(find.text('Copy the address'), findsNothing);
    await tester.tap(find.descendant(of: message, matching: find.text('Close')));
    await tester.pumpAndSettle();
    expect(message, findsNothing);

    // In the Help's window: in front of it, and closing it leaves the Help open.
    await tester.tap(find.text('How to add a computer'));
    await tester.pumpAndSettle();
    final inHelp = find.descendant(of: find.byType(HelpArticle), matching: find.text('Get the agent'));
    await tester.tap(inHelp);
    await tester.pumpAndSettle();
    expect(address.hitTestable(), findsOneWidget);
    await tester.tap(find.descendant(of: message, matching: find.text('Close')));
    await tester.pumpAndSettle();
    expect(message, findsNothing);
    expect(find.byType(HelpArticle), findsOneWidget);

    // The Help closed before the answer came: the message still comes.
    final late = Completer<bool>();
    answer = late.future;
    await tester.tap(inHelp);
    await tester.tap(find.byTooltip('Close'));
    await tester.pumpAndSettle();
    expect(find.byType(HelpArticle), findsNothing);
    late.complete(false);
    await tester.pumpAndSettle();
    expect(address.hitTestable(), findsOneWidget);
  });

  testWidgets('a double press opens the page once; pressed again later, it opens again (ΓΝΩΣΤΑ-BUG 141)', (tester) async {
    final opened = <String>[];
    var answer = Future.value(true);
    pageOpener = (url) {
      opened.add(url);
      return answer;
    };
    var now = const Duration(hours: 1);
    final clock = pageClock;
    pageClock = () => now;
    forgetPagesSent();
    addTearDown(() {
      pageOpener = openInBrowser;
      pageClock = clock;
      forgetPagesSent();
    });
    final add = helpTopic('add-a-computer')!;
    await tester.runAsync(() => HelpLibrary.text(add));
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: GetTheAgent())));
    final button = find.widgetWithText(FilledButton, 'Get the agent');

    // A double click: one tab.
    await tester.tap(button, kind: PointerDeviceKind.mouse);
    now += const Duration(milliseconds: 150);
    await tester.tap(button, kind: PointerDeviceKind.mouse);
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);
    // Once more while the browser is still coming up: still the one.
    now += const Duration(seconds: 2);
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);
    // Later, on purpose: it opens again.
    now += samePress;
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(opened, [agentPage, agentPage]);

    // The Help's own button: the same.
    opened.clear();
    now += samePress;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: HelpArticle(topic: add, onLink: (_) {}))));
    await tester.pumpAndSettle();
    await tester.tap(button, kind: PointerDeviceKind.mouse);
    now += const Duration(milliseconds: 150);
    await tester.tap(button, kind: PointerDeviceKind.mouse);
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);

    // No browser, the second press before the first one's answer: one window. Closed, a press at once tries again.
    opened.clear();
    now += samePress;
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: GetTheAgent())));
    final slow = Completer<bool>();
    answer = slow.future;
    await tester.tap(button);
    now += const Duration(milliseconds: 150);
    await tester.tap(button);
    slow.complete(false);
    await tester.pumpAndSettle();
    expect(opened, [agentPage]);
    expect(find.byType(AlertDialog), findsOneWidget);
    await tester.tap(find.text('Close'));
    await tester.pumpAndSettle();
    answer = Future.value(false);
    now += const Duration(milliseconds: 500);
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(opened, [agentPage, agentPage]);
    expect(find.byType(AlertDialog), findsOneWidget);
  });

  testWidgets('F1: the place in front decides; inside a window, that window\'s topic', (tester) async {
    var f1 = 0;
    Help.f1 = () => f1++;
    await tester.pumpWidget(MaterialApp(
      shortcuts: Help.shortcuts,
      actions: Help.actions,
      home: const Scaffold(body: TextField(autofocus: true)),
    ));
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.f1);
    expect(f1, 1);
    // Flutter's own keys are still there (Tab moves the focus, Escape closes a window).
    expect(Help.shortcuts.length, greaterThan(10));

    await tester.pumpWidget(MaterialApp(
      shortcuts: Help.shortcuts,
      actions: Help.actions,
      home: const Scaffold(
        body: HelpScope(topic: 'without-the-agent', section: 'proxmox', child: TextField(autofocus: true)),
      ),
    ));
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.f1);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    expect(f1, 1, reason: 'the window\'s own topic, not the page\'s');
    expect(find.text('Computers without the agent'), findsOneWidget);
    // A second F1 over the help opens no second window.
    await tester.sendKeyEvent(LogicalKeyboardKey.f1);
    await tester.pump();
    expect(find.byType(Dialog), findsOneWidget);
    await tester.tap(find.byTooltip('Close'));
    await tester.pumpAndSettle();
    expect(find.byType(Dialog), findsNothing);
    expect(Help.open, isFalse);
    Help.f1 = null;
  });

  testWidgets('the help window: a link leads on, Back comes back, All topics lists them', (tester) async {
    await tester.runAsync(HelpLibrary.loadAll);
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: Builder(builder: (context) => TextButton(onPressed: () => showHelp(context, 'problems'), child: const Text('open')))),
    ));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(find.text('When something goes wrong'), findsOneWidget);
    await tester.ensureVisible(find.text('Sound and microphone'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Sound and microphone'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Portlight Microphone', findRichText: true), findsOneWidget);
    await tester.tap(find.byTooltip('Back'));
    await tester.pumpAndSettle();
    expect(find.text('When something goes wrong'), findsOneWidget);
    await tester.tap(find.byTooltip('All topics'));
    await tester.pumpAndSettle();
    expect(find.text('Getting started'), findsOneWidget);
    await tester.tap(find.text('Add a computer'));
    await tester.pumpAndSettle();
    expect(find.text('Taking a computer out', findRichText: true), findsOneWidget);
    // On a computer Escape closes it, however far the links went (the Linux test, 27/11/2026).
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(Dialog), findsNothing);
    expect(Help.open, isFalse);
  });

  testWidgets('the Help page: the search keeps the topics that have every word', (tester) async {
    await tester.runAsync(HelpLibrary.loadAll);
    tester.view.physicalSize = const Size(1280, 1800); // room for every topic (the list builds what shows)
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: HelpPage(padding: EdgeInsets.all(16)))));
    await tester.pumpAndSettle();
    expect(find.byType(ListTile), findsNWidgets(helpTopics.length));
    await tester.enterText(find.byType(TextField), 'WAKE firmware');
    await tester.pumpAndSettle();
    expect(find.byType(ListTile), findsOneWidget);
    expect(find.widgetWithText(ListTile, 'Computers without the agent'), findsOneWidget);
    expect(find.textContaining('firmware'), findsOneWidget, reason: 'the words around it, under the title');
    await tester.enterText(find.byType(TextField), 'zzzz nothing');
    await tester.pumpAndSettle();
    expect(find.textContaining('Nothing about'), findsOneWidget);
  });

  testWidgets('the touch card fits a phone, in both ways', (tester) async {
    tester.view.physicalSize = const Size(360 * 3, 780 * 3);
    tester.view.devicePixelRatio = 3;
    addTearDown(tester.view.reset);
    for (final pad in [true, false]) {
      var done = 0;
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: Center(child: TouchTipCard(touchpad: pad, onDone: () => done++))),
      ));
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('Got it'));
      expect(done, 1);
    }
  });
}
