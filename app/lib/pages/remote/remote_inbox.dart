import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:localsend_app/pages/remote/remote_dialogs.dart';
import 'package:localsend_app/util/native/channel/android_channel.dart';
import 'package:localsend_app/util/native/open_file.dart';
import 'package:localsend_app/util/native/open_folder.dart';
import 'package:localsend_app/util/ui/snackbar.dart';
import 'package:localsend_isolates/util/file_path_helper.dart';
import 'package:localsend_isolates/util/file_size_helper.dart';
import 'package:path/path.dart' as path;

final _unsafeName = RegExp(r'[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069/\\]');

bool _validName(String name) =>
    name.isNotEmpty && name != '.' && name != '..' && name.toLowerCase() != '.remotesend-v1' && !_unsafeName.hasMatch(name) && !path.isAbsolute(name);

Future<bool> isReceivedFile(String inbox, String name) async {
  if (!path.isAbsolute(inbox) || !_validName(name)) return false;
  if (await FileSystemEntity.type(inbox, followLinks: false) != FileSystemEntityType.directory) return false;
  final file = path.join(inbox, name);
  return path.isWithin(inbox, file) && await FileSystemEntity.type(file, followLinks: false) == FileSystemEntityType.file;
}

Future<bool> _available(BuildContext context, String inbox, String name) async {
  final available = await isReceivedFile(inbox, name);
  if (!context.mounted) return false;
  if (!available) context.showSnackBar(context.trRemote('File unavailable or moved.', '文件不可用或已移动。'));
  return available;
}

/// The native side rechecks the private basename before opening a descriptor.
/// Do not use a byte-based file picker here: videos may exceed available RAM.
class AndroidReceivedActions extends StatefulWidget {
  final String inbox;
  final String name;
  AndroidReceivedActions({required this.inbox, required this.name}) : super(key: ValueKey((inbox, name)));

  @override
  State<AndroidReceivedActions> createState() => _AndroidReceivedActionsState();
}

class _AndroidReceivedActionsState extends State<AndroidReceivedActions> {
  bool _saving = false;

  Future<void> _save() async {
    if (_saving) return;
    setState(() => _saving = true);
    try {
      if (!await _available(context, widget.inbox, widget.name) || !mounted) return;
      final saved = await saveRemoteInboxFile(name: widget.name);
      if (saved && mounted) {
        context.showSnackBar(
          context.trRemote('Copy saved. On Android 10 or later, see Downloads/RemoteSend.', '副本已保存。Android 10 及以上可在「下载/RemoteSend」中找到。'),
        );
      }
    } catch (error) {
      if (!mounted) return;
      final tr = context.trRemote;
      final message = switch (error) {
        PlatformException(code: 'BUSY') => tr('Wait for the current copy to finish.', '请等待当前文件保存完成。'),
        PlatformException(code: 'FILE_UNAVAILABLE') => tr('File unavailable or moved.', '文件不可用或已移动。'),
        _ => tr('Could not save a copy. Check available storage.', '无法保存副本，请检查可用存储空间。'),
      };
      context.showSnackBar(message);
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    return Wrap(
      spacing: 6,
      children: [
        TextButton.icon(
          onPressed: _saving ? null : _save,
          icon: _saving
              ? const SizedBox.square(dimension: 18, child: CircularProgressIndicator(strokeWidth: 2))
              : const Icon(Icons.download_outlined),
          label: Text(_saving ? tr('Saving…', '正在保存…') : tr('Save a copy', '保存副本')),
        ),
        TextButton.icon(
          onPressed: () => openReceivedFile(context, widget.inbox, widget.name, share: true),
          icon: const Icon(Icons.share_outlined),
          label: Text(tr('Share', '分享')),
        ),
      ],
    );
  }
}

Future<void> openReceivedFile(BuildContext context, String inbox, String name, {bool share = false}) async {
  try {
    if (!await _available(context, inbox, name) || !context.mounted) return;
    if (Theme.of(context).platform == TargetPlatform.android) {
      await launchRemoteInboxFile(name: name, share: share);
    } else if (!share) {
      await openFile(context, name.guessFileType(), path.join(inbox, name));
    }
  } catch (_) {
    if (context.mounted) {
      context.showSnackBar(context.trRemote('The file or a compatible app is unavailable.', '文件不可用，或未安装支持此文件的应用。'));
    }
  }
}

typedef InboxFile = ({String name, int size, DateTime modified});

/// Rebuild from disk, not the in-memory activity list that resets on restart.
Future<List<InboxFile>> readRemoteInbox(String inbox) async {
  if (!path.isAbsolute(inbox)) throw const FileSystemException('Invalid inbox path');
  final type = await FileSystemEntity.type(inbox, followLinks: false);
  if (type == FileSystemEntityType.notFound) return [];
  if (type != FileSystemEntityType.directory) throw const FileSystemException('Invalid inbox directory');
  final files = <InboxFile>[];
  await for (final entry in Directory(inbox).list(followLinks: false)) {
    if (entry is! File) continue;
    final name = path.basename(entry.path);
    if (!_validName(name)) continue;
    final stat = await entry.stat();
    if (stat.type == FileSystemEntityType.file) files.add((name: name, size: stat.size, modified: stat.modified));
  }
  files.sort((a, b) => a.modified == b.modified ? a.name.compareTo(b.name) : b.modified.compareTo(a.modified));
  return files;
}

Future<void> showInbox(BuildContext context, String inbox, {required Listenable changes}) async {
  final platform = Theme.of(context).platform;
  if (platform != TargetPlatform.android && platform != TargetPlatform.iOS) {
    await openFolder(folderPath: inbox);
    return;
  }
  await Navigator.of(context).push<void>(
    MaterialPageRoute(
      builder: (_) => RemoteInboxPage(inbox: inbox, changes: changes),
    ),
  );
}

class RemoteInboxPage extends StatefulWidget {
  final String inbox;
  final Listenable? changes;
  final Future<List<InboxFile>> Function(String) load;
  const RemoteInboxPage({required this.inbox, this.changes, this.load = readRemoteInbox});

  @override
  State<RemoteInboxPage> createState() => _RemoteInboxPageState();
}

class _RemoteInboxPageState extends State<RemoteInboxPage> {
  late Future<List<InboxFile>> _files = widget.load(widget.inbox);
  final _query = TextEditingController();

  @override
  void initState() {
    super.initState();
    widget.changes?.addListener(_refresh);
  }

  @override
  void didUpdateWidget(RemoteInboxPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.changes != widget.changes) {
      oldWidget.changes?.removeListener(_refresh);
      widget.changes?.addListener(_refresh);
    }
    if (oldWidget.inbox != widget.inbox) _files = widget.load(widget.inbox);
  }

  @override
  void dispose() {
    widget.changes?.removeListener(_refresh);
    _query.dispose();
    super.dispose();
  }

  void _refresh() {
    final scan = widget.load(widget.inbox);
    setState(() {
      _files = scan;
    });
  }

  @override
  Widget build(BuildContext context) {
    final tr = context.trRemote;
    final android = Theme.of(context).platform == TargetPlatform.android;
    return Scaffold(
      appBar: AppBar(
        title: Text(tr('Inbox', '收件箱')),
        actions: [IconButton(tooltip: tr('Refresh', '刷新'), icon: const Icon(Icons.refresh), onPressed: _refresh)],
      ),
      body: SafeArea(
        child: FutureBuilder<List<InboxFile>>(
          future: _files,
          builder: (context, snapshot) {
            if (snapshot.hasError) return Center(child: Text(tr('Inbox unavailable. Try refreshing.', '无法读取收件箱，请刷新重试。')));
            final files = snapshot.data;
            if (files == null) return const Center(child: CircularProgressIndicator());
            if (files.isEmpty) return Center(child: Text(tr('No files yet', '暂无收件')));
            final query = _query.text.trim().toLowerCase();
            final matches = query.isEmpty ? files : files.where((file) => file.name.toLowerCase().contains(query)).toList();
            return CustomScrollView(
              keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
              slivers: [
                SliverPadding(
                  padding: const EdgeInsets.fromLTRB(16, 8, 16, 12),
                  sliver: SliverToBoxAdapter(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        TextField(
                          controller: _query,
                          autocorrect: false,
                          textInputAction: TextInputAction.search,
                          onChanged: (_) => setState(() {}),
                          decoration: InputDecoration(
                            labelText: tr('Search by file name', '搜索文件名'),
                            prefixIcon: const Icon(Icons.search),
                            suffixIcon: _query.text.isEmpty
                                ? null
                                : IconButton(
                                    tooltip: tr('Clear search', '清除搜索'),
                                    icon: const Icon(Icons.clear),
                                    onPressed: () => setState(_query.clear),
                                  ),
                            border: const OutlineInputBorder(),
                          ),
                        ),
                        if (android) ...[
                          const SizedBox(height: 12),
                          Text(
                            tr(
                              'Files stay in RemoteSend. Save a copy to Downloads/RemoteSend on Android 10 or later. Older versions ask where to save.',
                              '文件保存在应用内。保存副本后，可在「下载/RemoteSend」中找到。Android 10 之前的版本会询问保存位置。',
                            ),
                            style: Theme.of(context).textTheme.bodySmall,
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
                if (matches.isEmpty)
                  SliverToBoxAdapter(child: Center(child: Text(tr('No matching files', '没有匹配的文件'))))
                else
                  SliverList.separated(
                    itemCount: matches.length,
                    separatorBuilder: (_, _) => const Divider(height: 1),
                    itemBuilder: (context, index) {
                      final file = matches[index];
                      final local = MaterialLocalizations.of(context);
                      final modified = file.modified.toLocal();
                      final date = local.formatMediumDate(modified);
                      final time = local.formatTimeOfDay(
                        TimeOfDay.fromDateTime(modified),
                        alwaysUse24HourFormat: MediaQuery.alwaysUse24HourFormatOf(context),
                      );
                      return Column(
                        key: ValueKey(file.name),
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          ListTile(
                            title: Text(file.name, maxLines: 3, overflow: TextOverflow.ellipsis),
                            subtitle: Text('${file.size.asReadableFileSize} · $date $time'),
                            trailing: Tooltip(message: tr('Open file', '打开文件'), child: const Icon(Icons.open_in_new)),
                            onTap: () => openReceivedFile(context, widget.inbox, file.name),
                          ),
                          if (android)
                            Padding(
                              padding: const EdgeInsets.only(left: 8, right: 8, bottom: 4),
                              child: AndroidReceivedActions(inbox: widget.inbox, name: file.name),
                            ),
                        ],
                      );
                    },
                  ),
              ],
            );
          },
        ),
      ),
    );
  }
}
