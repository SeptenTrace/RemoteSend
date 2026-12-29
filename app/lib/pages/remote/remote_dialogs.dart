import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:pretty_qr_code/pretty_qr_code.dart';

extension RemoteText on BuildContext {
  String trRemote(String en, String zh) => Localizations.localeOf(this).languageCode == 'zh' ? zh : en;
}

Future<bool> confirmRemote(BuildContext context, {required String title, required String details, required String action}) async {
  return await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(title),
          scrollable: true,
          content: Text(details),
          actions: [
            TextButton(onPressed: () => Navigator.pop(context), child: Text(MaterialLocalizations.of(context).cancelButtonLabel)),
            FilledButton(onPressed: () => Navigator.pop(context, true), child: Text(action)),
          ],
        ),
      ) ??
      false;
}

class RevokeInvitation extends StatefulWidget {
  final RemoteSession session;
  final bool closeDialog;
  const RevokeInvitation({required this.session, this.closeDialog = false});

  @override
  State<RevokeInvitation> createState() => _RevokeInvitationState();
}

class _RevokeInvitationState extends State<RevokeInvitation> {
  bool _revoking = false;
  bool _failed = false;

  Future<void> _revoke() async {
    setState(() => _revoking = true);
    try {
      await widget.session.run({'op': 'cancel_invite'});
      if (mounted && widget.closeDialog && ModalRoute.of(context)?.isCurrent == true) Navigator.pop(context);
    } catch (_) {
      if (mounted) setState(() => _failed = true);
    } finally {
      if (mounted) setState(() => _revoking = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    return TextButton(
      onPressed: _revoking ? null : _revoke,
      child: Text(_failed ? context.trRemote('Retry revocation', '重试撤销') : context.trRemote('Revoke invitation', '撤销邀请')),
    );
  }
}

class PairDialog extends StatefulWidget {
  final RemoteSession session;
  final bool create;

  const PairDialog({required this.session, required this.create});

  @override
  State<PairDialog> createState() => _PairDialogState();
}

class _PairDialogState extends State<PairDialog> {
  final _alias = TextEditingController();
  final _ticket = TextEditingController();
  bool _accept = false;
  bool _loading = false;
  bool _copied = false;
  String? _created;
  String? _error;
  int _remaining = 0;
  Timer? _timer;
  late final Set<String> _known;

  @override
  void initState() {
    super.initState();
    _known = widget.session.status?.peers.map((peer) => peer.id).toSet() ?? {};
  }

  @override
  void dispose() {
    _timer?.cancel();
    _alias.dispose();
    _ticket.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    final tr = context.trRemote;
    if (!widget.create && _ticket.text.trim().isEmpty) {
      setState(() => _error = tr('Paste an invitation first.', '请先粘贴邀请。'));
      return;
    }
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final result = await widget.session.run({
        'op': widget.create ? 'invite' : 'pair',
        'auto_accept': _accept,
        if (!widget.create) ...{'name': _alias.text.trim(), 'ticket': _ticket.text.trim()},
      });
      if (!mounted) return;
      if (!widget.create) {
        Navigator.pop(context);
        return;
      }
      _created = result['ticket'] as String;
      _remaining = result['expires_in'] as int;
      final expiry = DateTime.now().add(Duration(seconds: _remaining));
      _timer = Timer.periodic(const Duration(seconds: 1), (timer) {
        if (widget.session.status?.peers.any((peer) => !_known.contains(peer.id)) ?? false) {
          timer.cancel();
          if (ModalRoute.of(context)?.isCurrent == true) Navigator.pop(context);
          return;
        }
        setState(() => _remaining = expiry.difference(DateTime.now()).inSeconds);
        if (_remaining <= 0) timer.cancel();
      });
    } catch (_) {
      // The submitted ticket is a secret. Never echo a parser or transport error containing it.
      if (mounted) _error = context.trRemote('Pairing failed. Check the connection and try a fresh invitation.', '配对失败，请检查网络并尝试使用新邀请。');
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    final generated = _created;
    final create = widget.create;
    return PopScope(
      canPop: !_loading,
      child: AlertDialog(
        title: Text(create ? tr('Invite a device', '邀请设备') : tr('Join a device', '加入设备')),
        scrollable: true,
        content: SizedBox(
          width: 360,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              if (generated == null) ...[
                if (create && widget.session.status?.inviting == true)
                  Text(tr('Creating a new invitation revokes the previous one.', '创建新邀请会撤销上一个邀请。')),
                Text(
                  create
                      ? tr(
                          'Anyone with this invitation can pair once in the next five minutes. Share it privately.',
                          '邀请在 5 分钟内有效，持有者可配对一次。请仅私下发给可信设备。',
                        )
                      : tr('Only paste an invitation from a device you trust.', '请仅粘贴可信设备生成的邀请。'),
                ),
                if (widget.session.relay.isEmpty || widget.session.relay == 'auto') ...[
                  const SizedBox(height: 10),
                  Text(
                    tr('Iroh’s public relays are rate limited and intended for development and testing.', 'Iroh 公共中继仅供开发测试，转发流量有限速。'),
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                ],
                if (!create) ...[
                  const SizedBox(height: 16),
                  TextField(
                    controller: _ticket,
                    enabled: !_loading,
                    obscureText: true,
                    enableIMEPersonalizedLearning: false,
                    enableSuggestions: false,
                    autocorrect: false,
                    decoration: InputDecoration(
                      labelText: tr('Invitation', '邀请'),
                      border: const OutlineInputBorder(),
                      suffixIcon: IconButton(
                        tooltip: tr('Paste', '粘贴'),
                        onPressed: () async {
                          final text = (await Clipboard.getData(Clipboard.kTextPlain))?.text;
                          if (mounted && text != null) _ticket.text = text.trim();
                        },
                        icon: const Icon(Icons.content_paste),
                      ),
                    ),
                  ),
                  const SizedBox(height: 12),
                  TextField(
                    controller: _alias,
                    enabled: !_loading,
                    maxLength: 48,
                    decoration: InputDecoration(labelText: tr('Nickname (optional)', '设备备注名（选填）')),
                  ),
                ],
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text(tr('Auto-accept from this device', '自动接收此设备的文件')),
                  subtitle: Text(tr('Allow all file types without asking.', '允许对方免确认发送任意文件。')),
                  value: _accept,
                  onChanged: _loading ? null : (value) => setState(() => _accept = value),
                ),
                if (_error != null) Text(_error!, style: TextStyle(color: Theme.of(context).colorScheme.error)),
                if (_loading) const LinearProgressIndicator(),
              ] else if (_remaining <= 0)
                Text(tr('This invitation has expired.', '此邀请已过期。'))
              else ...[
                if (generated.length <= 2048)
                  Semantics(
                    label: tr('Private invitation QR code', '私密配对二维码'),
                    excludeSemantics: true,
                    child: ColoredBox(
                      color: Colors.white,
                      child: Padding(
                        padding: const EdgeInsets.all(18),
                        child: AspectRatio(
                          aspectRatio: 1,
                          child: PrettyQrView.data(data: generated, errorCorrectLevel: QrErrorCorrectLevel.L),
                        ),
                      ),
                    ),
                  ),
                const SizedBox(height: 12),
                Text(
                  tr(
                    'Paste on your other device. Closing this window keeps the invitation valid for $_remaining s.',
                    '请在另一台设备上粘贴。关闭窗口后邀请仍有效，$_remaining 秒后过期。',
                  ),
                ),
                const SizedBox(height: 10),
                FilledButton.icon(
                  onPressed: () async {
                    await Clipboard.setData(ClipboardData(text: generated));
                    if (mounted) setState(() => _copied = true);
                  },
                  icon: Icon(_copied ? Icons.check : Icons.copy),
                  label: Text(_copied ? tr('Copied', '已复制') : tr('Copy invitation', '复制邀请')),
                ),
              ],
            ],
          ),
        ),
        actions: [
          if (generated != null && _remaining > 0) RevokeInvitation(session: widget.session, closeDialog: true),
          TextButton(
            onPressed: _loading ? null : () => Navigator.pop(context),
            child: Text(generated == null ? MaterialLocalizations.of(context).cancelButtonLabel : MaterialLocalizations.of(context).closeButtonLabel),
          ),
          if (generated == null)
            FilledButton(onPressed: _loading ? null : _submit, child: Text(create ? tr('Create invitation', '生成邀请') : tr('Pair', '配对'))),
        ],
      ),
    );
  }
}
