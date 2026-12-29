import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/pages/remote/remote_inbox.dart';
import 'package:path/path.dart' as path;

Widget _app(Widget home, {bool chinese = false, TargetPlatform platform = TargetPlatform.android}) {
  return MaterialApp(
    locale: chinese ? const Locale('zh') : const Locale('en'),
    localizationsDelegates: GlobalMaterialLocalizations.delegates,
    supportedLocales: const [Locale('en'), Locale('zh')],
    theme: ThemeData(platform: platform),
    home: home,
  );
}

void main() {
  test('inbox survives a restart, orders by modification time and excludes private state and links', () async {
    final root = await Directory.systemTemp.createTemp('rs-inbox-order');
    addTearDown(() => root.delete(recursive: true));
    final inbox = Directory(path.join(root.path, 'inbox'));
    expect(await readRemoteInbox(inbox.path), isEmpty);
    await inbox.create();
    await File(path.join(root.path, 'sensitive')).writeAsString('secret');
    await Directory(path.join(inbox.path, '.remotesend-v1')).create();
    await File(path.join(inbox.path, '.remotesend-v1', 'partial')).writeAsString('incomplete');
    await File(path.join(inbox.path, '.env')).writeAsString('ok');
    final image = await File(path.join(inbox.path, '壁纸.png')).writeAsString('latest');
    await image.setLastModified(DateTime.now().add(const Duration(days: 1)));
    if (!Platform.isWindows) {
      await Link(path.join(inbox.path, 'escape')).create(path.join(root.path, 'sensitive'));
      final linkedInbox = await Link(path.join(root.path, 'alias')).create(inbox.path);
      await expectLater(readRemoteInbox(linkedInbox.path), throwsA(isA<FileSystemException>()));
      await File(path.join(inbox.path, 'misleading\u202e.png')).writeAsString('invalid');
      await File(path.join(inbox.path, 'unsafe\nname')).writeAsString('invalid');
    }
    final files = await readRemoteInbox(inbox.path);
    expect(files.map((file) => file.name), ['壁纸.png', '.env']);
    expect(files.map((file) => file.size), [6, 2]);
  });

  testWidgets('mobile inbox has search, refresh, export and labeled controls at 320 px', (tester) async {
    tester.view.physicalSize = const Size(320, 720);
    tester.view.devicePixelRatio = 1;
    tester.platformDispatcher.textScaleFactorTestValue = 1.45;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    final entries = <InboxFile>[
      (name: '壁纸 01.PNG', size: 6140000000, modified: DateTime(2026, 3, 9, 16, 24)),
      (name: '机密文档.pdf', size: 398, modified: DateTime(2026, 3, 8)),
    ];
    await tester.pumpWidget(_app(RemoteInboxPage(inbox: '/inbox', load: (_) async => [...entries]), chinese: true));
    await tester.pumpAndSettle();
    expect(find.text('收件箱'), findsOneWidget);
    expect(find.textContaining('下载/RemoteSend'), findsOneWidget);
    expect(find.textContaining('6.1 GB'), findsOneWidget);
    await tester.enterText(find.byType(TextField), ' png ');
    await tester.pumpAndSettle();
    expect(find.text('壁纸 01.PNG'), findsOneWidget);
    expect(find.text('机密文档.pdf'), findsNothing);
    expect(find.text('保存副本'), findsOneWidget);
    expect(find.text('分享'), findsOneWidget);
    await expectLater(tester, meetsGuideline(labeledTapTargetGuideline));
    await expectLater(tester, meetsGuideline(androidTapTargetGuideline));
    await tester.enterText(find.byType(TextField), '找到我');
    await tester.pumpAndSettle();
    expect(find.text('没有匹配的文件'), findsOneWidget);
    entries.add((name: '找到我.jpg', size: 1024, modified: DateTime.now()));
    await tester.tap(find.byTooltip('刷新'));
    await tester.pumpAndSettle();
    expect(find.text('找到我.jpg'), findsOneWidget);
    await tester.tap(find.byTooltip('清除搜索'));
    await tester.pumpAndSettle();
    expect(find.text('壁纸 01.PNG'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('an open empty inbox updates when a delivery completes', (tester) async {
    final changes = ValueNotifier(0);
    addTearDown(changes.dispose);
    final entries = <InboxFile>[];
    await tester.pumpWidget(_app(RemoteInboxPage(inbox: '/inbox', changes: changes, load: (_) async => [...entries])));
    await tester.pumpAndSettle();
    expect(find.text('No files yet'), findsOneWidget);
    entries.add((name: 'new.zip', size: 1024, modified: DateTime(2026)));
    changes.value++;
    await tester.pumpAndSettle();
    expect(find.text('new.zip'), findsOneWidget);
    expect(find.text('No files yet'), findsNothing);
  });

  testWidgets('failed scans do not disclose paths and can recover with refresh', (tester) async {
    var attempt = 0;
    await tester.pumpWidget(
      _app(
        RemoteInboxPage(
          inbox: '/private/secret',
          load: (path) async {
            if (attempt++ == 0) throw FileSystemException('Unavailable', path);
            return [(name: 'file.txt', size: 0, modified: DateTime(2026))];
          },
        ),
        platform: TargetPlatform.iOS,
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('Inbox unavailable'), findsOneWidget);
    expect(find.textContaining('secret'), findsNothing);
    await tester.tap(find.byTooltip('Refresh'));
    await tester.pumpAndSettle();
    expect(find.text('file.txt'), findsOneWidget);
    expect(find.text('Save a copy'), findsNothing);
  });

  testWidgets('Android exports only the basename once, preserving the private original', (tester) async {
    const channel = MethodChannel('org.localsend.localsend_app/localsend');
    final calls = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call);
      switch (calls.length) {
        case 1:
          return true;
        case 2:
          return false;
        default:
          throw PlatformException(code: 'BUSY');
      }
    });
    final inbox = await tester.runAsync(() => Directory.systemTemp.createTemp('rs-export'));
    final file = File(path.join(inbox!.path, '原片.mp4'));
    addTearDown(() => inbox.delete(recursive: true));
    await tester.runAsync(() => file.writeAsString('original'));
    await tester.pumpWidget(
      _app(
        Scaffold(
          body: AndroidReceivedActions(inbox: inbox.path, name: '原片.mp4'),
        ),
      ),
    );
    final button = find.ancestor(of: find.text('Save a copy'), matching: find.byWidgetPredicate((widget) => widget is TextButton));
    final save = tester.widget<TextButton>(button).onPressed! as Future<void> Function();
    await tester.runAsync(() async {
      final pending = save();
      await save(); // A rapid double tap must not create a second copy.
      await pending;
    });
    await tester.pumpAndSettle();
    expect(calls.single.method, 'saveRemoteInboxFile');
    expect(calls.single.arguments, {'name': '原片.mp4'});
    expect(find.textContaining('Copy saved'), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
    await tester.runAsync(save);
    await tester.pumpAndSettle();
    expect(find.byType(SnackBar), findsNothing, reason: 'The system picker was cancelled');
    await tester.runAsync(save);
    await tester.pumpAndSettle();
    expect(find.text('Wait for the current copy to finish.'), findsOneWidget);
    expect(await tester.runAsync(file.readAsString), 'original');
    await tester.runAsync(() => file.delete());
    await tester.runAsync(save);
    await tester.pumpAndSettle();
    expect(calls, hasLength(3));
    expect(find.text('File unavailable or moved.'), findsOneWidget);
  });
}
