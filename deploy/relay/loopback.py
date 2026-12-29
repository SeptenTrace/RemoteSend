#!/usr/bin/env python3
"""Exercise the private relay template locally. No root or public sockets needed."""

import argparse
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import tempfile
import time
import tomllib

from check import address, require, validate


def openssl(*args, stdin=None):
    return subprocess.run(
        ["openssl", *args], input=stdin, stdout=subprocess.PIPE, check=True, timeout=15
    ).stdout


def local_config(folder):
    key, cert = folder / "key.pem", folder / "cert.pem"
    openssl(
        "req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-x509", "-nodes",
        "-days", "1", "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
        "-keyout", str(key), "-out", str(cert),
    )
    key.chmod(0o600)
    # Generate a disposable public key. Never add a shared test ID to a real allowlist.
    secret = openssl("genpkey", "-algorithm", "ED25519")
    public_id = openssl("pkey", "-pubout", "-outform", "DER", stdin=secret)[-32:].hex()
    with socket.socket() as web, socket.socket() as metrics, socket.socket() as auxiliary:
        for sock in [web, metrics, auxiliary]:
            sock.bind(("127.0.0.1", 0))
        port = web.getsockname()[1]
        template = Path(__file__).with_name("relay.toml.example").read_text(encoding="utf-8")
        data = (
            template.replace("access.allowlist = []", f'access.allowlist = ["{public_id}"]')
            .replace("https://relay.example.com/", f"https://127.0.0.1:{port}/")
            .replace("0.0.0.0:443", f"127.0.0.1:{port}")
            .replace("0.0.0.0:7842", "127.0.0.1:7842")
            .replace("127.0.0.1:18080", f"127.0.0.1:{auxiliary.getsockname()[1]}")
            .replace("127.0.0.1:19090", f"127.0.0.1:{metrics.getsockname()[1]}")
            .replace('"/etc/remotesend-relay/privkey.pem"', json.dumps(str(key)))
            .replace('"/etc/remotesend-relay/fullchain.pem"', json.dumps(str(cert)))
        )
        parsed = tomllib.loads(data)
        validate(parsed)
        for bind in ["https_bind_addr", "quic_bind_addr"]:
            require(address(parsed["tls"][bind])[0].is_loopback, "refusing nonlocal bind")
        for bad in [{"access": {}}, {"access": {"allowlist": []}}, {"metrics_bind_addr": "0.0.0.0:9090"}]:
            try:
                validate({**parsed, **bad})
            except (ValueError, KeyError):
                continue
            raise RuntimeError("unsafe configuration passed validation")
        path = folder / "relay.toml"
        path.write_text(data, encoding="utf-8")
    return path, port, cert


def run(binary):
    version = subprocess.check_output([binary, "--version"], text=True, timeout=10).strip()
    require(version == "iroh-relay 1.7.0", "expected iroh-relay 1.7.0")
    with tempfile.TemporaryDirectory() as tmp:
        path, port, cert = local_config(Path(tmp).resolve())
        context = ssl.create_default_context(cafile=str(cert))
        with subprocess.Popen(
            [binary, "--config-path", path], env={**os.environ, "RUST_LOG": "warn"}
        ) as process:
            try:
                for _ in range(80):
                    require(process.poll() is None, "relay exited during startup")
                    conn = http.client.HTTPSConnection("127.0.0.1", port, timeout=2, context=context)
                    try:
                        conn.request("GET", "/ping")
                        require(conn.getresponse().status == 200, "unexpected TLS probe status")
                        print(f"{version} passed private configuration and loopback TLS checks")
                        return
                    except ConnectionRefusedError:
                        time.sleep(0.1)
                    finally:
                        conn.close()
                raise TimeoutError("local relay never became ready")
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGINT)
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="iroh-relay")
    run(parser.parse_args().binary)
