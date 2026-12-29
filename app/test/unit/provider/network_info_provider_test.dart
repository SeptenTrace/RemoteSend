import 'package:localsend_app/model/state/network_state.dart';
import 'package:localsend_app/provider/local_ip_provider.dart';
import 'package:test/test.dart';

void main() {
  group('discovery interface changes', () {
    const initial = NetworkState(initialized: false, localIps: []);
    const offline = NetworkState(initialized: true, localIps: []);
    const wifi = NetworkState(initialized: true, localIps: ['192.168.0.14', '10.0.0.3']);
    const reordered = NetworkState(initialized: true, localIps: ['10.0.0.3', '192.168.0.14']);
    const changed = NetworkState(initialized: true, localIps: ['192.168.0.27', '10.0.0.3']);

    test('bind to fresh addresses after reconnect or DHCP changes', () {
      expect(discoveryInterfacesChanged(offline, wifi), isTrue);
      expect(discoveryInterfacesChanged(wifi, offline), isTrue);
      expect(discoveryInterfacesChanged(wifi, changed), isTrue);
    });

    test('initial enumeration and reordering do not disrupt the listener', () {
      expect(discoveryInterfacesChanged(initial, wifi), isFalse);
      expect(discoveryInterfacesChanged(wifi, reordered), isFalse);
    });
  });

  group('rankIpAddresses', () {
    test('filtered discovery never re-adds an excluded Wi-Fi subnet', () {
      expect(rankIpAddresses(['10.0.0.2'], '192.168.0.9', interfacesFiltered: true), ['10.0.0.2']);
      expect(rankIpAddresses([], '192.168.0.9', interfacesFiltered: true), isEmpty);
      expect(rankIpAddresses(['10.0.0.2', '10.0.0.3'], '10.0.0.3', interfacesFiltered: true), ['10.0.0.3', '10.0.0.2']);
    });

    test('should only sort list if no primary', () {
      expect(rankIpAddresses(['123.456', '222.1', '321.222'], null), ['123.456', '321.222', '222.1']);
    });

    test('should only take primary', () {
      expect(rankIpAddresses([], '123.123'), ['123.123']);
    });

    test('should sort primary first', () {
      expect(rankIpAddresses(['123.456', '222.1', '321.222'], '123.123'), ['123.123', '123.456', '321.222', '222.1']);
    });

    test('should sort primary first and remove duplicates', () {
      expect(rankIpAddresses(['123.456', '123.123', '222.1', '222.1', '321.222'], '123.123'), ['123.123', '123.456', '321.222', '222.1']);
    });
  });
}
