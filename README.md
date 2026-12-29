# RemoteSend

Send original files to your own devices on Wi-Fi or away from home. RemoteSend builds on [LocalSend](https://github.com/localsend/localsend), keeps its local sharing flow and adds a paired, encrypted Internet transport for the app and an automation-friendly CLI.

**In development.** The first targets are macOS (Apple Silicon) and Android (arm64). See the [development log and release gates](docs/remotesend/PROGRESS.md) before relying on a build.

## Design

* Keep the LocalSend v2 protocol and the Flutter UI for nearby devices. Internet connectivity is opt-in.
* Pair once via a private, single-use invitation. A device is identified by its public key, independently of its name or IP. Unattended receiving is granted separately per peer and direction.
* Use [Iroh](https://docs.rs/iroh/1.7.0/iroh/) for authenticated QUIC, NAT traversal, direct paths and encrypted relay fallback. Both devices must be online. There is no cloud file store or account.
* Stream files to a dedicated inbox, verify bytes before publishing, and resume interrupted transfers. Local automation should get a machine-readable receipt for each file.

## Upstream

RemoteSend is an independent fork. LocalSend's authors and contributors retain their copyrights. See [Apache 2.0](LICENSE), [upstream documentation](UPSTREAM.md) and the [fork design](docs/remotesend/DESIGN.md). Upstream downloads, donation links and release instructions in historical documents refer to LocalSend.
