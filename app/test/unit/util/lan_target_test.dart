import 'dart:async';

import 'package:localsend_app/util/lan_target.dart';
import 'package:localsend_isolates/model/device.dart';
import 'package:test/test.dart';

const device = Device(
  signalingId: null,
  ip: '192.168.1.9',
  version: '2.1',
  port: 53317,
  alias: 'LocalSend',
  https: true,
  fingerprint: 'LEGACY',
  deviceModel: null,
  deviceType: DeviceType.mobile,
  download: false,
  channels: [],
);

void main() {
  test('bare addresses use both defaults, explicit ports use just that installation', () {
    expect(parseLanTarget('192.168.1.9', 53319).ports, [53319, 53317]);
    expect(parseLanTarget('192.168.1.9:53317', 53319).ports, [53317]);
    expect(parseLanTarget('192.168.1.9:53319', 53319).ports, [53319]);
    expect(parseLanTarget('192.168.1.9', 51234).ports, [51234]);
    expect(parseLanTarget('192.168.1.9:51234', 53319).host, '192.168.1.9');
    for (final bad in ['192.168.1.9:0', '192.168.1.9:65536', '192.168.1.9:port', '[]:80']) {
      expect(() => parseLanTarget(bad, 53319), throwsFormatException);
    }
  });

  test('scoped IPv6 does not turn the last segment into a port', () {
    const host = 'fe80::1%3';
    expect(parseLanTarget(host, 53319).host, host);
    expect(parseLanTarget('fe80::5331', 53319).ports, [53319, 53317]);
    final target = parseLanTarget(formatLanTarget(host, 53317), 53319);
    expect(target.host, host);
    expect(target.ports, [53317]);
  });

  for (final self in [false, true]) {
    test('try LocalSend after ${self ? 'our own fingerprint' : 'a silent first port'}', () async {
      final probes = <int>[];
      final found = await findLanTarget(
        input: '192.168.1.9',
        port: 53319,
        ownFingerprint: 'SELF',
        probe: (host, port) async {
          probes.add(port);
          if (port == 53319) {
            if (self) return device.copyWith(fingerprint: 'SELF', port: port);
            throw TimeoutException('registration timed out');
          }
          return device;
        },
      );
      expect(probes, [53319, 53317]);
      expect(found, same(device));
    });
  }

  test('a co-installed app must not prevent the initial smart scan', () {
    final local = [device.ip!];
    final multi = device.copyWith(
      ip: 'fe80::9%3',
      channels: [HttpChannel(host: device.ip!, port: device.port, https: true)],
    );
    expect(needsLanScan([], local), isTrue);
    expect(needsLanScan([device], local), isTrue);
    expect(needsLanScan([multi], local), isTrue);
    expect(needsLanScan([device, device.copyWith(ip: '192.168.1.10')], local), isFalse);
  });

  test('a recent address cannot silently select a different device', () async {
    final probes = <int>[];
    await expectLater(
      findLanTarget(
        recent: device,
        input: device.ip!,
        port: 53319,
        ownFingerprint: 'SELF',
        probe: (host, port) async {
          probes.add(port);
          return device.copyWith(fingerprint: 'DIFFERENT');
        },
      ),
      throwsStateError,
    );
    expect(probes, [53317]);
  });
}
