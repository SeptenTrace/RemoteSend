import 'dart:async';

import 'package:connectivity_plus/connectivity_plus.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:localsend_app/pages/remote/remote_session.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Receiver {
  final changes = StreamController<List<ConnectivityResult>>.broadcast(sync: true);
  final calls = <RemoteMap>[];
  Future<RemoteMap> Function()? onNetworkChange;
  bool stopped = false;
  bool pluginUnavailable = false;
  int get hints => calls.where((c) => c['op'] == 'network_change').length;

  late final session = RemoteSession(
    networkChanges: () {
      if (pluginUnavailable) throw StateError('Platform integration unavailable');
      return changes.stream;
    },
    getPaths: () async => (home: '/identity', inbox: '/inbox'),
    command: (request) async {
      calls.add(request);
      switch (request['op']) {
        case 'start':
          stopped = false;
          continue status;
        status:
        case 'status':
          if (stopped) return {'running': false};
          return {'id': 'id', 'name': 'Android', 'inbox': '/inbox', 'peers': [], 'running': true};
        case 'network_change':
          return await onNetworkChange?.call() ?? {};
        case 'stop':
          stopped = true;
      }
      return {};
    },
  );
}

void main() {
  late _Receiver receiver;
  late RemoteSession session;
  const settle = Duration(milliseconds: 700);

  setUp(() {
    SharedPreferences.setMockInitialValues({});
    receiver = _Receiver();
    session = receiver.session;
  });

  tearDown(() => receiver.changes.close());

  testWidgets('debounces Wi-Fi/mobile transitions and subscribes only while enabled', (tester) async {
    await session.restore('Android');
    expect(receiver.changes.hasListener, isFalse);
    expect(receiver.calls, isEmpty);
    await session.enable('Android', 'off');
    expect(receiver.changes.hasListener, isTrue);
    // The connectivity plugin shares a broadcast stream with discovery. Its
    // first event for this subscriber may already be a real handover.
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(const Duration(milliseconds: 500));
    receiver.changes.add([ConnectivityResult.none]);
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(const Duration(milliseconds: 400));
    expect(receiver.hints, 0);
    await tester.pump(settle);
    expect(receiver.calls.last, {'op': 'network_change'});
    expect(receiver.hints, 1);
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(settle);
    expect(receiver.hints, 2);
    receiver.changes.add([ConnectivityResult.mobile]);
    await session.disable();
    expect(receiver.changes.hasListener, isFalse);
    session.didChangeAppLifecycleState(AppLifecycleState.paused);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump(settle);
    expect(receiver.calls.last, {'op': 'stop'});
    expect(receiver.hints, 2);
    session.dispose();
  });

  testWidgets('background handovers do not wake UI polling and resume covers missed callbacks', (tester) async {
    await session.enable('Android', '');
    session.didChangeAppLifecycleState(AppLifecycleState.hidden);
    session.didChangeAppLifecycleState(AppLifecycleState.paused);
    expect(receiver.changes.hasListener, isTrue);
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(const Duration(seconds: 6));
    expect(receiver.calls.map((c) => c['op']), ['start', 'network_change']);
    session.didChangeAppLifecycleState(AppLifecycleState.hidden);
    session.didChangeAppLifecycleState(AppLifecycleState.inactive);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump(settle);
    expect(receiver.calls.map((c) => c['op']), ['start', 'network_change', 'status', 'network_change']);
    session.didChangeAppLifecycleState(AppLifecycleState.inactive);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump(settle);
    expect(receiver.hints, 2);

    receiver.changes.add([ConnectivityResult.wifi]);
    session.didChangeAppLifecycleState(AppLifecycleState.detached);
    expect(receiver.changes.hasListener, isFalse);
    await tester.pump(settle);
    expect(receiver.hints, 2);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    expect(receiver.changes.hasListener, isTrue);
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(settle);
    expect(receiver.hints, 3);
    receiver.changes.add([ConnectivityResult.wifi]);
    session.dispose();
    await tester.pump(settle);
    expect(receiver.changes.hasListener, isFalse);
    expect(receiver.hints, 3);
  });

  testWidgets('missing plugins, event errors and failed hints leave the receiver usable', (tester) async {
    receiver.pluginUnavailable = true;
    await session.enable('Android', '');
    expect(session.status, isNotNull);
    expect(session.error, isNull);
    receiver.pluginUnavailable = false;
    session.didChangeAppLifecycleState(AppLifecycleState.paused);
    session.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await tester.pump();
    receiver.changes.addError(StateError('Transient OS error'));
    receiver.onNetworkChange = () async => throw StateError('Unsupported hint');
    await tester.pump(settle);
    expect(receiver.hints, 1);
    expect(session.error, isNull);
    expect(session.status, isNotNull);
    receiver.onNetworkChange = null;
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(settle);
    expect(receiver.hints, 2);
    expect(receiver.calls.where((c) => c['op'] == 'start'), hasLength(1));
    session.dispose();
  });

  testWidgets('serializes overlapping hints and drops queued work on shutdown', (tester) async {
    final pending = Completer<RemoteMap>();
    receiver.onNetworkChange = () => pending.future;
    await session.enable('Android', '');
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(settle);
    for (final result in [ConnectivityResult.none, ConnectivityResult.mobile]) {
      receiver.changes.add([result]);
      await tester.pump(settle);
    }
    expect(receiver.hints, 1);
    pending.complete({});
    await tester.pump();
    await tester.pump(settle);
    expect(receiver.hints, 2);

    final lastHint = Completer<RemoteMap>();
    receiver.onNetworkChange = () => lastHint.future;
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(settle);
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(settle);
    await session.disable();
    lastHint.completeError(StateError('Receiver stopped'));
    await tester.pump(const Duration(seconds: 3));
    expect(receiver.hints, 3);
    expect(receiver.calls.last['op'], 'stop');
    expect(session.status, isNull);
    expect(session.error, isNull);
    session.dispose();
  });

  testWidgets('late work from a previous node cannot block or requeue hints after re-enabling', (tester) async {
    final pending = Completer<RemoteMap>();
    receiver.onNetworkChange = () => pending.future;
    await session.enable('Android', '');
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(settle);
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(settle);
    expect(receiver.hints, 1);
    await session.disable();
    receiver.onNetworkChange = null;
    await session.enable('Android', '');
    receiver.changes.add([ConnectivityResult.mobile]);
    await tester.pump(settle);
    expect(receiver.hints, 2);
    pending.complete({});
    await tester.pump();
    await tester.pump(settle);
    expect(receiver.hints, 2);
    session.dispose();
  });

  testWidgets('a stopped native node discards pending hints before it restarts', (tester) async {
    await session.enable('Android', '');
    receiver.changes.add([ConnectivityResult.mobile]);
    receiver.stopped = true;
    await session.refresh();
    await tester.pump(settle);
    expect(receiver.hints, 0);
    expect(receiver.changes.hasListener, isTrue);
    receiver.changes.add([ConnectivityResult.wifi]);
    await tester.pump(settle);
    expect(receiver.hints, 1);
    session.dispose();
  });
}
