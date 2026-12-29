"""Opt-in acceptance test for a paired, screen-off Android lab handset.

Requires adb, read-only su access for verification, an already trusted CLI
sender, and a running RemoteSend APK in user 0. Never changes power settings,
unlocks, pairs, or deletes anything on the phone. The unique test file remains
in the app inbox. Run only on a test device with sufficient free disk space.
"""

import argparse
import hashlib
import json
import re
import secrets
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

INBOX = "/data/user/0/io.github.septentrace.remotesend/files/RemoteSend"
MIB = 1 << 20


def verify(options):
    def phone(command, timeout=45):
        return subprocess.check_output(
            ["adb", "-s", options.serial, "shell", command],
            text=True,
            timeout=timeout,
        ).strip()

    def sleeping():
        power = phone("dumpsys power | grep mWakefulness=")
        if not re.search(r"mWakefulness=(Dozing|Asleep)\b", power):
            raise RuntimeError("Keep the test phone asleep for this check.")

    def staged():
        # Use the change in staged bytes as a trigger only. The sender's
        # verified receipt determines the exact resume offset.
        output = phone(
            f"su -c 'if [ -d {INBOX}/.remotesend-v1 ]; then du -sk {INBOX}/.remotesend-v1; else echo 0; fi'"
        )
        return int(output.split()[0]) * 1024

    sleeping()
    if not phone("pidof io.github.septentrace.remotesend"):
        raise RuntimeError("Start RemoteSend and enable paired transfers.")
    profile = json.loads(phone(f"su -c 'cat {INBOX}/../remote/devices.json'"))
    binary = [options.binary, "--json", "--relay", "off"]
    sender = json.loads(subprocess.check_output([*binary, "identity"], timeout=20))
    if not profile["peers"].get(sender["id"], {}).get("auto_accept"):
        raise RuntimeError("The phone must already trust this test sender.")
    peers = json.loads(subprocess.check_output([*binary, "devices"], timeout=90))
    if not any(p["id"] == options.device and p["online"] for p in peers["peers"]):
        raise RuntimeError("No direct path to the requested paired device.")
    with tempfile.TemporaryDirectory() as tmp:
        available = phone(f"su -c 'df -k {INBOX}'").splitlines()[-1].split()
        # Leave a safety margin on both endpoints, especially for the 4 GiB case.
        free = min(int(available[3]) * 1024, shutil.disk_usage(tmp).free)
        if free < (options.mib + 1024) * MIB:
            raise RuntimeError(
                "Need space for the sample and 1 GiB free on both devices."
            )
        path = Path(tmp) / f"remotesend-qa-{secrets.token_hex(8)}.bin"
        digest = hashlib.sha256()
        with path.open("xb") as stream:
            for _ in range(options.mib):
                chunk = secrets.token_bytes(MIB)
                stream.write(chunk)
                digest.update(chunk)
        command = [*binary, "send", "--to", options.device, "--", str(path)]
        if options.interrupt:
            first = staged()
            end = time.monotonic() + options.timeout
            with subprocess.Popen(command, stdout=subprocess.DEVNULL) as process:
                try:
                    while staged() - first < options.interrupt * MIB:
                        if process.poll() is not None or time.monotonic() >= end:
                            raise RuntimeError("Could not interrupt at requested size.")
                        time.sleep(0.5)
                finally:
                    if process.poll() is None:
                        process.terminate()
            sleeping()
        result = json.loads(subprocess.check_output(command, timeout=options.timeout))
        (file,) = result["files"]
        if (
            not result["ok"]
            or result["peer"] != options.device
            or result["route"] != "direct"
            or file["name"] != path.name
            or file["size"] != options.mib * MIB
            or file["resumed"] < options.interrupt * MIB
            or file["resumed"] + result["bytes_sent"] != file["size"]
        ):
            raise RuntimeError("Unexpected transfer receipt.")
        sleeping()
        actual = phone(
            f"su -c 'sha256sum {INBOX}/{path.name}'", timeout=options.timeout
        ).split()[0]
        if digest.hexdigest() != actual:
            raise RuntimeError("Receiver SHA-256 mismatch.")
        sleeping()
        print(json.dumps({**file, "sha256": actual, "route": result["route"]}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True, help="Explicit adb serial")
    parser.add_argument("--device", required=True, help="Full paired phone ID")
    parser.add_argument("--binary", default="remotesend")
    parser.add_argument("--mib", type=int, default=32)
    parser.add_argument(
        "--interrupt", type=int, default=0, help="Stop after MiB written"
    )
    parser.add_argument("--timeout", type=int, default=1200)
    args = parser.parse_args()
    if not re.fullmatch("[0-9a-f]{64}", args.device):
        parser.error("Use the exact lowercase device ID.")
    if not 0 <= args.interrupt < args.mib <= 16384 or args.timeout < 1:
        parser.error("Require 0 <= interrupt < mib <= 16384 and a positive timeout.")
    verify(args)
