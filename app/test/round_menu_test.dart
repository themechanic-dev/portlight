// The round menu on an upright phone (03/12/2026): ten buttons and five screens took two bars out to ~360 dp,
// almost half the S22, with the fourth screen past its left edge. Three bars, a little smaller, now.

import 'dart:math' as math;

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/view.dart';

/// Where each button's middle is, as the menu places them (inner bar first; degrees from straight right, up).
List<List<math.Point<double>>> places(List<int> counts, double centreX, double centreY) {
  final radii = roundMenuRadii(counts);
  return [
    for (var r = 0; r < counts.length; r++)
      [
        for (var i = 0; i < counts[r]; i++)
          () {
            final deg = counts[r] < 2 ? 135.0 : 90 + 90 * i / (counts[r] - 1);
            final a = deg * math.pi / 180;
            return math.Point(centreX + radii[r] * math.cos(a), centreY - radii[r] * math.sin(a));
          }(),
      ],
  ];
}

void main() {
  test('ten buttons go on two bars of four and six, the screens on a third', () {
    final bars = roundMenuBars(List.generate(10, (i) => 'b$i'), ['all', '1', '2', '3', '4']);
    expect([for (final b in bars) b.length], [4, 6, 5]);
    expect(bars[0], ['b0', 'b1', 'b2', 'b3'], reason: 'sound, microphone, keyboard, touch stay nearest');
  });

  test('few buttons stay on one bar, and one screen makes no screens bar', () {
    expect([for (final b in roundMenuBars(List.generate(5, (i) => i), [0])) b.length], [5]);
    expect([for (final b in roundMenuBars(List.generate(3, (i) => i), [0, 1, 2])) b.length], [3, 3]);
  });

  // The S22 upright at its density: 1440 × 3088 px / 3.5 = 411 × 882 dp; a small phone: 360 × 740 dp.
  for (final (w, h) in [(411.0, 882.0), (360.0, 740.0)]) {
    for (final counts in [
      [4, 6, 5], // a Linux computer with four screens
      [4, 8, 7], // the most: twelve buttons and six screens
      [4, 6], // one screen
    ]) {
      test('on a ${w.round()} dp wide phone, bars $counts stay on the screen and under a third of it', () {
        const fab = 56.0, edge = 16.0, box = roundSpacing;
        final cx = w - edge - fab / 2, cy = h - edge - fab / 2;
        final all = places(counts, cx, cy);
        for (final bar in all) {
          for (final p in bar) {
            expect(p.x - box / 2, greaterThanOrEqualTo(0), reason: 'a button past the left edge at $p');
            expect(p.y - box / 2, greaterThanOrEqualTo(0));
          }
          for (var i = 1; i < bar.length; i++) {
            expect(bar[i].distanceTo(bar[i - 1]), greaterThanOrEqualTo(roundSpacing - 0.01),
                reason: 'neighbours too close');
          }
        }
        final radii = roundMenuRadii(counts);
        final reach = radii.last + roundBarWidth / 2; // from the round button's middle to the outer bar's edge
        expect(reach, lessThan(counts[1] > 6 ? 275 : 220), reason: 'how far the open menu reaches');
        if (w == 411 && counts.length == 3 && counts[1] == 6) {
          expect((h - (cy - reach)) / h, lessThan(0.30), reason: 'the S22: under a third of the height (was ~0.49)');
        }
      });
    }
  }

  test('the bars do not touch each other, nor the round button', () {
    final radii = roundMenuRadii([4, 6, 5]);
    expect(radii.first - roundBarWidth / 2, greaterThan(56 / 2 + 8));
    for (var i = 1; i < radii.length; i++) {
      expect(radii[i] - radii[i - 1], greaterThan(roundBarWidth));
    }
    expect(radii.last + roundBarWidth / 2, lessThan(230), reason: 'was ~390 dp with two bars');
  });
}
