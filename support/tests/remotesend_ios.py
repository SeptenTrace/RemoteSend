"""Check an iOS bundle or exercise it with a disposable simulator profile.

With --runtime, create and remove only the test's own simulator. Both CLI
profiles use direct transport. No phone, signing team or relay required.
"""

import argparse
import asyncio
import json
import plistlib
import re
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from remotesend_cli import Profile, check, event, online, verify_delivery

APP = "io.github.septentrace.remotesend"


def check_bundle(app, target):
    check(
        plistlib.loads((app / "Info.plist").read_bytes())["CFBundleIdentifier"] == APP,
        "Unexpected app ID",
    )
    # Both targets use arm64. Flutter may reuse a device framework when
    # switching targets, which only fails once Dart calls the native library.
    expected = "IOS" if target == "device" else "IOSSIMULATOR"
    runner_archs = set()
    for name in ("Runner", "App", "Flutter", "objective_c", "rust_lib_localsend_app"):
        binary = (
            app / name
            if name == "Runner"
            else app / "Frameworks" / f"{name}.framework" / name
        )
        archs = set(
            subprocess.check_output(
                ["xcrun", "lipo", "-archs", binary], text=True
            ).split()
        )
        info = subprocess.check_output(
            ["xcrun", "vtool", "-show-build", binary], text=True
        )
        platforms = re.findall(r"^\s*platform\s+(\S+)", info, re.MULTILINE)
        check(
            bool(archs) and platforms == [expected] * len(archs),
            f"{name} must target {expected} in every slice. Rebuild with fresh iOS native assets.",
        )
        if name == "Runner":
            runner_archs = archs
        check(runner_archs <= archs, f"{name} is missing a Runner architecture")


def simctl(*args, check_exit=True):
    result = subprocess.run(
        ["xcrun", "simctl", *args],
        check=False,
        capture_output=True,
        text=True,
        timeout=180,
    )
    if check_exit and result.returncode:
        raise RuntimeError(f"simctl {args[0]} failed: {result.stderr.strip()}")
    return result.stdout.strip()


def launch(udid):
    # SpringBoard may still be registering the application after bootstatus.
    for attempt in range(6):
        try:
            simctl("launch", udid, APP)
            return
        except RuntimeError:
            if attempt == 5:
                raise
            time.sleep(2)


@contextmanager
def simulator(args):
    udid = simctl("create", "RemoteSend QA", args.device_type, args.runtime)
    check(re.fullmatch(r"[A-Fa-f0-9-]{36}", udid), "Unexpected simulator ID")
    try:
        simctl("bootstatus", udid, "-b")
        simctl("install", udid, args.app)
        container = Path(simctl("get_app_container", udid, APP, "data"))
        check(
            udid in container.parts and container.is_dir(),
            "Expected the new simulator's application container",
        )
        launch(udid)
        prefs = container / "Library" / "Preferences" / f"{APP}.plist"
        for _ in range(60):
            if prefs.is_file() and "flutter.ls_alias" in plistlib.loads(
                prefs.read_bytes()
            ):
                break
            time.sleep(0.5)
        else:
            raise TimeoutError("First launch did not initialize Flutter preferences")
        simctl("terminate", udid, APP)
        simctl("shutdown", udid)
        yield udid, container
    finally:
        try:
            simctl("shutdown", udid, check_exit=False)
        finally:
            simctl("delete", udid)


async def prepare(root, args):
    sender = await Profile.create(root, "Mac", args)
    receiver = await Profile.create(root, "Simulator", args)
    async with receiver.process("invite", "--auto-accept") as invitation:
        code = event(await invitation.stdout.readline())
        result = await sender.run("pair", "--as", "手机", ticket=code["ticket"])
        check(result["id"] == receiver.id, "Unexpected receiver")
        paired = event(await invitation.stdout.readline())
        check(paired["event"] == "paired", "Pairing failed")
        check(await invitation.wait() == 0, "Invitation did not exit cleanly")
    return sender, receiver


async def smoke(root, args, udid, container):
    sender, receiver = await asyncio.wait_for(prepare(root, args), 60)
    # Provision an isolated fixture while the simulator is powered down.
    # The app must load it through its normal Flutter preferences and FFI.
    library = container / "Library"
    profile = library / "Application Support" / "remote"
    profile.parent.mkdir(parents=True, exist_ok=True)
    check(not profile.exists(), "Expected a fresh install")
    shutil.copytree(root / "Simulator" / "profile", profile)
    receiver.inbox = container / "Documents" / "RemoteSend"
    prefs = library / "Preferences" / f"{APP}.plist"
    prefs.parent.mkdir(parents=True, exist_ok=True)
    settings = plistlib.loads(prefs.read_bytes()) if prefs.exists() else {}
    # A simulator shares TCP ports with the Mac desktop app.
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    settings.update(
        {
            "flutter.ls_port": port,
            "flutter.rs_remote_enabled": True,
            "flutter.rs_remote_relay": "off",
        }
    )
    prefs.write_bytes(plistlib.dumps(settings, fmt=plistlib.FMT_BINARY))
    first, second = root / "原片 01.bin", root / "empty"
    first.write_bytes(bytes(range(256)) * 8193)
    second.touch()
    simctl("bootstatus", udid, "-b")
    for retry in (False, True):
        launch(udid)
        for _ in range(120):
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=1):
                    break
            except OSError:
                await asyncio.sleep(0.5)
        else:
            raise TimeoutError("Simulator app did not start its LAN listener")
        await asyncio.wait_for(online(sender, receiver), 60)
        await asyncio.wait_for(
            verify_delivery(sender, receiver, [first, second], retry=retry), 120
        )
        simctl("terminate", udid, APP)
    print(json.dumps({"ok": True, "bytes": first.stat().st_size, "retry_bytes": 0}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path)
    parser.add_argument("--binary", default="remotesend")
    parser.add_argument(
        "--device-type", default="com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--verify-only",
        choices=("device", "simulator"),
        help="Check the app and its embedded frameworks without booting a simulator",
    )
    mode.add_argument(
        "--runtime",
        help="iOS runtime ID from xcrun simctl list runtimes",
    )
    args = parser.parse_args()
    args.relay_only, args.relay = False, "off"
    target = args.verify_only or "simulator"
    if args.app is None:
        output = "iphoneos" if target == "device" else "iphonesimulator"
        args.app = Path("app/build/ios") / output / "Runner.app"
    args.app = args.app.resolve(strict=True)
    check_bundle(args.app, target)
    if args.verify_only:
        print(json.dumps({"ok": True, "target": target}))
        raise SystemExit(0)
    with tempfile.TemporaryDirectory() as temp, simulator(args) as device:
        asyncio.run(smoke(Path(temp), args, *device))
