# RemoteSend

Send an original file from a computer to a phone, even when they are on different networks. Use the familiar nearby sharing flow from [LocalSend](https://github.com/localsend/localsend), or pair once and tell an agent which device should receive a file.

**0.1.2 preview** · [中文指南](docs/remotesend/QUICKSTART.zh-CN.md) · [Test results and release gates](docs/remotesend/PROGRESS.md) · [Build instructions](docs/remotesend/BUILD.md) · [Self-host a relay](docs/remotesend/RELAY.md)

The preview targets macOS and Android first. It runs alongside LocalSend. The apps use separate IDs, preferences, keys and listening ports. Nearby sharing remains available with Internet features off. Use **Receive** and **Send** for LocalSend-compatible LAN sharing. Use **Remote** for paired transfers on any reachable network.

## Send from the command line

Build the CLI with the repository's Rust toolchain. The binary is `target/release/remotesend` (`.exe` on Windows). Add its directory to your PATH.

```sh
cargo build --locked --release -p remotesend
remotesend --name "Home Mac" invite
```

1. Open **Remote** on the receiving phone, set the device name to **Phone**, and enable remote transfers.
2. Paste the invitation into **Paste invitation** on the phone. Keep the terminal open until it confirms pairing. The private code expires after five minutes and works once. Verify device IDs before enabling unattended delivery.
3. For unattended transfers, turn on **Auto-accept from this device** on the phone for **Home Mac**. This permission is directional and allows any file type. Other paired senders still need confirmation.
4. Leave remote transfers enabled on the phone. On the computer, run the following.

```sh
remotesend --json devices
remotesend --json probe --to Phone
remotesend --json send --to Phone -- "./original.jpg" "./video with spaces.mp4"
```

A successful send returns the paired public ID, selected route, bytes sent, average speed and a verified receipt per file. Use the full ID for automation. If two paired devices share a name, select one by ID. Read newline-delimited JSON on stdout and check the exit status. An interrupted send can be retried with the same inputs. Verified bytes are reused, completed files are skipped if unchanged, and conflicting files get new names.

With 0.1.2 on both devices, an auto-accepted upload can reconnect twice after network loss. It keeps completed receipts and resumes the first unfinished file. Manual approval remains valid for a single attempt. Older receivers still support explicit retries.

For large files, add `--require-direct-start` to `send` or set `require_direct_start` in the [Codex tool](integrations/mcp/README.md). This permits relay-assisted setup and waits for a direct path before writing new content on each connection. A later network change can still move the connection to a relay. Use `--relay off` for a fully direct session without relay assistance.

On macOS, the desktop can [use an existing CLI identity](docs/remotesend/CLI.md#share-a-mac-profile) and serve the CLI and Codex while it receives. Separate identities remain the default until you select the folder. A CLI profile has one owner at a time. To receive on a computer, pair its receiving profile and enable auto-accept for the chosen peer, then keep `remotesend --json receive` running. Without that permission the headless receiver rejects the transfer. `devices` and `send` will never enable incoming file delivery. See [CLI operations and limits](docs/remotesend/CLI.md).

## Give an agent a restricted outbox

The [optional Codex MCP adapter](integrations/mcp/README.md) on macOS and Linux exposes `remotesend_devices`, `remotesend_probe` and `remotesend_send`. Configure one outbox and an explicit allowlist of paired public IDs. The tool accepts relative paths, refuses links and identity files, and never grants receive permission. Keep the sender binary and its profile outside the outbox.

## What leaves your device

Both devices must be online. [Iroh](https://docs.rs/iroh/1.7.0/iroh/) handles authenticated QUIC, direct paths, NAT traversal and encrypted relay fallback. No file is staged in a cloud account. A connection may initially use a relay while a direct path is negotiated. Use `initial_path`, `payload_path` and `path` to compare connection setup, first file data and completion. A snapshot cannot account for every packet. For a strict direct test, run `remotesend --json probe --to Phone --ipv6-only`. This mode cannot use a relay for rendezvous. Try an automatic probe first to refresh a paired device's IPv6 addresses after it changes networks.

The default paired mode uses public discovery and relays. Public infrastructure can observe device identifiers and connection metadata. [Iroh's public relays](https://docs.iroh.computer/add-a-relay) are rate limited and intended for testing. For production deployments, configure a [private HTTPS relay](docs/remotesend/RELAY.md) at both ends. Keep remote mode disabled for LAN-only app use.

Incoming files are data. RemoteSend never opens them automatically. On Android, open **Remote → Inbox** to find private downloads, share a file or save a copy to Downloads. Android may suspend a background app. Force-stopping it ends availability until the next launch. Real mobile-network transitions and device-specific power management still need field testing.

## Upstream

RemoteSend is an independent fork. LocalSend's authors and contributors retain their copyrights. See the [Apache 2.0 license](LICENSE), [upstream documentation](UPSTREAM.md) and [architecture decision](docs/remotesend/DESIGN.md). Historical upstream download, donation and signing instructions refer to LocalSend.
