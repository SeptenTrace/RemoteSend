import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:localsend_app/util/native/directories.dart';
import 'package:localsend_isolates/remote.dart';
import 'package:logging/logging.dart';
import 'package:path/path.dart' as path;
import 'package:path_provider/path_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

typedef RemoteMap = Map<String, dynamic>;
typedef RemotePaths = ({String home, String inbox});
typedef RemotePeer = ({String id, String name, bool autoAccept, bool online, String route, String? path});
typedef ReceiveRequest = ({String id, String peer, int? count, int? bytes, String? preview});

/// The route is authoritative. Only a direct route can identify an IP family.
/// An IP family by itself says nothing about whether a connection is local.
enum RemotePath {
  ipv6,
  ipv4,
  direct,
  relay,
  unknown
  ;

  static RemotePath resolve(Object? route, Object? path) => switch ((route, path)) {
    ('direct', 'ipv6') => ipv6,
    ('direct', 'ipv4') => ipv4,
    ('direct', _) => direct,
    ('relay', _) => relay,
    _ => unknown,
  };
}

// This is unverified sender metadata for display only. Never derive an inbox path from it.
final _unsafePreview = RegExp(r'[\x00-\x1f\x7f-\x9f\u061c\u200b-\u200f\u2028-\u202e\u2066-\u2069\ufeff/\\]');

String? _preview(Object? raw) {
  if (raw is! String || raw.trim().isEmpty) return null;
  final text = raw.replaceAll(_unsafePreview, '�');
  final runes = text.runes.toList(growable: false);
  if (runes.length <= 120) return text;
  // Keep the extension visible even for a deliberately long, misleading name.
  return '${String.fromCharCodes(runes, 0, 88)}…${String.fromCharCodes(runes, runes.length - 32)}';
}

ReceiveRequest _request(RemoteMap data) {
  final count = data['count'];
  final bytes = data['bytes'];
  return (
    id: data['id'] as String,
    peer: data['peer'] as String,
    count: count is int && count > 0 ? count : null,
    bytes: bytes is int && bytes >= 0 && (bytes > 0 || (count is int && count > 0)) ? bytes : null,
    preview: _preview(data['first']),
  );
}

class RemoteStatus {
  final String id;
  final String name;
  final String inbox;
  final bool relayConnected;
  final bool inviting;
  final Map<String, String> lan;
  final List<RemotePeer> peers;
  final List<ReceiveRequest> pending;
  final List<RemoteMap> transfers;

  RemoteStatus(RemoteMap status)
    : id = status['id'] as String,
      name = status['name'] as String,
      inbox = status['inbox'] as String,
      relayConnected = status['relay_connected'] == true,
      inviting = status['inviting'] == true,
      lan = {
        for (final p in status['peers'] as List)
          if (p['lan'] is String) p['id'] as String: p['lan'] as String,
      },
      peers = [
        for (final p in status['peers'] as List)
          (
            id: p['id'] as String,
            name: p['name'] as String,
            autoAccept: p['auto_accept'] == true,
            online: p['online'] == true,
            route: p['route'] as String? ?? 'unknown',
            path: p['path'] as String?,
          ),
      ],
      pending = [for (final r in status['pending'] as List? ?? const []) _request(r as RemoteMap)],
      transfers = (status['transfers'] as List? ?? const []).cast<RemoteMap>();

  String peerName(String id) => peers.where((p) => p.id == id).firstOrNull?.name ?? shortId(id);

  // A heartbeat can take a different path to the transfer it is probing.
  // Simultaneous send and receive streams may also use different IP families.
  Set<RemotePath> activePaths(String peer) {
    return {
      for (final transfer in transfers)
        if (transfer['state'] == 'active' && transfer['peer'] == peer) RemotePath.resolve(transfer['route'], transfer['path']),
    }..remove(RemotePath.unknown);
  }

  // Reconnecting keeps the job alive for polling and cancellation. The last
  // selected path no longer describes a working connection.
  bool reconnecting(String peer) => transfers.any((t) => t['peer'] == peer && t['state'] == 'reconnecting');

  static bool _running(RemoteMap t) => t['state'] == 'active' || t['state'] == 'reconnecting';

  bool hasOutgoing(String peer) => transfers.any((t) => t['peer'] == peer && t['direction'] == 'send' && _running(t));

  bool get active => transfers.any(_running);
}

String shortId(String id) => id.length > 14 ? '${id.substring(0, 8)}…${id.substring(id.length - 4)}' : id;

Future<RemotePaths> _paths() async {
  final support = Platform.isMacOS
      ? path.join(Platform.environment['HOME']!, 'Library', 'Application Support', 'RemoteSend')
      : path.join((await getApplicationSupportDirectory()).path, 'remote');
  // Private storage avoids Android scoped storage restrictions, including limitations on atomic renames.
  final root = Platform.isAndroid ? (await getApplicationSupportDirectory()).path : await getDefaultDestinationDirectory();
  return (home: support, inbox: path.join(root, 'RemoteSend'));
}

/// Lives above the lazy PageView, so a paired phone can receive while the LAN tab is visible.
/// The native node, not the polling timer, owns all ongoing transfers.
class RemoteSession extends ChangeNotifier with WidgetsBindingObserver {
  static const _enabledKey = 'rs_remote_enabled';
  static const _relayKey = 'rs_remote_relay';
  static const _nameKey = 'rs_remote_name';

  final Future<RemoteMap> Function(RemoteMap) _command;
  final Future<RemotePaths> Function() _getPaths;
  final Future<String?> Function(String)? _profile;
  final Stream<void> Function()? _networkChanges;
  StreamSubscription<void>? _networkListener;
  Timer? _networkDebounce;
  Object? _networkHint;
  bool _networkAgain = false;
  bool _detached = false;
  RemoteStatus? status;
  String name = '';
  String relay = '';
  bool changing = false;
  bool _hadRelay = false;
  bool restoreOnLaunch = false;
  bool _restartAllowed = false;
  bool get relayLost => _hadRelay && status?.relayConnected == false;
  Future<String> inboxPath() async => (await _getPaths()).inbox;
  String? error;
  Timer? _timer;
  bool _disposed = false;
  bool _paused = false;
  int _epoch = 0;
  int _sequence = 0;
  final _sending = <String>{};
  final void Function(String sender)? onNewRequest;
  final void Function(String inbox)? onReceived;
  // Never rescan a large inbox on every status or progress update.
  final inboxRevision = ValueNotifier(0);
  Set<String> _announced = {};
  Set<(String, String)> _received = {};

  RemoteSession({
    Future<RemoteMap> Function(RemoteMap) command = remoteCommand,
    Future<RemotePaths> Function() getPaths = _paths,
    Future<String?> Function(String)? profile,
    Stream<void> Function()? networkChanges,
    this.onNewRequest,
    this.onReceived,
  }) : _command = command,
       _profile = profile,
       _networkChanges = networkChanges,
       _getPaths = getPaths {
    WidgetsBinding.instance.addObserver(this);
  }

  bool sending(String id) => _sending.contains(id);
  bool get busy => _sending.isNotEmpty || status?.active == true;

  void _publish() {
    if (_disposed) return;
    final requests = status?.pending ?? const <ReceiveRequest>[];
    final fresh = requests.where((request) => !_announced.contains(request.id)).firstOrNull;
    _announced = {for (final request in requests) request.id};
    if (fresh != null) onNewRequest?.call(status!.peerName(fresh.peer));
    // The node keeps a bounded list of recent transfers. Announce a batch only
    // once and never treat a sender's unverified approval preview as a file.
    final completed = {
      for (final file in status?.transfers ?? const <RemoteMap>[])
        if (file['direction'] == 'receive' && file['state'] == 'complete') (file['peer'] as String, file['name'] as String),
    };
    if (completed.any((file) => !_received.contains(file))) {
      inboxRevision.value++;
      onReceived?.call(status!.inbox);
    }
    _received = completed;
    notifyListeners();
  }

  Future<void> restore(String alias) async {
    if (changing || _disposed) return;
    changing = true;
    try {
      final prefs = await SharedPreferences.getInstance();
      name = prefs.getString(_nameKey) ?? alias;
      relay = prefs.getString(_relayKey) ?? '';
      restoreOnLaunch = prefs.getBool(_enabledKey) == true;
      _restartAllowed = restoreOnLaunch;
      if (_restartAllowed && !_disposed) {
        await _start();
      } else if (!_disposed) {
        sharedHome = await _profile?.call('remoteProfile');
      }
    } catch (e) {
      error = e.toString();
    } finally {
      changing = false;
      _publish();
    }
  }

  Future<void> enable(String deviceName, String relayUrl) async {
    if (changing || status != null || _disposed) return;
    changing = true;
    _restartAllowed = false;
    name = deviceName.trim();
    relay = relayUrl.trim();
    _publish();
    try {
      final prefs = await SharedPreferences.getInstance();
      if (!await prefs.setString(_nameKey, name) || !await prefs.setString(_relayKey, relay)) {
        throw StateError('Unable to remember remote transfer settings');
      }
      await _start();
      if (_disposed) return;
      restoreOnLaunch = await prefs.setBool(_enabledKey, true);
      _restartAllowed = restoreOnLaunch;
      if (!restoreOnLaunch) throw StateError('Unable to remember startup preference');
    } catch (e) {
      error = e.toString();
    } finally {
      changing = false;
      _publish();
    }
  }

  static Future<String?> macProfile(String method) => const MethodChannel('main-delegate-channel').invokeMethod<String>(method);
  bool get supportsSharing => _profile != null;
  String? sharedHome;

  Future<void> chooseProfile(bool reset) async {
    if (changing || status != null || _disposed) return;
    changing = true;
    _publish();
    try {
      if (restoreOnLaunch) throw StateError('Disable automatic startup before switching profiles');
      final selected = await _profile!(reset ? 'resetRemoteProfile' : 'selectRemoteProfile');
      if (reset || selected != null) {
        sharedHome = selected;
        error = null;
      }
    } catch (e) {
      error = e.toString();
    } finally {
      changing = false;
      _publish();
    }
  }

  Future<void> _start() async {
    final paths = await _getPaths();
    if (_disposed) return;
    sharedHome = await _profile?.call('remoteProfile');
    if (_disposed) return;
    final result = await _command({
      'op': 'start',
      'name': name,
      'home': sharedHome ?? paths.home,
      if (sharedHome != null) 'shared': true,
      'inbox': paths.inbox,
      if (relay.isNotEmpty) 'relay': relay,
    });
    if (_disposed) return;
    status = RemoteStatus(result);
    _watchNetwork();
    _hadRelay = status!.relayConnected;
    error = null;
    _schedule();
  }

  Future<void> disable() async {
    if (changing || _disposed) return;
    // An explicit stop always wins, even if persisting that preference fails.
    _restartAllowed = false;
    _epoch++;
    _stopWatchingNetwork();
    _timer?.cancel();
    changing = true;
    _publish();
    try {
      // Even if preference writes fail, stop listening as soon as the user asks.
      await _command({'op': 'stop'});
      status = null;
      final prefs = await SharedPreferences.getInstance();
      restoreOnLaunch = !await prefs.setBool(_enabledKey, false);
      error = restoreOnLaunch ? 'Unable to remember startup preference' : null;
    } catch (e) {
      error = e.toString();
      _schedule();
    } finally {
      changing = false;
      _publish();
    }
  }

  void _schedule() {
    _timer?.cancel();
    if (_disposed || _paused || status == null) return;
    _timer = Timer(Duration(milliseconds: busy ? 700 : 2500), refresh);
  }

  // Storage may have been unavailable during startup, or the native receiver
  // may have gone away while the app was suspended. Retry only after opt-in.
  Future<void> _recover() async {
    if (!_restartAllowed || _paused || changing || _disposed || status != null) return;
    changing = true;
    try {
      await _start();
    } catch (e) {
      error = e.toString();
    } finally {
      changing = false;
      _publish();
    }
  }

  Future<void> refresh() async {
    if (_disposed || changing) return;
    if (status == null) return _recover();
    final epoch = _epoch;
    final sequence = ++_sequence;
    bool current() => !_disposed && epoch == _epoch && sequence == _sequence;
    _timer?.cancel();
    try {
      final result = await _command({'op': 'status'});
      if (!current()) return;
      error = null;
      if (result['running'] == false) {
        _stopWatchingNetwork();
        status = null;
        await _recover();
      } else {
        status = RemoteStatus(result);
        if (status!.relayConnected) _hadRelay = true;
      }
    } catch (e) {
      if (current()) error = e.toString();
    } finally {
      if (current()) {
        _publish();
        _schedule();
      }
    }
  }

  Future<RemoteMap> run(RemoteMap request) async {
    if (status == null || changing || _disposed) throw StateError('RemoteSend is stopped');
    final sending = request['op'] == 'send' ? request['peer'] as String : null;
    if (sending != null) {
      if (!_sending.add(sending)) throw StateError('Already sending');
      _publish();
      _schedule();
    }
    try {
      return await _command(request);
    } finally {
      if (sending != null) _sending.remove(sending);
      await refresh();
    }
  }

  // A network hint is best effort. A missing plugin or a stopped node must not
  // interrupt reception, replace a transfer error or trigger a listener restart.
  static void _networkError(Object error, StackTrace trace) {
    Logger('RemoteSession').fine('Network change notification unavailable', error, trace);
  }

  void _watchNetwork() {
    final changes = _networkChanges;
    if (changes == null || _networkListener != null || _disposed || _detached || status == null) return;
    try {
      _networkListener = changes().listen(
        (_) => _queueNetworkChange(),
        onError: _networkError,
        onDone: () => _networkListener = null,
      );
    } catch (e, trace) {
      _networkError(e, trace);
    }
  }

  void _queueNetworkChange() {
    if (_disposed || _detached || status == null || _networkChanges == null) return;
    _networkDebounce?.cancel();
    // Android can report a lost network 500 ms after the new one is available.
    _networkDebounce = Timer(const Duration(milliseconds: 600), _notifyNetworkChange);
  }

  Future<void> _notifyNetworkChange() async {
    if (_disposed || _detached || status == null) return;
    if (_networkHint != null) {
      _networkAgain = true;
      return;
    }
    final hint = _networkHint = Object();
    try {
      // Do not use run(): it also polls status and would wake the background UI.
      await _command({'op': 'network_change'});
    } catch (e, trace) {
      _networkError(e, trace);
    } finally {
      // An old node can finish after the user has stopped and re-enabled it.
      if (identical(_networkHint, hint)) {
        _networkHint = null;
        if (_networkAgain) {
          _networkAgain = false;
          _queueNetworkChange();
        }
      }
    }
  }

  void _stopWatchingNetwork() {
    _networkDebounce?.cancel();
    _networkHint = null;
    _networkAgain = false;
    final listener = _networkListener;
    _networkListener = null;
    if (listener != null) unawaited(listener.cancel().catchError(_networkError));
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (_disposed) return;
    if (state == AppLifecycleState.paused || state == AppLifecycleState.hidden || state == AppLifecycleState.detached) {
      // The native receiver stays active in the background. Only pause UI polling.
      _paused = true;
      _timer?.cancel();
      if (state == AppLifecycleState.detached) {
        _detached = true;
        _stopWatchingNetwork();
      }
    } else if (state == AppLifecycleState.resumed) {
      _detached = false;
      // Android may suppress background callbacks. Recover even if the radio
      // type did not change, for example after roaming between Wi-Fi networks.
      if (_paused && _restartAllowed && !changing) {
        _watchNetwork();
        _queueNetworkChange();
      }
      _paused = false;
      unawaited(refresh());
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _stopWatchingNetwork();
    _timer?.cancel();
    inboxRevision.dispose();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }
}
