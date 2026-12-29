"""CI-only smoke test on a disposable desktop. No remote service is enabled."""

import ctypes
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path


def check_bridge(library: Path) -> None:
    lib = ctypes.CDLL(str(library))
    command = lib.remotesend_command_v1
    command.argtypes = [ctypes.c_char_p]
    command.restype = ctypes.c_void_p
    free = lib.remotesend_free_v1
    free.argtypes = [ctypes.c_void_p]
    free.restype = None
    ptr = command(b'{"op":"status"}')
    if not ptr:
        sys.exit("Empty bridge response")
    try:
        if json.loads(ctypes.string_at(ptr)) != {
            "ok": True,
            "data": {"running": False},
        }:
            sys.exit("Unexpected initial service state")
    finally:
        free(ptr)
    print("Native bridge loaded and remote service off by default.")


def listening() -> bool:
    with socket.socket() as sock:
        sock.settimeout(0.5)
        return sock.connect_ex(("127.0.0.1", 53319)) == 0


def smoke(directory: Path) -> None:
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("Run this check only on a fresh GitHub-hosted runner.")
    if os.name == "nt":
        binary = directory / "remotesend_app.exe"
        bridge = directory / "rust_lib_localsend_app.dll"
    else:
        binary = directory / "remotesend_app"
        bridge = directory / "lib/librust_lib_localsend_app.so"
    check_bridge(bridge)
    if listening():
        sys.exit("Test port already in use")
    with subprocess.Popen([str(binary)], cwd=directory) as process:
        try:
            for _ in range(90):
                time.sleep(0.5)
                if process.poll() is not None:
                    sys.exit(f"App exited during startup ({process.returncode})")
                if listening():
                    print("App started and LAN service is listening.")
                    return
            sys.exit("Timed out waiting for the LAN service")
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(10)
                except subprocess.TimeoutExpired:
                    process.kill()


if __name__ == "__main__":
    smoke(Path(sys.argv[1]).resolve(strict=True))
