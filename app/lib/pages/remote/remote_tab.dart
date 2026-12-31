import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:intl/intl.dart' show NumberFormat;
import 'package:localsend_app/model/cross_file.dart';
import 'package:localsend_app/pages/remote/remote_dialogs.dart';
import 'package:localsend_app/pages/remote/remote_inbox.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:localsend_app/util/ui/snackbar.dart';
import 'package:localsend_app/widget/responsive_list_view.dart';
import 'package:localsend_isolates/util/file_size_helper.dart';

String _pathLabel(BuildContext context, RemotePath path) => switch (path) {
  RemotePath.ipv6 => context.trRemote('Direct (IPv6)', 'IPv6 直连'),
  RemotePath.ipv4 => context.trRemote('Direct (IPv4)', 'IPv4 直连'),
  RemotePath.direct => context.trRemote('Direct', '直连'),
  RemotePath.relay => context.trRemote('Encrypted relay', '加密中继'),
  RemotePath.unknown => context.trRemote('Checking route', '正在检测连接方式'),
};

String _failure(BuildContext context, String error) {
  final tr = context.trRemote;
  if (error.contains('transfer cancelled')) return tr('Transfer stopped', '已停止传输');
  if (error.contains('request denied')) return tr('The other device declined the transfer.', '对方未接受此次传输。');
  if (error.contains('device did not answer') || error.contains('no response from device')) {
    return tr('No response. Make sure RemoteSend is running on the other device.', '未收到响应，请确认对方已开启跨网传输。');
  }
  if (error.contains('request expired')) return tr('The receive request has expired.', '接收请求已过期。');
  if (error.contains('insufficient free space')) return tr('Not enough free space.', '可用空间不足。');
  return error;
}

class RemoteTab extends StatelessWidget {
  final RemoteSession session;

  final String? lanFingerprint;
  const RemoteTab({required this.session, this.lanFingerprint});

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: session,
      builder: (context, _) {
        final state = session.status;
        final tr = context.trRemote;
        return ResponsiveListView(
          key: PageStorageKey(state == null ? 'remote-setup' : 'remote'),
          padding: const EdgeInsets.all(16),
          children: [
            Row(
              children: [
                Expanded(child: Text(tr('Remote devices', '跨网设备'), style: Theme.of(context).textTheme.headlineSmall)),
                if (state != null) ...[
                  IconButton(tooltip: tr('Refresh', '刷新'), onPressed: session.refresh, icon: const Icon(Icons.refresh)),
                  IconButton(
                    tooltip: tr('Turn off remote transfers', '关闭跨网传输'),
                    onPressed: session.changing
                        ? null
                        : () async {
                            if (await confirmRemote(
                              context,
                              title: tr('Turn off remote transfers?', '关闭跨网传输？'),
                              details: tr(
                                'This stops active transfers and automatic startup. Your paired devices and files will be kept.',
                                '将中断当前跨网传输，并停止随应用启动。已配对设备和已收文件会保留。',
                              ),
                              action: tr('Turn off', '关闭'),
                            )) {
                              await session.disable();
                            }
                          },
                    icon: const Icon(Icons.power_settings_new),
                  ),
                ],
              ],
            ),
            const SizedBox(height: 12),
            if (session.changing) const LinearProgressIndicator(),
            if (session.error != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 12),
                child: Text(session.error!, style: TextStyle(color: Theme.of(context).colorScheme.error)),
              ),
            if (state == null && !session.changing) ...[
              if (session.restoreOnLaunch) TextButton(onPressed: session.disable, child: Text(tr('Disable automatic startup', '关闭自动启动'))),
              TextButton.icon(
                icon: const Icon(Icons.folder_open),
                label: Text(tr('Open inbox offline', '离线查看收件箱')),
                onPressed: () async {
                  try {
                    final inbox = await session.inboxPath();
                    if (context.mounted) await showInbox(context, inbox, changes: session.inboxRevision);
                  } catch (_) {
                    if (context.mounted) context.showSnackBar(context.trRemote('Inbox unavailable.', '收件箱不可用。'));
                  }
                },
              ),
              if (session.supportsSharing && !session.restoreOnLaunch) ...[
                Text(session.sharedHome ?? tr('Desktop profile', '桌面独立身份')),
                TextButton(
                  onPressed: () => session.chooseProfile(false),
                  child: Text(tr('Use existing RemoteSend-CLI folder', '使用已有 RemoteSend-CLI 文件夹')),
                ),
                TextButton(onPressed: () => session.chooseProfile(true), child: Text(tr('Restore desktop profile', '恢复桌面独立身份'))),
                Text(
                  tr(
                    'Enabling this profile activates its existing receive grants. The desktop inbox stays unchanged.',
                    '启用后将沿用所选身份的自动收件授权，桌面收件箱保持不变。',
                  ),
                ),
              ],
              _Setup(session: session),
            ] else if (state != null) ...[
              if (session.supportsSharing && session.sharedHome == null)
                Text(
                  tr(
                    'Desktop profile · To use the CLI profile, wait for transfers to finish and turn off remote transfers first.',
                    '当前使用独立身份。要共用 CLI 身份，请在传输结束后先关闭跨网传输。',
                  ),
                ),
              if (session.sharedHome != null) Text(tr('Shared with CLI · ${session.sharedHome}', '与 CLI 共用 · ${session.sharedHome}')),
              for (final request in state.pending) _ReceivePrompt(key: ValueKey(request.id), request: request, session: session, state: state),
              OutlinedButton.icon(
                onPressed: () => showInbox(context, state.inbox, changes: session.inboxRevision),
                icon: const Icon(Icons.folder_open),
                label: Text(tr('Inbox', '收件箱')),
              ),
              const SizedBox(height: 12),
              Card.filled(
                margin: EdgeInsets.zero,
                child: Padding(
                  padding: const EdgeInsets.all(16),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(tr('This device', '本机'), style: Theme.of(context).textTheme.labelMedium),
                      Row(
                        children: [
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(state.name, style: Theme.of(context).textTheme.titleLarge),
                                Text(shortId(state.id), style: Theme.of(context).textTheme.bodySmall),
                              ],
                            ),
                          ),
                          IconButton(
                            tooltip: tr('Copy device ID', '复制设备 ID'),
                            icon: const Icon(Icons.copy, size: 20),
                            onPressed: () async {
                              await Clipboard.setData(ClipboardData(text: state.id));
                              if (context.mounted) context.showSnackBar(context.trRemote('Device ID copied', '已复制设备 ID'));
                            },
                          ),
                        ],
                      ),
                      const SizedBox(height: 8),
                      if (lanFingerprint != null)
                        ExpansionTile(
                          tilePadding: EdgeInsets.zero,
                          title: Text(tr('Verify device IDs', '核对设备标识')),
                          children: [SelectableText('RemoteSend\n${state.id}\n\nHTTPS · SHA-256\n$lanFingerprint')],
                        ),
                      _RelayStatus(session: session, state: state),
                      const SizedBox(height: 12),
                      Wrap(
                        spacing: 10,
                        runSpacing: 6,
                        children: [
                          for (final create in [true, false])
                            FilledButton.tonalIcon(
                              onPressed: session.changing
                                  ? null
                                  : () => showDialog<void>(
                                      context: context,
                                      builder: (_) => PairDialog(session: session, create: create),
                                    ),
                              icon: Icon(create ? Icons.qr_code : Icons.link),
                              label: Text(create ? tr('Invite', '邀请设备') : tr('Paste invitation', '粘贴邀请')),
                            ),
                          if (state.inviting) RevokeInvitation(session: session),
                        ],
                      ),
                    ],
                  ),
                ),
              ),
              const SizedBox(height: 20),
              Text(tr('Paired devices', '已配对设备'), style: Theme.of(context).textTheme.titleMedium),
              if (state.peers.isEmpty)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 14),
                  child: Text(tr('Invite your other device once to send files across networks.', '邀请另一台设备配对，即可跨网络发送文件。')),
                ),
              for (final peer in state.peers) RemotePeerTile(key: ValueKey(peer.id), session: session, peer: peer),
              const SizedBox(height: 14),
              Text(tr('Transfers', '传输记录'), style: Theme.of(context).textTheme.titleMedium),
              if (state.transfers.isEmpty) Text(tr('No transfers this session.', '本次启动后暂无传输。')),
              for (final transfer in state.transfers) _TransferTile(state: state, session: session, transfer: transfer),
            ],
          ],
        );
      },
    );
  }
}

class _RelayStatus extends StatelessWidget {
  final RemoteSession session;
  final RemoteStatus state;
  const _RelayStatus({required this.session, required this.state});

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    final directOnly = session.relay == 'off';
    final lost = !directOnly && session.relayLost;
    final (icon, text) = switch ((directOnly, state.relayConnected, lost)) {
      (true, _, _) => (Icons.lan_outlined, tr('Direct connections only', '本机仅使用直连')),
      (_, true, _) => (Icons.cloud_done_outlined, tr('This device is connected to a relay', '本机已连接中继')),
      (_, _, true) => (Icons.cloud_off_outlined, tr('Relay disconnected. Direct connections are still possible.', '本机中继已断开，仍可尝试直连。')),
      _ => (Icons.cloud_outlined, tr('No relay connection yet. Direct connections are still possible.', '本机暂未连接中继，仍可尝试直连。')),
    };
    return Semantics(
      liveRegion: lost,
      child: Row(
        children: [
          Icon(icon, size: 18, color: lost ? Theme.of(context).colorScheme.error : Theme.of(context).colorScheme.primary),
          const SizedBox(width: 8),
          Expanded(child: Text(text, style: Theme.of(context).textTheme.bodyMedium)),
        ],
      ),
    );
  }
}

class _Setup extends StatefulWidget {
  final RemoteSession session;
  const _Setup({required this.session});

  @override
  State<_Setup> createState() => _SetupState();
}

class _SetupState extends State<_Setup> {
  late final _name = TextEditingController(text: widget.session.name);
  late final _relay = TextEditingController(text: widget.session.relay);
  final _form = GlobalKey<FormState>();

  @override
  void dispose() {
    _name.dispose();
    _relay.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    return Form(
      key: _form,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const SizedBox(height: 28),
          Icon(Icons.devices_rounded, size: 64, color: Theme.of(context).colorScheme.primary),
          const SizedBox(height: 16),
          Text(
            tr('Send original files over Wi-Fi or mobile data', '用 Wi-Fi 或移动网络传原件'),
            style: Theme.of(context).textTheme.titleLarge,
            textAlign: TextAlign.center,
          ),
          const SizedBox(height: 18),
          Text(
            tr(
              'Pair once and connect directly when possible. By default, public discovery links your device ID to a relay. Relays see connection metadata but cannot read your files.',
              '配对后优先直连。默认通过公共发现服务发布本机设备 ID 与中继地址的对应关系。中继可见连接元数据，无法读取文件内容。',
            ),
          ),
          const SizedBox(height: 8),
          Text(tr('Starts when you open the app. Mobile data charges may apply.', '开启后随应用启动。移动网络可能收费。')),
          const SizedBox(height: 20),
          TextFormField(
            controller: _name,
            maxLength: 48,
            decoration: InputDecoration(labelText: tr('This device’s name', '本机名称'), border: const OutlineInputBorder()),
            validator: (value) => value == null || value.trim().isEmpty ? tr('Enter a name', '请输入名称') : null,
          ),
          ExpansionTile(
            initiallyExpanded: _relay.text.isNotEmpty,
            maintainState: true,
            tilePadding: EdgeInsets.zero,
            title: Text(tr('Custom relay', '自建中继')),
            childrenPadding: const EdgeInsets.only(bottom: 16, top: 8),
            children: [
              TextFormField(
                controller: _relay,
                keyboardType: TextInputType.url,
                autocorrect: false,
                decoration: InputDecoration(
                  labelText: tr('HTTPS URL (optional)', 'HTTPS 地址（选填）'),
                  helperText: tr('Leave empty for public relays. Use off for direct only.', '留空使用公共中继，填 off 仅允许直连。'),
                  helperMaxLines: 3,
                  border: const OutlineInputBorder(),
                ),
                validator: (value) {
                  final text = value?.trim() ?? '';
                  if (text.isEmpty || text == 'off') return null;
                  final uri = Uri.tryParse(text);
                  if (uri == null || uri.scheme != 'https' || uri.host.isEmpty || uri.userInfo.isNotEmpty || uri.hasQuery || uri.hasFragment) {
                    return tr('Enter an HTTPS URL without credentials', '请输入不含凭据的 HTTPS 地址');
                  }
                  return null;
                },
              ),
            ],
          ),
          const SizedBox(height: 20),
          FilledButton.icon(
            icon: const Icon(Icons.public),
            onPressed: () async {
              if (_form.currentState!.validate()) await widget.session.enable(_name.text, _relay.text);
            },
            label: Text(tr('Enable remote transfers', '开启跨网传输')),
          ),
        ],
      ),
    );
  }
}

class RemotePeerTile extends StatefulWidget {
  final RemoteSession session;
  final RemotePeer peer;

  final List<CrossFile> selected;
  final Future<bool> Function()? sendLan;
  final Future<void> Function()? link;
  final bool linked;
  const RemotePeerTile({
    required this.session,
    required this.peer,
    this.selected = const [],
    this.sendLan,
    this.link,
    this.linked = false,
    super.key,
  });

  @override
  State<RemotePeerTile> createState() => _RemotePeerTileState();
}

class _RemotePeerTileState extends State<RemotePeerTile> {
  bool _busy = false;

  Future<void> _action(String action) async {
    final peer = widget.peer;
    final session = widget.session;
    final tr = context.trRemote;
    setState(() => _busy = true);
    try {
      if (action == 'send') {
        if (widget.sendLan != null && await widget.sendLan!()) return;
        if (!mounted) return;
        final selection = widget.selected.isEmpty
            ? await FilePicker.pickFiles(allowMultiple: true, withData: false)
            : FilePickerResult([for (final f in widget.selected) PlatformFile(name: f.name, size: f.size, path: f.path)]);
        if (!mounted || selection == null || selection.files.isEmpty) return;
        if (selection.paths.any((p) => p == null || !File(p).isAbsolute)) {
          context.showSnackBar(context.trRemote('Some files are unavailable. Select local copies.', '部分文件不可用，请选择本地副本。'));
          return;
        }
        final files = selection.files;
        final size = files.fold(0, (sum, file) => sum + file.size).asReadableFileSize;
        final count = files.length;
        final detail = files.take(5).map((file) => file.name).join('\n');
        final summary = tr(count == 1 ? '1 file' : '$count files', '$count 个文件');
        if (!await confirmRemote(
          context,
          title: tr('Send to ${peer.name}?', '发送至 ${peer.name}？'),
          details: '${shortId(peer.id)}\n\n$detail${count > 5 ? '\n…' : ''}\n\n$summary · $size',
          action: tr('Send', '发送'),
        )) {
          return;
        }
        final result = await session.run({'op': 'send', 'peer': peer.id, 'paths': selection.paths.cast<String>()});
        if (mounted) {
          final n = (result['files'] as List).length;
          final delivered = n == 1 ? 'Delivered 1 file to ${peer.name}' : 'Delivered $n files to ${peer.name}';
          context.showSnackBar(context.trRemote(delivered, '已向 ${peer.name} 送达 $n 个文件'));
        }
      } else if (action == 'link') {
        await widget.link!();
      } else if (action == 'unlink') {
        await session.run({'op': 'unlink_lan', 'peer': peer.id});
      } else if (action == 'forget') {
        if (await confirmRemote(
          context,
          title: tr('Forget ${peer.name}?', '取消与 ${peer.name} 的配对？'),
          details: tr('This device will need a new invitation to connect again.', '此设备需使用新邀请才能重新连接。'),
          action: tr('Forget', '取消配对'),
        )) {
          await session.run({'op': 'forget', 'peer': peer.id});
        }
      } else if (action == 'trust') {
        if (!peer.autoAccept &&
            !await confirmRemote(
              context,
              title: tr('Auto-accept from ${peer.name}?', '自动接收来自 ${peer.name} 的文件？'),
              details: tr('All files from this device will be saved without confirmation.', '此设备发送的所有文件都将免确认保存。'),
              action: tr('Allow', '允许'),
            )) {
          return;
        }
        await session.run({'op': 'trust', 'peer': peer.id, 'auto_accept': !peer.autoAccept});
      } else if (action == 'copy') {
        await Clipboard.setData(ClipboardData(text: peer.id));
        if (mounted) context.showSnackBar(context.trRemote('Device ID copied', '已复制设备 ID'));
      }
    } catch (e) {
      if (mounted) context.showSnackBar(_failure(context, e.toString()));
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final peer = widget.peer;
    final tr = context.trRemote;
    final active = widget.session.status?.activePaths(peer.id) ?? const <RemotePath>{};
    final reconnecting = active.isEmpty && widget.session.status?.reconnecting(peer.id) == true;
    final online = peer.online || active.isNotEmpty;
    // Keep the order stable even if the engine returns concurrent transfers in a different order.
    final pathLabel = active.isEmpty
        ? _pathLabel(context, RemotePath.resolve(peer.route, peer.path))
        : RemotePath.values.where(active.contains).map((path) => _pathLabel(context, path)).join(' + ');
    final sending = widget.session.sending(peer.id);
    final disabled = _busy || sending || widget.session.changing;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: Row(
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(peer.name, style: Theme.of(context).textTheme.titleMedium, maxLines: 2, overflow: TextOverflow.ellipsis),
                Text(
                  reconnecting
                      ? tr('Reconnecting…', '正在重连…')
                      : online
                      ? '${tr('Online', '在线')} · $pathLabel'
                      : widget.sendLan != null
                      ? tr('Paired channel offline', '配对通道离线')
                      : tr('Offline', '离线'),
                  style: TextStyle(
                    color: online && !reconnecting ? Theme.of(context).colorScheme.primary : Theme.of(context).colorScheme.onSurfaceVariant,
                  ),
                ),
                if (widget.sendLan != null) Text(tr('LAN found · checked on send', '已发现局域网路径 · 发送前验证')),
                Text(
                  '${shortId(peer.id)} · ${peer.autoAccept ? tr('Auto-accept', '自动接收') : tr('Ask each time', '每次询问')}',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
            ),
          ),
          if (sending)
            const Padding(
              padding: EdgeInsets.all(12),
              child: SizedBox.square(dimension: 20, child: CircularProgressIndicator(strokeWidth: 2)),
            )
          else
            IconButton.filledTonal(
              tooltip: tr('Send files to ${peer.name}', '发送文件到 ${peer.name}'),
              onPressed: disabled || widget.session.status?.hasOutgoing(peer.id) == true ? null : () => _action('send'),
              icon: const Icon(Icons.send_rounded),
            ),
          PopupMenuButton<String>(
            enabled: !disabled,
            tooltip: tr('Manage ${peer.name}', '管理 ${peer.name}'),
            onSelected: _action,
            itemBuilder: (_) => [
              if (widget.link != null) PopupMenuItem(value: 'link', child: Text(tr('Link LAN certificate', '关联局域网证书'))),
              if (widget.linked) PopupMenuItem(value: 'unlink', child: Text(tr('Unlink LAN certificate', '解除局域网关联'))),
              PopupMenuItem(value: 'trust', child: Text(peer.autoAccept ? tr('Ask each time', '每次询问') : tr('Enable auto-accept', '开启自动接收'))),
              PopupMenuItem(value: 'copy', child: Text(tr('Copy device ID', '复制设备 ID'))),
              PopupMenuItem(value: 'forget', child: Text(tr('Forget device', '取消配对'))),
            ],
          ),
        ],
      ),
    );
  }
}

class _ReceivePrompt extends StatefulWidget {
  final ReceiveRequest request;
  final RemoteSession session;
  final RemoteStatus state;
  const _ReceivePrompt({required this.request, required this.session, required this.state, super.key});

  @override
  State<_ReceivePrompt> createState() => _ReceivePromptState();
}

class _ReceivePromptState extends State<_ReceivePrompt> {
  bool _responding = false;

  Future<void> _decide(bool accept) async {
    if (_responding) return;
    setState(() => _responding = true);
    try {
      await widget.session.run({'op': 'decide', 'id': widget.request.id, 'accept': accept});
    } catch (e) {
      if (mounted) {
        setState(() => _responding = false);
        context.showSnackBar(_failure(context, e.toString()));
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    final request = widget.request;
    final name = widget.state.peerName(request.peer);
    final count = request.count;
    final bytes = request.bytes;
    final summary = [
      if (count != null) tr(count == 1 ? '1 file' : '$count files', '$count 个文件'),
      if (bytes != null)
        if (bytes < 1000)
          bytes.asReadableFileSize
        else
          '${bytes.asReadableFileSize} (${NumberFormat.decimalPattern(Localizations.localeOf(context).languageCode).format(bytes)} B)',
    ];
    return Card(
      color: Theme.of(context).colorScheme.secondaryContainer,
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(tr('Receive files from $name?', '接收来自 $name 的文件？'), style: Theme.of(context).textTheme.titleMedium),
            Text(shortId(request.peer), style: Theme.of(context).textTheme.bodySmall),
            const SizedBox(height: 10),
            if (summary.isEmpty && request.preview == null)
              Text(tr('The sender provided no file details.', '对方未提供文件详情。'))
            else ...[
              Text(tr('Reported by sender', '对方提供的文件信息'), style: Theme.of(context).textTheme.labelMedium),
              if (summary.isNotEmpty) Text(summary.join(' · ')),
              if (request.preview != null) ...[
                Text(tr('First file', '首个文件'), style: Theme.of(context).textTheme.labelMedium),
                Text(request.preview!, textDirection: TextDirection.ltr),
              ],
            ],
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              children: [
                TextButton(onPressed: _responding ? null : () => _decide(false), child: Text(tr('Decline', '拒绝'))),
                FilledButton(onPressed: _responding ? null : () => _decide(true), child: Text(tr('Accept once', '仅本次接收'))),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

String _timeLeft(BuildContext context, int remaining, int bytesPerSecond) {
  final tr = context.trRemote;
  final seconds = (remaining / bytesPerSecond).ceil();
  final minutes = (seconds / 60).round();
  final hours = minutes ~/ 60;
  final extra = minutes % 60;
  final days = (hours / 24).round();
  final time = switch (hours) {
    0 when seconds < 60 => tr('$seconds s', '$seconds 秒'),
    0 => tr('$minutes min', '$minutes 分钟'),
    >= 24 => tr('$days d', '$days 天'),
    _ when extra == 0 => tr('$hours h', '$hours 小时'),
    _ => tr('$hours h $extra min', '$hours 小时 $extra 分钟'),
  };
  return tr('About $time left', '还需约 $time');
}

class _TransferTile extends StatelessWidget {
  final RemoteStatus state;
  final RemoteMap transfer;
  final RemoteSession session;
  const _TransferTile({required this.state, required this.transfer, required this.session});

  Future<void> _cancel(BuildContext context) async {
    final id = transfer['peer'] as String;
    final peer = state.peerName(id);
    final tr = context.trRemote;
    if (!await confirmRemote(
      context,
      title: tr('Stop transfers with $peer?', '停止与 $peer 的传输？'),
      details: tr('Sending and receiving will both stop. Send the same files again to resume.', '将停止与此设备的收发。重新发送相同文件即可续传。'),
      action: tr('Stop transfers', '停止传输'),
    )) {
      return;
    }
    try {
      await session.run({'op': 'cancel', 'peer': id});
    } catch (_) {
      if (context.mounted) context.showSnackBar(context.trRemote('Unable to stop this transfer.', '未能停止此传输。'));
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = transfer;
    final tr = context.trRemote;
    final name = t['name'] as String;
    final done = (t['done'] as num).toInt();
    final total = (t['total'] as num).toInt();
    final speed = ((t['bytes_per_second'] as num?) ?? 0).round();
    final offset = t['resumed'];
    final resumed = offset is int && offset > 0 && offset <= done && offset <= total ? offset : 0;
    final attempt = t['attempt'];
    final incoming = t['direction'] == 'receive';
    final peer = state.peerName(t['peer'] as String);
    final path = RemotePath.resolve(t['route'], t['path']);
    final complete = t['state'] == 'complete';
    final reconnecting = t['state'] == 'reconnecting';
    final active = t['state'] == 'active' || reconnecting;
    // Restored bytes count towards completion, never towards the live rate.
    final moving = !reconnecting && active && speed > 0 && done > resumed && done < total;
    final rawError = active ? null : t['error'] as String?;
    final cancelled = rawError == 'transfer cancelled';
    final title = name.isNotEmpty
        ? name
        : active
        ? tr('Waiting for device', '等待设备响应')
        : incoming
        ? tr('Incoming transfer', '传入文件')
        : tr('Outgoing transfer', '传出文件');
    final connection = [
      peer,
      if (reconnecting) tr('Reconnecting…', '正在重连…') else if (active || path != RemotePath.unknown) _pathLabel(context, path),
      if (attempt is int && attempt > 1 && attempt <= 3) tr('Attempt $attempt', '第 $attempt 次尝试'),
    ];
    final details = [
      if (name.isNotEmpty) active ? '${done.asReadableFileSize} / ${total.asReadableFileSize}' : total.asReadableFileSize,
      if (moving) ...['${speed.asReadableFileSize}/s', _timeLeft(context, total - done, speed)],
      if (active && !reconnecting && name.isNotEmpty && done == total) tr('Finalizing', '正在确认'),
      if (complete) tr('Complete', '已完成'),
      if (cancelled) tr('Stopped', '已停止') else if (!active && !complete) tr('Failed', '失败'),
    ];
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Icon(
                incoming ? Icons.south_west : Icons.north_east,
                size: 18,
                semanticLabel: incoming ? tr('Receiving', '接收') : tr('Sending', '发送'),
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: Theme.of(context).textTheme.titleSmall,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              if (active)
                IconButton(
                  tooltip: tr('Stop transfers with $peer', '停止与 $peer 的传输'),
                  onPressed: () => _cancel(context),
                  icon: const Icon(Icons.stop_circle_outlined),
                ),
              if (incoming && complete)
                IconButton(
                  tooltip: tr('Open file', '打开文件'),
                  onPressed: () => openReceivedFile(context, state.inbox, name),
                  icon: const Icon(Icons.open_in_new),
                ),
            ],
          ),
          Text(connection.join(' · '), style: Theme.of(context).textTheme.bodySmall),
          if (details.isNotEmpty) Wrap(spacing: 12, children: [for (final detail in details) Text(detail)]),
          if (resumed > 0 && (active || complete))
            Text(
              complete && resumed == total
                  ? tr('File verified. No new data needed on this attempt.', '完整文件已校验，本次无需重传。')
                  : tr('${resumed.asReadableFileSize} verified and reused', '已校验并复用 ${resumed.asReadableFileSize}'),
              style: Theme.of(context).textTheme.bodySmall,
            ),
          if (incoming && complete && Theme.of(context).platform == TargetPlatform.android) AndroidReceivedActions(inbox: state.inbox, name: name),
          if (active)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: LinearProgressIndicator(value: total > 0 ? (done / total).clamp(0.0, 1.0) : null, semanticsLabel: title),
            ),
          if (rawError != null && !cancelled) Text(_failure(context, rawError), style: TextStyle(color: Theme.of(context).colorScheme.error)),
        ],
      ),
    );
  }
}
