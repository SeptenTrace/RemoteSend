import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

import 'package:ffi/ffi.dart';
import 'package:localsend_isolates/util/foreground_service.dart';

/// Run the call on a worker. A blocked send must never delay status or consent.
Future<Map<String, dynamic>> remoteCommand(Map<String, dynamic> command) async {
  final request = jsonEncode(command);
  final response = await Isolate.run(() => _invoke(request));
  if (Platform.isAndroid && (command['op'] == 'start' || command['op'] == 'stop')) {
    ForegroundService.setRemoteListening(command['op'] == 'start', chinese: Platform.localeName.startsWith('zh'));
  }
  return response;
}

Map<String, dynamic> _invoke(String request) {
  final DynamicLibrary lib;
  if (Platform.isAndroid || Platform.isLinux) {
    lib = DynamicLibrary.open('librust_lib_localsend_app.so');
  } else if (Platform.isWindows) {
    lib = DynamicLibrary.open('rust_lib_localsend_app.dll');
  } else {
    lib = DynamicLibrary.process();
  }
  final call = lib.lookupFunction<Pointer<Utf8> Function(Pointer<Utf8>), Pointer<Utf8> Function(Pointer<Utf8>)>('remotesend_command_v1');
  final free = lib.lookupFunction<Void Function(Pointer<Utf8>), void Function(Pointer<Utf8>)>('remotesend_free_v1');
  final input = request.toNativeUtf8();
  try {
    final output = call(input);
    try {
      final response = jsonDecode(output.toDartString()) as Map<String, dynamic>;
      if (response['ok'] != true) throw StateError(response['error'] as String);
      return response['data'] as Map<String, dynamic>;
    } finally {
      free(output);
    }
  } finally {
    malloc.free(input);
  }
}
