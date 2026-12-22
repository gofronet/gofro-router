#!/usr/bin/env python3
"""Exercise the actual packaged SSH entry point against a private test tree."""
import json
import base64
import hashlib
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import tempfile

CORE = Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("CORE_BIN", CORE / "../../target/release/gofro-core")).resolve()
OWNER = "a" * 64


def main(root):
    private = root / "managed"
    current = root / "current"
    current.mkdir()
    (current / "gofro-core").symlink_to(EXE)
    shutil.copy(CORE / "profiles.py", current)
    subprocess.run(["python3", "-I", current / "profiles.py", private, "init",
                    "192.0.2.1", "vpn.test"], check=True)
    server = current / "server.json"
    (private / "server.json").rename(server)
    entry = current / "managed.py"
    entry.write_text((CORE / "managed.py").read_text()
                     .replace("/opt/gofro-core", str(root))
                     .replace("/run/gofro-core/status.json", str(root / "status"))
                     .replace("/usr/local/sbin/gofro-warp", str(root / "warp")))
    (root / "warp").write_text(
        """#!/bin/sh
set -eu
[ "$*" = "status gt0" ]
echo '{"installed":false,"enabled":false,"connected":false}'
""")
    (root / "systemctl").write_text(
        """#!/bin/sh
set -eu
case "$*" in
    "reload gofro-core.service") [ ! -e "$ROOT/fail-reload" ] ;;
    "restart gofro-core.service") touch "$ROOT/restarted" ;;
    *) exit 1 ;;
esac
"$ROOT/current/gofro-core" --server --check --config "$ROOT/current/server.json"
python3 -c 'import json,sys; print(json.dumps({"revision":json.load(open(sys.argv[1]))["revision"]}))' "$ROOT/current/server.json" > "$ROOT/status"
""")
    for binary in ("systemctl", "warp"):
        (root / binary).chmod(0o700)

    def command(cmd, name=None, fail=False, owner=OWNER):
        data = json.dumps({"name": name}) if name is not None else ""
        result = subprocess.run(["python3", "-I", entry, owner], input=data, text=True,
                                capture_output=True, timeout=10,
                                env=dict(os.environ, PATH=f"{root}:{os.environ['PATH']}",
                                         ROOT=str(root), SSH_ORIGINAL_COMMAND=cmd))
        assert fail == bool(result.returncode), (cmd, result.returncode, result.stderr)
        assert "BEGIN" not in result.stderr
        if fail:
            assert not result.stdout
        elif cmd == "version":
            assert result.stdout.startswith("gofro-core ")
        elif result.stdout:
            return json.loads(result.stdout)

    command("version")
    assert command("capabilities") == {"core_protocol": 2}
    router = command("create-router-profile")
    assert router["warp"] and router == command("create-router-profile")
    assert command("create-router-profile", owner="b"*64)["id"] != router["id"]
    assert not command("managed-status")["peers"]
    command("create-friend", " bad\nname ", fail=True)
    command("create-friend", "x"*1024, fail=True)
    command("create-friend", " Guest ")
    status = command("managed-status")
    assert "BEGIN" not in str(status) and "identity" not in str(status)
    guest, = status["peers"]
    assert guest["name"] == "Guest" and guest["can_share"]
    key = guest["public_key"]
    friend = command(f"friend-profile {key}")
    assert friend["id"] != router["id"] and not friend["warp"]
    for client in (router, friend):
        path = root / "client.json"
        path.write_text(json.dumps(client))
        path.chmod(0o600)
        subprocess.run([EXE, "--check", "--config", path], check=True)
        subprocess.run(["openssl", "verify", "-x509_strict", "-purpose", "sslclient",
                        "-CAfile", private / "ca.pem"], text=True,
                       input=client["identity"]["certificate"], check=True)
    command(f"rename-friend {key}", "Дом")
    assert command("managed-status")["peers"][0]["name"] == "Дом"
    owner_key = next(k for k, v in json.loads((private / "clients.json").read_text()).items()
                     if v["owner"] == OWNER)
    for cmd in ("friend-profile", "revoke-friend", "rename-friend"):
        command(f"{cmd} {owner_key}", fail=True)
    command(f"revoke-friend {key}")
    revoked, = command("managed-status")["peers"]
    assert revoked["revoked"] and not revoked["can_share"]
    command(f"friend-profile {key}", fail=True)
    command("restart-vpn; true", fail=True)
    command("managed-status", owner="foreign", fail=True)
    next_guest = command("create-profile")
    assert next_guest["id"] == friend["id"] and next_guest["identity"] != friend["identity"]
    assert not json.loads((private / "clients.json").read_text())[key].get("profile")
    def renew(client, fail=False):
        cert = ssl.PEM_cert_to_DER_cert(client["identity"]["certificate"])
        key = base64.b64encode(hashlib.sha256(cert).digest()).decode()
        return command(f"renew-router {key}", fail=fail)

    before = json.loads(server.read_text())
    assert renew(router) is None
    renew(next_guest, fail=True)
    renew(command("create-router-profile", owner="b"*64), fail=True)
    assert json.loads(server.read_text()) == before
    # Simulate the renewal window for the original certificates only.
    code = entry.read_text()
    entry.write_text(code.replace("def due(cert):", "def due(cert):\n    return cert in " +
                                  repr([router["identity"]["certificate"], before["identity"]["certificate"]]) + "\n"))
    replacement = renew(router)
    assert replacement["id"] != router["id"] and replacement["warp"]
    assert replacement["identity"]["ca"] == router["identity"]["ca"]
    assert renew(router) == replacement
    staged = json.loads(server.read_text())
    assert before["identity"] != staged["identity"]
    assert all(p in staged["peers"] for p in before["peers"])
    assert len(staged["peers"]) == len(before["peers"]) + 1
    assert renew(replacement) is None
    assert renew(replacement) is None
    renew(router, fail=True)
    after = json.loads(server.read_text())
    assert len(after["peers"]) == len(before["peers"])
    assert not any(p["id"] == router["id"] for p in after["peers"])
    assert command("create-router-profile") == replacement
    print("PASS: certificate renewal, retry before commit, old key retirement and owner isolation")
    # Interrupt revocation after replacing the allowlist. On the next command
    # the stale daemon must catch up and the old secret must disappear on disk.
    victim = next(p for p in after["peers"] if p["id"] == next_guest["id"])
    after["peers"].remove(victim)
    after["revision"] += 1
    pending = private / "reload-pending.json"
    pending.write_text(json.dumps(after["revision"]))
    server.write_text(json.dumps(after))
    (root / "fail-reload").touch()
    assert all(p["revoked"] for p in command("managed-status")["peers"])
    assert (root / "restarted").exists()
    assert json.loads((root / "status").read_text())["revision"] == after["revision"]
    saved = json.loads((private / "clients.json").read_text())
    assert not pending.exists() and all(v.get("profile") != next_guest for v in saved.values())
    # A routine status read must not start a deliberately stopped service.
    (root / "status").unlink()
    (root / "restarted").unlink()
    command("managed-status")
    assert not (root / "restarted").exists()
    print("PASS: interrupted revocation recovered, restart confirmed and retired credential removed")
    for secret in (server, private / "clients.json", private / "ca.key"):
        assert not secret.stat().st_mode & 0o077
    print("PASS: managed Core owner retries, friend issuance, rename, revocation and isolation")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        main(Path(tmp))
