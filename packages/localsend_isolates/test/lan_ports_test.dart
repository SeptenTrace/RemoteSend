import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_isolates/constants.dart';

void main() {
  test('RemoteSend can coexist with LocalSend and still discover its devices', () {
    expect(defaultPort, 53319);
    expect(discoveryPort(defaultPort), 53317);
    expect(peerPorts(defaultPort), [53319, 53317]);
  });

  test('invalid saved or edited settings cannot advertise an undialable port or disable registration', () {
    for (final port in [null, -1, 0, 65536]) {
      expect(validLanPort(port), defaultPort);
    }
    for (final port in [1, 53317, 54321, 65535]) {
      expect(validLanPort(port), port);
    }
    for (final timeout in [null, -1, 0, 0x100000000]) {
      expect(validDiscoveryTimeout(timeout), defaultDiscoveryTimeout);
    }
    expect(validDiscoveryTimeout(1500), 1500);
  });

  test('custom channels and explicitly selected LocalSend ports stay exact', () {
    for (final port in [53317, 53318, 55555]) {
      expect(discoveryPort(port), port);
      expect(peerPorts(port), [port]);
    }
  });
}
