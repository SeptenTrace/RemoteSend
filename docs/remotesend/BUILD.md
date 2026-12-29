# Build and verify RemoteSend

Use a clean checkout, Flutter 3.41.9, the Rust toolchain in `rust-toolchain.toml` and the platform build tools for the target. Keep the checked-in lockfiles. The Rust crate `remotesend` builds the agent CLI and the paired transport. The legacy crate `localsend-cli` is a separate upstream program.

## Verify changes

```sh
(cd app && flutter pub get && flutter analyze && flutter test)
(cd packages/localsend_isolates && flutter test)
cargo fmt --package remotesend --check
cargo clippy --locked -p remotesend --all-targets -- -D warnings
cargo test --locked -p remotesend
cargo test --locked -p localsend --features full
cargo test --locked -p rust_lib_localsend_app
cargo test --locked -p server
cargo build --locked --release -p remotesend
python3 support/tests/remotesend_cli.py
python3 -B support/tests/remotesend_recovery.py
```

The default CLI check uses two private profiles and local QUIC. On macOS and Linux the recovery check limits the size of files written by a temporary receiver process, interrupts its second file after 4 MiB plus 7 bytes and restarts that profile. It verifies that one sender process completes all three files in two attempts. Allow time for QUIC loss detection. Run `python3 support/tests/remotesend_cli.py --ipv6-only` on a host with a usable non-loopback IPv6 address. The test reports a skip when none is available. Set `REMOTESEND_TEST_IPV6=1` for the optional strict IPv6 test in the MCP suite. For a large-file test, allow over 8 GiB of free space and run `cargo test --locked -p remotesend --release resumes_above_four_gib -- --ignored`. For a public relay check, explicitly run `python3 support/tests/remotesend_cli.py --relay-only`. The latter transfers three synthetic bytes over the Internet, then checks that the direct-start gate blocks another payload on that relay.

## Build installable previews

From the repository root, set `REMOTESEND_DIST` to an output directory if desired. Packaging defaults to `app/dist`. Each packaging script writes a SHA-256 sidecar. Verify the sidecars from inside the output directory with `shasum -a 256 -c *.sha256`.

* **macOS** requires Xcode and CocoaPods. Run `bash support/scripts/compile_mac_dmg.sh`. The default ad hoc identity has no signing team. Its build omits hardened runtime to load ad hoc frameworks while keeping the app sandbox. Real signing identities retain hardened runtime. Before external distribution, provision Developer ID, sign the nested targets in Xcode, and set `REMOTESEND_SIGN_ID` and `REMOTESEND_NOTARY_PROFILE` for DMG signing and notarization. The packaging script refuses a non-Developer ID app in this mode.
* **macOS CLI** uses `rustup target add aarch64-apple-darwin x86_64-apple-darwin` and `bash support/scripts/compile_mac_cli.sh all`. Use `arm64` or `x64` to build one architecture.
* **Android arm64** requires JDK 17, Android SDK 36, Build Tools 36.0.0, the Flutter-selected NDK and the Rust target `aarch64-linux-android`. Set `ANDROID_HOME`. Configure the ignored `app/android/key.properties` with `storeFile`, `storePassword`, `keyAlias` and `keyPassword`. Keep the keystore outside this checkout. Set `storeFile` to an absolute path. Run `REMOTESEND_ANDROID_TARGETS=android-arm64 bash support/scripts/compile_android_apk.sh`. The script verifies the app ID, rejects debug builds and checks the APK signature. Back up the signing key separately for in-place upgrades.
* **Linux and Windows** use the [desktop preview workflow](../../.github/workflows/remote-desktop.yml). It checks the native FFI response, launches the app on a fresh runner and waits for its LAN listener. The Windows archive is unsigned. The [CLI workflow](../../.github/workflows/remote-cli.yml) builds the binaries independently.
* **iOS** uses `rustup target add aarch64-apple-ios` followed by `(cd app && flutter build ios --release --no-codesign)`. Before archiving, run `python3 -B support/tests/remotesend_ios.py --verify-only device` from the repository root. The [unsigned build workflow](../../.github/workflows/remote-ios.yml) runs the same check. A matching provisioning profile, entitlements and signing identity are necessary for device deployment.

## Reproduce the cross-network check

Use a disposable receiver with a fresh private directory and an empty inbox. Do not reuse a personal profile. Run `remotesend --home /private/test/profile --inbox /private/test/inbox --json invite --auto-accept --receive` and keep the process running. Give the five-minute invitation to the repository's Actions secret `REMOTESEND_TEST_INVITATION` through a private prompt or stdin. Never use a workflow input for the ticket.

Dispatch [the Internet smoke test](../../.github/workflows/remote-wan.yml) on a trusted main branch after the CLI workflow succeeds. It uses the latest successful main Linux CLI artifact, pairs once and sends two deterministic payloads from a hosted runner. It reports route, size and SHA-256. Compare both files on the receiver with `sha256sum remotesend-*.bin` or `shasum -a 256 remotesend-*.bin`. Remove the temporary secret, stop the receiver and retire its disposable identity. This check exercises a separate Internet connection. A carrier transition requires a SIM-equipped device.

## Repeat the screen-off Android check

The production app does not need root or USB. The optional [lab verifier](../../support/tests/remotesend_android.py) uses an authorized rooted Android device in user 0 solely to measure private staging and independently hash the received file. It reads the public peer database to verify the sender has an existing grant. It never reads the phone's private key or changes the grant.

1. Install the APK. Pair the phone to the test CLI and enable auto-accept on the phone for this sender. Verify the full phone ID against the phone's **Remote** page.
2. Use an isolated test profile if possible. Ensure a direct path exists and no other transfer will run during measurement. Leave at least the sample size plus 1 GiB free on both endpoints. Return to the phone's home screen and lock it.
3. Set `SERIAL` to the adb serial and `PHONE_ID` to the verified public ID. Run the small sample first. The second command generates 4.25 GiB of random data and intentionally interrupts after 4 GiB.

```sh
python3 support/tests/remotesend_android.py --serial "$SERIAL" --device "$PHONE_ID"
python3 support/tests/remotesend_android.py --serial "$SERIAL" --device "$PHONE_ID" --mib 4352 --interrupt 4096
```

Only the sender process is interrupted. A retry must report a verified prefix at or above the requested boundary. The test checks the receipt, compares independently computed SHA-256 values and samples the device's sleep state. The unique sample remains in the receiving app's inbox. Use this only on a test device. It does not test cellular connectivity or a full Android Doze cycle.

## Test a simulator build on macOS

Install an iOS runtime in Xcode and use `xcrun simctl list runtimes` to choose its identifier. The example uses iOS 26.5 and an iPhone 17 Pro. Change `--device-type` if the installed runtime requires a different device. The Objective-C build hook runs with a filtered environment. If Xcode lives outside the system default, ensure `xcrun --show-sdk-path --sdk iphoneos` and its `iphonesimulator` equivalent also work without an inherited `DEVELOPER_DIR`. A wrapper on a build-only PATH can select that Xcode for the hook.

Use separate build directories for the simulator and a device when possible. Both use arm64, and switching targets in one checkout can leave a device-only `objective_c.framework` in a simulator bundle. The app can start its LAN listener while file access and the paired receiver fail. The simulator test checks the embedded platform and architecture of the runner, Flutter, app, Objective-C and Rust binaries before boot. Use `--verify-only simulator` for just this check. If the targets are mixed, move the generated `install_code_assets.stamp` files out of the iOS subdirectories of `app/.dart_tool/flutter_build/` (identified by `ios_arm64` in the adjacent `native_assets.json`) and rebuild the intended target.

```sh
rustup target add aarch64-apple-ios-sim x86_64-apple-ios
cargo build --locked --release -p remotesend
(cd app && flutter build ios --simulator --debug)
python3 support/tests/remotesend_ios.py --binary "$PWD/target/release/remotesend" \
  --runtime com.apple.CoreSimulator.SimRuntime.iOS-26-5
```

The [simulator check](../../support/tests/remotesend_ios.py) creates a temporary simulator, installs the app, and seeds an isolated profile paired with a local CLI sender. It uses a separate LAN port so the desktop app can stay open. It verifies startup, online probes, a direct two-file batch, independent SHA-256, restart and duplicate suppression. It removes only the simulator it created. This exercises the Flutter app and native receiver with a pre-existing grant. Pairing UI, share extensions and physical-device suspension require separate tests.
