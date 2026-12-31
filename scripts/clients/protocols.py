"""GP-12 synthetic sessions. Only server-local setup/observation may bypass the proxy."""

import re
import secrets


PORTS = {"postgres": 5432, "mysql": 3306, "redis": 6379, "ssh": 2222}
USERS = {"postgres": "postgres", "mysql": "mysql", "redis": "redis", "ssh": "gp"}
ENTRY = 12000


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def query(protocol, local=False):
    host, port = ("127.0.0.1", PORTS[protocol]) if local else ("gateway", ENTRY)
    if protocol == "postgres":
        return ["psql", "-XqwAt", "-v", "ON_ERROR_STOP=1", "-h", host, "-p", str(port),
                "-U", "gp", "-d", "gp", "-F", "|"]
    if protocol == "mysql":
        return ["mysql", "--defaults-file=/tmp/gp.cnf", "--protocol=TCP",
                "--connect-timeout=4", "--skip-reconnect", "--batch", "--unbuffered",
                "--skip-column-names", "-h", host, "-P", str(port), "-u", "gp", "gp"]
    require(protocol == "redis", "unsupported database")
    return ["redis-cli", "--raw", "-h", host, "-p", str(port)]


def ssh_options():
    return ["-F", "/dev/null", "-i", "/tmp/id", "-o", "IdentitiesOnly=yes",
            "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-o", "UpdateHostKeys=no",
            "-o", "StrictHostKeyChecking=yes", "-o", "GlobalKnownHostsFile=/dev/null",
            "-o", "UserKnownHostsFile=/tmp/known_hosts"]


def shell(held):
    remote = "cat /tmp/node"
    if held:
        remote = ("test -t 0 && stty -echo && cat /tmp/node && touch /tmp/active "
                  "&& read -r line && test \"$line\" = resume && cat /tmp/node")
    return ["ssh", *ssh_options(), "-tt" if held else "-T", "-p", str(ENTRY),
            "gp@gateway", remote]


SSHD = r"""
set -eu
umask 077
printf 'gp:%s\n' "$GP_PASSWORD" | chpasswd
unset GP_PASSWORD
mkdir /home/gp/.ssh
printf '%s\n' "$GP_PUBLIC" > /home/gp/.ssh/authorized_keys
chown -R gp:gp /home/gp/.ssh
ssh-keygen -q -t ed25519 -N '' -f /tmp/host
umask 022
printf '%s\n' "$GP_NODE" >/tmp/node
exec /usr/sbin/sshd -D -e -f /dev/null -h /tmp/host -p 2222 \
  -o PermitRootLogin=no -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no \
  -o AuthenticationMethods=publickey -o AllowUsers=gp -o DisableForwarding=yes \
  -o 'Subsystem=sftp internal-sftp'
"""

REDIS = r"""
umask 077
printf 'bind 0.0.0.0\nrequirepass %s\n' "$REDISCLI_AUTH" >/tmp/gp.conf
exec redis-server /tmp/gp.conf --save "" --appendonly no
"""

SQL_READ = "SELECT CONCAT(marker, ':', counter) FROM gp_node;\n"
SQL_HEAD = "BEGIN;\nUPDATE gp_node SET counter=counter+1;\n" + SQL_READ
SQL_TAIL = "COMMIT;\nBEGIN;\nUPDATE gp_node SET counter=counter+9;\nROLLBACK;\n" + SQL_READ


class Case:
    def __init__(self, lab, protocol):
        self.lab, self.protocol = lab, protocol
        self.password = secrets.token_hex(24)
        self.auth = {
            "postgres": {"PGPASSWORD": self.password, "PGCONNECT_TIMEOUT": "4"},
            "redis": {"REDISCLI_AUTH": self.password},
        }.get(protocol, {})

    def start(self):
        client = ["--read-only", "--cap-drop=ALL", "--user", USERS[self.protocol],
                  "--entrypoint", "/bin/sh"]
        self.lab.create("client", client, ["-ec", "exec sleep 3600"], self.auth)
        if self.protocol == "ssh":
            self.lab.execute("client", ["ssh-keygen", "-q", "-t", "ed25519",
                                        "-N", "", "-f", "/tmp/id"])
            self.public = self.lab.execute("client", ["cat", "/tmp/id.pub"]).strip()
        for node in "ab":
            self.start_server(node)
        if self.protocol == "mysql":
            for role in ("client", "node-a", "node-b"):
                self.lab.execute(role, ["sh", "-ec", "umask 077; cat >/tmp/gp.cnf"],
                                 "[client]\npassword=" + self.password + "\n")
        if self.protocol == "ssh":
            self.trust_servers()
        else:
            for node in "ab":
                self.seed(node)

    def start_server(self, node):
        options, args, env = [], [], dict(self.auth)
        if self.protocol == "postgres":
            options = ["--tmpfs", "/var/lib/postgresql/data:size=192m"]
            env.update(POSTGRES_USER="gp", POSTGRES_DB="gp", POSTGRES_PASSWORD=self.password)
        elif self.protocol == "mysql":
            options = ["--tmpfs", "/var/lib/mysql:size=512m"]
            args = ["--skip-log-bin", "--innodb-buffer-pool-size=32M", "--max-connections=20"]
            env.update(MYSQL_USER="gp", MYSQL_DATABASE="gp", MYSQL_PASSWORD=self.password,
                       MYSQL_ROOT_PASSWORD=secrets.token_hex(24))
        elif self.protocol == "redis":
            options = ["--user", "redis", "--entrypoint", "/bin/sh",
                       "--tmpfs", "/data:size=16m,mode=1777"]
            args = ["-ec", REDIS]
        else:
            options = ["--entrypoint", "/bin/sh"]
            args = ["-ec", SSHD]
            env.update(GP_NODE=node, GP_PUBLIC=self.public, GP_PASSWORD=secrets.token_hex(24))
        self.lab.create("node-" + node, options, args, env)

    def local(self, node, statement):
        return self.lab.execute("node-" + node, query(self.protocol, local=True), statement)

    def seed(self, node):
        redis = self.protocol == "redis"
        ping, reply = ("PING\n", "PONG") if redis else ("SELECT 1;\n", "1")
        self.lab.until(lambda: self.local(node, ping).strip() == reply,
                       "node-" + node + " startup", timeout=100)
        if redis:
            require(self.local(node, f"MSET gp_node {node} gp_count 0\n").strip() == "OK",
                    "redis initialization failed")
        else:
            self.local(node, "CREATE TABLE gp_node (marker CHAR(1), counter INTEGER);\n"
                       f"INSERT INTO gp_node VALUES ('{node}', 0);\n")

    def trust_servers(self):
        known = []
        for node in ("node-a", "node-b"):
            self.lab.until(lambda: self.lab.execute(node, ["test", "-s", "/tmp/node"]) == "",
                           node + " host key")
            public = self.lab.execute(node, ["cat", "/tmp/host.pub"]).split()
            require(len(public) >= 2 and public[0] == "ssh-ed25519", "unexpected host key")
            known.append(f"[gateway]:{ENTRY} {public[0]} {public[1]}\n")
        require(known[0] != known[1], "SSH servers must have separate host keys")
        self.lab.execute("client", ["sh", "-ec", "umask 077; cat >/tmp/known_hosts"],
                         "".join(known))

    def transfer(self):
        self.lab.execute("client", ["dd", "if=/dev/urandom", "of=/tmp/original",
                                    "bs=1024", "count=64"])
        scp = ["scp", *ssh_options(), "-P", str(ENTRY)]
        remote = "gp@gateway:/tmp/copied"
        self.lab.execute("client", [*scp, "/tmp/original", remote])
        self.lab.execute("client", [*scp, remote, "/tmp/returned"])
        self.lab.execute("client", ["cmp", "/tmp/original", "/tmp/returned"])
        self.lab.execute("node-b", ["test", "-s", "/tmp/copied"])

    def verify(self, node, counter):
        if self.protocol == "ssh":
            command, data, expected = shell(False), "", [node]
        elif self.protocol == "redis":
            command, data, expected = query("redis"), "MGET gp_node gp_count\n", [node, str(counter)]
        else:
            command, data, expected = query(self.protocol), SQL_READ, [f"{node}:{counter}"]
        require(self.lab.execute("client", command, data).splitlines() == expected,
                "incorrect node or committed value")

    def held(self, node):
        if self.protocol == "ssh":
            self.lab.execute("node-" + node, ["rm", "-f", "/tmp/active"])
            return shell(True), "", "resume\n"
        if self.protocol == "redis":
            return query("redis"), "GET gp_node\nCLIENT SETNAME gp12\nMULTI\nINCR gp_count\n", \
                "EXEC\nMGET gp_node gp_count\n"
        lock = "SELECT GET_LOCK('gp12', 0);\n" if self.protocol == "mysql" else ""
        return query(self.protocol), SQL_HEAD + lock, SQL_TAIL

    def active(self, node):
        # Observe app state, not just SYN acceptance or stdout buffering by client CLIs.
        if self.protocol == "ssh":
            return self.lab.execute("node-" + node, ["test", "-f", "/tmp/active"]) == ""
        if self.protocol == "redis":
            return any({"name=gp12", "multi=1"}.issubset(line.split())
                       for line in self.local(node, "CLIENT LIST\n").splitlines())
        statement = ("SELECT IS_USED_LOCK('gp12') IS NOT NULL;\n" if self.protocol == "mysql"
                     else "SELECT count(*) FROM pg_stat_activity WHERE datname='gp' "
                          "AND state='idle in transaction';\n")
        return self.local(node, statement).strip() == "1"

    def idle_transaction(self, node):
        # Observe the already updated row's transaction through a separate local
        # connection. Neither the process ID nor transaction ID enters the report.
        require(self.protocol == "postgres", "transaction identity requires PostgreSQL")
        rows = self.local(node, "SELECT pid, backend_xid FROM pg_stat_activity "
                                "WHERE datname='gp' AND state='idle in transaction';\n").strip()
        if not rows:
            return None
        require(re.fullmatch(r"[1-9][0-9]*\|[1-9][0-9]*", rows), "expected one idle write transaction")
        return rows

    def expected(self, node, counter=1):
        if self.protocol == "ssh":
            return [node, node]
        if self.protocol == "redis":
            return [node, "OK", "OK", "QUEUED", str(counter), node, str(counter)]
        row = f"{node}:{counter}"
        return [row] + (["1"] if self.protocol == "mysql" else []) + [row]
