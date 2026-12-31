import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/model/cross_file.dart';
import 'package:localsend_app/pages/remote/remote_inbox.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:localsend_app/pages/remote/remote_tab.dart';
import 'package:localsend_isolates/model/file_type.dart';
import 'package:shared_preferences/shared_preferences.dart';

const _peer = {'id': 'abc123', 'name': 'Tablet', 'auto_accept': false, 'online': true, 'route': 'relay'};

const _activeTransfer = {
  'peer': 'abc123',
  'name': 'movie.mp4',
  'direction': 'send',
  'state': 'active',
  'route': 'direct',
  'done': 2000,
  'total': 4000,
  'bytes_per_second': 1500,
};

class _Backend {
  final calls = <RemoteMap>[];
  RemoteMap last(String op) => calls.lastWhere((c) => c['op'] == op);
  final status = <String, dynamic>{
    'id': 'this-device',
    'name': 'Desk',
    'inbox': '/inbox',
    'peers': <RemoteMap>[_peer],
    'pending': <RemoteMap>[],
    'transfers': <RemoteMap>[],
    'running': true,
  };
  Completer<RemoteMap>? pendingPoll;
  Completer<RemoteMap>? sending;

  Future<RemoteMap> call(RemoteMap command) async {
    calls.add(command);
    switch (command['op']) {
      case 'start':
        return status;
      case 'status':
        return pendingPoll?.future ?? Future.value(status);
      case 'invite':
        status['inviting'] = true;
        return {'ticket': 'rs1_secret', 'expires_in': 300};
      case 'cancel_invite':
        status['inviting'] = false;
      case 'cancel':
        status['transfers'] = <RemoteMap>[];
      case 'pair':
        if (command['ticket'] == 'bad') throw StateError('Secret should stay private');
        return _peer;
      case 'send':
        return sending?.future ??
            Future.value({
              'files': [{}, {}],
            });
      case 'decide':
        status['pending'] = <RemoteMap>[];
      case 'forget':
        status['peers'] = <RemoteMap>[];
      case 'trust':
        status['peers'] = [
          {..._peer, 'auto_accept': command['auto_accept']},
        ];
    }
    return {};
  }

  RemoteSession session() {
    return RemoteSession(command: call, getPaths: () async => (home: '/identity', inbox: '/inbox'));
  }
}

Future<void> _show(WidgetTester tester, RemoteSession session, {bool chinese = false}) async {
  await tester.pumpWidget(
    MaterialApp(
      locale: chinese ? const Locale('zh') : const Locale('en'),
      localizationsDelegates: GlobalMaterialLocalizations.delegates,
      supportedLocales: const [Locale('en'), Locale('zh')],
      home: Scaffold(
        body: RemoteTab(session: session),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

Future<void> _tap(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('shared profile keeps the inbox, refuses a missing bookmark and rolls back explicitly', (tester) async {
    SharedPreferences.setMockInitialValues({});
    final backend = _Backend();
    String? shared;
    var inaccessible = false;
    final session = RemoteSession(
      command: backend.call,
      getPaths: () async => (home: '/desktop', inbox: '/inbox'),
      profile: (method) async {
        if (method == 'selectRemoteProfile') shared = '/cli';
        if (method == 'resetRemoteProfile') shared = null;
        if (inaccessible) throw StateError('profile unavailable');
        return shared;
      },
    );
    addTearDown(session.dispose);
    await session.chooseProfile(false);
    await session.enable('Mac', 'off');
    expect(backend.last('start'), containsPair('home', '/cli'));
    expect(backend.last('start'), containsPair('shared', true));
    expect(backend.last('start'), containsPair('inbox', '/inbox'));
    await session.disable();
    inaccessible = true;
    await session.enable('Mac', 'off');
    expect(session.status, isNull);
    expect(backend.calls.where((c) => c['op'] == 'start'), hasLength(1));
    inaccessible = false;
    await session.chooseProfile(true);
    await session.enable('Mac', 'off');
    expect(backend.last('start'), containsPair('home', '/desktop'));
    expect(backend.last('start').containsKey('shared'), false);
    await session.disable();
  });

  late _Backend backend;

  setUp(() {
    SharedPreferences.setMockInitialValues({});
    backend = _Backend();
  });

  testWidgets('never starts before opt-in, restores an explicit relay and stops across launches', (tester) async {
    final session = backend.session();
    await session.restore('Desk');
    expect(backend.calls, isEmpty);
    await session.enable('Desk', 'https://relay.example');
    expect(backend.calls.single, {
      'op': 'start',
      'name': 'Desk',
      'home': '/identity',
      'inbox': '/inbox',
      'relay': 'https://relay.example',
    });
    session.dispose();
    final restarted = backend.session();
    await restarted.restore('Other name');
    expect(backend.calls.last, backend.calls.first);
    expect(backend.calls.length, 2);
    await restarted.disable();
    expect(backend.calls.last['op'], 'stop');
    restarted.dispose();
    final disabled = backend.session();
    await disabled.restore('Other name');
    expect(disabled.status, isNull);
    expect(backend.calls.length, 3);
    disabled.dispose();
  });

  testWidgets('an opted-in receiver recovers on resume without changing the profile or relay', (tester) async {
    final initial = backend.session();
    await initial.enable('Desk', 'off');
    initial.dispose();
    var attempts = 0;
    final restarted = RemoteSession(
      command: backend.call,
      getPaths: () async {
        if (++attempts == 1) throw const FileSystemException('Temporarily unavailable');
        return (home: '/identity', inbox: '/inbox');
      },
    );
    await restarted.restore('Another name');
    expect(restarted.status, isNull);
    expect(restarted.error, isNotNull);
    restarted.didChangeAppLifecycleState(AppLifecycleState.paused);
    await tester.pump(const Duration(seconds: 12));
    expect(attempts, 1);
    restarted.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump();
    expect(backend.calls.last, backend.calls.first);
    expect(restarted.status!.peers.single.id, 'abc123');
    expect(restarted.error, isNull);

    backend.pendingPoll = Completer<RemoteMap>()..complete({'running': false});
    await restarted.refresh();
    expect(backend.calls.last, backend.calls.first);
    expect(attempts, 3);
    await restarted.disable();
    restarted.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump(const Duration(seconds: 5));
    expect(attempts, 3);
    expect(restarted.status, isNull);
    expect(backend.calls.last['op'], 'stop');
    restarted.dispose();
  });

  testWidgets('only completed incoming batches cause a single inbox notice', (tester) async {
    final notices = <String>[];
    final session = RemoteSession(command: backend.call, getPaths: () async => (home: '/identity', inbox: '/inbox'), onReceived: notices.add);
    await session.enable('Desk', '');
    const incoming = {'peer': 'abc123', 'name': 'sample.txt', 'state': 'complete', 'direction': 'receive'};
    backend.status['transfers'] = [
      {...incoming, 'state': 'failed'},
      {...incoming, 'state': 'active'},
      {...incoming, 'direction': 'send'},
    ];
    await session.refresh();
    expect(notices, isEmpty);
    backend.status['transfers'] = [
      incoming,
      {...incoming, 'name': 'batch.jpg'},
    ];
    await session.refresh();
    await session.refresh();
    expect(notices, ['/inbox']);
    backend.status['transfers'] = [
      {...incoming, 'name': 'video.mp4'},
      incoming,
    ];
    await session.refresh();
    expect(notices, ['/inbox', '/inbox']);
    expect(session.inboxRevision.value, 2);
    session.dispose();
  });

  testWidgets('Android inbox stays reachable offline and only finished incoming files offer a copy', (tester) async {
    final session = backend.session();
    await session.restore('Desk');
    await _show(tester, session);
    expect(find.text('Open inbox offline').hitTestable(), findsOneWidget);
    const incoming = {
      'peer': 'abc123',
      'name': 'photo.jpg',
      'direction': 'receive',
      'state': 'complete',
      'route': 'relay',
      'done': 1024,
      'total': 1024,
    };
    backend.status['transfers'] = [
      incoming,
      {...incoming, 'direction': 'send', 'name': 'desktop.jpg'},
      {...incoming, 'state': 'failed', 'name': 'failed.mov'},
    ];
    await session.enable('Desk', '');
    await tester.pumpAndSettle();
    expect(find.text('Inbox').hitTestable(), findsOneWidget);
    expect(find.byTooltip('Open file'), findsOneWidget);
    expect(find.text('Save a copy'), findsOneWidget);
    expect(find.text('Share'), findsOneWidget);
    expect(tester.widget<AndroidReceivedActions>(find.byType(AndroidReceivedActions)).name, 'photo.jpg');
    session.dispose();
  });

  testWidgets('a delayed status result cannot re-enable a stopped receiver', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    backend.pendingPoll = Completer<RemoteMap>();
    final stale = session.refresh();
    await session.disable();
    backend.pendingPoll!.complete(backend.status);
    await stale;
    expect(session.status, isNull);
    session.dispose();
  });

  testWidgets('pauses background UI polling and refreshes on resume while a batch is in flight', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    backend.sending = Completer<RemoteMap>();
    final send = session.run({
      'op': 'send',
      'peer': 'abc123',
      'paths': ['/large-video.mp4'],
    });
    expect(session.sending('abc123'), isTrue);
    await expectLater(session.run({'op': 'send', 'peer': 'abc123'}), throwsStateError);
    await tester.pump(const Duration(seconds: 1));
    expect(backend.calls.last['op'], 'status');
    session.didChangeAppLifecycleState(AppLifecycleState.paused);
    final count = backend.calls.length;
    await tester.pump(const Duration(seconds: 8));
    expect(backend.calls.length, count);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump();
    expect(backend.calls.length, count + 1);
    backend.sending!.complete({'files': []});
    await send;
    expect(session.sending('abc123'), isFalse);
    session.dispose();
  });

  testWidgets('setup validates relay without leaking credentials to the node', (tester) async {
    final session = backend.session();
    await session.restore('Desk');
    await _show(tester, session);
    await _tap(tester, find.text('Custom relay'));
    await tester.enterText(find.byType(TextFormField).last, 'https://user:password@relay.example');
    await _tap(tester, find.text('Enable remote transfers'));
    expect(backend.calls, isEmpty);
    expect(find.text('Enter an HTTPS URL without credentials'), findsOneWidget);
    await tester.enterText(find.byType(TextFormField).last, 'off');
    await _tap(tester, find.text('Enable remote transfers'));
    expect(backend.calls.first['relay'], 'off');
    expect(find.text('Direct connections only'), findsOneWidget);
    expect(find.textContaining('Relay disconnected'), findsNothing);
    await _tap(tester, find.text('Invite'));
    expect(find.textContaining('rate limited'), findsNothing);
    session.dispose();
  });

  testWidgets('local relay loss is announced independently from reachable direct devices', (tester) async {
    backend.status['peers'] = [
      {..._peer, 'route': 'direct'},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    expect(find.textContaining('No relay connection yet'), findsOneWidget);
    backend.status['relay_connected'] = true;
    await session.refresh();
    await tester.pump();
    expect(find.text('This device is connected to a relay'), findsOneWidget);
    backend.status['relay_connected'] = false;
    await session.refresh();
    await tester.pump();
    expect(find.textContaining('Relay disconnected'), findsOneWidget);
    expect(find.text('Online · Direct'), findsOneWidget);
    expect(tester.widget<IconButton>(find.widgetWithIcon(IconButton, Icons.send_rounded)).onPressed, isNotNull);
    backend.status['relay_connected'] = true;
    await session.refresh();
    await tester.pump();
    expect(find.textContaining('Relay disconnected'), findsNothing);
    session.dispose();
  });

  testWidgets('path changes refresh live labels and completed transfers keep their own route', (tester) async {
    backend.status['peers'] = [
      {..._peer, 'route': 'direct', 'path': 'ipv4'},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    expect(find.text('Online · Direct (IPv4)'), findsOneWidget);

    // Use the same peer and transfer throughout, including a change of IP family
    // without a change of route. Exercise the actual automatic refresh timer.
    for (final (route, path, label) in [
      ('direct', 'ipv6', 'Direct (IPv6)'),
      ('direct', 'ipv4', 'Direct (IPv4)'),
      ('relay', 'relay', 'Encrypted relay'),
    ]) {
      backend.status['transfers'] = [
        {..._activeTransfer, 'route': route, 'path': path},
      ];
      await tester.pump(const Duration(seconds: 3));
      await tester.pump();
      expect(find.text('Online · $label'), findsOneWidget);
      expect(find.text('Tablet · $label'), findsOneWidget);
      expect(find.textContaining('LAN'), findsNothing);
    }

    backend.status['peers'] = [
      {..._peer, 'route': 'direct', 'path': 'ipv6'},
    ];
    backend.status['transfers'] = [
      {..._activeTransfer, 'route': 'relay', 'path': 'relay', 'state': 'complete', 'done': 4000},
      {..._activeTransfer, 'name': 'other.txt', 'path': 'ipv4', 'state': 'failed'},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.text('Online · Direct (IPv6)'), findsOneWidget);
    expect(find.text('Tablet · Encrypted relay'), findsOneWidget);
    expect(find.text('Tablet · Direct (IPv4)'), findsOneWidget);
    session.dispose();
  });

  testWidgets('a narrow Chinese device shows both active paths in a stable order', (tester) async {
    tester.view.physicalSize = const Size(320, 720);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    backend.status['peers'] = [
      {..._peer, 'online': false, 'route': 'unknown', 'path': 'unknown'},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session, chinese: true);
    expect(find.text('离线'), findsOneWidget);
    const upload = {..._activeTransfer, 'path': 'ipv4'};
    final download = {..._activeTransfer, 'name': '相片.jpg', 'path': 'ipv6', 'direction': 'receive'};
    for (final transfers in [
      [upload, download],
      [download, upload],
    ]) {
      backend.status['transfers'] = transfers;
      await session.refresh();
      await tester.pump();
      expect(find.text('在线 · IPv6 直连 + IPv4 直连'), findsOneWidget);
      expect(find.text('Tablet · IPv6 直连'), findsOneWidget);
      expect(find.text('Tablet · IPv4 直连'), findsOneWidget);
      expect(find.textContaining('局域网'), findsNothing);
    }
    backend.status['transfers'] = [
      download,
      {...upload, 'route': 'relay', 'path': 'relay'},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.text('在线 · IPv6 直连 + 加密中继'), findsOneWidget);
    expect(find.text('Tablet · 加密中继'), findsOneWidget);
    expect(tester.takeException(), isNull);
    session.dispose();
  });

  testWidgets('legacy and incomplete transfer data never borrow an IP family from a heartbeat', (tester) async {
    backend.status['peers'] = [
      {..._peer, 'route': 'direct', 'path': 'ipv6'},
    ];
    backend.status['transfers'] = [_activeTransfer];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    expect(find.text('Online · Direct'), findsOneWidget);
    expect(find.text('Tablet · Direct'), findsOneWidget);
    expect(find.textContaining('IPv6'), findsNothing);
    expect(RemotePath.resolve('direct', 'unknown'), RemotePath.direct);
    expect(RemotePath.resolve('direct', 'unrecognized'), RemotePath.direct);
    expect(RemotePath.resolve('relay', 'ipv6'), RemotePath.relay);
    expect(RemotePath.resolve('unknown', 'ipv4'), RemotePath.unknown);
    session.dispose();
  });

  testWidgets('resumes above four GiB without treating the verified offset as traffic on a narrow phone', (tester) async {
    tester.view.physicalSize = const Size(320, 650);
    tester.view.devicePixelRatio = 1;
    tester.platformDispatcher.textScaleFactorTestValue = 1.7;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    const resumed = 4298375168;
    final file = {
      ..._activeTransfer,
      'name': '夜空 2026.mov',
      'direction': 'receive',
      'path': 'ipv6',
      'attempt': 2,
      'total': 6000000000,
      'resumed': resumed,
      'done': resumed,
      'bytes_per_second': 500000,
    };
    backend.status['transfers'] = [file];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session, chinese: true);
    expect(find.text('Tablet · IPv6 直连 · 第 2 次尝试'), findsOneWidget);
    expect(find.text('已校验并复用 4.3 GB'), findsOneWidget);
    expect(find.textContaining('/s'), findsNothing);
    expect(find.textContaining('还需约'), findsNothing);

    backend.status['transfers'] = [
      {...file, 'done': 4500000000},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.text('500.0 KB/s'), findsOneWidget);
    expect(find.text('还需约 50 分钟'), findsOneWidget);
    expect(tester.widget<LinearProgressIndicator>(find.byType(LinearProgressIndicator)).value, 0.75);

    backend.status['transfers'] = [
      {...file, 'done': 6000000000},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.text('正在确认'), findsOneWidget);
    expect(find.textContaining('还需约'), findsNothing);
    expect(find.byTooltip('打开文件'), findsNothing);
    backend.status['transfers'] = [
      {...file, 'done': 6000000000, 'state': 'complete'},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.text('已校验并复用 4.3 GB'), findsOneWidget);
    expect(find.text('已完成'), findsOneWidget);
    expect(find.byTooltip('打开文件'), findsOneWidget);
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(tester.takeException(), isNull);
    session.dispose();
  });

  testWidgets('a reconnecting job remains cancellable without advertising a stale speed, path or error', (tester) async {
    backend.status['transfers'] = [
      {..._activeTransfer, 'path': 'ipv4', 'state': 'reconnecting', 'attempt': 2, 'error': 'connection lost'},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    expect(session.busy, isTrue);
    expect(session.status!.activePaths('abc123'), isEmpty);
    expect(find.text('Reconnecting…'), findsOneWidget);
    expect(find.text('Tablet · Reconnecting… · Attempt 2'), findsOneWidget);
    expect(find.textContaining('Online'), findsNothing);
    expect(find.textContaining('IPv4'), findsNothing);
    expect(find.textContaining('/s'), findsNothing);
    expect(find.textContaining(' left'), findsNothing);
    expect(find.textContaining('connection lost'), findsNothing);
    expect(find.text('Failed'), findsNothing);
    expect(tester.widget<IconButton>(find.widgetWithIcon(IconButton, Icons.send_rounded)).onPressed, isNull);
    await _tap(tester, find.byTooltip('Stop transfers with Tablet'));
    await _tap(tester, find.text('Stop transfers'));
    expect(backend.last('cancel'), {'op': 'cancel', 'peer': 'abc123'});
    expect(session.busy, isFalse);
    expect(tester.widget<IconButton>(find.widgetWithIcon(IconButton, Icons.send_rounded)).onPressed, isNotNull);
    session.dispose();
  });

  testWidgets('fully verified repeats, empty files and legacy receipts have distinct completion details', (tester) async {
    final file = {..._activeTransfer, 'state': 'complete', 'done': 4000};
    backend.status['transfers'] = [
      {...file, 'resumed': 4000, 'attempt': 3},
      {...file, 'name': 'empty.txt', 'done': 0, 'total': 0, 'resumed': 0},
      {...file, 'name': 'old.png'},
      {...file, 'name': 'invalid.txt', 'resumed': 4500, 'attempt': -1},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    expect(find.text('Tablet · Direct · Attempt 3'), findsOneWidget);
    expect(find.text('Complete'), findsNWidgets(4));
    expect(find.text('0 B'), findsOneWidget);
    expect(find.text('File verified. No new data needed on this attempt.'), findsOneWidget);
    expect(find.textContaining('verified and reused'), findsNothing);
    expect(find.textContaining('/s'), findsNothing);
    expect(find.textContaining(' left'), findsNothing);
    session.dispose();
  });

  testWidgets('time remaining follows the current file and disappears if the rate stalls', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    for (final (bytes, time) in [(2001, '3 s'), (60000, '1 min'), (3600000, '1 h'), (3720000, '1 h 2 min'), (172800000, '2 d')]) {
      backend.status['transfers'] = [
        {..._activeTransfer, 'total': 2000 + bytes, 'bytes_per_second': 1000},
      ];
      await session.refresh();
      await tester.pump();
      expect(find.text('About $time left'), findsOneWidget);
    }
    backend.status['transfers'] = [
      {..._activeTransfer, 'bytes_per_second': 0},
    ];
    await session.refresh();
    await tester.pump();
    expect(find.textContaining(' left'), findsNothing);
    expect(find.text('0 B/s'), findsNothing);
    session.dispose();
  });

  testWidgets('an invitation survives closing its dialog and can be revoked explicitly', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    await _tap(tester, find.text('Invite'));
    await _tap(tester, find.text('Create invitation'));
    await _tap(tester, find.text('Close'));
    expect(session.status!.inviting, isTrue);
    await _tap(tester, find.text('Revoke invitation'));
    expect(backend.last('cancel_invite'), {'op': 'cancel_invite'});
    expect(find.text('Revoke invitation'), findsNothing);
    await _tap(tester, find.text('Invite'));
    await _tap(tester, find.text('Create invitation'));
    await _tap(tester, find.text('Revoke invitation').last);
    expect(find.text('Copy invitation'), findsNothing);
    expect(session.status!.inviting, isFalse);
    session.dispose();
  });

  testWidgets('invitation defaults to manual approval and closes when a new device joins', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    await _tap(tester, find.text('Invite'));
    expect(find.textContaining('rate limited'), findsOneWidget);
    await _tap(tester, find.text('Create invitation'));
    expect(backend.last('invite'), {'op': 'invite', 'auto_accept': false});
    expect(find.text('Copy invitation'), findsOneWidget);
    expect(find.text('rs1_secret'), findsNothing);
    backend.status['peers'] = [
      _peer,
      {..._peer, 'id': 'new-device', 'name': 'Phone'},
    ];
    await session.refresh();
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(find.text('Copy invitation'), findsNothing);
    expect(find.text('Phone'), findsOneWidget);
    session.dispose();
  });

  testWidgets('join redacts errors, trims the ticket and records trust only on request', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    await _tap(tester, find.text('Paste invitation'));
    expect(tester.widget<TextField>(find.byType(TextField).first).obscureText, isTrue);
    await tester.enterText(find.byType(TextField).first, 'bad');
    await _tap(tester, find.text('Pair'));
    expect(find.textContaining('Secret should stay private'), findsNothing);
    expect(find.textContaining('Pairing failed'), findsOneWidget);
    await tester.enterText(find.byType(TextField).first, '  rs1_test  ');
    await tester.enterText(find.byType(TextField).last, 'My phone');
    await _tap(tester, find.byType(Switch));
    await _tap(tester, find.text('Pair'));
    expect(backend.last('pair'), {'op': 'pair', 'ticket': 'rs1_test', 'name': 'My phone', 'auto_accept': true});
    expect(find.text('Join a device'), findsNothing);
    session.dispose();
  });

  testWidgets('shows a Chinese approval request, route and transfer speed on narrow phones', (tester) async {
    tester.view.physicalSize = const Size(320, 720);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    backend.status['pending'] = [
      {'id': 'request-nine', 'peer': 'abc123'},
    ];
    backend.status['transfers'] = [
      {
        'peer': 'abc123',
        'name': '片段.mp4',
        'direction': 'receive',
        'state': 'active',
        'route': 'direct',
        'done': 1000,
        'total': 4000,
        'bytes_per_second': 3200,
      },
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session, chinese: true);
    expect(find.text('对方未提供文件详情。'), findsOneWidget);
    expect(find.text('在线 · 直连'), findsOneWidget);
    expect(find.text('在线 · 加密中继'), findsNothing);
    expect(find.text('Tablet · 直连'), findsOneWidget);
    expect(find.textContaining('3.2 KB/s'), findsOneWidget);
    expect(tester.widget<LinearProgressIndicator>(find.byType(LinearProgressIndicator)).value, 0.25);
    await _tap(tester, find.text('仅本次接收'));
    expect(backend.last('decide'), {'op': 'decide', 'id': 'request-nine', 'accept': true});
    expect(find.text('仅本次接收'), findsNothing);
    await _tap(tester, find.byTooltip('停止与 Tablet 的传输'));
    await _tap(tester, find.text('停止传输'));
    expect(backend.last('cancel'), {'op': 'cancel', 'peer': 'abc123'});
    expect(find.text('片段.mp4'), findsNothing);
    expect(tester.takeException(), isNull);
    session.dispose();
  });

  testWidgets('manual consent shows the sender summary and sends only the opaque request ID', (tester) async {
    tester.view.physicalSize = const Size(320, 568);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    backend.status['pending'] = [
      {'id': 'batch', 'peer': 'abc123', 'count': 3, 'bytes': 6123456789, 'first': '夜空 01.mov'},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session, chinese: true);
    expect(find.text('对方提供的文件信息'), findsOneWidget);
    expect(find.text('3 个文件 · 6.1 GB (6,123,456,789 B)'), findsOneWidget);
    expect(find.text('首个文件'), findsOneWidget);
    expect(find.text('夜空 01.mov'), findsOneWidget);
    expect(find.byTooltip('打开文件'), findsNothing);
    expect(find.byTooltip('分享文件'), findsNothing);
    await _tap(tester, find.text('拒绝'));
    expect(backend.last('decide'), {'op': 'decide', 'id': 'batch', 'accept': false});
    expect(tester.takeException(), isNull);
    session.dispose();
  });

  testWidgets('a hostile preview stays inert, preserves the extension and cannot spoof a second line', (tester) async {
    final first = '../abc\\test\n\u202e${'x' * 125}.exe';
    backend.status['pending'] = [
      {'id': 'untrusted', 'peer': 'abc123', 'count': 1, 'bytes': 0, 'first': first},
    ];
    final session = backend.session();
    await session.enable('Desk', 'https://relay.example');
    await _show(tester, session);
    expect(find.text('1 file · 0 B'), findsOneWidget);
    final preview = session.status!.pending.single.preview!;
    expect(preview, endsWith('.exe'));
    expect(preview, isNot(contains(RegExp(r'[/\\\n\u202e]'))));
    expect(preview.runes.length, lessThanOrEqualTo(121));
    expect(find.text(preview), findsOneWidget);
    expect(find.text(first), findsNothing);
    expect(find.byTooltip('Open file'), findsNothing);
    await _tap(tester, find.text('Invite'));
    expect(find.textContaining('rate limited'), findsNothing);
    session.dispose();
  });

  testWidgets('one notice per pending request even when status is refreshed repeatedly', (tester) async {
    final senders = <String>[];
    final session = RemoteSession(command: backend.call, getPaths: () async => (home: '/identity', inbox: '/inbox'), onNewRequest: senders.add);
    await session.enable('Desk', '');
    backend.status['pending'] = [
      {'id': 'r1', 'peer': 'abc123'},
    ];
    await session.refresh();
    await session.refresh();
    expect(senders, ['Tablet']);
    await session.run({'op': 'decide', 'id': 'r1', 'accept': false});
    backend.status['pending'] = [
      {'id': 'r2', 'peer': 'abc123'},
    ];
    await session.refresh();
    expect(senders, ['Tablet', 'Tablet']);
    session.dispose();
  });

  testWidgets('a cancelled connection never displays a live waiting or failure message', (tester) async {
    backend.status['transfers'] = [
      {
        'peer': 'abc123',
        'name': '',
        'direction': 'send',
        'state': 'failed',
        'error': 'transfer cancelled',
        'route': 'unknown',
        'done': 0,
        'total': 0,
        'bytes_per_second': 0,
      },
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session, chinese: true);
    expect(find.text('已停止'), findsOneWidget);
    expect(find.text('等待设备响应'), findsNothing);
    expect(find.text('失败'), findsNothing);
    expect(find.text('transfer cancelled'), findsNothing);
    session.dispose();
  });

  testWidgets('small screens fit long names and large fonts with labeled tap targets', (tester) async {
    tester.view.physicalSize = const Size(320, 650);
    tester.view.devicePixelRatio = 1;
    tester.platformDispatcher.textScaleFactorTestValue = 1.7;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    backend.status['name'] = 'Phone' * 9;
    backend.status['peers'] = [
      {..._peer, 'name': 'Tablet' * 8},
    ];
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    await expectLater(tester, meetsGuideline(labeledTapTargetGuideline));
    await expectLater(tester, meetsGuideline(androidTapTargetGuideline));
    await _tap(tester, find.text('Invite'));
    await expectLater(tester, meetsGuideline(labeledTapTargetGuideline));
    await _tap(tester, find.text('Create invitation'));
    await tester.ensureVisible(find.text('Copy invitation'));
    await tester.pump();
    expect(tester.takeException(), isNull);
    await _tap(tester, find.text('Close'));
    await _tap(tester, find.text('Paste invitation'));
    await tester.ensureVisible(find.byType(Switch));
    await tester.pump();
    expect(tester.takeException(), isNull);
    session.dispose();
  });

  testWidgets('requires explicit approval before auto-accept or forgetting a device', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    await _show(tester, session);
    await _tap(tester, find.byTooltip('Manage Tablet'));
    await _tap(tester, find.text('Enable auto-accept'));
    expect(backend.calls.where((c) => c['op'] == 'trust'), isEmpty);
    await _tap(tester, find.text('Allow'));
    expect(backend.last('trust'), {'op': 'trust', 'peer': 'abc123', 'auto_accept': true});
    await _tap(tester, find.byTooltip('Manage Tablet'));
    await _tap(tester, find.text('Forget device'));
    await _tap(tester, find.text('Forget'));
    expect(backend.last('forget'), {'op': 'forget', 'peer': 'abc123'});
    expect(find.text('Tablet'), findsNothing);
    session.dispose();
  });

  testWidgets('same row uses the selected file on paired fallback and never replays a LAN handoff', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    var lan = true;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: RemotePeerTile(
            session: session,
            peer: session.status!.peers.single,
            sendLan: () async => lan,
            selected: const [
              CrossFile(
                name: 'sample',
                fileType: FileType.other,
                size: 3,
                thumbnail: null,
                asset: null,
                path: '/data/sample',
                bytes: null,
                lastModified: null,
                lastAccessed: null,
              ),
            ],
          ),
        ),
      ),
    );
    await _tap(tester, find.byTooltip('Send files to Tablet'));
    expect(find.text('Send'), findsNothing);
    lan = false;
    await _tap(tester, find.byTooltip('Send files to Tablet'));
    expect(find.textContaining('sample'), findsOneWidget);
    await _tap(tester, find.text('Send'));
    expect(backend.calls.where((c) => c['op'] == 'send').single, {
      'op': 'send',
      'peer': 'abc123',
      'paths': ['/data/sample'],
    });
    session.dispose();
  });

  testWidgets('batches file paths without reading bytes and asks for confirmation before sending', (tester) async {
    final session = backend.session();
    await session.enable('Desk', '');
    const channel = MethodChannel('miguelruivo.flutter.plugins.filepicker');
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (call) async {
      expect(call.arguments['allowMultipleSelection'], true);
      expect(call.arguments['withData'], false);
      return [
        {'name': 'a.bin', 'path': '/data/a.bin', 'size': 2},
        {'name': 'b.mov', 'path': '/data/b.mov', 'size': 6000000000},
      ];
    });
    await _show(tester, session);
    await _tap(tester, find.byTooltip('Send files to Tablet'));
    expect(find.textContaining('6.0 GB'), findsOneWidget);
    expect(backend.calls.where((c) => c['op'] == 'send'), isEmpty);
    await _tap(tester, find.text('Send'));
    expect(
      backend.last('send'),
      {
        'op': 'send',
        'peer': 'abc123',
        'paths': ['/data/a.bin', '/data/b.mov'],
      },
    );
    session.dispose();
  });

  testWidgets('Android grants access by inbox basename only, even for dotfiles', (tester) async {
    const channel = MethodChannel('org.localsend.localsend_app/localsend');
    final calls = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call);
      return null;
    });
    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData(platform: TargetPlatform.android),
        home: const Scaffold(body: Text('open')),
      ),
    );
    final context = tester.element(find.text('open'));
    await tester.runAsync(() async {
      final inbox = await Directory.systemTemp.createTemp('rs-share-test');
      try {
        await File('${inbox.path}/.env').writeAsString('test');
        await openReceivedFile(context, inbox.path, '.env', share: true);
        await openReceivedFile(context, inbox.path, '.env');
        await openReceivedFile(context, inbox.path, '../.env', share: true);
        await openReceivedFile(context, inbox.path, '.remotesend-v1', share: true);
      } finally {
        await inbox.delete(recursive: true);
      }
    });
    expect(calls.map((call) => call.method), ['launchRemoteInboxFile', 'launchRemoteInboxFile']);
    expect(calls.map((call) => call.arguments), [
      {'name': '.env', 'share': true},
      {'name': '.env', 'share': false},
    ]);
  });

  test('opening received files allows dotfiles and rejects traversal, private state and symlinks', () async {
    final root = await Directory.systemTemp.createTemp('rs-inbox-test');
    addTearDown(() => root.delete(recursive: true));
    final file = await File('${root.path}/photo.jpg').writeAsString('ok');
    await File('${root.path}/.gitignore').writeAsString('hidden');
    await File('${root.path}/.remotesend-v1').writeAsString('private');
    if (!Platform.isWindows) {
      await Link('${root.path}/alias').create(file.path);
      final linkedRoot = await Link('${root.path}/linked-root').create(root.path);
      expect(await isReceivedFile(linkedRoot.path, 'photo.jpg'), isFalse);
    }
    expect(await isReceivedFile(root.path, 'photo.jpg'), isTrue);
    expect(await isReceivedFile(root.path, '.gitignore'), isTrue);
    for (final name in ['.remotesend-v1', '.', '..', 'alias', 'photo.jpg/more', '../photo.jpg', '..\\photo.jpg', file.path]) {
      expect(await isReceivedFile(root.path, name), isFalse, reason: name);
    }
  });
}
