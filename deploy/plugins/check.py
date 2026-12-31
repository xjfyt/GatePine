"""In-container checks. The host launcher owns all lifecycle and credentials."""
import contextlib
import http.client
import http.server
import json
import os
from pathlib import Path
import runpy
import sqlite3
import sys
import threading

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))
from smoke import Admin, HOST, LOCAL, TIMEOUT, check, fetch, random_password  # noqa: E402

fixture = runpy.run_path(str(SCRIPTS / "plugin-smoke.py"))
wait_until = fixture["wait_until"]
WEB, ORIGIN = 18080, 19090


class Origin(fixture["Origin"]):
    # Each phase owns a different loopback fixture on the same port. Do not
    # leave an idle upstream transport in the pool across checker processes.
    def end_headers(self):
        self.send_header("Connection", "close")
        super().end_headers()


def mark(phase):
    # The host reports only these markers on failure.
    print("CHECK " + phase, file=sys.stderr, flush=True)


def commit(admin, base, draft):
    change = {"baseRevision": base, "config": draft, "reason": "Plugin lab"}
    admin.call("/preview", change)
    check(admin.call("/publish", change)["revision"] == base + 1, "unexpected publication")


def counters(admin):
    return admin.call("/metrics")["plugins"]


def plugins(admin, revision, *configured):
    snapshot = admin.call("/metrics/plugins")
    check(snapshot["enabled"] and snapshot["revision"] == revision and not snapshot["evictions"],
          "plugin host or revision")
    rows = {row["id"]: row for row in snapshot["rows"]}
    check(len(rows) == len(snapshot["rows"])
          and {name for name, row in rows.items() if row["configured"]} == set(configured),
          "plugin references")
    return rows


def settled(admin, revision, *configured, first, second=0, pending=0):
    # Only v1 can be streaming here. Check each meter against the global view
    # before reading the two independent ledgers.
    def delivered():
        metrics = counters(admin)
        if (metrics["reportAcknowledged"], metrics["reportPending"], metrics["reportFailed"]) != (
                first + second, pending, 0):
            return False
        rows = plugins(admin, revision, *configured)
        for name, count, held in (("meter-v1", first, pending), ("meter-v2", second, 0)):
            if name == "meter-v2" and revision == 1:
                check(name not in rows, "unreferenced socket was listed")
                continue
            row = rows[name]
            if not (row["sampled"] and row["inFlight"] == 0 and row["reportPending"] == held
                    and row["reportAcknowledged"] == count and row["reportFailed"] == 0
                    and row["lastReport"] == ("acknowledged" if count else None)):
                return False
        return True

    wait_until(delivered, "per-plugin meter acknowledgement")


def ledger(version, expected):
    path = Path("/ledger", version, "meter/usage.sqlite")
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT request_id, revision, route, input_tokens, output_tokens,"
                          " status, policy, consumer_policy, consumer FROM events").fetchall()
    check(len(rows) == len(expected) and {r[0]: r[1:5] for r in rows} == expected, "report attribution")
    check(all(r[5:] == (200, "usage", "keys", "team") for r in rows), "report identity")


def switch(admin, origin, values):
    mark("initial-publication")
    draft = fixture["config"](WEB, origin)
    probe = {"id": "probe", "listenerId": "http", "host": HOST, "pathPrefix": "/probe",
             "action": "proxy", "serviceId": "origin"}
    draft["routes"].append(probe)
    commit(admin, 0, draft)
    mark("configured-plugins")
    rows = plugins(admin, 1, "auth-v1", "meter-v1")
    check(set(rows) == {"auth-v1", "meter-v1"} and not any(r["sampled"] for r in rows.values()),
          "unused plugins")
    mark("auth")
    fetch(WEB, "/auth", 401)
    check(plugins(admin, 1, "auth-v1", "meter-v1")["auth-v1"]["lastAuthorization"] == "rejected",
          "local rejection")
    fetch(WEB, "/auth", 401, headers={"Authorization": "Bearer " + random_password()})
    auth = plugins(admin, 1, "auth-v1", "meter-v1")["auth-v1"]
    check(auth["lastAuthorization"] == "denied" and auth["denied"] == 2, "plugin denial")
    fetch(WEB, "/auth", headers={"Authorization": "Bearer " + values["token"]})
    check(origin.calls == ["/auth"] and not origin.leaked, "authorization forwarding")

    mark("first-event")
    key = {"X-API-Key": values["team"]}
    stream_headers = {"Host": HOST, "Authorization": "Bearer " + values["team"],
                      "Content-Type": "application/json"}
    body = {"model": "demo", "stream": True, "messages": [{"role": "user", "content": "ping"}]}
    with contextlib.closing(http.client.HTTPConnection(LOCAL, WEB, timeout=TIMEOUT)) as conn:
        conn.request("POST", "/ai/v1/chat/completions", json.dumps(body), stream_headers)
        with conn.getresponse() as stream:
            check(stream.status == 200 and b"hello" in stream.readline(), "first event")
            old = stream.headers["X-Request-Id"]
            try:
                mark("new-binding")
                settled(admin, 1, "auth-v1", "meter-v1", first=0, pending=1)
                usage = next(p for p in draft["policies"] if p["id"] == "usage")
                usage["plugin"]["id"] = "meter-v2"
                commit(admin, 1, draft)
                new = fetch(WEB, "/meter/new", headers=key)[0]["X-Request-Id"]
                settled(admin, 2, "auth-v1", "meter-v2", first=0, second=1, pending=1)
                second = {new: ("2", "meter", "0", "0")}
                mark("live-ledgers")
                ledger("v2", second)
                ledger("v1", {})
            finally:
                origin.release.set()
            check(b"data: [DONE]" in stream.read(), "old stream ended early")

    mark("finished-ledgers")
    settled(admin, 2, "auth-v1", "meter-v2", first=1, second=1)
    first = {old: ("1", "ai", "7", "3")}
    ledger("v1", first)
    ledger("v2", second)

    mark("rollback")
    result = admin.call("/rollback", {"baseRevision": 2, "revision": 1, "reason": "Switch back"})
    check(result["revision"] == 3, "rollback revision")
    restored = fetch(WEB, "/meter/again", headers=key)[0]["X-Request-Id"]
    check(len({new, old, restored}) == 3, "unique request IDs")
    settled(admin, 3, "auth-v1", "meter-v1", first=2, second=1)
    first[restored] = ("3", "meter", "0", "0")
    ledger("v1", first)
    ledger("v2", second)
    check(not origin.leaked, "unexpected forwarded credential")


def offline(admin, origin, values):
    mark("offline-denial")
    fetch(WEB, "/auth", 503, headers={"Authorization": "Bearer " + values["token"]})
    fetch(WEB, "/meter/offline", 503, headers={"X-API-Key": values["team"]})
    fetch(WEB, "/probe")
    check(origin.calls == ["/probe"] and counters(admin)["unavailable"] >= 2, "offline behavior")
    settled(admin, 3, "auth-v1", "meter-v1", first=2, second=1)
    rows = plugins(admin, 3, "auth-v1", "meter-v1")
    for name in ("auth-v1", "meter-v1"):
        row = rows[name]
        check(row["lastAuthorization"] == "offline" and row["unavailable"] == 1
              and row["inFlight"] == row["reportPending"] == 0, "offline plugin drain")
    mark("remove-routes")
    current = admin.call("/config")
    check(current["revision"] == 3, "unexpected active state")
    draft = current["config"]
    draft["policies"], draft["aiTargets"] = [], []
    draft["routes"] = [r for r in draft["routes"] if r["id"] == "probe"]
    commit(admin, 3, draft)
    for path in ("/auth", "/meter", "/ai"):
        fetch(WEB, path, 404)
    fetch(WEB, "/probe")
    check(origin.calls == ["/probe", "/probe"], "disabled paths reached the origin")
    settled(admin, 4, first=2, second=1)


def main(phase):
    mark("private-loopback")
    interfaces = Path("/proc/net/dev").read_text().splitlines()[2:]
    check(os.geteuid() == 10001 and {s.split(":")[0].strip() for s in interfaces} == {"lo"},
          "only run in the disposable gateway namespace")
    values = json.load(sys.stdin)
    guest = Admin(9080)

    def ready():
        try:
            return guest.call("/status")["initialized"] == (phase == "offline")
        except (OSError, http.client.HTTPException):
            return False

    mark("admin-ready")
    wait_until(ready, "wait for gateway")
    admin = guest.session("pluginlab", values["password"], "admin", bootstrap=(phase == "switch"))
    mark("private-origin")
    with http.server.ThreadingHTTPServer((LOCAL, ORIGIN), Origin) as origin:
        origin.calls, origin.leaked = [], False
        origin.release = threading.Event()
        thread = threading.Thread(target=origin.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            {"switch": switch, "offline": offline}[phase](admin, origin, values)
        finally:
            origin.release.set()
            origin.shutdown()
            thread.join()
    print("PASS " + phase, flush=True)


if __name__ == "__main__":
    main(sys.argv[1])
