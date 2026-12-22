#!/usr/bin/env python3
"""Offline enrollment for gofro-core. Only distribute the individual JSON files."""
import argparse
import fcntl
import ipaddress
import json
import os
from pathlib import Path
import re
import ssl
import subprocess
import tempfile
import time


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL)


def save(path, value):
    with tempfile.NamedTemporaryFile(dir=path.parent, mode="w", delete=False) as f:
        json.dump(value, f, indent=2)
        f.write("\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name, path)
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def issue(directory, name, server=False):
    # Do not silently issue a profile beyond the end of the trust anchor's life.
    expiry = subprocess.check_output(["openssl", "x509", "-in", directory / "ca.pem",
                                      "-enddate", "-noout"], text=True).strip()
    until = ssl.cert_time_to_seconds(expiry.removeprefix("notAfter="))
    days = min(365, int((until - time.time() - 60) // 86400))
    if days <= 30:
        raise ValueError("CA expires soon; enroll a new CA and clients")
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        key, csr, cert, ext = (Path(tmp) / s for s in ("key", "csr", "cert", "ext"))
        usage = "serverAuth" if server else "clientAuth"
        extensions = ("basicConstraints=critical,CA:FALSE\n"
                      "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n"
                      f"extendedKeyUsage={usage}\nkeyUsage=critical,digitalSignature\n")
        if server:
            extensions += f"subjectAltName=DNS:{name}\n"
        ext.write_text(extensions)
        openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
                "-nodes", "-subj", f"/CN={name[:64]}", "-keyout", key, "-out", csr)
        openssl("x509", "-req", "-in", csr, "-CA", directory / "ca.pem",
                "-CAkey", directory / "ca.key", "-days", str(days), "-extfile", ext, "-out", cert)
        return dict(ca=(directory / "ca.pem").read_text(),
                    certificate=cert.read_text(), private_key=key.read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    sub = parser.add_subparsers(dest="action", required=True)
    init = sub.add_parser("init")
    init.add_argument("ip", type=ipaddress.IPv4Address)
    init.add_argument("name")
    init.add_argument("--port", type=int, default=443)
    add = sub.add_parser("add")
    add.add_argument("--warp", action="store_true", help="authorize the secondary WARP identity")
    add.add_argument("id", type=int)
    sub.add_parser("revoke").add_argument("id", type=int)
    sub.add_parser("renew-server", help="replace the TLS key pair under the same CA")
    args = parser.parse_args()
    os.umask(0o077)
    directory = args.directory
    server_path = directory / "server.json"
    if args.action == "init":
        if args.ip.is_unspecified or args.ip.is_multicast or int(args.ip) == 0xffffffff:
            parser.error("invalid IPv4 endpoint")
        if not (1 <= args.port <= 65535 and len(args.name) <= 253 and "." in args.name
                and all(re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", label)
                        for label in args.name.split(".")) and not args.name.replace(".", "").isdigit()):
            parser.error("expected a DNS name and port 1..65535")
        directory.mkdir(mode=0o700)
        openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
                "-nodes", "-days", "1825", "-subj", "/CN=Gofro private CA",
                "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext", "subjectKeyIdentifier=hash",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout", directory / "ca.key", "-out", directory / "ca.pem")
        save(directory / "endpoint.json",
             dict(endpoint=f"{args.ip}:{args.port}", server_name=args.name))
        save(server_path, dict(mode="server", listen=f"0.0.0.0:{args.port}",
                               identity=issue(directory, args.name, True), peers=[]))
        return
    if args.action != "renew-server" and not 2 <= args.id <= 254:
        parser.error("id must be in 2..254")
    if directory.stat().st_mode & 0o077:
        parser.error("private directory required (0700)")
    with (directory / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        server = json.loads(server_path.read_text())
        server["revision"] = server.get("revision", 0) + 1
        if args.action == "renew-server":
            name = json.loads((directory / "endpoint.json").read_text())["server_name"]
            identity = issue(directory, name, True)
            if identity["ca"] != server["identity"]["ca"]:
                parser.error("unexpected CA")
            server["identity"] = identity
            save(server_path, server)
            print("Replace the VPS profile and reload gofro-core to rotate the server certificate.")
            return
        client = directory / f"client-{args.id}.json"
        peers = server["peers"]
        found = any(p["id"] == args.id for p in peers)
        if args.action == "revoke":
            if not found:
                parser.error("unknown peer")
            server["peers"] = [p for p in peers if p["id"] != args.id]
            save(server_path, server)
            client.unlink(missing_ok=True)
            print("Replace the VPS profile and reload gofro-core to apply revocation.")
            return
        if found or client.exists():
            parser.error("id already enrolled")
        identity = issue(directory, f"client-{args.id}")
        endpoint = json.loads((directory / "endpoint.json").read_text())
        save(client, dict(mode="client", id=args.id, warp=args.warp, identity=identity, **endpoint))
        peers.append(dict(id=args.id, warp=args.warp, certificate=identity["certificate"]))
        save(server_path, server)
        print(f"VPS: {server_path}; client: {client}")


if __name__ == "__main__":
    main()
