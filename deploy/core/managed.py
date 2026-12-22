#!/usr/bin/python3 -I
"""Restricted SSH command for a dedicated, managed Core VPS."""
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import ssl
import subprocess
import sys
import time
import unicodedata

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from profiles import issue, save

ROOT = Path("/opt/gofro-core")
STATUS = Path("/run/gofro-core/status.json")
WARP = "/usr/local/sbin/gofro-warp"
UNIT = "gofro-core.service"
RENEW_BEFORE = 30 * 86400


def run(*args, timeout=30):
    return subprocess.check_output(args, timeout=timeout, text=True, stdin=subprocess.DEVNULL)


def name_input():
    raw = sys.stdin.buffer.read(1025)
    if len(raw) > 1024:
        raise ValueError()
    name = json.loads(raw)["name"].strip()
    if not 1 <= len(name) <= 60 or any(unicodedata.category(c) == "Cc" for c in name):
        raise ValueError()
    return name


def applied(revision):
    try:
        return json.loads(STATUS.read_text())["revision"] == revision
    except (OSError, KeyError, ValueError):
        return False


def confirm(revision):
    # systemd's kill command only acknowledges signal delivery. Confirm that
    # the daemon actually published this generation before returning success.
    for _ in range(50):
        if applied(revision):
            return
        time.sleep(0.1)
    raise RuntimeError("reload not confirmed")


def activate(revision):
    try:
        run("systemctl", "reload", UNIT)
        confirm(revision)
    except Exception:
        # A failed revocation cannot leave the old allowlist serving forever.
        run("systemctl", "restart", UNIT)
        confirm(revision)


def publish(path, server):
    pending = ROOT / "managed/reload-pending.json"
    server["revision"] = server.get("revision", 0) + 1
    save(pending, server["revision"])
    save(path, server)
    activate(server["revision"])
    pending.unlink()


def key_for(cert):
    der = ssl.PEM_cert_to_DER_cert(cert)
    return base64.b64encode(hashlib.sha256(der).digest()).decode()


def due(cert):
    end = subprocess.check_output(["openssl", "x509", "-noout", "-enddate"],
                                  input=cert, text=True, timeout=5).strip()
    return ssl.cert_time_to_seconds(end.removeprefix("notAfter=")) <= time.time() + RENEW_BEFORE


def dispatch(command, owner):
    private = ROOT / "managed"
    server_path = ROOT / "current/server.json"
    server = json.loads(server_path.read_text())
    endpoint = json.loads((private / "endpoint.json").read_text())
    records_path = private / "clients.json"
    records = json.loads(records_path.read_text()) if records_path.exists() else {}
    active = {key_for(p["certificate"]): p for p in server["peers"]}
    # A previous SSH process could have died after publishing server.json
    # but before SIGHUP. Never confirm a revocation or return a staged key
    # while the running daemon is still using the old permissions.
    pending = private / "reload-pending.json"
    if pending.exists():
        revision = server.get("revision", 0)
        if json.loads(pending.read_text()) == revision and not applied(revision):
            activate(revision)
        pending.unlink()
    # The allowlist is authoritative after a crash between atomic file writes.
    scrubbed = False
    for key in records.keys() - active.keys():
        if records[key].pop("profile", None) is not None:
            scrubbed = True
    if not active.keys() <= records.keys():
        raise ValueError("unmanaged peer")
    if scrubbed:
        save(records_path, records)
    if command == "managed-status":
        peers = [dict(public_key=k, name=v["name"], revoked=k not in active,
                      can_share=k in active and "profile" in v)
                 for k, v in records.items() if not v.get("owner")]
        version = run(HERE / "gofro-core", "--version").strip().split()[1]
        warp = json.loads(run(WARP, "status", "gt0"))
        return dict(version=version, peers=peers, warp=warp)
    renewal = re.fullmatch(r"renew-router ([A-Za-z0-9+/]{43}=)", command)
    if renewal or command in ("create-router-profile", "create-profile", "create-friend"):
        router = bool(renewal) or command == "create-router-profile"
        if router:
            owned = [key for key, record in records.items()
                     if key in active and record.get("owner") == owner]
            if renewal and renewal[1] not in owned:
                raise ValueError("unknown owner certificate")
            if due(server["identity"]["certificate"]):
                identity = issue(private, endpoint["server_name"], True)
                if identity["ca"] != server["identity"]["ca"]:
                    raise ValueError("unexpected CA")
                server["identity"] = identity
                publish(server_path, server)
            # The router reports the certificate in its committed configuration.
            # Keep the old address authorized through probe, activation and save;
            # retrying before the save returns the same staged credential.
            if owned:
                latest = owned[-1]
                if renewal and renewal[1] == latest and len(owned) > 1:
                    for old in owned[:-1]:
                        server["peers"].remove(active.pop(old))
                        del records[old]
                    publish(server_path, server)
                    save(records_path, records)
                if not due(active[latest]["certificate"]):
                    if renewal and renewal[1] == latest:
                        return None
                    return records[latest]["profile"]
                if len(owned) > 1 and (not renewal or renewal[1] != latest):
                    # A staged certificate expired during a long offline period.
                    # Retain the last confirmed address and retire only the offer.
                    server["peers"].remove(active.pop(latest))
                    del records[latest]
                    publish(server_path, server)
                    save(records_path, records)
        name = name_input() if command == "create-friend" else "Router" if router else "Guest"
        used = {peer["id"] for peer in active.values()}
        client_id = next(i for i in range(2, 255) if i not in used)
        identity = issue(private, f"client-{client_id}")
        profile = dict(mode="client", id=client_id, warp=router, identity=identity, **endpoint)
        cert = identity["certificate"]
        records[key_for(cert)] = dict(name=name, owner=owner if router else None, profile=profile)
        save(records_path, records)
        server["peers"].append(dict(id=client_id, warp=router, certificate=cert))
        publish(server_path, server)
        return profile if command != "create-friend" else None
    match = re.fullmatch(r"(friend-profile|rename-friend|revoke-friend) ([A-Za-z0-9+/]{43}=)", command)
    if not match:
        raise ValueError()
    action, key = match.groups()
    record = records[key]
    if record.get("owner") or key not in active:
        raise ValueError()
    if action == "friend-profile":
        return record["profile"]
    if action == "rename-friend":
        record["name"] = name_input()
    else:
        server["peers"].remove(active[key])
        publish(server_path, server)
        record.pop("profile")
    save(records_path, records)


def main():
    os.umask(0o077)
    if len(sys.argv) != 2 or not re.fullmatch("[a-f0-9]{64}", sys.argv[1]):
        raise ValueError()
    command = os.environ.get("SSH_ORIGINAL_COMMAND", "")
    if command == "capabilities":
        print('{"core_protocol":2}')
        return
    if command == "update":
        run(HERE / "gofro-server-install", "--core-update", timeout=900)
        return
    with (ROOT / "install.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if HERE != (ROOT / "current").resolve():
            raise RuntimeError("release changed")
        if command == "version":
            print(run(HERE / "gofro-core", "--version").strip())
        elif command == "restart-vpn":
            run("systemctl", "restart", UNIT)
        elif command in ("enable-warp", "disable-warp"):
            run(WARP, "enable-core" if command == "enable-warp" else "disable", "gt0", timeout=900)
        else:
            result = dispatch(command, sys.argv[1])
            if result is not None:
                print(json.dumps(result))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        sys.exit("Core management command failed")
