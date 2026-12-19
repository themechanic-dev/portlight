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

/// Opens [url] in the browser; when that did not work, a window with its address, to open it by hand. A window
/// and not a line at the bottom: that line belongs to the page, so under the Help's window it was dimmed, and on
/// a phone, where the Help fills the screen, not there at all (the second look at 0.1.2, 20/12/2026).
Future<void> openPage(BuildContext context, String url) async {
  // The app's, not the button's: the Help may be closed by the time the answer comes.
  final navigator = Navigator.of(context, rootNavigator: true);
  if (await pageOpener(url) || !navigator.mounted) return;
  await showDialog<void>(
    context: navigator.context,
    builder: (context) => AlertDialog(
      icon: const Icon(Icons.open_in_new),
      title: const Text('The browser did not open'),
      content: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
        const Text('Open this page in a browser:'),
        const SizedBox(height: 8),
        SelectableText(url),
      ]),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Close')),
        FilledButton.icon(
          icon: const Icon(Icons.copy),
          label: const Text('Copy the address'),
          onPressed: () {
            Clipboard.setData(ClipboardData(text: url));
            Navigator.pop(context);
          },
        ),
      ],
    ),
  );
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
