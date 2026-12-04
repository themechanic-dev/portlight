// Connect by address (03/12/2026): «tailnet:» alone reached nothing and put the tailnet's own words on the screen.

import 'package:flutter_test/flutter_test.dart';
import 'package:portlight/main.dart';

void main() {
  test('an address needs a computer after its kind', () {
    expect(addressComplete('tailnet:'), isFalse);
    expect(addressComplete('  tailnet:  '), isFalse);
    expect(addressComplete('tailnet::3389'), isFalse);
    expect(addressComplete('tcp:'), isFalse);
    expect(addressComplete(''), isFalse);
    expect(addressComplete('tailnet:office-pc'), isTrue);
    expect(addressComplete('tailnet:office-pc:3389'), isTrue);
    expect(addressComplete('tcp:192.0.2.7:3390'), isTrue);
    expect(addressComplete('console:{"agent":"x"}'), isTrue);
  });
}
