import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:localsend_app/pages/remote/unified_devices.dart';
import 'package:localsend_isolates/model/device.dart';

void main() {
  final id = 'a' * 64;
  final cert = 'B' * 64;
  final phone = Device.empty.copyWith(alias: 'Phone', ip: '192.168.2.42', port: 53319, https: true, fingerprint: cert);
  RemoteStatus status({String? link, bool conflict = false, bool cellular = false}) => RemoteStatus({
    'id': 'mac',
    'name': 'Mac',
    'inbox': '/inbox',
    'peers': [
      {'id': id, 'name': 'Phone', 'online': cellular, 'route': cellular ? 'relay' : 'unknown', 'lan': link},
      if (conflict) {'id': 'c' * 64, 'name': 'Phone', 'lan': link},
    ],
  });

  test('same name and address do not link devices, even with the same label on a paired peer', () {
    final list = UnifiedDevices(status(), [phone]);
    expect(list.paired, isEmpty);
    expect(list.nearby, [phone]);
    expect(list.candidates, [phone]);
  });
  test('verified mapping follows a renamed phone to another subnet, retaining unrelated devices', () {
    final moved = phone.copyWith(alias: 'New', ip: '192.168.50.12');
    final other = phone.copyWith(fingerprint: 'D' * 64);
    final list = UnifiedDevices(status(link: cert), [moved, other]);
    expect(list.paired[id], moved);
    expect(list.nearby, [other]);
    expect(list.candidates, [other]);
  });
  test('ambiguous, plaintext and changed certificate observations stay separate', () {
    final plain = phone.copyWith(https: false);
    expect(UnifiedDevices(status(link: cert), [plain]).nearby, [plain]);
    expect(UnifiedDevices(status(link: cert, conflict: true), [phone]).nearby, [phone]);
    expect(UnifiedDevices(status(link: 'E' * 64), [phone]).nearby, [phone]);
  });
  test('paired row survives LAN disappearance and uses the current route', () {
    final offline = status(link: cert);
    final mobile = status(link: cert, cellular: true);
    expect(offline.peers.single.online, isFalse);
    expect(mobile.peers.single.id, offline.peers.single.id);
    expect(UnifiedDevices(mobile, []).paired, isEmpty);
    expect(mobile.peers.single.route, 'relay');
  });
}
