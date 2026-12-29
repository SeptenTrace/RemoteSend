# RemoteSend for Codex

This optional macOS/Linux stdio server uses the [official Python MCP SDK](https://github.com/modelcontextprotocol/python-sdk). It exposes two tools.

| Tool | Inputs and result |
| --- | --- |
| `remotesend_devices` | No arguments. Returns approved, paired devices with full IDs, labels, online status and routes. |
| `remotesend_send` | Takes `device_id` and `files`, a list of 1–128 distinct relative paths in one outbox. Returns the route, speed, transferred bytes and verified file receipts including BLAKE3 and resumed bytes. |

Both tools report `route` as `direct`, `relay` or `unknown`. A supporting CLI also supplies an optional `path` label of `ipv6`, `ipv4`, `relay` or `unknown`. Older CLIs omit `path`, so a direct connection alone leaves the IP family unspecified. The device probe and the transfer can take different paths. Use the send receipt for the actual delivery. The adapter filters out network addresses, relay URLs and credentials from transport metadata.

Pairing, trust changes, file browsing, shell commands and receiving are unavailable through this adapter. Use the **CLI built from the same release**. Its `devices` and `send` modes disable incoming sessions. Older preview binaries could accept uploads during those operations.

## Set up

Use Python 3.11+ and a trusted checkout. From the repository root, install into a virtual environment and create a dedicated outbox. Skip the build if you have the matching binary.

```sh
cargo build --locked --release -p remotesend
VENV="$HOME/.venvs/remotesend-mcp"
python3 -m venv "$VENV"
"$VENV/bin/python" -m pip install -r integrations/mcp/requirements.txt
mkdir -m 700 "$HOME/RemoteSend-Outbox"
```

Use an existing CLI profile, or pair once in a private terminal. On the receiving device, create an invitation and choose whether to allow unattended deliveries from this sender. Paste the invitation into the first command's standard input. Keep it out of chat and shell history.

```sh
PROFILE="$HOME/.config/RemoteSend-CLI"
./target/release/remotesend --home "$PROFILE" pair --as phone
./target/release/remotesend --home "$PROFILE" --json devices
```

Confirm the receiver's full ID on that device. For a [private relay](../../docs/remotesend/RELAY.md), use the same `--relay https://your.host/` during pairing and in the server arguments. The default `auto` uses public Iroh infrastructure. Set `off` for direct paths only.

## Configure Codex

Add an entry to your [Codex MCP configuration](https://developers.openai.com/codex/mcp/). Replace every example path with an absolute path and the placeholder with the verified 64-character lowercase hexadecimal ID. Repeat the `--allow-device` argument for each additional trusted ID.

```toml
[mcp_servers.remotesend]
command = "/Users/me/.venvs/remotesend-mcp/bin/python"
args = [
  "-IB", "/Users/me/RemoteSend/integrations/mcp/server.py",
  "--cli", "/Users/me/RemoteSend/target/release/remotesend",
  "--home", "/Users/me/.config/RemoteSend-CLI",
  "--outbox", "/Users/me/RemoteSend-Outbox",
  "--relay", "auto",
  "--allow-device", "REPLACE_WITH_VERIFIED_DEVICE_ID",
]
tool_timeout_sec = 3600
```

Restart the MCP server after changing the policy. Place a test file at `RemoteSend-Outbox/exports/photo.png` and ask Codex to list approved devices, then send `exports/photo.png` to the verified ID. Check the receipt. The receiving app must be running and reachable. If interrupted, retry the same files to resume.

## Security and operation

* The CLI probes paired peers before a send. The adapter returns only allowlisted peers and checks exact ID membership. Treat device and file names as untrusted data. Keep other processes using this same profile stopped while the adapter is active.
* Only put files intended for delivery in the outbox. The adapter rejects absolute paths, parent traversal, hidden entries, symlinks, existing hard links, special files and common identity filenames. It cannot recognize secrets renamed to ordinary files. Keep the profile, server and CLI outside the outbox. These restrictions apply to the MCP tools. Granting an agent separate shell or filesystem access gives it independent capabilities.
* The adapter holds a directory descriptor and stages each opened file under a private temporary name in the profile. Same-volume hard links avoid a full copy. Other volumes require space for a temporary copy. Finish writing files before sending. A forced process kill can leave `.mcp-*` directories in the profile. Inspect leftovers with the adapter stopped before removing them.
* Calls are serialized. Device probes time out after 90 seconds and the CLI send after 12 hours. Raise the host's tool timeout as needed. The adapter never changes MCP host approval settings.

## Tests

From `integrations/mcp`, run `"$VENV/bin/python" -B -m unittest -v`. Set `REMOTESEND_TEST_CLI` to the absolute binary path to include two direct QUIC tests through the actual stdio protocol. They use temporary profiles, synthetic files and local interfaces with public relays off.

The interruption test applies a 768 KiB file-size limit only to a temporary receiver process. Once the OS stops it mid-batch, the test cancels the MCP request, checks staging cleanup and restarts the receiver with its original identity. It verifies the exact resume offset, BLAKE3 receipts, final bytes, a zero-byte repeat send and rejection of a second paired device outside the allowlist.
