// Recordings (M14, his choice 26/11/2026: «A · Record + Claude»): where they go, their names, and what happens when
// one ends. The core writes them (an MP4 per screen, the pictures as they came, the sound mixed); here: the folder
// (Videos/Portlight; on Android the app's cache first, then the phone's Movies/Portlight), and «Show».

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';

import 'places.dart';

const _channel = MethodChannel('portlight/view');

class Recordings {
  /// Where they are written: the user's Videos folder, Portlight in it; on Android the app's cache (they go into
  /// Movies/Portlight when they end).
  static Future<String> folder() async {
    if (Platform.isAndroid) {
      final d = await _channel.invokeMethod<String>('recordings').catchError((_) => null);
      return d ?? Places.join(Places.data, 'recordings');
    }
    final videos = await _channel.invokeMethod<String>('videos').catchError((_) => null);
    final base = videos != null && videos.isNotEmpty ? videos : Places.join(Places.userHome, 'Videos');
    return Places.join(base, 'Portlight');
  }

  /// The folder as the user knows it, for messages.
  static String get place => Platform.isAndroid ? 'Movies/Portlight' : 'Videos/Portlight';

  /// The files' name: «computer 2026-11-26 22.30», and « Claude» for Claude's work.
  static String name(String computer, {bool claude = false, DateTime? at}) {
    final t = at ?? DateTime.now();
    String two(int n) => n.toString().padLeft(2, '0');
    final clean = computer.replaceAll(RegExp(r'[\\/:*?"<>|\x00-\x1f]'), '-').trim();
    return '${clean.isEmpty ? 'computer' : clean} ${t.year}-${two(t.month)}-${two(t.day)} ${two(t.hour)}.${two(t.minute)}'
        '${claude ? ' Claude' : ''}';
  }

  /// A recording ended with these files: on Android they go into Movies/Portlight. Where each is now, to show it.
  static Future<List<String>> keep(List<String> files) async {
    if (!Platform.isAndroid || files.isEmpty) return files;
    final saved = await _channel.invokeListMethod<String>('saveRecordings', {'files': files}).catchError((_) => null);
    return saved ?? const [];
  }

  /// Android: what a recording the app never ended left in its cache (it closed, the phone turned off) goes into
  /// Movies/Portlight now.
  static Future<void> keepLeftovers() async {
    if (!Platform.isAndroid) return;
    await _channel.invokeListMethod<String>('saveRecordings', {'files': <String>[]}).catchError((_) => null);
  }

  /// One shown: the file manager at it (Linux, Windows), the phone's video player (Android).
  static Future<void> show(String where) => Platform.isAndroid
      ? _channel.invokeMethod('showRecording', {'where': where})
      : _channel.invokeMethod('showFile', {'path': where});
}
