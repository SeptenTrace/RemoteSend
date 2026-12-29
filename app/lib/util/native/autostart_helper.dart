import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:localsend_app/util/native/macos_channel.dart';
import 'package:logging/logging.dart';
import 'package:win32_registry/win32_registry.dart';

const startHiddenFlag = '--hidden';

final _logger = Logger('AutoStartHelper');

Future<bool> enableAutoStart({required bool startHidden}) async {
  try {
    switch (defaultTargetPlatform) {
      case TargetPlatform.linux:
        final contents = linuxAutoStartEntry(
          executable: Platform.resolvedExecutable,
          environment: Platform.environment,
          startHidden: startHidden,
        );
        final file = File(linuxAutoStartFilePath(Platform.environment));
        if (!file.parent.existsSync()) {
          file.parent.createSync(recursive: true);
        }
        file.writeAsStringSync(contents);
        return true;
      case TargetPlatform.macOS:
        await setLaunchAtLogin(true);
        await setLaunchAtLoginMinimized(startHidden);
        return true;
      case TargetPlatform.windows:
        _getWindowsRegistryKey().createValue(
          RegistryValue.string(
            _windowsRegistryKeyValue,
            '"${Platform.resolvedExecutable}"${startHidden ? ' $startHiddenFlag' : ''}',
          ),
        );
        return true;
      default:
        return false;
    }
  } catch (e) {
    _logger.warning('Could not enable auto start', e);
    return false;
  }
}

Future<bool> disableAutoStart() async {
  try {
    switch (defaultTargetPlatform) {
      case TargetPlatform.linux:
        final file = File(linuxAutoStartFilePath(Platform.environment));
        if (file.existsSync()) {
          file.deleteSync();
        }
        break;
      case TargetPlatform.macOS:
        await setLaunchAtLogin(false);
        break;
      case TargetPlatform.windows:
        _getWindowsRegistryKey().deleteValue(_windowsRegistryKeyValue);
        break;
      default:
        break;
    }
    return true;
  } catch (e) {
    _logger.warning('Could disable auto start', e);
    return false;
  }
}

Future<bool> isAutoStartEnabled() async {
  switch (defaultTargetPlatform) {
    case TargetPlatform.linux:
      return File(linuxAutoStartFilePath(Platform.environment)).existsSync();
    case TargetPlatform.macOS:
      return await getLaunchAtLogin();
    case TargetPlatform.windows:
      return _getWindowsRegistryKey().getStringValue(_windowsRegistryKeyValue)?.contains(Platform.resolvedExecutable) ?? false;
    default:
      return false;
  }
}

Future<bool> isAutoStartHidden() async {
  switch (defaultTargetPlatform) {
    case TargetPlatform.linux:
      final file = File(linuxAutoStartFilePath(Platform.environment));
      if (!file.existsSync()) {
        return false;
      }
      return file.readAsStringSync().contains(startHiddenFlag);
    case TargetPlatform.macOS:
      return await getLaunchAtLoginMinimized();
    case TargetPlatform.windows:
      return _getWindowsRegistryKey().getStringValue(_windowsRegistryKeyValue)?.contains(startHiddenFlag) ?? false;
    default:
      return false;
  }
}

const _windowsRegistryKeyValue = 'RemoteSend';

RegistryKey _getWindowsRegistryKey() {
  return Registry.openPath(
    RegistryHive.currentUser,
    path: r'Software\Microsoft\Windows\CurrentVersion\Run',
    desiredAccessRights: AccessRights.allAccess,
  );
}

// package_info_plus uses the Dart package name ("localsend_app") on Linux.
// Keep the desktop integration independent of the upstream profile.
@visibleForTesting
String linuxAutoStartFilePath(Map<String, String> environment) {
  final configHome = environment['XDG_CONFIG_HOME'];
  final base = configHome != null && configHome.startsWith('/') ? configHome : '${environment['HOME']}/.config';
  return '$base/autostart/io.github.septentrace.remotesend.desktop';
}

@visibleForTesting
String linuxAutoStartEntry({required String executable, required Map<String, String> environment, required bool startHidden}) {
  // An AppImage's temporary mount goes away after exit. Use the original
  // image path only if this process is actually running from that mount.
  final mount = environment['APPDIR'];
  final image = environment['APPIMAGE'];
  if (mount != null && mount.startsWith('/') && executable.startsWith('$mount/') && image != null && image.startsWith('/')) {
    executable = image;
  }
  if (executable.contains(RegExp(r'[\r\n\x00]'))) {
    throw const FormatException('Invalid desktop executable path');
  }
  // Desktop strings and Exec arguments each consume one layer of escaping.
  final quoted = executable.replaceAll('%', '%%').replaceAllMapped(RegExp(r'["\\$`]'), (match) => '\\${match[0]}').replaceAll('\\', '\\\\');
  return '''
[Desktop Entry]
Type=Application
Name=RemoteSend
Icon=remotesend
Exec="$quoted"${startHidden ? ' $startHiddenFlag' : ''}
StartupNotify=false
Terminal=false
''';
}
