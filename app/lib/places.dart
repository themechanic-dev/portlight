// Where the app keeps its files and finds its own parts, on each system (M8, 20/11/2026): Linux by the XDG
// rules (~/.config, ~/.local/share), Windows in the user's AppData, as Windows programs do; Android (M10) in
// the app's own folder, which Android gives (`init`). One UI, only the plumbing differs.

import 'dart:io';

import 'package:flutter/services.dart';

class Places {
  static Map<String, String> get _env => Platform.environment;

  /// Android: the app's folder, its libraries' folder and the phone's name, asked once at the start.
  static String _androidFiles = '.';
  static String _androidLibs = '.';
  static String androidDevice = 'android';

  static Future<void> init() async {
    if (!Platform.isAndroid) return;
    final m = await const MethodChannel('portlight/view').invokeMapMethod<String, String>('places');
    _androidFiles = m?['files'] ?? _androidFiles;
    _androidLibs = m?['libs'] ?? _androidLibs;
    androidDevice = m?['device'] ?? androidDevice;
  }

  /// The app's home: HOME on Linux (inside a snap, the snap's own), USERPROFILE on Windows.
  static String get home => _env['HOME'] ?? _env['USERPROFILE'] ?? '.';

  /// Portlight from the Snap Store (28/11/2026): the Store updates it, its own settings live in the snap's
  /// folders, and the user's real home is elsewhere.
  static bool get snap => isSnap(_env);

  static bool isSnap(Map<String, String> env) => (env['SNAP'] ?? '').isNotEmpty && (env['SNAP_NAME'] ?? '').isNotEmpty;

  /// The user's own home, where other programs (Claude) keep their settings: inside a snap SNAP_REAL_HOME.
  static String get userHome => userHomeOf(_env);

  static String userHomeOf(Map<String, String> env) =>
      (isSnap(env) ? env['SNAP_REAL_HOME'] : null) ?? env['HOME'] ?? env['USERPROFILE'] ?? '.';

  /// The bridge's name in a snap, which Claude starts: `/snap/bin/<snap>.mcp` stays the same across the Store's
  /// updates (the snap's own folder has its revision in it).
  static String snapBridgeOf(Map<String, String> env) =>
      '/snap/bin/${(env['SNAP_INSTANCE_NAME'] ?? '').isNotEmpty ? env['SNAP_INSTANCE_NAME'] : env['SNAP_NAME']}.mcp';

  /// The app's own folder (its libraries and the Claude bridge are there).
  static String get exeDir => File(Platform.resolvedExecutable).parent.path;

  static String join(String a, String b) => '$a${Platform.pathSeparator}$b';

  /// Other programs' settings live under it: ~/.config, %APPDATA%.
  static String get userConfig => Platform.isAndroid
      ? _androidFiles
      : Platform.isWindows
          ? (_env['APPDATA'] ?? join(home, r'AppData\Roaming'))
          : (_env['XDG_CONFIG_HOME'] ?? '$home/.config');

  /// The app's settings (theme, Claude's switches): ~/.config/portlight, %APPDATA%\Portlight; on Android
  /// in the app's folder.
  static String get config => Platform.isAndroid ? join(_androidFiles, 'config') : join(userConfig, Platform.isWindows ? 'Portlight' : 'portlight');

  /// The app's data (its device in the tailnet): ~/.local/share/portlight, %LOCALAPPDATA%\Portlight.
  static String get data => Platform.isAndroid
      ? join(_androidFiles, 'data')
      : Platform.isWindows
          ? join(_env['LOCALAPPDATA'] ?? join(home, r'AppData\Local'), 'Portlight')
          : '${_env['XDG_DATA_HOME'] ?? '$home/.local/share'}/portlight';

  /// The app's log file, portlight.log (03/12/2026): ~/.local/share/portlight/logs, %LOCALAPPDATA%\Portlight\logs.
  static String get logs => join(data, 'logs');

  /// The app core (Rust): found by the system next to the app.
  static String get clientLib => Platform.isWindows ? 'pl_client.dll' : 'libpl_client.so';

  /// Tailscale (Go), by its full path: the core loads it too. On Android the libraries are unpacked into the
  /// app's library folder when it is installed.
  static String get tsnetLib => Platform.isAndroid
      ? join(_androidLibs, 'libpltsnet.so')
      : Platform.isWindows
          ? join(exeDir, 'pltsnet.dll')
          : '$exeDir/lib/libpltsnet.so';

  /// The bridge Claude starts.
  static String get bridge => snap ? snapBridgeOf(_env) : join(exeDir, Platform.isWindows ? 'portlight-mcp.exe' : 'portlight-mcp');

  /// The Claude app's settings folder. On Windows the Microsoft Store's Claude keeps it inside its package
  /// (measured 03/11/2026): %LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude. Inside a snap
  /// XDG_CONFIG_HOME is the snap's: the Claude app's is in the user's real ~/.config.
  static String get claudeAppConfig {
    if (snap) return '$userHome/.config/Claude';
    if (Platform.isWindows) {
      final packages = Directory(join(_env['LOCALAPPDATA'] ?? join(home, r'AppData\Local'), 'Packages'));
      try {
        for (final d in packages.listSync().whereType<Directory>()) {
          final name = d.path.split(Platform.pathSeparator).last;
          if (name.startsWith('Claude_')) return join(d.path, r'LocalCache\Roaming\Claude');
        }
      } on FileSystemException {
        // no packages folder: the classic install
      }
    }
    return join(userConfig, 'Claude');
  }
}
