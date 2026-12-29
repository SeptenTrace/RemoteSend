"""An outbound-only stdio adapter for the RemoteSend CLI on macOS and Linux."""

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

HEX_256 = re.compile(r"[0-9a-f]{64}")
PATHS = {"direct": ("ipv6", "ipv4", "unknown"), "relay": ("relay", "unknown"), "unknown": ("unknown",)}
PATH_LABELS = ("ipv6", "ipv4", "relay", "unknown")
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


def connection_fields(report: dict) -> dict[str, str]:
    """A connection can switch paths between opening and the final snapshot."""
    fields = route_fields(report)
    if report.get("initial_path") in PATH_LABELS:
        fields["initial_path"] = report["initial_path"]
    return fields


def is_counter(value) -> bool:
    # bool is a subclass of int. Keep only counters the CLI can actually emit.
    return type(value) is int and 0 <= value < 2**64


def delivery_receipt(report: dict, device_id: str, sizes: list[int], require_direct_start: bool) -> dict:
    error = "Invalid receipt. Check the recipient before retrying."
    files = report.get("files")
    sent = report.get("bytes_sent")
    speed = report.get("bytes_per_second")
    require(
        report.get("peer") == device_id
        and isinstance(files, list)
        and len(files) == len(sizes)
        and is_counter(sent)
        and is_counter(speed),
        error,
    )
    verified = []
    for row, size in zip(files, sizes):
        require(isinstance(row, dict), error)
        name, digest, resumed = row.get("name"), row.get("blake3"), row.get("resumed")
        require(
            isinstance(name, str)
            and name not in ("", ".", "..")
            and not any(c in name for c in ("/", "\\", ":", "\x00"))
            and isinstance(digest, str)
            and HEX_256.fullmatch(digest)
            and is_counter(row.get("size"))
            and row["size"] == size
            and is_counter(resumed)
            and resumed <= size,
            error,
        )
        verified.append({"name": name, "size": size, "resumed": resumed, "blake3": digest})
    require(sent == sum(row["size"] - row["resumed"] for row in verified), error)
    receipt = {
        "peer": device_id,
        "bytes_sent": sent,
        "bytes_per_second": speed,
        **connection_fields(report),
        "files": verified,
    }
    attempts = report.get("attempts")
    if is_counter(attempts) and 1 <= attempts <= 3:
        receipt["attempts"] = attempts
    for key in ("elapsed_ms", "payload_bytes_written", "path_changes"):
        value = report.get(key)
        if is_counter(value) and (key != "payload_bytes_written" or value >= sent):
            receipt[key] = value
    # A retry can reuse every byte even when the initial attempt wrote data.
    # Keep missing fields absent for older CLIs.
    written = receipt.get("payload_bytes_written", sent)
    payload = report.get("payload_path")
    if require_direct_start:
        require(payload in ("ipv4", "ipv6") or (payload is None and written == 0), error)
    if "payload_path" in report and (payload in PATH_LABELS or (payload is None and written == 0)):
        receipt["payload_path"] = payload
    return receipt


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
    require(allowed and all(HEX_256.fullmatch(i) for i in allowed), "Specify full lowercase device IDs.")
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
            with anyio.fail_after(12 * 3600 if args[0] == "send" else 90):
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
        if (
            proc.returncode != 0
            and args[0] == "send"
            and "--require-direct-start" in args
            and isinstance(data, dict)
            and data.get("ok") is False
            and data.get("code") == "direct_required"
        ):
            raise ToolError(
                "No direct path was available to start sending new file data. "
                "Retry the same files when a direct path is available."
            )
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

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True, openWorldHint=True))
    async def remotesend_probe(device_id: str, ipv6_only: bool = False) -> dict[str, object]:
        """Check one approved full device ID without sending files. ipv6_only disables relay and IPv4."""
        require(device_id in allowed, "Device ID is not allowed.")
        flags = ["--ipv6-only"] if ipv6_only else []
        async with lock:
            result = await invoke("probe", "--to", device_id, "--wait", "6", *flags)
        elapsed = result.get("elapsed_ms")
        require(
            result.get("peer") == device_id and type(elapsed) is int and elapsed >= 0,
            "Invalid probe response.",
        )
        report = {"peer": device_id, "elapsed_ms": elapsed, **connection_fields(result)}
        attempts = result.get("attempts")
        if type(attempts) is int and attempts in (1, 2):
            report["attempts"] = attempts
        return report

    @server.tool(annotations=ToolAnnotations(readOnlyHint=False, destructiveHint=False, openWorldHint=True))
    async def remotesend_send(
        device_id: str, files: list[str], ipv6_only: bool = False, require_direct_start: bool = False
    ) -> dict[str, object]:
        """Send 1–128 relative outbox files to an approved full ID. ipv6_only disables relay and IPv4.
        require_direct_start allows relay negotiation but requires direct IP to start data on each connection.
        The path can change during transfer.
        """
        require(device_id in allowed, "Device ID is not allowed.")
        require(1 <= len(files) <= 128 and len(set(files)) == len(files), "Provide 1–128 distinct paths.")
        flags = ["--ipv6-only"] if ipv6_only else []
        if require_direct_start:
            flags.append("--require-direct-start")
        async with lock:
            # Both flags require a CLI that never resolves a full ID as an
            # alias. For older CLIs keep the exact pairing check before sending.
            if not flags:
                require(any(p["id"] == device_id for p in await devices()), "Device ID is not paired.")
            try:
                with tempfile.TemporaryDirectory(prefix=".mcp-", dir=home) as staging:
                    paths = [
                        await anyio.to_thread.run_sync(stage, root_fd, path, Path(staging) / str(i))
                        for i, path in enumerate(files)
                    ]
                    sizes = [path.stat().st_size for path in paths]
                    result = await invoke("send", "--to", device_id, *flags, "--", *map(str, paths))
            except OSError:
                raise ToolError(
                    "Cannot stage files. Check outbox paths, permissions and free space."
                ) from None
            return delivery_receipt(result, device_id, sizes, require_direct_start)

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
