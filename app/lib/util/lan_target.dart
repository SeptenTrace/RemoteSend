import 'package:localsend_isolates/constants.dart';
import 'package:localsend_isolates/model/device.dart';

/// A literal port always selects a single installation. Bare IPv6 addresses
/// have no port; brackets distinguish a scoped IPv6 address plus a port.
({String host, List<int> ports}) parseLanTarget(String input, int port) {
  final address = input.trim();
  final match = RegExp(r'^(?:\[([^\[\]]+)\]|([^:\[\]]+)):(\d+)$').firstMatch(address);
  if (match != null) {
    final explicit = int.tryParse(match[3]!);
    if (explicit == null || explicit < 1 || explicit > 65535) {
      throw const FormatException('Expected a port between 1 and 65535.');
    }
    return (host: match[1] ?? match[2]!, ports: [explicit]);
  }
  final host = address.startsWith('[') && address.endsWith(']') ? address.substring(1, address.length - 1) : address;
  if (host.isEmpty || host.contains('[') || host.contains(']') || ':'.allMatches(host).length == 1) {
    throw const FormatException('Expected an IP address or IP:port.');
  }
  return (host: host, ports: peerPorts(port));
}

String formatLanTarget(String host, int port) => host.contains(':') ? '[$host]:$port' : '$host:$port';

/// Avoid auto-sending back to this app when LocalSend shares our IP. A recent
/// target must still have its original identity, even on plaintext networks.
Future<Device> findLanTarget({
  required String input,
  required int port,
  required String ownFingerprint,
  required Future<Device> Function(String host, int port) probe,
  Device? recent,
}) async {
  final target = recent == null ? parseLanTarget(input, port) : (host: recent.ip!, ports: [recent.port]);
  for (final candidate in target.ports) {
    try {
      final device = await probe(target.host, candidate);
      if (device.fingerprint == ownFingerprint) {
        throw StateError('This address belongs to this device.');
      }
      if (recent != null && device.fingerprint != recent.fingerprint) {
        throw StateError('The device at this address has changed.');
      }
      return device;
    } catch (_) {
      if (candidate == target.ports.last) rethrow;
    }
  }
  throw StateError('No available port.');
}

/// A co-installed LocalSend can register before the send tab opens, even
/// when multicast is blocked between machines. Still run staged discovery.
bool needsLanScan(Iterable<Device> devices, List<String> localIps) {
  bool local(String? host) => host != null && (host == '::1' || host.startsWith('127.') || localIps.contains(host));
  return devices.every((device) => local(device.ip) || device.channels.whereType<HttpChannel>().any((c) => local(c.host)));
}
