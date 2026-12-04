// Portlight look: calm, modern, the same on Linux, Windows and Android.

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// Fixed-width text (commands, fingerprints, paths). Windows has no font called «monospace» (the test on VM 304,
/// 27/11/2026: it fell back to Segoe UI), so its own come next; Linux and Android take «monospace».
const monoFallback = ['Consolas', 'Cascadia Mono', 'Courier New'];

TextStyle? mono(TextStyle? style) => style?.copyWith(fontFamily: 'monospace', fontFamilyFallback: monoFallback);

/// The window's own title bar as dark as the app (Windows, Linux): Settings → Appearance may differ from the
/// system's theme, and the title bar followed only the system's (28/11/2026, VM 300: a light bar over the dark app).
class FrameTheme {
  static bool? _told;

  /// Once for each change; `MaterialApp.builder` calls it with the theme it builds.
  static void tell(bool dark) {
    if (!(Platform.isWindows || Platform.isLinux) || _told == dark) return;
    _told = dark;
    const MethodChannel('portlight/view').invokeMethod('darkFrame', {'on': dark}).catchError((_) => null);
  }

  @visibleForTesting
  static void forget() => _told = null;
}

class PortlightTheme {
  static const seed = Color(0xFF4F8CFF);

  static ThemeData light() => _base(ColorScheme.fromSeed(seedColor: seed, brightness: Brightness.light));

  static ThemeData dark() => _base(ColorScheme.fromSeed(
        seedColor: seed,
        brightness: Brightness.dark,
        surface: const Color(0xFF0E131C),
      ));

  static ThemeData _base(ColorScheme scheme) => ThemeData(
        useMaterial3: true,
        colorScheme: scheme,
        scaffoldBackgroundColor: scheme.surface,
        navigationRailTheme: NavigationRailThemeData(
          backgroundColor: scheme.surfaceContainerLow,
          indicatorColor: scheme.primaryContainer,
        ),
        chipTheme: ChipThemeData(
          side: BorderSide(color: scheme.outlineVariant),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
        ),
      );
}
