# RemoteSend development log

**0.1.0 preview · 2026-12-29.** The scope below records what each test actually covered. A successful build alone does not establish device compatibility.

## Implementation

| Area | Current state |
| --- | --- |
| Baseline | Forked LocalSend `0ec50e58`. Kept the Flutter app, LocalSend v2 and Rust workspace. New install identity `io.github.septentrace.remotesend`. |
| Nearby sharing | Advertise TCP 53319, keep multicast discovery on 53317 and probe both ports. Rejoin after interface changes. Manual targets can include a port, recent devices retain the expected fingerprint. |
| Paired mode | Persistent device keys, renewable online probes, five-minute single-use invitations, separate auto-accept per receiver and peer, cancellation and revocation. Direct QUIC and encrypted relay with public, custom HTTPS and direct-only modes. |
| File delivery | Bounded streaming, per-file BLAKE3 verification, persisted partials and receipts, verified prefix recovery, no overwrite and no automatic opening. Receiver enforces the declared count, size and first filename shown at consent. |
| App | Remote devices, invite and paste, manual approval, active route, progress, speed and searchable offline inbox. Android foreground service and streaming export to Downloads. |
| Automation | JSON CLI and black-box tests. Ordinary sender commands cannot receive uploads. Release, packaging and upstream publishing workflows are separated. |

## Verification

| Test | Evidence |
| --- | --- |
| Internet, separate networks | [Hosted Linux runner to a locked Android 14 phone](https://github.com/SeptenTrace/RemoteSend/actions/runs/52541162684). The native test receiver observed relay followed by direct on an 81,920-byte payload. A second forced-relay delivery was 106,496 bytes. Both independent SHA-256 values matched. The phone used Wi-Fi and no SIM. Temporary receiver and test invitation retired. |
| LAN, Mac and Android native endpoints | Four files including a PNG, Unicode filename, empty file and binary, 16,394,927 bytes total. Independent SHA-256 matched. Reverse direction compared equal for 16,384,000 bytes. The phone was asleep during receiving. |
| Interrupted transfer | 1 GiB of random data resumed at 71,303,168 bytes with a matching SHA-256. After adding bounded busy retries, a 256 MiB test resumed at 21,495,808 bytes on the first reissued command, also hash verified. |
| 64-bit offsets | The locked Android native receiver resumed a 4.25 GiB random file at 4,307,550,208 bytes. The retry sent 255,852,544 bytes. Both SHA-256 values were `41292d7e889be8f260c3693a62978543be83055dd575c3611820b3ab4c55e796`. An additional opt-in local stream regression covers this boundary. |
| Consent and recovery | Tests cover replay, expired or cancelled invitations, one-batch manual approval, revocation, changed metadata, duplicate receipt verification, partial corruption, file collisions, unsafe paths, endpoint shutdown and exclusive profile ownership. |
| Self-hosted relay | Iroh 1.7.0 on loopback with a dedicated test CA. Allowlisted IDs paired and transferred 2,097,355 random bytes with exact comparison. An unlisted ID was rejected. Public TLS and systemd operation on a remote host remain unverified. |
| LAN interoperability | A regression client using LocalSend 1.17 protocol messages exercises probe, registration and upload over real mutual TLS. On macOS the original LocalSend and packaged RemoteSend ran concurrently on their separate ports, and the latter observed registration from the former. |
| macOS | An early ad hoc build passed static signature checks but failed library validation. Fixed signing configuration and verified the DMG, mounted-app launch, LAN listener, remote service connection and shutdown. Apple Silicon tested. Intel CLI cross-compiled. |
| Cross-platform CLI | [Linux and Windows x64 runners](https://github.com/SeptenTrace/RemoteSend/actions/runs/52539257214) built and tested the CLI. Archive hashes independently verified. |

## Automated checks

The merged Flutter app passed 211 tests and static analysis. Isolate tests passed 33 with five skips on this host. Rust tests include 183 original-core checks with LAN regressions, authenticated paired endpoints, native bridge lifecycle, the signaling server and a large-stream test. The optional [MCP adapter](../../integrations/mcp/README.md) has a real stdio handshake and two-profile delivery test. The [desktop workflow](https://github.com/SeptenTrace/RemoteSend/actions/runs/52541553534) checks packaged libraries and a live LAN listener on fresh runners.

## Stable release gates

- [x] Real Internet test with two different networks, direct and forced relay, independently checked bytes.
- [x] Paired identity, approval, revocation, interruption, duplicate, malicious filename and large-offset tests.
- [ ] Install and verify the signed Android app with screen off, re-entry, export and unattended delivery.
- [ ] Test Wi-Fi to cellular and back during a large transfer. Check carrier NAT, long idle, device sleep policy and reconnect after the receiving process is killed.
- [ ] Verify packaged Windows, Linux and iOS behavior on the corresponding platforms. Check share extensions, URI handling, accessibility and update paths.
- [ ] Complete independent dependency, transport and signing review. Provision production relay capacity and document its availability and privacy commitments.
- [ ] Test production signing, notarization, installer upgrade and rollback. Keep pre-release signing material outside version control.

See the [build and test guide](BUILD.md), [CLI contract](CLI.md), [architecture](DESIGN.md) and [self-hosted relay guide](RELAY.md).
