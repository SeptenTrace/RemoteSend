#!/usr/bin/env python3
"""Fail closed before starting the private relay profile. Requires Python 3.11+."""

import ipaddress
import re
import ssl
import stat
import sys
import tomllib
from pathlib import Path
from urllib.parse import urlsplit


def require(ok, message):
    if not ok:
        raise ValueError(message)


def address(text):
    host, port = text.rsplit(":", 1)
    ip = ipaddress.ip_address(host.removeprefix("[").removesuffix("]"))
    require(0 < int(port) <= 65535, "invalid bind port")
    return ip, int(port)


def validate(config):
    require(config.get("enable_relay") is True, "relay disabled")
    require(set(config["access"]) == {"allowlist"}, "use only access.allowlist")
    ids = config["access"]["allowlist"]
    require(isinstance(ids, list) and ids, "add a nonempty access.allowlist")
    require(all(re.fullmatch("[0-9a-f]{64}", item) for item in ids), "use public endpoint IDs")
    require(len(ids) == len(set(ids)), "duplicate endpoint ID")
    require(config["min_protocol_version"] == "iroh-relay-v3", "require relay protocol v3")
    require(address(config["http_bind_addr"])[0].is_loopback, "HTTP must stay on loopback")
    if config.get("enable_metrics", True):
        require(address(config["metrics_bind_addr"])[0].is_loopback, "metrics must stay on loopback")

    urls = config["relay_urls"]
    require(isinstance(urls, list) and len(urls) == 1, "set one canonical relay URL")
    url = urlsplit(urls[0])
    require(
        url.scheme == "https" and url.hostname and url.hostname != "relay.example.com"
        and url.path == "/" and url.username is None and url.port != 0
        and "?" not in urls[0] and "#" not in urls[0],
        "use an explicit HTTPS origin ending in /",
    )
    tls = config["tls"]
    require(tls["cert_mode"] == "Manual", "expected manual TLS")
    require(not tls.get("dangerous_http_only", False), "HTTPS required")
    require(address(tls["https_bind_addr"])[1] == (url.port or 443), "HTTPS port mismatch")
    if config.get("enable_quic_addr_discovery", False):
        require(address(tls["quic_bind_addr"])[1] == 7842, "use UDP 7842 for address discovery")
    rx = config["limits"]["client"]["rx"]
    for key in ("bytes_per_second", "max_burst_bytes"):
        require(type(rx[key]) is int and 0 < rx[key] < 2**32, f"invalid {key}")

    cert, key = Path(tls["manual_cert_path"]), Path(tls["manual_key_path"])
    require(cert.is_absolute() and key.is_absolute(), "use absolute TLS paths")
    require(cert.is_file() and key.is_file(), "missing TLS certificate or key")
    require(stat.S_IMODE(key.stat().st_mode) in (0o600, 0o640), "use private key mode 0600 or 0640")
    # Verify that the daemon can load the supplied certificate and matching PEM key.
    ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER).load_cert_chain(cert, key, password=b"")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: check.py /path/to/relay.toml")
    try:
        path = Path(sys.argv[1])
        require(path.is_file() and path.stat().st_mode & 0o022 == 0, "invalid config file or permissions")
        with path.open("rb") as source:
            validate(tomllib.load(source))
    except (OSError, KeyError, ValueError, TypeError, AttributeError) as error:
        sys.exit(f"Relay preflight failed: {error}")
    print("RemoteSend relay preflight passed")
