#!/usr/bin/env python3
"""Exercise the renewal worker and an isolated gateway with locally generated PEMs."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import renew
import smoke


def issue(path, days):
    conf = path / "leaf.conf"
    conf.write_text("""[req]
prompt=no
distinguished_name=dn
x509_extensions=ext
[dn]
CN=demo.example
[ext]
subjectAltName=DNS:demo.example
basicConstraints=critical,CA:FALSE
extendedKeyUsage=serverAuth
""")
    subprocess.run(["openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                    "-config", str(conf), "-days", str(days), "-out", str(path / "fullchain.pem"),
                    "-keyout", str(path / "privkey.pem")], check=True, capture_output=True, timeout=20)


def install(path, token):
    temp = path.with_suffix(".new")
    with temp.open("x") as target:
        os.fchmod(target.fileno(), 0o600)
        target.write(token)
    os.replace(temp, path)


@contextmanager
def watch(options):
    proc = subprocess.Popen([sys.executable, "-I", "-u", str(SCRIPTS / "renew.py"),
                             "--watch", "--interval-hours", "1", "--renew-before-days", "7", *options],
                            stdin=subprocess.DEVNULL, env={k:v for k,v in os.environ.items()
                                                            if not k.startswith("GATEPINE_")})
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.terminate()
        try:
            code = proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        smoke.check(code == 0, "renewal worker did not stop cleanly")


def expect(proc, report, status, revision, timeout=20):
    start = time.monotonic()
    while time.monotonic() - start < timeout:
        smoke.check(proc.poll() is None, "renewal worker exited before receipt")
        if report.is_file():
            row = json.loads(report.read_bytes())
            smoke.check(row["status"] != "failed", "renewal check failed")
            if row["status"] == status:
                smoke.check(row.get("revision") == revision and "lastVerifiedAt" in row
                            and "nextCheckAt" in row, "unexpected receipt fields")
                print(json.dumps({"status":status,"revision":revision,"elapsed":round(time.monotonic()-start,2)}),
                      flush=True)
                return row
        time.sleep(.2 if timeout < 60 else 2)
    raise RuntimeError("renewal check overdue")


def exercise(root, binary, hourly):
    ports = smoke.fixture_ports()
    data, reports, source = (root / name for name in ("data", "reports", "source"))
    for p in (data, reports, source):
        p.mkdir(mode=0o700)
    password = smoke.random_password()
    token, report = root / "rotation.key", reports / "demo.json"
    common = ["--id", "demo", "--sni", "demo.example", "--listener", "edge", "--warn-days", "0",
              "--admin", "http://127.0.0.1:" + str(ports["admin"]), "--port", str(ports["secure"]),
              "--token-file", str(token), "--apply", "--pem-dir", str(source), "--status-dir", str(reports),
              "--ca-file", str(source / "fullchain.pem")]
    issue(source, 3)
    def gateway(initialized):
        return smoke.gateway(binary, data, ports["admin"], initialized,
                             extra_env={"GATEPINE_RENEWAL_DIR": str(reports)})

    with gateway(False) as guest:
        admin = guest.session("rotator", password, "admin", bootstrap=True)
        grant = admin.call("/tokens", {"name":"demo","role":"admin","ttlDays":1,
                           "scopes":["config:read","config:write","certificates:write"]})
        install(token, grant["token"])
        create = ["--create-bind", "127.0.0.1", "--create-port", str(ports["secure"]), "--allow-warnings"]
        smoke.check(renew.run(renew.parser().parse_args(common + create)) == 0, "initial deployment")
        args = renew.parser().parse_args(common)
        old = renew.probe(args)
        with watch(common) as proc:
            first = expect(proc, report, "unchanged", 1)
            rotated = admin.call("/tokens/" + grant["id"] + "/rotate", {})
            install(token, rotated["token"])
            fail_old = smoke.Admin(ports["admin"], grant["token"])
            fail_old.call("/me", expected=(401,))
            issue(source, 60)
            if hourly:
                next_row = expect(proc, report, "deployed", 2, 3730)
                smoke.check(first["nextCheckAt"] <= next_row["attemptedAt"], "timer ran early")
        if not hourly:
            with watch(common) as proc:
                next_row = expect(proc, report, "deployed", 2)
        fresh = renew.probe(args)
        smoke.check(old != fresh and fresh == renew.inspect(source, args.sni, args.ca_file)[2], "leaf mismatch")
        smoke.check(admin.call("/config")["revision"] == 2, "unexpected revision")

    with gateway(True) as guest, watch(common) as proc:
        admin = guest.session("rotator", password, "admin")
        final = expect(proc, report, "not_due", 2)
        smoke.check(next_row["lastVerifiedAt"] == final["lastVerifiedAt"], "verification timestamp changed")
        renewal = admin.call("/certificates")[0]["renewal"]
        smoke.check(renewal["status"] == "not_due" and "nextCheckAt" in renewal, "restart status")
        smoke.check(admin.call("/config")["revision"] == 2 and renew.probe(args) == fresh, "restart mismatch")
    print("PASS", "hourly" if hourly else "restart", "rotation, key replacement, receipt, SNI and restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--wait-one-hour", action="store_true", help="observe a real scheduled check")
    args = parser.parse_args()
    if os.name != "posix" or not shutil.which("openssl") or not args.binary.is_file():
        parser.error("requires POSIX, openssl and a local gateway binary")
    with tempfile.TemporaryDirectory(prefix="gp-rotation-") as folder:
        exercise(Path(folder), args.binary.resolve(), args.wait_one_hour)
