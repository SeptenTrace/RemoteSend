"""Only temporary profiles and synthetic files are used. No existing devices are contacted."""

import asyncio
import errno
import json
import os
import sys
import tempfile
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import patch

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.server.mcpserver.exceptions import ToolError

from server import make_server, stage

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
if (p/"fail").exists():
    print(json.dumps(dict(ok=False, error="PRIVATE")))
    sys.exit(1)
if args == ["devices"]:
    peers = [dict(id=i*64, name="Phone", online=True, route="direct", auto_accept=True) for i in "12"]
    print(json.dumps(dict(ok=True, peers=peers, inbox="PRIVATE", pending=["PRIVATE"])))
else:
    assert args[:4] == ["send", "--to", "1"*64, "--"]
    paths = [Path(s) for s in args[4:]]
    assert all(f.is_relative_to(p/"profile") and f.read_bytes() == b"sample" for f in paths)
    files = [dict(name=f.name, size=6, resumed=0, blake3="a"*64) for f in paths]
    print(json.dumps(dict(ok=True, peer=args[2], route="direct", files=files, bytes_sent=6*len(files),
                          bytes_per_second=123, extra="PRIVATE")))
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
        params = StdioServerParameters(command=sys.executable, args=args)
        async with (
            stdio_client(params) as channels,
            ClientSession(*channels, read_timeout_seconds=60) as session,
        ):
            await session.initialize()
            yield session

    async def test_stdio_tools_and_receipts(self):
        async with self.session(self.cli, self.home, PHONE) as session:
            tools = {t.name: t for t in (await session.list_tools()).tools}
            self.assertEqual(set(tools), {"remotesend_devices", "remotesend_send"})
            self.assertTrue(tools["remotesend_devices"].annotations.read_only_hint)
            self.assertFalse(tools["remotesend_send"].annotations.read_only_hint)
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
            self.assertNotIn("PRIVATE", str(result))
            self.assertEqual(self.source.stat().st_nlink, 1)
            self.assertFalse(list(self.home.glob(".mcp-*")))
            denied = await session.call_tool("remotesend_send", {"device_id": OTHER, "files": ["--help"]})
            self.assertTrue(denied.is_error)
            (self.root / "fail").touch()
            error = await session.call_tool("remotesend_devices")
            self.assertTrue(error.is_error)
            self.assertNotIn("PRIVATE", str(error))

    async def test_only_explicit_paired_ids(self):
        app = self.start()
        for target in [OTHER, "--help", PHONE[:8], "Phone", UNPAIRED]:
            with self.assertRaises(ToolError):
                await app.call_tool("remotesend_send", {"device_id": target, "files": ["--help"]})
        self.assertEqual((self.root / "calls").read_text().splitlines(), ['["devices"]'])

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

    @unittest.skipUnless(os.environ.get("REMOTESEND_TEST_CLI"), "set REMOTESEND_TEST_CLI for real QUIC")
    async def test_real_cli_over_stdio(self):
        cli = Path(os.environ["REMOTESEND_TEST_CLI"]).resolve(strict=True)
        sender, receiver, inbox = (self.root / p for p in ("sender", "receiver", "inbox"))
        base = [str(cli), "--json", "--relay", "off", "--home"]
        peer = await asyncio.create_subprocess_exec(
            *base,
            receiver,
            "--inbox",
            inbox,
            "invite",
            "--auto-accept",
            "--receive",
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            invite = json.loads(await asyncio.wait_for(peer.stdout.readline(), timeout=10))
            pairing = await asyncio.create_subprocess_exec(
                *base,
                sender,
                "pair",
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL,
            )
            output, _ = await asyncio.wait_for(
                pairing.communicate((invite["ticket"] + "\n").encode()), timeout=45
            )
            device = json.loads(output)["id"]
            self.assertEqual(device, invite["id"])
            async with self.session(cli, sender, device) as session:
                files = ["--help", "测试.bin"]
                payload = os.urandom(1024 * 1024 + 51)
                (self.box / files[1]).write_bytes(payload)
                result = await session.call_tool("remotesend_send", {"device_id": device, "files": files})
                self.assertFalse(result.is_error, result)
                self.assertEqual(result.structured_content["route"], "direct")
                self.assertEqual(result.structured_content["bytes_sent"], len(payload) + 6)
                self.assertEqual((inbox / files[1]).read_bytes(), payload)
                self.assertEqual((inbox / files[0]).read_bytes(), b"sample")
        finally:
            if peer.returncode is None:
                peer.terminate()
            await peer.wait()


if __name__ == "__main__":
    unittest.main()
