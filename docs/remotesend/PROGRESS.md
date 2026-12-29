# RemoteSend development log

**0.1.1 preview · 2026-12-30.** The scope below records what each test actually covered. A successful build alone does not establish device compatibility.

## IPv6 preview · 0.1.1

* **Upgrade with a stale IPv6 port.** A paired Android 14 device still had two of its original IPv6 addresses, but none of the old IPv6 ports belonged to the running app. Strict IPv6 timed out. Installing build 2 over build 1 preserved pairing and the receive grant. The next automatic probe began on IPv4 and finished on IPv6. An independent process then reached the device using only IPv6. A second in-place install preserved both UDP ports. Linux CI also caught an immediate restart that changed the IPv6 port. The engine now retries a busy port for up to 135 ms of backoff before falling back. A regression holds the socket briefly and then holds it across all retries to cover both outcomes.
* **Locked phone on Wi-Fi.** With IPv4, discovery and relays disabled on the sender, a Mac transferred 67,119,761 bytes in two files to the Android app. Both independent SHA-256 checks matched. The installed MCP adapter separately delivered a 10,897-byte PNG through strict IPv6 while the display was asleep. A second PNG using automatic routing also selected IPv6 without any forced transport flags. The sender reported IPv6 at setup, payload start and completion. The on-device SHA-256 matched.
* **Delivering the update.** The 0.1.0 CLI sent the signed 0.1.1 Android APK to an already paired phone. The receiver acknowledged all 55,590,058 bytes and its BLAKE3 matched an independent hash of the package. The old receipt reported a direct connection without identifying the IP family or phone network.
* **Wi-Fi off after reinstallation.** The same paired key answered an authenticated probe and supplied two updated IPv6 candidates. The 0.1.1 MCP sender delivered a new 10,897-byte PNG with no resumed bytes. Its BLAKE3 matched the receiver's receipt. Connection setup, payload start and completion all reported relay. The owner confirmed Wi-Fi was off. The radio generation was unconfirmed for this run.
* **Direct connectivity remains open.** Two strict IPv6 probes timed out. A separate diagnostic bound only its IPv6 UDP sockets to the Mac's physical interface. Its strict probe also timed out, while automatic routing still reached the receiver over a relay. This does not isolate the cause. No system route or firewall settings were changed.
* **Regression tests.** Android lifecycle tests cover switching networks, background and resume, plugin errors and stopping during a notification. CLI tests exercise direct IPv4 or IPv6, strict IPv6, and a separate public relay-only run. Control-message compatibility, port conflicts, hint validation, cancellation and per-file route history are covered in Rust.

Repeated direct probes on the sleeping handset exposed intermittent missing control replies after successful handshakes. A direct probe can now reconnect once within the control budget. A real QUIC regression withholds the first reply and verifies a second authenticated ping. The retry never reissues a file request. A follow-up on the same phone completed all ten strict IPv6 probes and both automatic probes. The automatic probes selected different IP families. This short run does not establish overnight availability.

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

## Installed-app checks

* **Android 14, arm64.** A locally signed release APK passed the package ID, signer, ABI and 16 KiB ZIP alignment checks. All five arm64 shared libraries had ELF LOAD alignment of at least 16 KiB. An early package advertised plugin-only architectures. The packaging check now rejects that build, and the corrected APK contains only complete arm64 libraries.
* **Screen off.** With the app behind the launcher, Android reported a connected-device foreground service and a sleeping display. A Mac CLI batch of three files (PNG, Unicode document and an empty file), a 256 MiB random file and a forced-relay PNG all matched independent SHA-256 values. The 256 MiB direct sample averaged 22,356,753 payload bytes per second on that run. This does not measure carrier performance.
* **Resume in the signed app.** The locked phone received a 4,563,402,752-byte file. After deliberately stopping the sender beyond 4 GiB, the next command reused 4,298,375,168 bytes and sent only 265,027,584. The phone and Mac both produced the SHA-256 recorded in the 64-bit offset test. The [repeatable verifier](../../support/tests/remotesend_android.py) also passed for 128 MiB with an interruption after 24 MiB.
* **Receiver process loss.** During a separate 128 MiB direct transfer, force-stopping the Android app interrupted the send. The first command returned a connection error. Explicitly relaunching the app via adb while the screen remained locked restored the foreground service. Retrying reused 15,204,352 bytes and sent the remaining 119,013,376 bytes. SHA-256 matched. A subsequent MCP retry sent zero payload bytes. A force-stopped app still requires relaunch.
* **Forced idle.** Both Android idle modes were disabled on this test ROM. During a temporary deep-idle test, the controller reported `IDLE` before and after a direct 32-byte transfer and its independent SHA-256 check. Original settings were restored. This short test does not cover overnight standby or vendor-specific background limits.
* **Internet to the installed app.** [Hosted Linux sender to Android APK](https://github.com/SeptenTrace/RemoteSend/actions/runs/52545650033) delivered 81,920 and 106,496 bytes with the phone locked. Both runs ended on a relay. Both SHA-256 values matched. The temporary peer was unpaired and the one-use secret removed. Only the original Mac sender remained trusted.
* **5G field check.** The phone owner confirmed Wi-Fi was off and the OPPO handset showed 5G. The Mac paired with the installed app and sent a 10,897-byte PNG through the Codex MCP adapter using automatic routing. The receipt reported `relay`, zero resumed bytes and a BLAKE3 digest matching a separate calculation on the source. This verifies a small file on cellular data. Direct cellular routing, screen-off delivery on this handset and handoff during a transfer remain unverified.
* **Upgrade and export.** Installing the corrected APK over the original retained the public key, receive grant, private inbox and automatic service startup on launch. A 256 MiB copy in Downloads matched the source hash. Two exports of the same PNG had distinct names and equal content.
* **Agent.** A configured Codex stdio server listed only the allowlisted phone. MCP calls delivered a 10,897-byte PNG and a 3,871,083-byte 1080p MP4 to the locked app. Both independent SHA-256 checks matched.
* **LocalSend.** The original Mac application discovered the Android RemoteSend instance on its separate port. The full 19-byte test message appeared on the phone. The LAN upload regression separately verifies file bytes over mTLS.
* **Desktop packages.** [Linux and Windows x64 GUI builds](https://github.com/SeptenTrace/RemoteSend/actions/runs/52543553645) both loaded the packaged Rust bridge, launched the app and verified the listener. [CLI builds](https://github.com/SeptenTrace/RemoteSend/actions/runs/52542631688) passed the paired transfer tests. Full desktop interaction still needs user testing.
* **iOS.** Two hosted build attempts could not acquire a macOS runner. Local Xcode builds produced an unsigned arm64 application and a debug simulator build after linking Network, SystemConfiguration and libresolv. Both exported the two RemoteSend FFI entry points. An iOS 26.5 simulator with a pre-paired disposable profile received a 2,097,408-byte file and an empty file over direct QUIC, with matching SHA-256. Launching again and retrying sent zero payload bytes. No physical iPhone, cellular service or production signing was involved.

## Automated checks

The merged Flutter app passed 220 tests and static analysis. Isolate tests passed 33 with five skips on this host. Rust tests include 183 original-core checks with LAN regressions, authenticated paired endpoints, native bridge lifecycle, the signaling server and a large-stream test. The optional [MCP adapter](../../integrations/mcp/README.md) passed 13 checks including real stdio, rejection of an unlisted paired device, cancellation cleanup and interrupted batch recovery. [Earlier Linux CI for the MCP adapter](https://github.com/SeptenTrace/RemoteSend/actions/runs/52549354596). The [desktop workflow](https://github.com/SeptenTrace/RemoteSend/actions/runs/52543553645) checks packaged libraries and a live LAN listener on fresh runners.

## Stable release gates

- [x] Real Internet test with two different networks, direct and forced relay, independently checked bytes.
- [x] Paired identity, approval, revocation, interruption, duplicate, malicious filename and large-offset tests.
- [x] Install and verify the signed Android app with screen off, re-entry, export and unattended delivery.
- [x] Interrupt the receiving process, relaunch the signed app and confirm a retry uses the saved prefix.
- [x] Pair a physical Android phone and deliver a verified file over 5G through the agent adapter.
- [x] Verify a signed Android upgrade, stable IPv6 ports and a strict IPv6-only transfer to a sleeping phone on Wi-Fi.
- [ ] Verify direct IPv6 with the receiving phone confirmed on cellular and Wi-Fi disabled.
- [ ] Test Wi-Fi to cellular and back during a large transfer. Check carrier NAT, overnight idle and multiple Android vendors' sleep policies.
- [ ] Verify packaged Windows, Linux and iOS behavior on the corresponding platforms. Check share extensions, URI handling, accessibility and update paths.
- [ ] Complete independent dependency, transport and signing review. Provision production relay capacity and document its availability and privacy commitments.
- [ ] Rebuild distributable artifacts on clean workers, check for local paths, test production signing, notarization, installer upgrade and rollback. Keep pre-release signing material outside version control.

See the [build and test guide](BUILD.md), [CLI contract](CLI.md), [architecture](DESIGN.md) and [self-hosted relay guide](RELAY.md).
