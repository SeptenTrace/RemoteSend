# Architecture decision · Keep LAN sharing, add a paired transport

LocalSend's LAN protocol stays separate from Internet authorization. A nearby sender's alias, IP address or self-reported fingerprint must never grant unattended Internet access. The Flutter app and CLI share a Rust engine with versioned, bounded control messages and streaming file bodies.

## Alternatives considered

* [Syncthing](https://docs.syncthing.net/users/stdiscosrv.html) is a useful reference for persistent identities, discovery and optional self-hosting. Folder synchronization and its conflict semantics are a poor match for a one-off send.
* [WebRTC](https://webrtc.org/getting-started/peer-connections) is already present upstream. Internet signaling, persistent device discovery and TURN infrastructure would still need to be operated and integrated with the CLI.
* [sendme](https://github.com/n0-computer/sendme) demonstrates ticket-based transfers. A long-lived receiver also needs per-device policy, revocation and a way to confirm durable delivery.
* [Iroh 1.7](https://docs.rs/iroh/1.7.0/iroh/) fits the existing Rust workspace. It supplies mutually authenticated QUIC, direct IP paths, path migration, hole punching and encrypted relay transport. We use its public API and leave key exchange and encryption to the library. We disable the optional port mapper. Iroh may use a relay for initial connectivity while negotiating a direct path. The UI must report the actual selected path, including transitions.

## Privacy boundaries

Public discovery and relay operators can observe connection metadata, including addresses, identifiers, timing and byte counts. A relay cannot read the QUIC application stream. Both endpoints must be online. Private deployments should use one explicitly configured HTTPS relay at both ends and avoid the public lookup service. LAN-only operation must not publish to Internet discovery.

Invitations are short-lived bearer credentials. Exchange privately and verify the device identity. Auto-receive is a separate explicit choice. Store identity and peer policy in a private application directory, never inside the receiver's inbox. A sender cannot choose a destination path, and a receipt follows integrity verification and publication. A compromised trusted device can send unwanted files. Never automatically execute or open received content.

## IPv6 and network changes

The dual-stack endpoint reuses separate UDP ports across restarts and falls back to an ephemeral port on conflict. Android forwards debounced connectivity and resume events to Iroh. Each handover cancels stale presence checks before the next round, while preserving the active endpoint, ongoing transfers and device keys.

A paired ping can request up to four current IPv6 global unicast sockets. These hints travel inside the authenticated control stream and stay in the private peer store. The cache preserves IPv4 and relay entries. It can also learn a selected direct IPv6 path from an older peer. Empty or invalid updates cannot erase usable addresses. A hint never grants access, and an IP address alone cannot authorize a file. Older peers can ignore the optional ping fields.

Automatic mode uses Iroh's path selection. It can choose IPv6 when both paths are competitive and keep a faster IPv4 path. Only a selected IP path ends the pre-payload wait. Hash and resume work count toward the 2.5 second budget, or 6 seconds for batches of at least 4 MiB. A verified duplicate needs no payload wait. A forced relay skips that wait too. The strict IPv6 sender binds a single IPv6 socket with no lookup or relay. It never enables incoming uploads.

## Upstream maintenance

Keep the upstream Git remote fetch-only in development. Keep the original package names, license, LocalSend protocol and existing Rust/Flutter bridge. Keep the remote engine, UI and documentation in dedicated paths. Review upstream changes to trust, storage, discovery, packaging and lifecycle before updating the baseline. Submit no RemoteSend-specific changes upstream.
