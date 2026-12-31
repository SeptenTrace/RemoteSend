# Run a private RemoteSend relay

Use this guide to put the same **Iroh 1.7.0** relay in both clients. Direct transfers remain available. If the devices cannot reach one another directly, the relay forwards encrypted packets while both clients are online. It has no file inbox, offline queue or pairing database.

Only the **relay host** needs public reachability. The phone and home computer need no incoming port rules, public IP address or VPN. Use an existing server you administer. Check its bandwidth bill and traffic policy before deployment. Iroh describes the default [public relays](https://docs.iroh.computer/add-a-relay) as a development and testing service.

## 1. Prepare the clients

Collect the **full public device ID** for each profile. In the app, enable Remote devices with the custom relay field set to `off`, then copy the device ID. You can turn remote transfers off and re-enable them with the private URL later. For the CLI, run this once under the account and profile the agent will use.

```sh
remotesend --json identity
```

The desktop app and CLI have separate profiles by default. Allowlist each distinct identity you intend to use. A [shared Mac profile](CLI.md#share-a-mac-profile) needs only one ID. Keep each profile's `identity.key` on that device. A public ID is 64 lowercase hexadecimal characters. Copy it from the device itself and confirm the ID with its owner. Never upload a pairing invitation or private key to the server.

## 2. Get the relay

The example targets a Linux server with systemd, Python 3.11+ and a dedicated DNS name. Use the [upstream v1.7.0 release](https://github.com/n0-computer/iroh/releases/tag/v1.7.0) for the host architecture, matching its published SHA-256 digest, or build the open-source server as an unprivileged user with a current stable Rust toolchain and C build tools.

```sh
cargo install iroh-relay --locked --version '=1.7.0' --features server --bin iroh-relay
iroh-relay --version
```

From the RemoteSend checkout, first run the isolated smoke check. It requires OpenSSL with Ed25519 and `req -addext` support. It starts a temporary relay on loopback only, checks configuration failures and HTTPS `/ping`, then stops it. UDP 7842 must be free locally. This exercises TLS startup without changing system trust or contacting a certificate issuer.

```sh
python3 -B deploy/relay/loopback.py --binary "$(command -v iroh-relay)"
```

## 3. Configure DNS, TLS and access

Point an A record at the relay host. The template listens on IPv4. Publish AAAA only after configuring and testing IPv6 listeners and firewall rules. Use a dedicated DNS name with a publicly trusted certificate covering that exact name. The stock clients use [embedded WebPKI roots](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/src/tls.rs). Serve the leaf and intermediate certificates in PEM order and use the matching unencrypted private key with restricted file permissions.

| Port in this example | Exposure | Purpose |
| --- | --- | --- |
| TCP 443 | Relay host, public | HTTPS probes and long-lived WebSocket relay connections |
| UDP 7842 | Relay host, public | QUIC address discovery to help direct connections |
| TCP 18080 | Loopback only | Auxiliary HTTP listener required by the server |
| TCP 19090 | Loopback only | OpenMetrics endpoint, optional |

The [port defaults](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/src/defaults.rs) differ for HTTP and metrics. Set every bind address explicitly. If UDP is unavailable, HTTPS relaying can still work. Keep the server directly reachable on the configured origin. A conventional HTTP proxy may block WebSocket upgrades, long idle connections or UDP address discovery.

Copy [the template](../../deploy/relay/relay.toml.example) to a private working directory. Set `relay_urls` to the exact public HTTPS origin, including a trailing slash. Replace the empty `access.allowlist` with the collected public IDs, each quoted and separated by commas in a TOML array. Keep the array at the top level, above the first section header. Leave the v3 minimum in place to bind client authentication to the relay origin.

The [Iroh configuration loader](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/src/main.rs) falls back to defaults when the file is missing. Omitting access control permits everyone. Use the supplied [preflight](../../deploy/relay/check.py) and [service](../../deploy/relay/remotesend-relay.service) together. The preflight checks the private profile, permissions and certificate/key pairing. DNS, certificate expiry, trust chain and actual network reachability need separate checks.

The [upstream access modes](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/README.md#access-control) include HTTP authorization and shared tokens. This profile uses public IDs only. RemoteSend rejects credentials and query strings in relay URLs. The allowlist controls relaying. Public probes and QUIC address discovery remain reachable. Peers must still pair and grant receive permission separately.

## 4. Start on the server

On a fresh server, run the following from the checkout. Set the three paths to the prepared files. The installation uses a non-login service account. For upgrades, preserve the previous files and skip account creation.

```sh
CONFIG=/private/path/relay.toml
CERT=/private/path/fullchain.pem
KEY=/private/path/privkey.pem
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin remotesend-relay
sudo install -d -o root -g remotesend-relay -m 0750 /etc/remotesend-relay
sudo install -o root -g remotesend-relay -m 0640 "$CONFIG" /etc/remotesend-relay/relay.toml
sudo install -o root -g remotesend-relay -m 0640 "$CERT" /etc/remotesend-relay/fullchain.pem
sudo install -o root -g remotesend-relay -m 0640 "$KEY" /etc/remotesend-relay/privkey.pem
sudo install -m 0755 "$(command -v iroh-relay)" /usr/local/bin/iroh-relay
sudo install -D -m 0755 deploy/relay/check.py /usr/local/libexec/remotesend-relay-check
sudo install -m 0644 deploy/relay/remotesend-relay.service /etc/systemd/system/
sudo -u remotesend-relay /usr/bin/python3 -I /usr/local/libexec/remotesend-relay-check /etc/remotesend-relay/relay.toml
sudo systemctl daemon-reload
sudo systemctl enable --now remotesend-relay
sudo systemctl status remotesend-relay --no-pager
```

Replace `relay.example.com` with your own host in all commands below. Set the same URL on both devices. In the app, use **Remote devices → Custom relay** during setup. For CLI operations, set `REMOTESEND_RELAY` for each process or pass `--relay`. This setting selects one origin for this profile. In custom mode the RemoteSend engine uses Iroh's minimal preset with that relay and omits public address lookup. Plan for an outage of this host when direct paths are unavailable.

## 5. Verify a transfer

From outside the relay host, check the TLS chain and expect an HTTP 200 response. A successful probe alone cannot establish that a device is authorized.

```sh
export REMOTESEND_RELAY=https://relay.example.com/
curl --fail --silent --show-error --max-time 10 --output /dev/null --write-out '%{http_code}\n' "${REMOTESEND_RELAY}ping"
```

For an end-to-end check, run the next command on a **test receiver** with the same environment variable. This grants the client that redeems the invitation unattended access. Exchange the single-use invitation privately. If the profiles are already paired and authorized, run `remotesend --relay-only receive` instead.

```sh
remotesend --relay-only invite --auto-accept --receive
```

In a separate allowlisted sender profile, set the same relay variable. Run `pair` once, paste the invitation into its standard input and press Return. Use an isolated terminal without session recording. Then send a small, non-sensitive file.

```sh
remotesend --relay-only pair --as relay-test
remotesend --relay-only --json devices
remotesend --relay-only --json send --to relay-test ./test.bin
```

Check the sender's exit code and JSON for `ok: true`, `route: "relay"`, size and BLAKE3 receipt. Compare the original and received files independently with `b3sum` or `shasum -a 256`. Stop the test receiver with Ctrl-C. To revoke unattended delivery after the test, run `remotesend trust <sender-id> --auto-accept false` on the receiver, substituting the sender’s full device ID. For normal use, omit `--relay-only` to restore direct paths and keep the private relay URL on both devices.

## Operations and privacy

* **Permissions.** Remove a retired device from the relay allowlist, restart the service and forget that ID on the remaining clients. Relay removal alone leaves direct pairing intact.
* **Capacity.** The template limits each connection's ingress to 8 MiB/s with a 1 MiB burst. Direct paths bypass the relay. Manage monthly traffic and aggregate egress separately. Iroh 1.7.0 [does not enforce](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/src/server.rs#L571-L585) `accept_conn_limit` or `accept_conn_burst`. Use host-side controls and provider alerts for abuse and cost limits.
* **Metadata.** The [relay can observe](https://docs.iroh.computer/about/faq) addresses, device IDs, timing and traffic volume. File names and bytes travel inside the authenticated end-to-end stream. Limit log retention, avoid debug logs in production and keep management endpoints private.
* **Maintenance.** Monitor certificate expiry and service availability. With `Manual` TLS, reinstall both renewed PEM files, rerun preflight and restart the service. Re-test forced relaying after upgrades. To roll back, restore the saved executable and configuration, rerun preflight and restart. Repeat the same send to resume an interrupted transfer.
* **Troubleshooting.** Check `journalctl -u remotesend-relay` locally. An authorization denial usually means the wrong profile ID was listed. A relay-only timeout with a healthy probe warrants checking both allowlist entries, the exact relay URL, certificate trust, and WebSocket support. Test mobile data separately to evaluate carrier routing and handoff.
