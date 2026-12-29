/// The protocol version.
///
/// Version table:
/// Protocols | App (Official implementation)
/// ----------|------------------------------
/// 1.0       | 1.0.0 - 1.8.0
/// 1.0, 2.0  | 1.9.0 - 1.14.0
/// 1.0, 2.1  | 1.15.0 - 1.17.0
/// 2.2       | 1.18.0
const protocolVersion = '2.2';

/// The HTTP server also handles desktop instance handover. Keep this separate
/// from LocalSend and the optional LocalSend agent (53317 and 53318).
const defaultPort = 53319;
const localSendPort = 53317;

/// Multicast stays on the shared LocalSend channel. Custom networks retain
/// the upstream single-port behavior. Mirrors the Rust discovery adapter.
int discoveryPort(int port) => port == defaultPort ? localSendPort : port;

/// Try RemoteSend first, keeping a custom or previously selected port exact.
List<int> peerPorts(int port) => port == defaultPort ? const [defaultPort, localSendPort] : [port];

/// The default discovery timeout in milliseconds.
/// This is the time the discovery server waits for responses.
/// If no response is received within this time, the target server is unavailable.
const defaultDiscoveryTimeout = 500;

/// The default multicast group should be 224.0.0.0/24
/// because on some Android devices this is the only IP range
/// that can receive UDP multicast messages.
const defaultMulticastGroup = '224.0.0.167';
