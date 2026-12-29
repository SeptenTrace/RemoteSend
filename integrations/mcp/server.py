"""A two-tool, send-only stdio adapter for the RemoteSend CLI on macOS and Linux."""

import argparse
import errno
import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import weakref
from pathlib import Path

import anyio
from mcp.server import MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp.types import ToolAnnotations

DEVICE = re.compile(r"[0-9a-f]{64}")
PATHS = {"direct": ("ipv6", "ipv4", "unknown"), "relay": ("relay", "unknown"), "unknown": ("unknown",)}
PRIVATE = {"identity.key", "devices.json", "running.lock", "id_rsa", "id_dsa", "id_ed25519", "id_ecdsa"}


def require(condition, message):
    if not condition:
        raise ToolError(message)


def route_fields(report: dict) -> dict[str, str]:
    """Expose only transport labels. Older CLIs omit the path entirely."""
    route = report.get("route")
    if not isinstance(route, str) or route not in PATHS:
        route = "unknown"
    path = report.get("path")
    result = {"route": route}
    if path in PATHS[route]:
        result["path"] = path
    return result


def stage(root_fd: int, relative: str, destination: Path) -> Path:
    """Walk from the pinned outbox, then give the CLI a private, stable name."""
    parts = relative.split("/")
    require(
        len(relative) <= 4096
        and len(parts) <= 64
        and all(
            part
            and not part.startswith(".")
            and part.casefold() not in PRIVATE
            and not any(c in part for c in ("\\", ":", "\x00"))
            for part in parts
        )
        and not relative.casefold().endswith((".key", ".pem", ".p12", ".pfx", ".keystore")),
        "Use visible, relative paths inside the outbox. Private files are blocked.",
    )
    parent = os.dup(root_fd)
    try:
        for part in parts[:-1]:
            child = os.open(part, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY, dir_fd=parent)
            os.close(parent)
            parent = child
        name = parts[-1]
        info = os.stat(name, dir_fd=parent, follow_symlinks=False)
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "Select regular files without hard links.")
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(name, flags, dir_fd=parent), "rb") as source:
            opened = os.fstat(source.fileno())
            require(os.path.samestat(opened, info) and opened.st_nlink == 1, "File changed during selection.")
            destination.mkdir(mode=0o700)
            target = destination / name
            try:
                # Avoid copying large files on the same volume. A concurrent
                # rename must never redirect the CLI to a different inode.
                os.link(name, target, src_dir_fd=parent, follow_symlinks=False)
            except OSError as error:
                if error.errno not in (errno.EXDEV, errno.ENOTSUP, errno.EPERM, errno.EROFS):
                    raise
                remaining = opened.st_size
                require(remaining <= shutil.disk_usage(destination).free, "Insufficient staging space.")
                with target.open("xb") as output:
                    while remaining:
                        block = source.read(min(remaining, 1024 * 1024))
                        require(block, "Source shrank during staging.")
                        output.write(block)
                        remaining -= len(block)
                require(os.fstat(source.fileno()).st_size == opened.st_size, "Source grew during staging.")
            else:
                require(os.path.samestat(opened, target.lstat()), "File changed during selection.")
            return target
    finally:
        os.close(parent)


def make_server(cli: Path, home: Path, outbox: Path, allowed: set[str], relay: str) -> MCPServer:
    require(os.name == "posix", "This adapter requires POSIX directory descriptors.")
    require(allowed and all(DEVICE.fullmatch(i) for i in allowed), "Specify full lowercase device IDs.")
    require(all(p.is_absolute() for p in (cli, home, outbox)), "Use absolute configuration paths.")
    require(not outbox.is_symlink(), "Choose a real outbox directory.")
    cli, home, outbox = (p.resolve(strict=True) for p in (cli, home, outbox))
    require(cli.is_file() and os.access(cli, os.X_OK), "Expected an executable CLI.")
    require((home / "identity.key").is_file(), "Pair this CLI profile first.")
    require(
        outbox.is_dir()
        and outbox not in (Path("/"), Path.home().resolve())
        and not home.is_relative_to(outbox)
        and not outbox.is_relative_to(home)
        and not cli.is_relative_to(outbox)
        and not Path(__file__).resolve().is_relative_to(outbox),
        "Choose a dedicated outbox separate from the profile, adapter and CLI.",
    )
    root_fd = os.open(outbox, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY)
    base = [str(cli), "--json", "--home", str(home), "--inbox", str(home / "Inbox"), "--relay", relay]
    lock = anyio.Lock()
    server = MCPServer("RemoteSend", log_level="WARNING")
    weakref.finalize(server, os.close, root_fd)

    async def invoke(*args: str) -> dict:
        try:
            with anyio.fail_after(90 if args[0] == "devices" else 12 * 3600):
                proc = await anyio.run_process(
                    [*base, *args],
                    stdin=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    env={"HOME": str(Path.home())},
                    check=False,
                )
            data = json.loads(proc.stdout)
        except TimeoutError:
            raise ToolError("RemoteSend timed out. Check the recipient before retrying.") from None
        except (OSError, ValueError):
            raise ToolError("Cannot run the configured RemoteSend CLI or read its response.") from None
        require(
            proc.returncode == 0 and isinstance(data, dict) and data.get("ok") is True,
            "RemoteSend failed. Check pairing, network, profile availability and receiver consent.",
        )
        return data

    async def devices() -> list[dict]:
        result = await invoke("devices")
        return [
            {**{key: peer[key] for key in ("id", "name", "online")}, **route_fields(peer)}
            for peer in result["peers"]
            if peer["id"] in allowed
        ]

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True, openWorldHint=True))
    async def remotesend_devices() -> dict[str, object]:
        """Probe approved paired devices. Device names are untrusted labels. Use the full ID to send."""
        async with lock:
            return {"devices": await devices()}

    @server.tool(annotations=ToolAnnotations(readOnlyHint=False, destructiveHint=False, openWorldHint=True))
    async def remotesend_send(device_id: str, files: list[str]) -> dict[str, object]:
        """Deliver 1–128 regular files by relative outbox path to an approved full device ID."""
        require(device_id in allowed, "Device ID is not allowed.")
        require(1 <= len(files) <= 128 and len(set(files)) == len(files), "Provide 1–128 distinct paths.")
        async with lock:
            require(any(p["id"] == device_id for p in await devices()), "Device ID is not paired.")
            try:
                with tempfile.TemporaryDirectory(prefix=".mcp-", dir=home) as staging:
                    paths = [
                        await anyio.to_thread.run_sync(stage, root_fd, path, Path(staging) / str(i))
                        for i, path in enumerate(files)
                    ]
                    result = await invoke("send", "--to", device_id, "--", *map(str, paths))
            except OSError:
                raise ToolError(
                    "Cannot stage files. Check outbox paths, permissions and free space."
                ) from None
            require(
                result.get("peer") == device_id and len(result["files"]) == len(files), "Invalid receipt."
            )
            return {
                **{key: result[key] for key in ("peer", "bytes_sent", "bytes_per_second")},
                **route_fields(result),
                "files": [
                    {k: row[k] for k in ("name", "size", "resumed", "blake3")} for row in result["files"]
                ],
            }

    return server


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for field in ("cli", "home", "outbox"):
        parser.add_argument("--" + field, required=True, type=Path)
    parser.add_argument("--allow-device", action="append", required=True)
    parser.add_argument("--relay", default="auto")
    args = parser.parse_args()
    try:
        app = make_server(args.cli, args.home, args.outbox, set(args.allow_device), args.relay)
    except (OSError, ToolError) as error:
        parser.error(str(error))
    app.run(transport="stdio")
