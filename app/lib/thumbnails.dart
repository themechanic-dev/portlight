// The cards' small pictures (M13, his choice 26/11/2026: «A · Καρτέλες + μικρογραφίες»): each computer's
// screens as they are now, from its agent (the work port's Thumbnail: never through a picture connection, which
// would take the screen from whoever watches it), every 15 s while the list is on screen (60 s on mobile data).
// A computer without that (an older agent, one without the agent, a console) shows the last picture of its last
// connection instead.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'files.dart';
import 'native.dart';
import 'tailnet.dart';

const _channel = MethodChannel('portlight/view');

class Thumbnails extends ChangeNotifier {
  Thumbnails(this.core, this.tailnet) {
    _current = this;
    _life = AppLifecycleListener(onShow: () => _inFront(true), onHide: () => _inFront(false));
    tailnet.addListener(_computersChanged);
  }

  static Thumbnails? _current;

  /// The app's pictures (made when the app starts).
  static Thumbnails? get current => _current;

  final Core core;
  final Tailnet tailnet;

  /// By target (`Computer.target`, a tab's key): the PNG's bytes.
  final _pictures = <String, Uint8List>{};
  // ignore: unused_field
  AppLifecycleListener? _life;
  bool _listShown = false;
  bool _foreground = true;
  bool _asking = false;
  Timer? _next;

  /// The computers asked at least once: one that comes in the list later is asked at once, not at the next round.
  final _asked = <String>{};

  /// The picture asked for: 16:9, about the card's width (280) at 1.4 pixels a point.
  static const width = 400, height = 225;
  static const every = Duration(seconds: 15);
  static const everyOnData = Duration(seconds: 60);

  Uint8List? of(String target) => _pictures[target];

  /// The last picture of a connection that ended: the card shows it until a newer one comes.
  void keep(String target, Uint8List png) {
    _pictures[target] = png;
    // A connection ends while its page goes (the widgets being taken down): the cards hear of it right after.
    scheduleMicrotask(notifyListeners);
  }

  /// The list of computers is on screen, or not: pictures come only while it is.
  void listShown(bool shown) {
    if (shown == _listShown) return;
    _listShown = shown;
    _plan();
  }

  void _inFront(bool on) {
    _foreground = on;
    _plan();
  }

  bool get _wanted => _listShown && _foreground;

  bool _gives(Computer c) => c.online && c.address.isNotEmpty && c.features.contains('thumbnail');

  /// A computer came in the list (the app just started, or signed in, or it was turned on): its picture now,
  /// not up to 15 s later (26/11/2026: the phone's cards stayed empty that long).
  void _computersChanged() {
    if (_wanted && !_asking && tailnet.computers.any((c) => _gives(c) && !_asked.contains(c.target))) _plan();
  }

  void _plan() {
    _next?.cancel();
    _next = null;
    if (_wanted) unawaited(_round());
  }

  /// Every computer whose agent gives them, one after the other; then the next round.
  Future<void> _round() async {
    if (_asking) return;
    _asking = true;
    try {
      for (final c in [...tailnet.computers]) {
        if (!_wanted) break;
        if (!_gives(c)) continue;
        _asked.add(c.target);
        try {
          final answer = await askFiles(core, c.address, {'op': 'thumbnail', 'max_w': width, 'max_h': height});
          final png = (answer['data'] as Map<String, dynamic>?)?['png'] as String?;
          if (png == null) continue;
          final bytes = base64Decode(png);
          // A screen that did not change gives the same bytes: no new picture, no redraw.
          if (listEquals(_pictures[c.target], bytes)) continue;
          _pictures[c.target] = bytes;
          notifyListeners();
        } catch (e) {
          // The card keeps the picture it has (the screen locked, the computer gone a moment).
          logLine('[thumbnail] ${c.name}: $e');
        }
      }
    } finally {
      _asking = false;
    }
    if (!_wanted) return;
    final metered = Platform.isAndroid && (await _channel.invokeMethod<bool>('metered').catchError((_) => false) ?? false);
    if (!_wanted || _next != null) return;
    _next = Timer(metered ? everyOnData : every, () {
      _next = null;
      unawaited(_round());
    });
  }
}

/// A card's picture: 16:9, the screens contained, dark around them.
class ThumbnailPicture extends StatelessWidget {
  const ThumbnailPicture({super.key, required this.png, this.dim = false});

  final Uint8List png;

  /// An old picture (the last connection's, a computer that is off): faded.
  final bool dim;

  @override
  Widget build(BuildContext context) {
    return AspectRatio(
      aspectRatio: 16 / 9,
      child: ColoredBox(
        color: Colors.black,
        child: Opacity(
          opacity: dim ? 0.55 : 1,
          child: Image.memory(png, fit: BoxFit.contain, gaplessPlayback: true, filterQuality: FilterQuality.medium),
        ),
      ),
    );
  }
}

/// A card's picture inside its padding (a Proxmox guest's console, a computer without the agent): the last one of
/// its last connection, when there is one.
class CardPicture extends StatelessWidget {
  const CardPicture({super.key, required this.target});

  final String target;

  @override
  Widget build(BuildContext context) {
    final pictures = Thumbnails.current;
    if (pictures == null) return const SizedBox.shrink();
    return ListenableBuilder(
      listenable: pictures,
      builder: (context, _) {
        final png = pictures.of(target);
        if (png == null) return const SizedBox.shrink();
        return Padding(
          padding: const EdgeInsets.only(bottom: 14),
          child: ClipRRect(borderRadius: BorderRadius.circular(10), child: ThumbnailPicture(png: png)),
        );
      },
    );
  }
}
