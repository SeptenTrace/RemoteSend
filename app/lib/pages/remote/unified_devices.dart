import 'package:flutter/material.dart';
import 'package:localsend_app/pages/remote/remote_dialogs.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:localsend_app/provider/device_info_provider.dart';
import 'package:localsend_app/provider/http_provider.dart';
import 'package:localsend_isolates/model/device.dart';
import 'package:localsend_isolates/rust/api/model.dart';
import 'package:localsend_isolates/util/rust.dart';
import 'package:refena_flutter/refena_flutter.dart';

/// Only an explicit binding between two complete identifiers can hide a LAN row.
class UnifiedDevices {
  final paired = <String, Device>{};
  final nearby = <Device>[];
  final candidates = <Device>[];

  UnifiedDevices(RemoteStatus? status, Iterable<Device> devices) {
    final links = <String, List<String>>{};
    for (final peer in status?.peers ?? const <RemotePeer>[]) {
      final fp = status!.lan[peer.id];
      if (fp != null && RegExp(r'^[0-9a-f]{64}$').hasMatch(peer.id)) {
        (links[fp] ??= []).add(peer.id);
      }
    }
    for (final d in devices) {
      if (d.https && d.ip != null && d.signalingId == null && !d.download && RegExp(r'^[0-9A-F]{64}$').hasMatch(d.fingerprint)) {
        final owners = links[d.fingerprint];
        if (owners == null) {
          candidates.add(d);
        } else if (owners.length == 1) {
          paired[owners.single] = d;
          continue;
        }
      }
      nearby.add(d);
    }
  }

  Future<void> link(BuildContext context, RemoteSession session, RemotePeer peer) async {
    final tr = context.trRemote;
    final device = await showDialog<Device>(
      context: context,
      builder: (context) => SimpleDialog(
        title: Text(tr('Select LAN certificate', '选择局域网证书')),
        children: [
          for (final d in candidates) SimpleDialogOption(onPressed: () => Navigator.pop(context, d), child: Text('${d.alias}\n${d.fingerprint}')),
        ],
      ),
    );
    if (device == null || !context.mounted) return;
    if (await confirmRemote(
      context,
      title: tr('Verify both IDs on the same device', '请在同一台设备上核对两项标识'),
      details:
          '${peer.name}\n${peer.id}\n\n${device.alias} · HTTPS\n${device.fingerprint}\n\n${tr("Link only after checking both. Files may go directly to this certificate.", "只有两项都核对无误才能关联。文件可能直接发给持有该证书的设备。")}',
      action: tr('Link', '确认关联'),
    )) {
      await session.run({'op': 'link_lan', 'peer': peer.id, 'fingerprint': device.fingerprint});
    }
  }
}

/// No file or consent request has been issued at this point. A stale address
/// may fall back to QUIC. Never replay a declined or partially completed upload.
Future<bool> verifyLan(BuildContext context, Device device) async {
  try {
    final client = context.ref.read(httpProvider).registrationClient(timeoutMs: 1500, fingerprint: device.fingerprint);
    final response = await client.register(
      protocol: ProtocolType.https,
      ip: device.ip!,
      port: device.port,
      payload: context.ref.read(deviceFullInfoProvider).toRegisterDto(),
    );
    return response.toDevice(device.ip!, device.port, true).fingerprint == device.fingerprint;
  } catch (_) {
    return false;
  }
}
