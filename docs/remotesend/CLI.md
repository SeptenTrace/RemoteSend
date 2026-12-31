# CLI and agent integration

The executable is `remotesend`. Global options work before or after the subcommand. Pass file paths after `--` and use an argument array in scripts. Keep device names and filenames out of shell source. The default profile is the OS configuration directory plus `RemoteSend-CLI`. Use a private `--home` per identity. The default inbox is the system Downloads directory plus `RemoteSend`, with a fallback inside the profile when Downloads is unavailable.

## Pair privately

On the device creating an invitation, run `remotesend --name Laptop invite`. Add `--qr` for terminal rendering. A QR code contains the same private information as the text. The current app can display a QR and accept pasted text. Use a trusted channel. Do not put the ticket in public issue reports or logs. A new invitation supersedes the previous one in the running endpoint.

On the other device, run `remotesend --json --name Desktop pair --as Laptop` and supply the code on stdin. Each device keeps its own name for its peer. Use `remotesend --json identity` and compare the public keys with the paired device records. Protect the profile and its backups. Losing the key requires re-pairing. LocalSend favorites do not grant Internet access.

| Command | Behavior |
| --- | --- |
| `devices` | Probe known peers. Each record includes ID, name, local receive policy, online state and route. |
| `probe --to ID [--wait 6] [--ipv6-only]` | Probe one paired receiver without announcing or sending files. The reply includes `initial_path`, `path`, `route` and `elapsed_ms`. |
| `send --to ID [--ipv6-only] [--require-direct-start] -- one two` | Wait for verified receipts. Requires a paired ID or unique exact peer name. |
| `trust ID --auto-accept true` | Give this peer permission to deliver arbitrary files to this receiver. Use `false` to revoke unattended access. |
| `receive` | Run a headless receiver until interrupted. `--once` exits after one successful batch. |
| `invite --auto-accept --receive` | Pair, grant unattended delivery to the pairing peer and leave the receiver running. Use only for a private, verified invitation. |
| `forget ID` | Remove the peer from this profile. Revoke on both sides if access is no longer wanted. |

## Share a Mac profile

When idle, turn off remote transfers in the Mac app. Select **Use existing RemoteSend-CLI folder**, grant access to the exact existing private directory (normally `~/Library/Application Support/RemoteSend-CLI`, mode 0700), match the CLI relay setting and enable remote transfers. Check **Verify device IDs** against `remotesend --json identity`. The app remembers a security-scoped folder bookmark. The old desktop profile stays in place. The selected profile's receive grants now apply to the desktop inbox. To switch back, turn off remote transfers when idle, select **Restore desktop profile**, and re-enable. Changes stay with the profile that made them.

The desktop holds the exclusive profile lock and runs one monitored endpoint. Matching CLI builds use a same-UID Unix socket inside that private directory for `identity`, `devices`, `probe` and `send`. Files are staged under temporary `.sender-*` directories using hard links or copies. A forced kill may leave staging behind. Inspect only when idle. A long custom path can exceed the macOS Unix socket path limit. No network control port is exposed. After a request is submitted, a socket failure is never retried by starting a new sender.

Pairing, trust, cancellation and receiving remain desktop operations while shared. Standalone commands requiring exclusive access, including `--ipv6-only` and `--relay-only`, fail while the desktop owns the profile. Mismatched relay policies fail closed. The direct-start gate works over IPC. When the desktop releases the profile the CLI can operate standalone again. A separate headless CLI receiver still requires exclusive access. The app monitors online state while remote mode is enabled. CLI `devices` returns a point-in-time probe. A failed probe does not erase pairing.

## Check a direct path

Start with automatic routing. This permits a relay to introduce the endpoints while they negotiate direct UDP. The probe checks the paired receiver's response, and newer receivers can refresh their IPv6 addresses in that authenticated exchange.

```sh
remotesend --json probe --to Phone --wait 6
remotesend --json probe --to Phone --ipv6-only
remotesend --json send --to Phone --ipv6-only -- ./photo.png
```

`--wait` accepts 1–8 seconds, default 6. It gives an established relay connection extra time to switch to a selected direct path. A working direct path can return immediately. The initial handshake has a separate timeout of up to 18 seconds. The total includes the authenticated ping. If a direct connection completes the handshake but stalls for two seconds on its ping, the CLI retries just that ping on a fresh connection within the original ten-second control budget. The `attempts` field counts these probes. An explicit denial ends the request immediately. A probe neither requests consent nor uploads a test file.

`--ipv6-only` disables IPv4, Internet discovery and relay transport for that sender process. It cannot be combined with a forced or custom relay. It requires a usable saved IPv6 address and a reachable receiver. A failed strict probe can reflect stale hints or a firewall even when automatic routing can establish direct IPv6 with relay coordination. Normal sends retain IPv4 and relay fallback.

## Large files

```sh
remotesend --json send --to Phone --require-direct-start -- ./movie.mp4
```

This optional gate allows the relay to help discover a direct route. On each connection, the sender waits up to eight seconds for a selected IP path, counting hashing and resume negotiation against that wait. It checks again at the first payload write. If the path is still relayed or unknown, the CLI exits with `ok=false` and `code=direct_required`. No automatic downgrade follows. Approval, metadata, completed earlier files or earlier attempts may already have occurred. Fully verified duplicates need no gate. A subsequent migration can still carry data over a relay. Use `--relay off` to exclude relay transport and public discovery throughout.

After an approved connection times out or resets, the sender can reconnect at most twice, with one- and two-second backoffs. QUIC loss detection and handshakes take additional time. The receiver must advertise support and still allow unattended delivery. A manual decision, a legacy peer, a denial, an explicit cancellation, a changed source or a failed verification never authorizes an automatic retry. Reconnects retain all path restrictions. An explicit repeat command is still available after a failure.

## Structured sends

```python
import json
import subprocess

def deliver(device_id, paths):
    result = subprocess.run(
        ["remotesend", "--json", "send", "--to", device_id, "--", *paths],
        capture_output=True, text=True, check=False,
    )
    if not result.stdout:
        raise RuntimeError("Sender did not produce a receipt")
    receipt = json.loads(result.stdout)
    if result.returncode or not receipt["ok"] or receipt["peer"] != device_id:
        raise RuntimeError(receipt.get("error", "Unexpected receiver"))
    return receipt["files"]
```

With `--json`, stdout contains one JSON object per event. `invite` and `receive` emit multiple events. A send emits a terminal object. Check the process result and `ok` before reporting completion. Failure returns a nonzero status and an error string. Exit 2 indicates invalid arguments. An interrupted process may have no final JSON. Do not infer delivery from online state alone.

| Field | Meaning |
| --- | --- |
| `peer`, `route` | Authenticated public ID and route at completion. The route is `direct`, `relay` or `unknown`. |
| `initial_path`, `path` | Selected path at connection setup and final observation. Each is `ipv6`, `ipv4`, `relay` or `unknown`. |
| `payload_path` | Selected path immediately before the first new file data. Null when no payload is needed, including a fully resumed batch. |
| `attempts`, `elapsed_ms` | Upload attempts including reconnects (1–3), and wall time for the send in milliseconds. Busy responses do not start a new attempt. |
| `path_changes` | Observed transitions between known selected paths. Sampling can miss short changes. |
| `bytes_sent` | Sum of `size - resumed` over verified file receipts. Already confirmed files retain their original receipts on reconnect. |
| `payload_bytes_written`, `bytes_per_second` | File bytes accepted by the local transport across all attempts and their mean rate over the entire operation. Excludes framing and transport overhead. Use network metering for billed usage. |
| `files[].name` | Published filename, including collision suffix if any. |
| `files[].size`, `files[].resumed` | Total file length and previously verified bytes. A complete retry may send zero new bytes. |
| `files[].blake3` | Content digest checked by both ends. This detects corruption, not malicious content. |

Receiver activity exposes the verified offset in `resumed` and the current `attempt`. Completed rows include `batch_complete`. A receiver using `--once` waits for an entire successful batch even if an earlier batch published some files before failing. The receiver publishes completed files individually. If a batch stops midway, earlier files remain. Resend the same files to the same identity to reuse the verified prefix. A declined request is final. A busy response after a dropped connection triggers bounded retries. The CLI accepts up to 1,024 regular files and 16 TiB per batch subject to storage and platform limits. Directories, unsafe names and source symlinks are rejected. No recompression is performed.

## Configuration

| Option | Environment variable | Purpose |
| --- | --- | --- |
| `--home` | `REMOTESEND_HOME` | Private directory containing the device key, peer grants, lock and UDP ports. |
| `--inbox` | `REMOTESEND_INBOX` | A local directory for received files. Keep credentials outside it. |
| `--name` | `REMOTESEND_NAME` | Local display name shared at pairing. |
| `--relay` | `REMOTESEND_RELAY` | `auto` for public discovery and relays, `off` for direct only, or an HTTPS relay origin shared by both peers. |
| `--relay-only` | — | Diagnostic mode that disables direct IP paths. Requires a relay. |

Avoid storing personal data in the device display name. A relay learns connection metadata and cannot decrypt application payloads. A private relay affects availability, so monitor it separately. Manual configuration details are in the [relay guide](RELAY.md).
