import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/util/native/autostart_helper.dart';

void main() {
  test('autostart uses its own desktop ID even with the upstream Dart package name', () {
    expect(
      linuxAutoStartFilePath({'HOME': '/home/test', 'XDG_CONFIG_HOME': 'relative'}),
      '/home/test/.config/autostart/io.github.septentrace.remotesend.desktop',
    );
    expect(linuxAutoStartFilePath({'XDG_CONFIG_HOME': '/custom'}), '/custom/autostart/io.github.septentrace.remotesend.desktop');
  });

  test('AppImage startup uses the persistent image and quotes the desktop command', () {
    final desktop = linuxAutoStartEntry(
      executable: '/tmp/mount/remotesend_app',
      environment: {'APPDIR': '/tmp/mount', 'APPIMAGE': '/home/test/Remote Send 100%.AppImage'},
      startHidden: true,
    );
    expect(desktop, contains('Name=RemoteSend\n'));
    expect(desktop, contains('Exec="/home/test/Remote Send 100%%.AppImage" --hidden\n'));
    expect(desktop, isNot(contains('localsend')));
  });

  test('unrelated AppImage variables have no effect', () {
    final desktop = linuxAutoStartEntry(
      executable: '/opt/remotesend/remotesend_app',
      environment: {'APPDIR': '/tmp/mount', 'APPIMAGE': '/home/test/Other.AppImage'},
      startHidden: false,
    );
    expect(desktop, contains('Exec="/opt/remotesend/remotesend_app"\n'));
  });
}
