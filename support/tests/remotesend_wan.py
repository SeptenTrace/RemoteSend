"""Manual, cross-network interoperability probe using a disposable profile.

The receiver must use a separate empty profile with auto-accept, a fresh inbox,
and a one-use invitation. Keep the invitation out of logs and command arguments.
No user files, peer IDs, addresses, or names are included in test output.
"""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path


def main(binary: Path) -> None:
    ticket = os.environ.pop("REMOTESEND_TEST_INVITATION", "").strip()
    if not ticket.startswith("rs1_"):
        sys.exit("A private, short-lived test invitation is required.")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        base = [
            str(binary.resolve(strict=True)),
            "--json",
            "--home",
            str(root / "identity"),
            "--inbox",
            str(root / "inbox"),
            "--name",
            "RemoteSend test runner",
        ]

        def run(*args: str, stdin: str = "") -> dict:
            result = subprocess.run(
                base + list(args),
                input=stdin,
                check=False,
                text=True,
                capture_output=True,
                timeout=95,
            )
            if result.returncode:
                sys.exit(
                    "RemoteSend operation failed. Check receiver state and invitation lifetime."
                )
            data = json.loads(result.stdout)
            if data.get("ok") is not True:
                sys.exit("Missing RemoteSend acknowledgement.")
            return data

        pair = run("pair", "--as", "receiver", stdin=ticket + "\n")
        print("Paired with the test receiver.", flush=True)
        for mode in ("auto", "relay-only"):
            payload = (b"RemoteSend WAN " + mode.encode() + b"\n") * 4096
            path = root / f"remotesend-{mode}.bin"
            path.write_bytes(payload)
            opts = ["--relay-only"] if mode == "relay-only" else []
            receipt = run(*opts, "send", "--to", "receiver", "--", str(path))
            (file,) = receipt["files"]
            route = receipt["route"]
            if (
                receipt["peer"] != pair["id"]
                or file["size"] != len(payload)
                or file["name"] != path.name
                or file["resumed"] != 0
                or route not in ("direct", "relay")
                or (mode == "relay-only" and route != "relay")
            ):
                sys.exit("Unexpected transfer receipt.")
            digest = hashlib.sha256(payload).hexdigest()
            print(
                f"{mode} route={route} bytes={len(payload)} sha256={digest}", flush=True
            )


if __name__ == "__main__":
    main(Path(sys.argv[1]))
