#!/usr/bin/env python3
"""Black-box RemoteSend CLI checks, using Python 3.9+ and disposable profiles.

    cargo build --locked -p remotesend --release
    python3 support/tests/remotesend_cli.py
    python3 support/tests/remotesend_cli.py --ipv6-only
    python3 support/tests/remotesend_cli.py --relay-only

By default both endpoints run on this host with --relay off. A non-loopback
network interface is required. --ipv6-only skips hosts without a usable local
IPv6 address. The opt-in relay smoke sends only three bytes.
"""

import argparse
import asyncio
import base64
import hashlib
import ipaddress
import json
import os
import re
import signal
import socket
import sys
import tempfile
from contextlib import asynccontextmanager
from pathlib import Path


class Failure(Exception):
    """Only fixed diagnostics. CLI output may contain a private invitation."""


def check(condition, message):
    if not condition:
        raise Failure(message)


def event(line, success=True):
    try:
        obj = json.loads(line)
    except ValueError:
        raise Failure("Expected one JSON event on stdout") from None
    check(isinstance(obj, dict) and obj.get("ok") is success, "Unexpected JSON result")
    if not success:
        check(isinstance(obj.get("error"), str) and obj["error"], "Missing error")
    return obj


class NoLocalIPv6(Exception):
    """The opt-in IPv6 check needs a non-loopback unicast address."""


def local_ipv6(hint):
    address = hint.get("Ip", "")
    if not address.startswith("["):
        return False
    ip = ipaddress.IPv6Address(address[1:].split("]", 1)[0])
    if ip.is_loopback or ip.is_link_local or ip.is_unspecified or ip.is_multicast or ip.ipv4_mapped:
        return False
    try:
        # Accept only addresses assigned to this host. Never probe the Internet.
        with socket.socket(socket.AF_INET6, socket.SOCK_DGRAM) as sock:
            sock.bind((str(ip), 0))
        return True
    except OSError:
        return False


def ipv6_invitation(ticket):
    check(ticket.startswith("rs1_"), "Unexpected invitation format")
    body = ticket[4:]
    data = json.loads(base64.urlsafe_b64decode(body + "=" * (-len(body) % 4)))
    hints = [hint for hint in data["addr"]["addrs"] if local_ipv6(hint)]
    if not hints:
        raise NoLocalIPv6
    data["addr"]["addrs"] = hints
    encoded = base64.urlsafe_b64encode(json.dumps(data).encode()).decode().rstrip("=")
    return "rs1_" + encoded, hints


class Profile:
    def __init__(self, root, name, args):
        self.inbox = root / name / "inbox"
        self.home = root / name / "profile"
        self.route = "relay" if args.relay_only else "direct"
        self.paths = ("relay",) if args.relay_only else ("ipv4", "ipv6")
        if getattr(args, "ipv6_only", False):
            self.paths = ("ipv6",)
        self.base = [
            args.binary,
            "--json",
            "--name",
            name,
            "--home",
            self.home,
            "--inbox",
            self.inbox,
            "--relay",
            args.relay,
        ]
        if args.relay_only:
            self.base.append("--relay-only")

    def check_path(self, result):
        check(result["route"] == self.route and result["path"] in self.paths, "Unexpected selected path")

    @classmethod
    async def create(cls, root, name, args):
        profile = cls(root, name, args)
        profile.id = (await profile.run("identity"))["id"]
        check(isinstance(profile.id, str) and profile.id, "Missing device identity")
        return profile

    @asynccontextmanager
    async def process(self, *cmd):
        # Never forward raw output, even for a failed command. Only pair reads
        # stdin, so the ticket never appears in process listings or tracebacks.
        if cmd[0] in ("probe", "send") and self.paths == ("ipv6",):
            cmd = (cmd[0], "--ipv6-only", *cmd[1:])
        proc = await asyncio.create_subprocess_exec(
            *self.base,
            *cmd,
            stdin=asyncio.subprocess.PIPE if cmd[0] == "pair" else asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            yield proc
        finally:
            if proc.returncode is None:
                try:
                    proc.terminate()
                    await asyncio.wait_for(proc.wait(), 3)
                except asyncio.TimeoutError:
                    proc.kill()
                except ProcessLookupError:
                    pass
                await proc.wait()

    async def run(self, *cmd, ticket=None, code=0):
        async with self.process(*cmd) as proc:
            data = (ticket + "\n").encode() if ticket is not None else None
            stdout, _ = await proc.communicate(data)
            check(proc.returncode == code, f"{cmd[0]} exited {proc.returncode}, expected {code}")
            check(len(stdout.splitlines()) == 1, f"{cmd[0]} did not emit exactly one event")
            return event(stdout, code == 0)


async def receive_event(proc, receiver):
    result = event(await proc.stdout.readline())
    check(result["event"] == "receive" and result["id"] == receiver.id, "Wrong receiver")
    return result["transfers"]


async def online(sender, receiver):
    status = await sender.run("devices")
    check(len(status["peers"]) == 1, "Expected a single paired device")
    peer = status["peers"][0]
    check(peer["id"] == receiver.id and peer["name"] == "手机", "Lost pairing or alias")
    check(peer["auto_accept"] is False, "Trust leaked to the opposite direction")
    check(peer["online"] is True, "Wrong device status")
    receiver.check_path(peer)


async def probe(sender, receiver):
    check(not sender.inbox.exists() and not any(receiver.inbox.iterdir()), "Expected empty inboxes")
    result = await sender.run("probe", "--to", "手机", "--wait", "2")
    check(result["peer"] == receiver.id, "Probe resolved the wrong device")
    receiver.check_path(result)
    check(result["initial_path"] in (*receiver.paths, "unknown"), "Unexpected initial path")
    check(type(result["elapsed_ms"]) is int and result["elapsed_ms"] >= 0, "Invalid probe timing")
    check(not sender.inbox.exists() and not any(receiver.inbox.iterdir()), "Probe wrote to an inbox")


async def denied(sender, receiver, source):
    failure = await sender.run("send", "--to", "手机", source, code=1)
    check("denied" in failure["error"], "Expected receiver denial, not a transport failure")
    check(not (receiver.inbox / source.name).exists(), "Unapproved file delivered")


# Known BLAKE3 vectors exercise receipt correctness without native dependencies.
VECTORS = {
    b"abc": "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
    b"": "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
}


async def verify_delivery(sender, receiver, paths, *, retry=False):
    target = "手机" if retry or receiver.route == "relay" else receiver.id
    gate = [] if receiver.route == "relay" else ["--require-direct-start"]
    result = await sender.run("send", "--to", target, *gate, "--", *paths)
    check(result["peer"] == receiver.id, "Wrong delivery peer")
    receiver.check_path(result)
    check(result["initial_path"] in (*receiver.paths, "unknown"), "Unexpected initial send path")
    if retry:
        check(result["payload_path"] is None, "Already delivered files had a payload path")
    else:
        check(result["payload_path"] in receiver.paths, "Unexpected first payload path")
    check(len(result["files"]) == len(paths), "Incomplete receipt list")
    total = 0
    for src, receipt in zip(paths, result["files"]):
        data = src.read_bytes()
        total += len(data)
        check(receipt["name"] == src.name and receipt["size"] == len(data), "Wrong receipt")
        check(receipt["resumed"] == (len(data) if retry else 0), "Incorrect resume offset")
        check(re.fullmatch("[a-f0-9]{64}", receipt["blake3"]), "Malformed BLAKE3")
        if data in VECTORS:
            check(receipt["blake3"] == VECTORS[data], "Incorrect BLAKE3 receipt")
        dest = receiver.inbox / src.name
        check(dest.is_file() and not dest.is_symlink(), "Missing received file")
        check(
            hashlib.sha256(dest.read_bytes()).digest() == hashlib.sha256(data).digest(),
            "Received bytes differ",
        )
    check(result["bytes_sent"] == (0 if retry else total), "Wrong byte count")
    check(
        result["attempts"] == 1 and result["payload_bytes_written"] == result["bytes_sent"],
        "Wrong attempt accounting",
    )
    check(result["elapsed_ms"] >= 0 and result["path_changes"] >= 0, "Invalid transfer telemetry")
    check(
        type(result["bytes_per_second"]) is int and result["bytes_per_second"] >= 0,
        "Missing transfer rate",
    )


async def deliver(sender, receiver, listener, paths, *, retry=False):
    await verify_delivery(sender, receiver, paths, retry=retry)
    while True:
        rows = await receive_event(listener, receiver)
        check(all(row["state"] != "failed" for row in rows), "Receiver reported failure")
        for row in rows:
            if row["state"] == "active" and row["route"] == "unknown":
                check(row["path"] == "unknown", "Unexpected path before transfer")
            else:
                receiver.check_path(row)
        complete = [row for row in rows if row["state"] == "complete"]
        if complete:
            check({row["name"] for row in complete} == {p.name for p in paths}, "Incomplete receive event")
            check(
                all(
                    row["peer"] == sender.id
                    and row["direction"] == "receive"
                    and row["done"] == row["total"]
                    and row["resumed"] == (row["total"] if retry else 0)
                    and row["attempt"] == 1
                    and row["batch_complete"] is True
                    for row in complete
                ),
                "Wrong receiver progress",
            )
            return


async def smoke(root, args):
    if args.ipv6_only and not socket.has_ipv6:
        raise NoLocalIPv6
    route = "relay" if args.relay_only else "direct"
    if args.ipv6_only:
        route = "IPv6 direct"
    print(f"Checking {route} pairing, path probes and transfer permissions", flush=True)
    sender = await Profile.create(root, "Desktop", args)
    receiver = await Profile.create(root, "Phone", args)
    check(sender.id != receiver.id, "Expected distinct identities")
    sample = root / "测试 🎴.txt"
    sample.write_bytes(b"abc")
    if not args.relay_only and not args.ipv6_only:
        await sender.run("probe", "--wait", "2", code=2)
        for wait in ("0", "9"):
            await sender.run("probe", "--to", "手机", "--wait", wait, code=2)
        for wait in ("1", "8"):
            await sender.run("probe", "--to", "手机", "--wait", wait, code=1)
        await sender.run("send", "--to", "手机", code=2)
        await sender.run("pair", ticket="invalid-invitation", code=1)
        await sender.run("send", "--to", "手机", sample, code=1)

    auto_accept = args.relay_only or args.ipv6_only
    flags = ["--auto-accept"] if auto_accept else []
    async with receiver.process("invite", "--receive", *flags) as listener:
        invitation = event(await listener.stdout.readline())
        check(
            invitation["id"] == receiver.id and invitation["expires_in"] == 300,
            "Unexpected invitation identity or lifetime",
        )
        ticket = invitation["ticket"]
        check(isinstance(ticket, str) and ticket, "Missing invitation")
        if args.ipv6_only:
            ticket, hints = ipv6_invitation(ticket)
        paired = await sender.run("pair", "--as", "手机", ticket=ticket)
        check(paired["id"] == receiver.id and paired["name"] == "手机", "Wrong pairing result")
        receiver.check_path(paired)
        if args.ipv6_only:
            # Pairing returns fresh dual-stack hints. Keep only local IPv6
            # candidates in the stopped, disposable sender before reopening it.
            db = sender.home / "devices.json"
            state = json.loads(db.read_bytes())
            state["peers"][receiver.id]["addr"]["addrs"] = hints
            db.write_text(json.dumps(state), encoding="utf-8")
        accepted = event(await listener.stdout.readline())
        check(accepted["event"] == "paired" and len(accepted["peers"]) == 1, "Missing pairing")
        peer = accepted["peers"][0]
        check(
            peer["id"] == sender.id and peer["auto_accept"] is auto_accept,
            "Wrong incoming permission",
        )
        receiver.check_path(peer)
        await receive_event(listener, receiver)
        await online(sender, receiver)
        await probe(sender, receiver)
        if args.ipv6_only:
            binary = root / "IPv6.bin"
            binary.write_bytes(bytes(range(256)) * 8193)
            await deliver(sender, receiver, listener, [sample, binary])
            return
        if args.relay_only:
            await deliver(sender, receiver, listener, [sample])
            blocked = root / "requires-direct.bin"
            blocked.write_bytes(b"new sample")
            denied_start = await sender.run(
                "send", "--to", receiver.id, "--require-direct-start", "--", blocked, code=1
            )
            check(
                denied_start.get("code") == "direct_required",
                "Expected direct-only start to refuse the relay",
            )
            check(not (receiver.inbox / blocked.name).exists(), "Blocked file published")
            check(
                all(part.stat().st_size == 0 for part in (receiver.inbox / ".remotesend-v1").glob("*.part")),
                "Blocked payload reached the relay receiver",
            )
            print("PASS: automatic relay works and a direct-start gate blocks new payload", flush=True)
            return
        replay = await sender.run("pair", ticket=ticket, code=1)
        check("denied" in replay["error"], "Expected explicit single-use invitation denial")
        await denied(sender, receiver, sample)

    print("Checking restart, batch receipts, hashes, retries and revocation", flush=True)
    result = await receiver.run("trust", sender.id, "--auto-accept", "true")
    check(result["auto_accept"] is True, "Could not enable automatic reception")
    empty = root / "empty"
    empty.touch()
    binary = root / "原片 01.bin"
    binary.write_bytes(bytes(range(256)) * 8193)
    for retry in (False, True):
        async with receiver.process("receive", "--once") as listener:
            await receive_event(listener, receiver)
            await online(sender, receiver)
            await deliver(sender, receiver, listener, [sample, empty, binary], retry=retry)
            check(await listener.wait() == 0, "receive --once did not exit successfully")

    await receiver.run("forget", sender.id)
    blocked = root / "blocked.bin"
    blocked.write_bytes(b"not approved")
    async with receiver.process("receive") as listener:
        await receive_event(listener, receiver)
        await denied(sender, receiver, blocked)
    check((await receiver.run("devices"))["peers"] == [], "Forgotten device persisted")


async def main(args):
    # Cancel through the context managers so children exit before profile cleanup.
    task = asyncio.current_task()
    if os.name == "posix":
        for sig in (signal.SIGINT, signal.SIGTERM):
            asyncio.get_running_loop().add_signal_handler(sig, task.cancel)
    with tempfile.TemporaryDirectory(prefix="remotesend-cli-") as folder:
        await asyncio.wait_for(smoke(Path(folder).resolve(), args), timeout=120)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    binary = "remotesend.exe" if os.name == "nt" else "remotesend"
    parser.add_argument("--binary", type=Path, default=Path("target/release") / binary)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--relay-only", action="store_true", help="Run only the opt-in network test")
    mode.add_argument("--ipv6-only", action="store_true", help="Limit direct hints to usable local IPv6")
    parser.add_argument("--relay", help="off (default), or auto / a trusted HTTPS URL with --relay-only")
    options = parser.parse_args()
    options.relay = options.relay or ("auto" if options.relay_only else "off")
    if options.relay_only and options.relay == "off":
        parser.error("--relay-only requires an active relay")
    if not options.relay_only and options.relay != "off":
        parser.error("Pass --relay-only to opt in to network tests")
    if not options.binary.is_file():
        parser.error("No CLI binary found, run cargo build --release -p remotesend or specify --binary")
    options.binary = options.binary.resolve()
    try:
        asyncio.run(main(options))
    except NoLocalIPv6:
        print("SKIP: no usable non-link-local IPv6 address advertised on this host")
        sys.exit(0)
    except Failure as exc:
        sys.exit(f"FAIL: {exc}")
    except (asyncio.CancelledError, KeyboardInterrupt):
        sys.exit("Interrupted")
    except asyncio.TimeoutError:
        sys.exit("FAIL: timed out waiting for a CLI event or exit")
    except (OSError, KeyError, TypeError, ValueError) as exc:
        sys.exit(f"FAIL: check the executable, local network and JSON schema ({type(exc).__name__})")
    print("PASS")
