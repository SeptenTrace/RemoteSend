import 'dart:io';

import 'package:flutter/material.dart';
import 'package:localsend_app/pages/remote/remote_dialogs.dart';
import 'package:localsend_app/util/native/channel/android_channel.dart';
import 'package:localsend_app/util/native/open_file.dart';
import 'package:localsend_app/util/native/open_folder.dart';
import 'package:localsend_app/util/ui/snackbar.dart';
import 'package:localsend_isolates/util/file_path_helper.dart';
import 'package:path/path.dart' as path;

bool _reserved(String name) => name == '.' || name == '..' || name.toLowerCase() == '.remotesend-v1';

Future<bool> isReceivedFile(String inbox, String name) async {
  if (name.isEmpty || _reserved(name) || name.contains('/') || name.contains('\\') || path.isAbsolute(name)) return false;
  if (await FileSystemEntity.type(inbox, followLinks: false) != FileSystemEntityType.directory) return false;
  final file = path.join(inbox, name);
  return path.isWithin(inbox, file) && await FileSystemEntity.type(file, followLinks: false) == FileSystemEntityType.file;
}

class ShareReceivedFile extends StatelessWidget {
  final String inbox;
  final String name;
  const ShareReceivedFile({required this.inbox, required this.name});

  @override
  Widget build(BuildContext context) {
    return IconButton(
      icon: const Icon(Icons.share_outlined),
      tooltip: context.trRemote('Share file', '分享文件'),
      onPressed: () => openReceivedFile(context, inbox, name, share: true),
    );
  }
}

Future<void> openReceivedFile(BuildContext context, String inbox, String name, {bool share = false}) async {
  try {
    final available = await isReceivedFile(inbox, name);
    if (!context.mounted) return;
    if (!available) {
      context.showSnackBar(context.trRemote('File unavailable or moved.', '文件不可用或已移动。'));
      return;
    }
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

Future<List<String>> _load(String inbox) async {
  final directory = Directory(inbox);
  if (await FileSystemEntity.type(inbox, followLinks: false) != FileSystemEntityType.directory) return [];
  final files = <String>[];
  await for (final entry in directory.list(followLinks: false)) {
    final name = path.basename(entry.path);
    if (entry is File && !_reserved(name)) files.add(name);
  }
  files.sort();
  return files;
}

Future<void> showInbox(BuildContext context, String inbox) async {
  if (!Platform.isAndroid && !Platform.isIOS) {
    await openFolder(folderPath: inbox);
    return;
  }
  // Private Android files survive app restarts even when the native transfer list has reset.
  final files = _load(inbox);
  if (!context.mounted) return;
  await showDialog<void>(
    context: context,
    builder: (context) {
      final tr = context.trRemote;
      return AlertDialog(
        title: Text(tr('Inbox', '收件箱')),
        content: SizedBox(
          width: 420,
          height: MediaQuery.sizeOf(context).height * 0.55,
          child: FutureBuilder<List<String>>(
            future: files,
            builder: (context, snapshot) {
              if (snapshot.hasError) return Text(snapshot.error.toString());
              final names = snapshot.data;
              if (names == null) return const Center(child: CircularProgressIndicator());
              if (names.isEmpty) return Center(child: Text(tr('No files yet', '暂无收件')));
              return ListView.builder(
                itemCount: names.length,
                itemBuilder: (context, index) => ListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text(names[index], maxLines: 3, overflow: TextOverflow.ellipsis),
                  trailing: Theme.of(context).platform == TargetPlatform.android
                      ? ShareReceivedFile(inbox: inbox, name: names[index])
                      : const Icon(Icons.open_in_new),
                  onTap: () => openReceivedFile(context, inbox, names[index]),
                ),
              );
            },
          ),
        ),
        actions: [TextButton(onPressed: () => Navigator.pop(context), child: Text(MaterialLocalizations.of(context).closeButtonLabel))],
      );
    },
  );
}
