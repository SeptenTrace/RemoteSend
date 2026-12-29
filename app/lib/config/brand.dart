import 'package:localsend_app/gen/strings.g.dart';

const appBrand = 'RemoteSend';
const projectUrl = 'https://github.com/SeptenTrace/RemoteSend';

/// Only apply to interface copy inherited from upstream. Do not transform
/// device names, transfer metadata, URLs, identifiers or contributor credits.
/// Keeping the locale catalogs intact makes upstream translation merges simple.
String brandedLabel(String label) {
  final upstreamName = t.appName;
  if (upstreamName.isNotEmpty) {
    label = label.replaceAll(upstreamName, appBrand);
  }
  return label.replaceAll(RegExp('LocalSend', caseSensitive: false), appBrand);
}

String get projectSummary => LocaleSettings.currentLocale.languageCode == 'zh'
    ? 'RemoteSend 是基于 LocalSend 的独立开源项目。可以在局域网内直接分享文件，也可以与已配对的设备跨网传输。'
    : 'RemoteSend is an independent fork of LocalSend. Share files on your local network or connect to paired devices over the internet.';

String get privacySummary => LocaleSettings.currentLocale.languageCode == 'zh'
    ? '局域网发现会向附近设备公布设备名称、类型和连接信息。关闭局域网加密或使用 HTTP 分享链接时，文件以明文传输。\n\n'
          '跨网功能需要主动开启。配对信息保存在本机。跨网传输使用端到端加密，发现服务和中继在建立连接时可能看到设备标识、IP 地址、时间和流量大小。'
          '中继转发加密数据，文件不会上传到云盘。请只向可信设备分享配对邀请。'
    : 'LAN discovery advertises your device name, type and connection details to nearby devices. '
          'Disabling LAN encryption or sharing via an HTTP link sends file contents in clear text.\n\n'
          'Internet transfers are opt-in and end-to-end encrypted. Pairings are stored locally. '
          'Discovery services and relays may see device IDs, IP addresses, timing and traffic volume. '
          'Relays forward encrypted traffic. Files are not uploaded to cloud storage. Share invitations only with trusted devices.';
