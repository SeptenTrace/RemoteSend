# Development log

## 2026-12-29 · Foundation

* Forked LocalSend main at `0ec50e58`. The fork has an independent installation identity on Android and macOS.
* Confirmed an arm64 Android 14 test device is reachable over USB with the screen locked. This verifies the test harness only.
* Started parallel work on the paired-device transport, durable file delivery, app integration and installation coexistence.

## Release gates

The stable release requires evidence for each applicable item. Unchecked items are open.

- [ ] Authenticated pair, replay rejection, consent and revocation tests
- [ ] Direct and relay-only transfers with matching independent file hashes
- [ ] Interrupted, resumed, duplicate, conflicting, malformed and large inputs
- [ ] Desktop and Android UI, lock-screen and original LocalSend interoperability
- [ ] Real cellular network handoff and reconnect on a SIM-equipped device
- [ ] Cross-platform builds, dependency review, signing and packaged smoke tests
