"""Only temporary profiles and synthetic files are used. No existing devices are contacted."""

import asyncio
import errno
import json
import os
import signal
import sys
import tempfile
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import patch

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.server.mcpserver.exceptions import ToolError

from server import delivery_receipt, make_server, stage

HERE = Path(__file__).resolve().parent
PHONE, OTHER, UNPAIRED = "1" * 64, "2" * 64, "3" * 64

# This double enforces the complete CLI argument shape and inspects the files
# as the child sees them. Output includes unrelated fields to test redaction.
FAKE = r"""#!/usr/bin/env python3
import json, sys
from pathlib import Path
p = Path(__file__).parent
args = sys.argv[1:]
assert args[:7] == ["--json", "--home", str(p/"profile"), "--inbox", str(p/"profile/Inbox"), "--relay", "off"]
args = args[7:]
with (p/"calls").open("a") as log:
    print(json.dumps(args), file=log)
if (p/"fail").exists() or (len(args) > 2 and args[2] != "1"*64):
    print(json.dumps(dict(ok=False, error="PRIVATE")))
    sys.exit(1)
probe = delivery = {"route": "direct"}
if (p/"reports").exists():
    probe, delivery = json.loads((p/"reports").read_text())
if args == ["devices"]:
    peers = [dict(id=i*64, name="Phone", online=True, auto_accept=True, **probe) for i in "12"]
    print(json.dumps(dict(ok=True, peers=peers, inbox="PRIVATE", pending=["PRIVATE"])))
elif args[0] == "probe":
    assert args[:5] == ["probe", "--to", "1"*64, "--wait", "6"]
    assert args[5:] in ([], ["--ipv6-only"])
    reply = dict(ok=True, peer=args[2], elapsed_ms=12, files=["PRIVATE"], secret="PRIVATE")
    print(json.dumps({**reply, **probe}))
else:
    assert args[:3] == ["send", "--to", "1"*64]
    assert args[3:args.index("--")] in (
        [], ["--ipv6-only"], ["--require-direct-start"], ["--ipv6-only", "--require-direct-start"]
    )
    paths = [Path(s) for s in args[args.index("--")+1:]]
    assert all(f.is_relative_to(p/"profile") and f.read_bytes() == b"sample" for f in paths)
    files = [dict(name=f.name, size=6, resumed=0, blake3="a"*64) for f in paths]
    reply = dict(ok=True, peer=args[2], files=files, bytes_sent=6*len(files),
                 bytes_per_second=123, extra="PRIVATE")
    print(json.dumps({**reply, **delivery}))
    if delivery.get("ok") is False:
        sys.exit(1)
"""


class Adapter(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.cli, self.home, self.box = (self.root / p for p in ("cli", "profile", "outbox"))
        self.home.mkdir()
        self.box.mkdir()
        (self.home / "identity.key").write_bytes(b"PRIVATE")
        self.cli.write_text(FAKE)
        self.cli.chmod(0o700)
        self.source = self.box / "--help"
        self.source.write_bytes(b"sample")

    def start(self, ids=(PHONE, UNPAIRED)):
        return make_server(self.cli, self.home, self.box, set(ids), "off")

    def test_invalid_launch_policy(self):
        for ids in [(), ("Phone",), (PHONE[:8],), ("g" * 64,), ("A" * 64,)]:
            with self.assertRaises(ToolError):
                self.start(ids)
        alias = self.root / "alias"
        alias.symlink_to(self.box, target_is_directory=True)
        for outbox in [self.root, self.home, alias, Path("/"), Path(".")]:
            with self.assertRaises(ToolError):
                make_server(self.cli, self.home, outbox, {PHONE}, "off")

    @asynccontextmanager
    async def session(self, cli, home, device):
        args = [
            "-IB",
            str(HERE / "server.py"),
            "--cli",
            str(cli),
            "--home",
            str(home),
            "--outbox",
            str(self.box),
            "--relay",
            "off",
            "--allow-device",
            device,
        ]
        params = StdioServerParameters(command=sys.executable, args=args, env={"HOME": str(self.root)})
        async with (
            stdio_client(params) as channels,
            ClientSession(*channels, read_timeout_seconds=60) as session,
        ):
            await session.initialize()
            yield session

    async def test_stdio_tools_and_receipts(self):
        async with self.session(self.cli, self.home, PHONE) as session:
            tools = {t.name: t for t in (await session.list_tools()).tools}
            self.assertEqual(set(tools), {"remotesend_devices", "remotesend_probe", "remotesend_send"})
            self.assertTrue(tools["remotesend_devices"].annotations.read_only_hint)
            self.assertTrue(tools["remotesend_probe"].annotations.read_only_hint)
            self.assertFalse(tools["remotesend_send"].annotations.read_only_hint)
            for tool, required in (
                ("remotesend_probe", {"device_id"}),
                ("remotesend_send", {"device_id", "files"}),
            ):
                schema = tools[tool].input_schema
                self.assertEqual(set(schema["required"]), required)
                options = {"ipv6_only"}
                if tool == "remotesend_send":
                    options.add("require_direct_start")
                self.assertEqual(set(schema["properties"]), required | options)
                for key in options:
                    self.assertIs(schema["properties"][key]["default"], False)
            data = (await session.call_tool("remotesend_devices")).structured_content
            self.assertEqual(
                data, {"devices": [{"id": PHONE, "name": "Phone", "online": True, "route": "direct"}]}
            )
            (self.box / "相册").mkdir()
            photo = "相册/$(touch bad) 🎴.png"
            (self.box / photo).write_bytes(b"sample")
            result = await session.call_tool(
                "remotesend_send", {"device_id": PHONE, "files": ["--help", photo]}
            )
            self.assertFalse(result.is_error, result)
            self.assertEqual(result.structured_content["bytes_sent"], 12)
            for field in ("path", "initial_path", "payload_path"):
                self.assertNotIn(field, result.structured_content)
            self.assertNotIn("PRIVATE", str(result))
            self.assertEqual(self.source.stat().st_nlink, 1)
            self.assertFalse(list(self.home.glob(".mcp-*")))
            denied = await session.call_tool("remotesend_send", {"device_id": OTHER, "files": ["--help"]})
            self.assertTrue(denied.is_error)
            (self.root / "fail").touch()
            error = await session.call_tool("remotesend_devices")
            self.assertTrue(error.is_error)
            self.assertNotIn("PRIVATE", str(error))

    async def test_probe_and_strict_send_use_only_the_selected_peer(self):
        probe = {"route": "direct", "path": "ipv6", "initial_path": "relay"}
        strict = {**probe, "initial_path": "ipv6"}
        delivery = {**strict, "payload_path": "ipv6"}
        reports = self.root / "reports"
        async with self.session(self.cli, self.home, PHONE) as session:
            reports.write_text(json.dumps([probe, delivery]))
            # The SDK ignores undeclared arguments. The fake checks that the
            # profile, relay and wait policy remain fixed in the actual argv.
            args = {"device_id": PHONE, "home": "/override", "relay": "auto", "wait": 99}
            result = await session.call_tool("remotesend_probe", args)
            self.assertEqual(result.structured_content, {"peer": PHONE, "elapsed_ms": 12, **probe})
            self.assertNotIn("PRIVATE", str(result))
            reports.write_text(json.dumps([{**strict, "attempts": 2}, delivery]))
            args["ipv6_only"] = True
            result = await session.call_tool("remotesend_probe", args)
            self.assertEqual(
                result.structured_content, {"peer": PHONE, "elapsed_ms": 12, "attempts": 2, **strict}
            )
            self.assertEqual(list(self.home.iterdir()), [self.home / "identity.key"])
            result = await session.call_tool("remotesend_send", {**args, "files": ["--help"]})
            self.assertFalse(result.is_error, result)
            self.assertEqual({k: result.structured_content[k] for k in delivery}, delivery)
        default, strict_probe, strict_send = map(json.loads, (self.root / "calls").read_text().splitlines())
        self.assertEqual(default, ["probe", "--to", PHONE, "--wait", "6"])
        self.assertEqual(strict_probe, [*default, "--ipv6-only"])
        self.assertEqual(strict_send[:-1], ["send", "--to", PHONE, "--ipv6-only", "--"])

    async def test_invalid_probe_and_path_metadata_are_never_echoed(self):
        reports = self.root / "reports"
        secret = "https://user:PRIVATE@[2001:db8::1]/"
        async with self.session(self.cli, self.home, PHONE) as session:
            for invalid in (
                {"peer": OTHER},
                {"peer": secret},
                *({"elapsed_ms": t} for t in (-1, True, secret)),
            ):
                reports.write_text(json.dumps([invalid, {}]))
                result = await session.call_tool("remotesend_probe", {"device_id": PHONE})
                self.assertTrue(result.is_error)
                self.assertNotIn(OTHER, str(result))
                self.assertNotIn("PRIVATE", str(result))
            invalid = {"route": "direct", "path": secret, "initial_path": [secret], "payload_path": secret}
            invalid["attempts"] = secret
            reports.write_text(json.dumps([invalid, invalid]))
            probe = await session.call_tool("remotesend_probe", {"device_id": PHONE})
            sent = await session.call_tool("remotesend_send", {"device_id": PHONE, "files": ["--help"]})
            for result in (probe, sent):
                self.assertFalse(result.is_error, result)
                self.assertNotIn("PRIVATE", str(result))
                self.assertFalse({"path", "initial_path", "payload_path"} & result.structured_content.keys())

    async def test_delivery_reports_each_path_and_explicit_zero_byte_retry(self):
        final = {"route": "direct", "path": "ipv4", "initial_path": "relay"}
        async with self.session(self.cli, self.home, PHONE) as session:
            for payload, size in (("ipv6", 6), (None, 0)):
                files = [{"name": "--help", "size": 6, "resumed": 6 - size, "blake3": "a" * 64}]
                delivery = {**final, "payload_path": payload, "bytes_sent": size, "files": files}
                (self.root / "reports").write_text(json.dumps([{}, delivery]))
                result = await session.call_tool("remotesend_send", {"device_id": PHONE, "files": ["--help"]})
                self.assertFalse(result.is_error, result)
                self.assertEqual({key: result.structured_content[key] for key in delivery}, delivery)

    async def test_direct_start_allows_negotiation_and_tracks_earlier_writes(self):
        reports = self.root / "reports"
        args = {"device_id": PHONE, "files": ["--help"], "require_direct_start": True}
        delivery = {
            "route": "relay",
            "initial_path": "relay",
            "payload_path": "ipv4",
            "path": "relay",
            "attempts": 3,
            "elapsed_ms": 15742,
            "payload_bytes_written": 9,
            "path_changes": 2,
            "bytes_sent": 0,
            "files": [{"name": "--help", "size": 6, "resumed": 6, "blake3": "a" * 64}],
        }
        async with self.session(self.cli, self.home, PHONE) as session:
            reports.write_text(json.dumps([{}, delivery]))
            result = await session.call_tool("remotesend_send", args)
            self.assertFalse(result.is_error, result)
            self.assertEqual({key: result.structured_content[key] for key in delivery}, delivery)
            reports.write_text(json.dumps([{}, {"route": "direct", "path": "ipv6", "payload_path": "ipv6"}]))
            result = await session.call_tool("remotesend_send", {**args, "ipv6_only": True})
            self.assertFalse(result.is_error, result)
        first, second = map(json.loads, (self.root / "calls").read_text().splitlines())
        self.assertEqual(first[:-1], ["send", "--to", PHONE, "--require-direct-start", "--"])
        self.assertEqual(second[:-1], ["send", "--to", PHONE, "--ipv6-only", "--require-direct-start", "--"])

    async def test_direct_start_fails_closed_and_redacts_cli_errors(self):
        reports = self.root / "reports"
        args = {"device_id": PHONE, "files": ["--help"], "require_direct_start": True}
        async with self.session(self.cli, self.home, PHONE) as session:
            for code in ("direct_required", "invalid_arguments"):
                reports.write_text(json.dumps([{}, {"ok": False, "code": code, "error": "PRIVATE"}]))
                error = await session.call_tool("remotesend_send", args)
                self.assertTrue(error.is_error)
                self.assertNotIn("PRIVATE", str(error))
                self.assertEqual("No direct path" in str(error), code == "direct_required")
            reports.write_text(json.dumps([{}, {"payload_path": "relay"}]))
            result = await session.call_tool("remotesend_send", args)
            self.assertTrue(result.is_error)
            self.assertIn("Invalid receipt", str(result))
        calls = list(map(json.loads, (self.root / "calls").read_text().splitlines()))
        self.assertEqual(len(calls), 3)
        for call in calls:
            self.assertEqual(call[:-1], ["send", "--to", PHONE, "--require-direct-start", "--"])
        self.assertEqual(self.source.stat().st_nlink, 1)
        self.assertFalse(list(self.home.glob(".mcp-*")))

    def test_invalid_receipts_fail_closed_and_optional_counters_are_filtered(self):
        file = {"name": "--help", "size": 6, "resumed": 0, "blake3": "a" * 64}
        valid = {"peer": PHONE, "files": [file], "bytes_sent": 6, "bytes_per_second": 123}
        for invalid in (
            {"peer": OTHER},
            {"bytes_sent": 7},
            {"bytes_per_second": "PRIVATE"},
            {"files": None},
            {"files": [None]},
            {"files": [{}]},
            *(
                {"files": [{**file, **row}]}
                for row in (
                    {"resumed": True},
                    {"resumed": -1},
                    {"resumed": 7},
                    {"name": "/PRIVATE"},
                    {"blake3": "PRIVATE"},
                    {"size": 7, "resumed": 1},
                )
            ),
        ):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ToolError, "^Invalid receipt"):
                delivery_receipt({**valid, **invalid}, PHONE, [6], False)
        for value in (False, -1, 1.5, "PRIVATE", 2**64, [1], None):
            stats = dict.fromkeys(("attempts", "elapsed_ms", "payload_bytes_written", "path_changes"), value)
            result = delivery_receipt({**valid, **stats}, PHONE, [6], False)
            self.assertFalse(set(result) & set(stats))
        for attempts in (0, 4):
            result = delivery_receipt(
                {**valid, "attempts": attempts, "payload_bytes_written": 5}, PHONE, [6], False
            )
            self.assertNotIn("attempts", result)
            self.assertNotIn("payload_bytes_written", result)
        resumed = {**valid, "bytes_sent": 0, "files": [{**file, "resumed": 6}], "payload_path": None}
        self.assertIsNone(delivery_receipt(resumed, PHONE, [6], True)["payload_path"])

    async def test_stdio_reports_only_safe_path_labels_for_each_operation(self):
        ipv6 = {"route": "direct", "path": "ipv6"}
        ipv4 = {"route": "direct", "path": "ipv4"}
        relay = {"route": "relay", "path": "relay"}
        unknown = {"route": "unknown", "path": "unknown"}
        private = {"ip": "2001:db8::42", "url": "https://user:PRIVATE@192.0.2.1/"}
        cases = [
            # The path can change between discovery and delivery.
            (ipv6, ipv4, ipv6, ipv4),
            (ipv4, ipv6, ipv4, ipv6),
            (relay, unknown, relay, unknown),
            (unknown, relay, unknown, relay),
            (
                {"route": "direct", "path": private["ip"]},
                {"route": "relay", "path": private},
                {"route": "direct"},
                {"route": "relay"},
            ),
            (
                {"route": private, "path": private["url"]},
                {"route": "direct", "path": "relay"},
                {"route": "unknown"},
                {"route": "direct"},
            ),
        ]
        async with self.session(self.cli, self.home, PHONE) as session:
            for probe, delivery, expected_probe, expected_delivery in cases:
                with self.subTest(probe=probe, delivery=delivery):
                    (self.root / "reports").write_text(
                        json.dumps([{**private, **probe}, {**private, **delivery}])
                    )
                    listed = await session.call_tool("remotesend_devices")
                    sent = await session.call_tool(
                        "remotesend_send", {"device_id": PHONE, "files": ["--help"]}
                    )
                    for response in (listed, sent):
                        self.assertFalse(response.is_error, response)
                        for sensitive in ("PRIVATE", "2001:db8", "192.0.2.1"):
                            self.assertNotIn(sensitive, str(response))
                    (peer,) = listed.structured_content["devices"]
                    self.assertEqual(peer, {"id": PHONE, "name": "Phone", "online": True, **expected_probe})
                    fields = {k: v for k, v in sent.structured_content.items() if k in ("route", "path")}
                    self.assertEqual(fields, expected_delivery)

    async def test_only_explicit_paired_ids(self):
        app = self.start()
        for target in [OTHER, "--help", PHONE[:8], "Phone", UNPAIRED]:
            with self.assertRaises(ToolError):
                await app.call_tool("remotesend_send", {"device_id": target, "files": ["--help"]})
        self.assertEqual((self.root / "calls").read_text().splitlines(), ['["devices"]'])
        for tool, params in (("remotesend_probe", {}), ("remotesend_send", {"files": ["--help"]})):
            for target in [OTHER, "--help", PHONE[:8], "Phone", UNPAIRED]:
                with self.assertRaises(ToolError):
                    await app.call_tool(tool, {"device_id": target, "ipv6_only": True, **params})
        calls = list(map(json.loads, (self.root / "calls").read_text().splitlines()))
        self.assertEqual([c[0] for c in calls], ["devices", "probe", "send"])
        for command in calls[1:]:
            self.assertEqual(command[1:3], ["--to", UNPAIRED])
            self.assertIn("--ipv6-only", command)
        self.assertFalse(list(self.home.glob(".mcp-*")))

    async def test_invalid_batch_does_not_send_or_leave_staging_files(self):
        app = self.start()
        for files in [[], ["--help"] * 2, ["--help", "../profile/identity.key"]]:
            with self.assertRaises(ToolError):
                await app.call_tool("remotesend_send", {"device_id": PHONE, "files": files})
        self.assertNotIn('"send"', (self.root / "calls").read_text())
        self.assertEqual(self.source.stat().st_nlink, 1)
        self.assertFalse(list(self.home.glob(".mcp-*")))

    def test_reject_escapes_private_files_and_special_files(self):
        fd = os.open(self.box, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, fd)
        (self.box / "link").symlink_to(self.home / "identity.key")
        (self.box / "parent").symlink_to(self.home, target_is_directory=True)
        (self.box / "alias").hardlink_to(self.home / "identity.key")
        (self.box / "dir").mkdir()
        (self.home / "photo").write_bytes(b"PRIVATE")
        os.mkfifo(self.box / "pipe")
        blocked = [
            "identity.key",
            "IDENTITY.KEY",
            "devices.json",
            "running.lock",
            ".env",
            "cert.pem",
            "id_rsa",
        ]
        for item in blocked:
            (self.box / item).write_bytes(b"PRIVATE")
        for item in [
            *blocked,
            "link",
            "parent/photo",
            "alias",
            "dir",
            "pipe",
            "",
            "../profile/photo",
            "dir/../--help",
            str(self.source),
            "C:\\tmp\\file",
            "missing",
            "./--help",
            "foo//file",
        ]:
            with self.subTest(item=item), self.assertRaises((ToolError, OSError)):
                stage(fd, item, self.root / "staged")

    def test_swapped_source_and_cross_volume_copy(self):
        fd = os.open(self.box, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, fd)
        link = os.link

        def swap(*args, **kwargs):
            self.source.unlink()
            self.source.write_bytes(b"replaced")
            link(*args, **kwargs)

        with patch("server.os.link", swap), self.assertRaises(ToolError):
            stage(fd, "--help", self.root / "swapped")
        (self.root / "swapped" / "--help").unlink()
        with patch("server.os.link", side_effect=OSError(errno.EXDEV, "different device")):
            copied = stage(fd, "--help", self.root / "copy")
        self.assertEqual(copied.read_bytes(), b"replaced")
        self.assertFalse(copied.samefile(self.source))

    @asynccontextmanager
    async def receiver(self, cli, sender, inbox, *, limit=None, restart=False, name="Phone"):
        """Pair a disposable local receiver or restart it with the same identity."""
        base = [str(cli), "--json", "--relay", "off", "--home"]
        mode = ["receive"] if restart else ["invite", "--auto-accept", "--receive"]
        command = [*base, inbox.parent / "profile", "--inbox", inbox, "--name", name, *mode]
        if limit:
            # Only the child inherits the file limit. SIGXFSZ stops the actual
            # receiver at a reproducible offset, independent of network speed.
            wrapper = """
import os, resource, signal, sys
limit = int(sys.argv[1])
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
signal.signal(signal.SIGXFSZ, signal.SIG_DFL)
os.execv(sys.argv[2], sys.argv[2:])
"""
            command = [sys.executable, "-IB", "-c", wrapper, str(limit), *command]
        options = {
            "stdout": asyncio.subprocess.PIPE,
            "stderr": asyncio.subprocess.DEVNULL,
            "env": {"HOME": str(self.root)},
        }
        peer = await asyncio.create_subprocess_exec(*command, **options)
        try:
            event = json.loads(await asyncio.wait_for(peer.stdout.readline(), timeout=10))
            self.assertTrue(event["ok"])
            if not restart:
                pairing = await asyncio.create_subprocess_exec(
                    *base,
                    sender,
                    "pair",
                    stdin=asyncio.subprocess.PIPE,
                    **options,
                )
                try:
                    output, _ = await asyncio.wait_for(
                        pairing.communicate((event["ticket"] + "\n").encode()), timeout=45
                    )
                finally:
                    if pairing.returncode is None:
                        pairing.kill()
                    await pairing.wait()
                self.assertEqual(pairing.returncode, 0)
                self.assertEqual(json.loads(output)["id"], event["id"])
            yield peer, event["id"]
        finally:
            if peer.returncode is None:
                peer.terminate()
            await peer.wait()

    @unittest.skipUnless(
        sys.platform == "darwin" and os.getenv("REMOTESEND_TEST_CLI") and os.getenv("REMOTESEND_TEST_BRIDGE"),
        "set REMOTESEND_TEST_CLI and REMOTESEND_TEST_BRIDGE for desktop IPC",
    )
    async def test_desktop_owns_profile_during_stdio(self):
        import ctypes

        lib = ctypes.CDLL(os.environ["REMOTESEND_TEST_BRIDGE"])
        lib.remotesend_command_v1.argtypes = [ctypes.c_char_p]
        lib.remotesend_command_v1.restype = ctypes.c_void_p
        lib.remotesend_free_v1.argtypes = [ctypes.c_void_p]
        lib.remotesend_free_v1.restype = None

        def desktop(op, **fields):
            ptr = lib.remotesend_command_v1(json.dumps(dict(op=op, **fields)).encode())
            try:
                reply = json.loads(ctypes.string_at(ptr))
                self.assertTrue(reply["ok"], reply.get("error"))
                return reply["data"]
            finally:
                lib.remotesend_free_v1(ptr)

        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        # Short socket path even under the macOS per-user temporary directory.
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            sender = Path(tmp).resolve() / "sender"
            inbox = self.root / "phone" / "inbox"
            async with self.receiver(cli, sender, inbox) as (_, device):
                state = desktop("start", shared=True, home=str(sender), name="Mac",
                                inbox=str(self.root / "desktop-inbox"), relay="off")
                try:
                    self.assertEqual(state["peers"][0]["id"], device)
                    async with self.session(cli, sender, device) as session:
                        for target, path in [(OTHER, "--help"), (device, "../profile/identity.key")]:
                            result = await session.call_tool("remotesend_send", {"device_id": target, "files": [path]})
                            self.assertTrue(result.is_error)
                        self.assertEqual(list(inbox.iterdir()), [])
                        result = await session.call_tool("remotesend_send", {
                            "device_id": device, "files": ["--help"], "require_direct_start": True,
                        })
                        self.assertFalse(result.is_error, result)
                        self.assertEqual(result.structured_content["bytes_sent"], 6)
                        self.assertEqual((inbox / "--help").read_bytes(), b"sample")
                        self.assertEqual(desktop("status")["transfers"][0]["peer"], device)
                        self.assertFalse(list(sender.glob(".sender-*")))
                finally:
                    desktop("stop")
                self.assertFalse((sender / "sender-v1.sock").exists())

    @unittest.skipUnless(os.environ.get("REMOTESEND_TEST_CLI"), "set REMOTESEND_TEST_CLI for real QUIC")
    async def test_real_cli_over_stdio(self):
        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        sender, inbox = self.root / "sender", self.root / "phone" / "inbox"
        async with (
            self.receiver(cli, sender, inbox) as (_, device),
            self.session(cli, sender, device) as session,
        ):
            files = ["--help", "测试.bin"]
            payload = os.urandom(1024 * 1024 + 51)
            (self.box / files[1]).write_bytes(payload)
            result = await session.call_tool("remotesend_send", {"device_id": device, "files": files})
            self.assertFalse(result.is_error, result)
            self.assertEqual(result.structured_content["route"], "direct")
            self.assertEqual(result.structured_content["bytes_sent"], len(payload) + 6)
            self.assertEqual((inbox / files[1]).read_bytes(), payload)
            self.assertEqual((inbox / files[0]).read_bytes(), b"sample")

    @unittest.skipUnless(os.environ.get("REMOTESEND_TEST_CLI"), "set REMOTESEND_TEST_CLI for real QUIC")
    async def test_guarded_send_checks_exact_ids_and_reports_each_attempt(self):
        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        sender, inbox = self.root / "sender", self.root / "phone" / "inbox"
        args = {"files": [self.source.name], "require_direct_start": True}
        help_proc = await asyncio.create_subprocess_exec(
            cli, "send", "--help", stdout=asyncio.subprocess.PIPE
        )
        usage, _ = await help_proc.communicate()
        self.assertEqual(help_proc.returncode, 0)
        async with self.receiver(cli, sender, inbox, name=UNPAIRED) as (_, device):
            # A 64-character device name must never stand in for an unpaired ID.
            async with self.session(cli, sender, UNPAIRED) as session:
                denied = await session.call_tool("remotesend_send", {**args, "device_id": UNPAIRED})
                self.assertTrue(denied.is_error)
                self.assertEqual(list(inbox.iterdir()), [])
            async with self.session(cli, sender, device) as session:
                for size in (6, 0):
                    result = await session.call_tool("remotesend_send", {**args, "device_id": device})
                    if b"--require-direct-start" not in usage:
                        # An older CLI must fail without an unguarded retry.
                        self.assertTrue(result.is_error)
                        self.assertEqual(list(inbox.iterdir()), [])
                        return
                    self.assertFalse(result.is_error, result)
                    body = result.structured_content
                    self.assertEqual(body["bytes_sent"], size)
                    self.assertEqual(body["payload_bytes_written"], size)
                    self.assertEqual(body["attempts"], 1)
                    self.assertGreaterEqual(body["elapsed_ms"], 0)
                    self.assertGreaterEqual(body["path_changes"], 0)
                    if size:
                        self.assertIn(body["payload_path"], ("ipv4", "ipv6"))
                    else:
                        self.assertIsNone(body["payload_path"])
                    self.assertEqual((inbox / self.source.name).read_bytes(), b"sample")

    @unittest.skipUnless(
        os.environ.get("REMOTESEND_TEST_CLI") and os.environ.get("REMOTESEND_TEST_IPV6") == "1",
        "set REMOTESEND_TEST_CLI and REMOTESEND_TEST_IPV6=1 on a host with IPv6",
    )
    async def test_real_cli_ipv6_probe_send_and_retry(self):
        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        sender, inbox = self.root / "sender", self.root / "phone" / "inbox"
        async with (
            self.receiver(cli, sender, inbox) as (_, device),
            self.session(cli, sender, device) as session,
        ):
            args = {"device_id": device, "ipv6_only": True}
            probe = await session.call_tool("remotesend_probe", args)
            self.assertFalse(probe.is_error, probe)
            data = probe.structured_content
            self.assertEqual(data["peer"], device)
            self.assertEqual((data["initial_path"], data["path"]), ("ipv6", "ipv6"))
            self.assertGreaterEqual(data["elapsed_ms"], 0)
            self.assertEqual(list(inbox.iterdir()), [])
            for size, path in ((6, "ipv6"), (0, None)):
                result = await session.call_tool("remotesend_send", {**args, "files": ["--help"]})
                self.assertFalse(result.is_error, result)
                receipt = result.structured_content
                self.assertEqual(receipt["peer"], device)
                self.assertEqual((receipt["initial_path"], receipt["path"]), ("ipv6", "ipv6"))
                self.assertEqual((receipt["bytes_sent"], receipt["payload_path"]), (size, path))
                self.assertEqual((inbox / "--help").read_bytes(), b"sample")

    @unittest.skipUnless(os.environ.get("REMOTESEND_TEST_CLI"), "set REMOTESEND_TEST_CLI for real QUIC")
    async def test_interrupted_cli_batch_resumes_over_stdio(self):
        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        sender = self.root / "sender"
        inbox, other = (self.root / name / "inbox" for name in ("phone", "other"))
        payload = bytes(range(251)) * 8193 + b"EOF"
        # Fixed BLAKE3 vector computed independently of the receipt.
        digest = "6511aa409629bef018b32b7dd564ba0c883b04229f01d2a401904888f9658d8a"
        limit = 768 * 1024
        source = self.box / "resume.bin"
        source.write_bytes(payload)
        files = [self.source.name, source.name]
        async with (
            self.receiver(cli, sender, other) as (_, excluded),
            self.receiver(cli, sender, inbox, limit=limit) as (peer, device),
            self.session(cli, sender, device) as session,
        ):
            args = {"device_id": device, "files": files}
            denied = await session.call_tool("remotesend_send", {**args, "device_id": excluded})
            self.assertTrue(denied.is_error)
            self.assertEqual(list(other.iterdir()), [])

            sending = asyncio.create_task(session.call_tool("remotesend_send", args))
            try:
                self.assertEqual(await asyncio.wait_for(peer.wait(), timeout=20), -signal.SIGXFSZ)
            finally:
                sending.cancel()
                (outcome,) = await asyncio.gather(sending, return_exceptions=True)
            # QUIC may have already reported the interruption before cancellation.
            if isinstance(outcome, BaseException):
                self.assertIsInstance(outcome, asyncio.CancelledError)
            else:
                self.assertTrue(outcome.is_error, outcome)
            async with asyncio.timeout(8):
                while list(sender.glob(".mcp-*")):
                    await asyncio.sleep(0.02)
            self.assertEqual(source.stat().st_nlink, 1)
            self.assertEqual(self.source.stat().st_nlink, 1)
            self.assertEqual((inbox / files[0]).read_bytes(), b"sample")
            self.assertFalse((inbox / files[1]).exists())
            (partial,) = (inbox / ".remotesend-v1").glob("*.part")
            self.assertEqual(partial.read_bytes(), payload[:limit])

            async with self.receiver(cli, sender, inbox, restart=True) as (_, restored):
                self.assertEqual(restored, device)
                allowed = (await session.call_tool("remotesend_devices")).structured_content["devices"]
                self.assertEqual([peer["id"] for peer in allowed], [device])
                for offset in (limit, len(payload)):
                    result = await session.call_tool("remotesend_send", args)
                    self.assertFalse(result.is_error, result)
                    body = result.structured_content
                    self.assertEqual(body["peer"], device)
                    self.assertEqual(body["route"], "direct")
                    self.assertEqual(body["bytes_sent"], len(payload) - offset)
                    first, second = body["files"]
                    self.assertEqual(
                        first,
                        {
                            "name": files[0],
                            "size": 6,
                            "resumed": 6,
                            "blake3": "15d61c69cbe868bcde776d350a56102fd8128d40415a8fefa508a53e9b8bf6d9",
                        },
                    )
                    self.assertEqual(
                        second, {"name": files[1], "size": len(payload), "resumed": offset, "blake3": digest}
                    )
                    self.assertEqual((inbox / files[1]).read_bytes(), payload)
                    self.assertFalse(partial.exists())
                    self.assertCountEqual([p.name for p in inbox.iterdir()], [".remotesend-v1", *files])
                    self.assertFalse(list(sender.glob(".mcp-*")))
                self.assertEqual(list(other.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
