#!/usr/bin/env python3
"""Exercise automatic batch recovery on Linux or macOS with Python 3.9+.

    python3 -B support/tests/remotesend_recovery.py --binary target/debug/remotesend

Both endpoints use disposable profiles on this host with public discovery and
relays disabled. As in remotesend_cli.py, a non-loopback interface is required.
"""

import argparse
import asyncio
import hashlib
import os
import signal
import sys
import tempfile
from pathlib import Path

from remotesend_cli import Failure, Profile, check, event, receive_event

# Interrupt seven bytes into a new block to exercise non-aligned prefix checks.
LIMIT = 4 * 1024 * 1024 + 7
# exec keeps the PID and applies the limit only to the first temporary receiver.
LIMIT_RECEIVER = """
import os, resource, signal, sys
limit = int(sys.argv[1])
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
signal.signal(signal.SIGXFSZ, signal.SIG_DFL)
os.execv(sys.argv[2], sys.argv[2:])
"""

# Fixed BLAKE3 vectors computed separately from the CLI. Also compare SHA-256
# of the received files with the source data using the Python standard library.
FILES = (
    ("first.txt", b"abc", "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"),
    (
        "interrupted.bin",
        bytes(range(251)) * 24577 + b"EOF",
        "278434b7f94f7e74251164eb1069d0081e174a6ee06c5ef58c9eb9b7ef55aedf",
    ),
    ("last.txt", b"all done\n", "f6484a09a82997a55060829f123c325e503ffde1ad45de1a35ab3127c675051c"),
)


def verify(result, receiver, first):
    check(result["peer"] == receiver.id, "Wrong receiver")
    receiver.check_path(result)
    check(result["payload_path"] in receiver.paths, "Expected direct payload")
    check(result["attempts"] == 2, "Expected one automatic reconnect")
    receipts = result["files"]
    check(len(receipts) == len(FILES), "Missing or duplicate receipt")
    total = 0
    for (name, data, digest), row, offset in zip(FILES, receipts, (0, LIMIT, 0)):
        check(row["name"] == name and row["size"] == len(data), "Wrong receipt name or size")
        check(row["blake3"] == digest, "Incorrect BLAKE3 receipt")
        check(row["resumed"] == offset, "Incorrect resume offset")
        dest = receiver.inbox / name
        check(dest.is_file() and not dest.is_symlink(), "Missing published file")
        check(hashlib.sha256(dest.read_bytes()).digest() == hashlib.sha256(data).digest(), "Wrong file bytes")
        total += len(data)
    check(result["bytes_sent"] == total - LIMIT, "Wrong net byte count")
    check(result["payload_bytes_written"] >= total, "Lost bytes from the interrupted connection")
    saved = (receiver.inbox / FILES[0][0]).stat()
    check(os.path.samestat(first, saved) and first.st_mtime_ns == saved.st_mtime_ns, "First file replaced")
    entries = {p.name for p in receiver.inbox.iterdir() if p.name != ".remotesend-v1"}
    check(entries == {name for name, _, _ in FILES}, "Unexpected inbox entries")
    check(not any((receiver.inbox / ".remotesend-v1").glob("*.part")), "Partial left after completion")


async def recovery(root, binary):
    args = argparse.Namespace(binary=binary, relay="off", relay_only=False)
    sender = await Profile.create(root, "Sender", args)
    receiver = await Profile.create(root, "Receiver", args)
    limited = Profile(root, "Receiver", args)
    limited.base[:0] = [sys.executable, "-IB", "-c", LIMIT_RECEIVER, str(LIMIT)]
    paths = []
    for name, data, _ in FILES:
        paths.append(root / name)
        paths[-1].write_bytes(data)

    async with limited.process("invite", "--auto-accept", "--receive") as initial:
        invitation = event(await initial.stdout.readline())
        check(invitation["id"] == receiver.id, "Unexpected initial receiver")
        paired = await sender.run("pair", ticket=invitation["ticket"])
        check(paired["id"] == receiver.id, "Wrong paired peer")
        check(event(await initial.stdout.readline())["event"] == "paired", "Pairing did not finish")
        await receive_event(initial, receiver)

        # Exactly one invocation. Restart only the receiver, while this sender
        # is still waiting for the interrupted file's receipt.
        async with sender.process(
            "send", "--require-direct-start", "--to", receiver.id, "--", *paths
        ) as sending:
            status = await asyncio.wait_for(initial.wait(), timeout=30)
            check(status == -signal.SIGXFSZ, "Receiver did not hit its private file limit")
            check(sending.returncode is None, "Sender exited before recovery")
            first = (receiver.inbox / paths[0].name).stat()
            parts = list((receiver.inbox / ".remotesend-v1").glob("*.part"))
            check(len(parts) == 1 and parts[0].stat().st_size == LIMIT, "Unexpected interrupted prefix")
            check(
                not any((receiver.inbox / path.name).exists() for path in paths[1:]), "Premature publication"
            )
            async with receiver.process("receive") as restarted:
                rows = await receive_event(restarted, receiver)
                stdout, _ = await sending.communicate()
                check(sending.returncode == 0, "Automatic recovery failed")
                check(len(stdout.splitlines()) == 1, "Expected a single terminal receipt")
                verify(event(stdout), receiver, first)
                while not any(r["state"] == "complete" for r in rows):
                    rows = await receive_event(restarted, receiver)
                check(len(rows) == 2, "Retried a previously acknowledged file")
                check(all(r["attempt"] == 2 for r in rows), "Receiver did not record the reconnect")
                offsets = {r["name"]: r["resumed"] for r in rows if r["state"] == "complete"}
                check(offsets == {paths[1].name: LIMIT, paths[2].name: 0}, "Wrong receiver recovery history")


async def main(binary):
    task = asyncio.current_task()
    for sig in (signal.SIGINT, signal.SIGTERM):
        asyncio.get_running_loop().add_signal_handler(sig, task.cancel)
    with tempfile.TemporaryDirectory(prefix="remotesend-recovery-") as folder:
        await asyncio.wait_for(recovery(Path(folder).resolve(), binary), timeout=100)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--binary", type=Path, default=Path("target/release/remotesend"))
    options = parser.parse_args()
    if sys.platform not in ("darwin", "linux"):
        print("SKIP: process file limits require Linux or macOS")
        sys.exit(0)
    if not options.binary.is_file():
        parser.error("Build remotesend or specify --binary")
    try:
        asyncio.run(main(options.binary.resolve()))
    except Failure as error:
        sys.exit(f"FAIL: {error}")
    except (asyncio.CancelledError, KeyboardInterrupt):
        sys.exit("Interrupted")
    except asyncio.TimeoutError:
        sys.exit("FAIL: timed out waiting for the interrupted receiver or automatic recovery")
    except (OSError, KeyError, TypeError, ValueError) as error:
        sys.exit(f"FAIL: check the CLI, local interfaces and receipt format ({type(error).__name__})")
    print(f"PASS: 3 verified files, 1 sender process, 2 attempts, resumed at {LIMIT} bytes")
