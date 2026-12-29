import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_isolates/constants.dart';

void main() {
  test('RemoteSend can coexist with LocalSend and still discover its devices', () {
    expect(defaultPort, 53319);
    expect(discoveryPort(defaultPort), 53317);
    expect(peerPorts(defaultPort), [53319, 53317]);
  });

  test('custom channels and explicitly selected LocalSend ports stay exact', () {
    for (final port in [53317, 53318, 55555]) {
      expect(discoveryPort(port), port);
      expect(peerPorts(port), [port]);
    }
  });
}
