// Touch on a phone or tablet (M10, 20/11/2026): fingers become the remote computer's mouse. Two ways, with
// a switch in the bar; his choice for the first one: «Σαν touchpad».
//
// Touchpad: the finger moves the pointer as on a laptop's touchpad (the pointer stays where it is when the
// finger lifts); a tap clicks, two fingers tap for the right button or move to scroll, touch and hold then
// move drags (also tap, then touch again and move). Direct: a tap clicks where the finger is, a drag drags,
// touch and hold is the right button. In both, two fingers pinch to zoom the picture in and out.

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';

enum TouchMode { touchpad, direct }

/// What the gestures act on: the remote computer's mouse and the view's zoom.
abstract class TouchTarget {
  /// Where the remote pointer is, in the remote desktop's pixels.
  Offset get cursor;

  /// The remote pointer goes here (clamped to the desktop).
  void moveTo(Offset remote);

  /// A button (1 left, 2 right) at the pointer.
  void button(int button, bool down);

  /// The wheel at the pointer: 120 a notch, positive up (or right).
  void wheel(int units, bool horizontal);

  /// A point of the view as a point of the remote desktop.
  Offset toRemote(Offset local);

  /// Remote pixels per pixel of the view, at the zoom now.
  double get remotePerLocal;

  /// Zoom the picture by `factor` around `focal` (a point of the view), and move it by `pan`.
  void zoom(double factor, Offset focal, Offset pan);
}

class TouchInput {
  TouchInput(this.target);

  final TouchTarget target;
  TouchMode mode = TouchMode.touchpad;

  // How far a finger may move and still tap (view pixels), how still it must be to hold, how long a tap may
  // last, when a touch becomes a hold.
  static const _slop = 12.0;
  static const _still = 6.0;
  static const _tapTime = Duration(milliseconds: 280);
  static const _holdTime = Duration(milliseconds: 450);
  static const _doubleTapGap = Duration(milliseconds: 300);
  // A click holds the button this long (a press and release in the same instant is not always a click).
  static const _clickHold = Duration(milliseconds: 40);
  // Two fingers: a pinch when their distance changes more than their middle moves (and by this much), a
  // scroll when the middle moves more (by this much). Measured from where they touched, not step by step:
  // fingers closing from far apart also move each one past the slop (20/11/2026: pinching in scrolled).
  static const _pinchBy = 20.0;
  static const _scrollBy = 14.0;
  // Scrolling: wheel units per view pixel (30 pixels = one notch of 120).
  static const _wheelPerPixel = 4.0;

  final Map<int, Offset> _start = {};
  final Map<int, Offset> _last = {};
  DateTime _downAt = DateTime.now();
  int _most = 0; // the most fingers down at once in this gesture
  bool _moved = false; // past the slop
  double _farthest = 0; // how far the finger got from where it touched
  bool _dragging = false; // the left button is held
  bool _held = false; // touch and hold happened
  Timer? _holdTimer;
  String _two = ''; // two fingers: '', 'pinch' or 'scroll'
  double _twoStartDistance = 0, _twoLastDistance = 0;
  Offset _twoStartCentre = Offset.zero, _twoLastCentre = Offset.zero;
  double _wheelRest = 0, _wheelRestX = 0;
  DateTime? _lastTapUp;
  Offset? _lastTapAt;
  bool _tapDrag = false; // a touch right after a tap: moving it drags

  void handle(PointerEvent e) {
    switch (e) {
      case PointerDownEvent():
        _down(e);
      case PointerMoveEvent():
        _move(e);
      case PointerUpEvent():
        _up(e, cancelled: false);
      case PointerCancelEvent():
        _up(e, cancelled: true);
      default:
    }
  }

  void _down(PointerDownEvent e) {
    if (_start.isEmpty) {
      _downAt = DateTime.now();
      _most = 0;
      _moved = false;
      _farthest = 0;
      _held = false;
      _two = '';
      final lastUp = _lastTapUp;
      _tapDrag = mode == TouchMode.touchpad &&
          lastUp != null &&
          DateTime.now().difference(lastUp) < _doubleTapGap &&
          _lastTapAt != null &&
          (e.localPosition - _lastTapAt!).distance < _slop * 3;
      _holdTimer?.cancel();
      _holdTimer = Timer(_holdTime, _hold);
    }
    _start[e.pointer] = e.localPosition;
    _last[e.pointer] = e.localPosition;
    _most = math.max(_most, _start.length);
    if (_start.length == 2) {
      _holdTimer?.cancel();
      if (_dragging) {
        target.button(1, false);
        _dragging = false;
      }
      final (a, b) = _pair();
      _twoStartDistance = (a - b).distance;
      _twoLastDistance = _twoStartDistance;
      _twoStartCentre = (a + b) / 2;
      _twoLastCentre = _twoStartCentre;
    }
  }

  (Offset, Offset) _pair() {
    final v = _last.values.toList();
    return (v[0], v[1]);
  }

  void _hold() {
    // Only a finger that stayed still (one moving slowly is pointing, measured 20/11/2026).
    if (_start.length != 1 || _moved || _farthest > _still) return;
    _held = true;
    final at = _start.values.first;
    if (mode == TouchMode.touchpad) {
      // Touch and hold: the left button stays down, and moving drags.
      target.button(1, true);
      _dragging = true;
    } else {
      // Direct: the right button where the finger is.
      target.moveTo(target.toRemote(at));
      _click(2);
    }
  }

  void _move(PointerMoveEvent e) {
    final before = _last[e.pointer];
    if (before == null) return;
    _last[e.pointer] = e.localPosition;
    final away = (e.localPosition - _start[e.pointer]!).distance;
    _farthest = math.max(_farthest, away);
    if (!_moved && away > _slop) {
      _moved = true;
      _holdTimer?.cancel();
    }
    if (_start.length == 1 && _most == 1) {
      if (mode == TouchMode.touchpad) {
        // Every move counts, small ones too (pointing at something small); a tap stays a tap within the slop.
        if (_tapDrag && _moved && !_dragging) {
          target.button(1, true);
          _dragging = true;
        }
        // The finger's way, in remote pixels, a little faster when the finger is fast (as touchpads do).
        final delta = e.localPosition - before;
        final speed = delta.distance;
        final gain = 1.0 + math.min(speed / 25.0, 1.5);
        target.moveTo(target.cursor + delta * target.remotePerLocal * gain);
      } else {
        if (!_moved || _held) return; // a tap, or the right button was given
        if (!_dragging) {
          target.moveTo(target.toRemote(_start[e.pointer]!));
          target.button(1, true);
          _dragging = true;
        }
        target.moveTo(target.toRemote(e.localPosition));
      }
      return;
    }
    if (_start.length == 2) {
      final (a, b) = _pair();
      final distance = (a - b).distance;
      final centre = (a + b) / 2;
      if (_two.isEmpty && _twoStartDistance > 0) {
        final spread = (distance - _twoStartDistance).abs();
        final slide = (centre - _twoStartCentre).distance;
        if (spread > _pinchBy && spread > slide) {
          _two = 'pinch';
        } else if (slide > _scrollBy && slide > spread) {
          _two = 'scroll';
        }
      }
      if (_two == 'pinch' && _twoLastDistance > 0) {
        target.zoom(distance / _twoLastDistance, centre, centre - _twoLastCentre);
      } else if (_two == 'scroll') {
        // Natural scrolling, as on the phone: the content follows the fingers.
        final d = centre - _twoLastCentre;
        _wheelRest += d.dy * _wheelPerPixel;
        _wheelRestX += -d.dx * _wheelPerPixel;
        final units = _wheelRest.truncate();
        if (units != 0) {
          target.wheel(units, false);
          _wheelRest -= units;
        }
        final unitsX = _wheelRestX.truncate();
        if (unitsX != 0) {
          target.wheel(unitsX, true);
          _wheelRestX -= unitsX;
        }
      }
      _twoLastDistance = distance;
      _twoLastCentre = centre;
    }
  }

  void _up(PointerEvent e, {required bool cancelled}) {
    final start = _start.remove(e.pointer);
    _last.remove(e.pointer);
    if (start == null || _start.isNotEmpty) return;
    // The last finger is up: what was the gesture?
    _holdTimer?.cancel();
    final quick = DateTime.now().difference(_downAt) < _tapTime;
    if (_dragging) {
      target.button(1, false);
      _dragging = false;
      _lastTapUp = null;
    } else if (!cancelled && !_moved && !_held && quick && _two.isEmpty) {
      if (_most == 1) {
        if (mode == TouchMode.direct) target.moveTo(target.toRemote(start));
        _click(1);
        _lastTapUp = DateTime.now();
        _lastTapAt = start;
      } else if (_most == 2) {
        _click(2);
        _lastTapUp = null;
      }
    } else {
      _lastTapUp = null;
    }
    _two = '';
    _wheelRest = 0;
    _wheelRestX = 0;
    _tapDrag = false;
  }

  void _click(int button) {
    target.button(button, true);
    Timer(_clickHold, () => target.button(button, false));
  }

  void dispose() {
    _holdTimer?.cancel();
  }
}
