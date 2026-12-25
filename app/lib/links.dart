// The pages the app opens in the browser: the sign-in page (tailnet.dart), and the one with the agent's files
// (19/12/2026). Whoever has the app from the Snap Store does not find the agent there (a system service is not a
// strict snap), so the empty list and the Help have a button that leads to it.

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'native.dart' show logLine;

/// The newest release on GitHub, with the agent's files for Linux and Windows. The Help's text has it too.
const agentPage = 'https://github.com/themechanic-dev/portlight/releases/latest';

/// Opens [url] in the user's browser (on Android in a Custom Tab over the app); false when it could not.
/// [signIn], Android: the sign-in page, which needs the app's notification while it is in front.
Future<bool> openInBrowser(String url, {bool signIn = false}) async {
  try {
    if (Platform.isAndroid) {
      await const MethodChannel('portlight/view').invokeMethod('openUrl', {'url': url, 'signIn': signIn});
    } else if (Platform.isWindows) {
      // The user's default browser (xdg-open is Linux's).
      await Process.run('rundll32', ['url.dll,FileProtocolHandler', url]);
    } else {
      final r = await Process.run('xdg-open', [url]);
      if (r.exitCode != 0) {
        logLine('[links] xdg-open ended with ${r.exitCode}: ${'${r.stderr}'.trim()}');
        return false;
      }
    }
    return true;
  } on Exception catch (e) {
    logLine('[links] could not open the browser: $e');
    return false;
  }
}

/// What opens a page for [openPage]; a test puts its own here.
@visibleForTesting
Future<bool> Function(String url) pageOpener = openInBrowser;

/// A clock that only goes forward, for [openPage]; a test moves its own.
@visibleForTesting
Duration Function() pageClock = _sinceStart;

final _watch = Stopwatch()..start();
Duration _sinceStart() => _watch.elapsed;

/// A second press of the same page this soon after the first is taken as the same press: a double click, or a
/// press again while the browser is still coming up, opened two tabs (ΓΝΩΣΤΑ-BUG 141, 20/12/2026). Pressed
/// again later, the page opens again.
const samePress = Duration(seconds: 3);

/// When each page was last sent to the browser.
final _sent = <String, Duration>{};

/// A test starts with no page sent.
@visibleForTesting
void forgetPagesSent() => _sent.clear();

/// Opens [url] in the browser; when that did not work, a window with its address, to open it by hand. A window
/// and not a line at the bottom: that line belongs to the page, so under the Help's window it was dimmed, and on
/// a phone, where the Help fills the screen, not there at all (the second look at 0.1.2, 20/12/2026).
Future<void> openPage(BuildContext context, String url) async {
  final now = pageClock();
  if (_sent[url] case final last? when now - last < samePress) return;
  _sent[url] = now;
  // The app's, not the button's: the Help may be closed by the time the answer comes.
  final navigator = Navigator.of(context, rootNavigator: true);
  if (await pageOpener(url)) return;
  // Nothing opened: a press after the window below is a new try, however soon.
  _sent.remove(url);
  if (!navigator.mounted) return;
  await showDialog<void>(context: navigator.context, builder: (context) => _NoBrowser(url: url));
}

/// The page's address, to open it by hand.
class _NoBrowser extends StatefulWidget {
  const _NoBrowser({required this.url});

  final String url;

  @override
  State<_NoBrowser> createState() => _NoBrowserState();
}

class _NoBrowserState extends State<_NoBrowser> {
  // The window stays, and says it: before, it closed at once, and nothing told that the address was copied
  // (ΓΝΩΣΤΑ-BUG 141).
  bool _copied = false;

  Future<void> _copy() async {
    try {
      await Clipboard.setData(ClipboardData(text: widget.url));
    } on PlatformException catch (e) {
      logLine('[links] could not copy the address: $e');
      return;
    }
    if (mounted) setState(() => _copied = true);
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      icon: const Icon(Icons.open_in_new),
      title: const Text('The browser did not open'),
      content: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
        const Text('Open this page in a browser:'),
        const SizedBox(height: 8),
        SelectableText(widget.url),
      ]),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Close')),
        FilledButton.icon(
          icon: Icon(_copied ? Icons.check : Icons.copy),
          label: Text(_copied ? 'Copied' : 'Copy the address'),
          onPressed: _copy,
        ),
      ],
    );
  }
}

/// A button that opens a page in the browser.
class PageButton extends StatelessWidget {
  const PageButton({super.key, required this.label, required this.url});

  final String label;
  final String url;

  @override
  Widget build(BuildContext context) {
    return FilledButton.icon(
      onPressed: () => openPage(context, url),
      icon: const Icon(Icons.open_in_new),
      label: Text(label),
    );
  }
}
